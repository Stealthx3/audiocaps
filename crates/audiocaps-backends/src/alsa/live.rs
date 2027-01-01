// SPDX-License-Identifier: LGPL-2.1-or-later
//! The alsa-lib reader. Passive rules, all enforced here:
//!
//! - A PCM is opened only with `SND_PCM_NONBLOCK`, only when no sound server manages the cards,
//!   and only when `/proc` shows a free sub-device. The open reads the parameter *ranges*
//!   (`snd_pcm_hw_params_any`) and channel maps; `hw_params` is never installed, nothing is
//!   prepared, started or written, and the handle is closed straight away.
//! - Control devices are opened read-only in effect: elements are listed and read, never written,
//!   locked or subscribed.
//! - The configuration is read with `snd_config_update`, which loads files only; no PCM plugin
//!   is instantiated, so nothing connects to PulseAudio, PipeWire or JACK.

use alsa::hctl::HCtl;
use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Direction, Output};

use super::dump::{
    AlsaDump, CardDump, ControlDump, DUMP_FORMAT, HwRanges, NotOpened, PcmDump, PcmResult,
    StreamDir,
};
use crate::root::SystemRoot;
use audiocaps_parse::procfs;

/// Standard rates tested against a device's rate range.
pub const STANDARD_RATES: [u32; 17] = [
    5512, 8000, 11025, 16000, 22050, 32000, 44100, 48000, 64000, 88200, 96000, 176400, 192000,
    352800, 384000, 705600, 768000,
];

const EBUSY: i32 = 16;

/// Whether a control is one the backend reads: jacks, IEC958 switches/status, ELD.
pub fn wanted_control(name: &str) -> bool {
    name.ends_with(" Jack") || name.starts_with("IEC958") || name == "ELD"
}

static CONFIG_CACHE: std::sync::Mutex<Option<std::sync::Arc<String>>> = std::sync::Mutex::new(None);

/// Reads the global configuration as alsa-lib loads it. alsa-lib reloads only when a
/// configuration file changed; until then the saved text is reused.
pub fn read_config() -> Result<std::sync::Arc<String>, String> {
    let reloaded = alsa::config::update().map_err(|e| e.to_string())?;
    let mut cache = CONFIG_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if !reloaded && let Some(c) = cache.as_ref() {
        return Ok(c.clone());
    }
    let cfg = alsa::config::update_ref().map_err(|e| e.to_string())?;
    let mut out = Output::buffer_open().map_err(|e| e.to_string())?;
    cfg.save(&mut out).map_err(|e| e.to_string())?;
    let text = std::sync::Arc::new(out.buffer_string(|b| String::from_utf8_lossy(b).into_owned()));
    *cache = Some(text.clone());
    Ok(text)
}

/// The refusal behind alsa-lib's "no such file" or "no such device". It looks a card up through the
/// control node, and when it may not open that node it says the card is missing. So the node is
/// opened here once more, the way alsa-lib just tried to.
fn hidden_refusal(control: &str, errno: i32) -> Option<std::io::Error> {
    use std::os::unix::fs::OpenOptionsExt;
    if !matches!(errno, 2 | 6 | 19) {
        return None;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open(control)
        .err()
        .filter(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
}

/// Reads the wanted controls of one card.
pub fn read_controls(card: u32) -> Result<Vec<ControlDump>, String> {
    let h = HCtl::new(&format!("hw:{card}"), true).map_err(|e| {
        let node = format!("/dev/snd/controlC{card}");
        match hidden_refusal(&node, e.errno().abs()) {
            Some(why) => format!("{node}: {why}"),
            None => e.to_string(),
        }
    })?;
    h.load().map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for elem in h.elem_iter() {
        let Ok(id) = elem.get_id() else { continue };
        let Ok(name) = id.get_name() else { continue };
        if !wanted_control(name) {
            continue;
        }
        let Ok(info) = elem.info() else { continue };
        let count = info.get_count();
        let ty = info.get_type();
        let kind = match ty {
            alsa::ctl::ElemType::Boolean => "boolean",
            alsa::ctl::ElemType::Integer => "integer",
            alsa::ctl::ElemType::Integer64 => "integer64",
            alsa::ctl::ElemType::Enumerated => "enumerated",
            alsa::ctl::ElemType::Bytes => "bytes",
            alsa::ctl::ElemType::IEC958 => "iec958",
            alsa::ctl::ElemType::None => "none",
        };
        let mut values = Vec::new();
        if let Ok(v) = elem.read() {
            match ty {
                alsa::ctl::ElemType::Bytes => {
                    if let Some(b) = v.get_bytes() {
                        values = b
                            .iter()
                            .take(count as usize)
                            .map(|&x| i64::from(x))
                            .collect();
                    }
                }
                _ => {
                    for i in 0..count.min(128) {
                        let x = match ty {
                            alsa::ctl::ElemType::Boolean => v.get_boolean(i).map(i64::from),
                            alsa::ctl::ElemType::Integer => v.get_integer(i).map(i64::from),
                            alsa::ctl::ElemType::Integer64 => v.get_integer64(i),
                            alsa::ctl::ElemType::Enumerated => v.get_enumerated(i).map(i64::from),
                            _ => None,
                        };
                        if let Some(x) = x {
                            values.push(x);
                        }
                    }
                }
            }
        }
        out.push(ControlDump {
            iface: format!("{:?}", id.get_interface()).to_ascii_lowercase(),
            name: name.to_string(),
            device: id.get_device(),
            index: id.get_index(),
            kind: kind.to_string(),
            values,
        });
    }
    Ok(out)
}

/// Whether `/proc` shows the PCM with no free sub-device, and the owner if known.
pub fn busy(root: &SystemRoot, card: u32, device: u32, stream: StreamDir) -> Option<Option<u32>> {
    let s = match stream {
        StreamDir::Playback => 'p',
        StreamDir::Capture => 'c',
    };
    let base = format!("/proc/asound/card{card}/pcm{device}{s}");
    let info = procfs::parse_pcm_info(&root.read_string(&format!("{base}/info")).ok()?);
    if info.subdevices_avail != Some(0) {
        return None;
    }
    let owner = root
        .read_string(&format!("{base}/sub0/status"))
        .ok()
        .and_then(|t| match procfs::parse_pcm_status(&t) {
            procfs::PcmStatus::Open { owner_pid, .. } => owner_pid,
            procfs::PcmStatus::Closed => None,
        });
    Some(owner)
}

type RangeKey = (u32, String, u32, StreamDir, u64);

/// Ranges already read, by (card index, card id, device, direction, signature). The signature covers
/// the card itself and the attached HDMI/DP sink (see `signature`), so a free PCM is opened once per
/// card and sink, and later probes reuse the result, with or without a watch. A watch also clears it
/// on kernel hotplug events.
static RANGE_CACHE: std::sync::Mutex<Vec<(RangeKey, HwRanges)>> = std::sync::Mutex::new(Vec::new());

/// Forgets cached ranges (after a hotplug event).
pub(crate) fn invalidate_cache() {
    RANGE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// What a PCM's ranges depend on besides its name: which card it is, and the HDMI/DP sink. The kernel's HDMI
/// constraint for an open stream comes from the sink's ELD, so ranges read with one sink attached
/// are wrong for the next. The signature covers the card's ELD texts (`/proc/asound/cardN/eld#*`)
/// and its ELD and HDMI/DP jack controls; it changes whenever a sink comes, goes or is replaced.
fn signature(root: &SystemRoot, card: u32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    crate::sysfs::card_identity(root, card).hash(&mut h);
    let dir = format!("/proc/asound/card{card}");
    let mut names: Vec<String> = root
        .read_dir(&dir)
        .map(|v| v.into_iter().map(|e| e.name).collect())
        .unwrap_or_default();
    names.retain(|n| n.starts_with("eld#"));
    names.sort();
    for n in names {
        root.read_string(&format!("{dir}/{n}"))
            .unwrap_or_default()
            .hash(&mut h);
        n.hash(&mut h);
    }
    if root.is_live() {
        for c in read_controls(card).unwrap_or_default() {
            if c.name == "ELD" || c.name.ends_with(" Jack") && c.name.contains("HDMI/DP") {
                (&c.name, c.device, &c.values).hash(&mut h);
            }
        }
    }
    h.finish()
}

/// Reads one PCM's hardware parameter ranges, if the passive rules allow opening it.
pub fn read_pcm(
    root: &SystemRoot,
    card: u32,
    device: u32,
    stream: StreamDir,
    managing_server: Option<&str>,
) -> PcmResult {
    let sink = signature(root, card);
    read_pcm_with(root, card, device, stream, managing_server, sink, || {
        let dir = match stream {
            StreamDir::Playback => Direction::Playback,
            StreamDir::Capture => Direction::Capture,
        };
        let pcm = PCM::new(&format!("hw:{card},{device}"), dir, true)?;
        let r = HwParams::any(&pcm).map(|hw| ranges(&pcm, &hw));
        drop(pcm);
        r
    })
}

/// `read_pcm` with the device open passed in, and the sink signature it was read under.
fn read_pcm_with(
    root: &SystemRoot,
    card: u32,
    device: u32,
    stream: StreamDir,
    managing_server: Option<&str>,
    sink: u64,
    open: impl FnOnce() -> Result<HwRanges, alsa::Error>,
) -> PcmResult {
    if let Some(server) = managing_server {
        return PcmResult::NotOpened {
            reason: NotOpened::ManagedByServer,
            detail: Some(server.to_string()),
        };
    }
    let key: Option<RangeKey> = root
        .read_string(&format!("/proc/asound/card{card}/id"))
        .ok()
        .map(|id| (card, id.trim().to_string(), device, stream, sink));
    // Ranges read from a free open with the same sink attached are the device's own, also while
    // the PCM is in use now.
    if let Some(k) = &key
        && let Some((_, r)) = RANGE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(ck, _)| ck == k)
    {
        return PcmResult::Ranges(r.clone());
    }
    if let Some(owner) = busy(root, card, device, stream) {
        return PcmResult::NotOpened {
            reason: NotOpened::Busy,
            detail: owner.map(|p| format!("owner pid {p}")),
        };
    }
    let ranges = match open() {
        Ok(r) => r,
        Err(e) => {
            let errno = e.errno().abs();
            return if errno == EBUSY {
                PcmResult::NotOpened {
                    reason: NotOpened::Busy,
                    detail: Some("open returned EBUSY".into()),
                }
            } else {
                let node = format!("/dev/snd/controlC{card}");
                match hidden_refusal(&node, errno) {
                    Some(why) => PcmResult::Error {
                        errno: why.raw_os_error(),
                        message: format!("{node}: {why}"),
                    },
                    None => PcmResult::Error {
                        errno: Some(errno),
                        message: e.to_string(),
                    },
                }
            };
        }
    };
    if let Some(k) = key {
        let mut cache = RANGE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|(ck, _)| !(ck.0 == k.0 && ck.1 == k.1 && ck.2 == k.2 && ck.3 == k.3));
        cache.push((k, ranges.clone()));
    }
    PcmResult::Ranges(ranges)
}

fn ranges(pcm: &PCM, hw: &HwParams<'_>) -> HwRanges {
    let access = Access::all()
        .iter()
        .filter(|a| hw.test_access(**a).is_ok())
        .map(|a| {
            match a {
                Access::MMapInterleaved => "MMAP_INTERLEAVED",
                Access::MMapNonInterleaved => "MMAP_NONINTERLEAVED",
                Access::MMapComplex => "MMAP_COMPLEX",
                Access::RWInterleaved => "RW_INTERLEAVED",
                Access::RWNonInterleaved => "RW_NONINTERLEAVED",
            }
            .to_string()
        })
        .collect();
    // Only real format codes: alsa-lib asserts (aborts) on SND_PCM_FORMAT_UNKNOWN (-1) and on
    // codes past its mask size.
    let formats = Format::all()
        .iter()
        .filter(|f| (0..64).contains(&(**f as i32)))
        .filter(|f| hw.test_format(**f).is_ok())
        .map(|f| f.to_string())
        .collect();
    let rmin = hw.get_rate_min().unwrap_or(0);
    let rmax = hw.get_rate_max().unwrap_or(0);
    let rates: Vec<u32> = STANDARD_RATES
        .iter()
        .copied()
        .filter(|r| (rmin..=rmax).contains(r) && hw.test_rate(*r).is_ok())
        .collect();
    // A continuous clock accepts odd rates inside the range too.
    let rate_continuous = rmax > rmin + 2
        && [rmin + 1, (rmin + rmax) / 2 + 1]
            .iter()
            .all(|r| !STANDARD_RATES.contains(r) && hw.test_rate(*r).is_ok());
    let chmaps = pcm
        .query_chmaps()
        .take(32)
        .map(|(t, m)| {
            let kind = format!("{t:?}").to_ascii_lowercase();
            let positions = m.to_string();
            (
                kind,
                positions.split_whitespace().map(str::to_string).collect(),
            )
        })
        .collect();
    HwRanges {
        access,
        formats,
        channels: (
            hw.get_channels_min().unwrap_or(0),
            hw.get_channels_max().unwrap_or(0),
        ),
        rate: (rmin, rmax),
        rates,
        rate_continuous,
        period_us: (
            hw.get_period_time_min().unwrap_or(0),
            hw.get_period_time_max().unwrap_or(0),
        ),
        buffer_us: (
            hw.get_buffer_time_min().unwrap_or(0),
            hw.get_buffer_time_max().unwrap_or(0),
        ),
        chmaps,
    }
}

/// A full dump of every card and PCM, for the capture tool. Same passive rules as the probe.
pub fn dump_all(root: &SystemRoot) -> AlsaDump {
    let managing = crate::servers::managing_server(root);
    let (config, config_error) = match read_config() {
        Ok(c) => (Some(c.to_string()), None),
        Err(e) => (None, Some(e)),
    };
    let pcms = root
        .read_string("/proc/asound/pcm")
        .map(|t| procfs::parse_pcm(&t))
        .unwrap_or_default();
    let cards = root
        .read_string("/proc/asound/cards")
        .map(|t| procfs::parse_cards(&t))
        .unwrap_or_default();
    let mut out = AlsaDump {
        format: DUMP_FORMAT,
        managing_server: managing.clone(),
        config,
        config_error,
        cards: vec![],
    };
    for card in &cards {
        let (controls, controls_error) = match read_controls(card.index) {
            Ok(c) => (Some(c), None),
            Err(e) => (None, Some(e)),
        };
        let mut cd = CardDump {
            index: card.index,
            controls,
            controls_error,
            pcms: vec![],
        };
        for p in pcms.iter().filter(|p| p.card == card.index) {
            for (n, stream) in [
                (p.playback, StreamDir::Playback),
                (p.capture, StreamDir::Capture),
            ] {
                if n == 0 {
                    continue;
                }
                cd.pcms.push(PcmDump {
                    device: p.device,
                    stream,
                    result: read_pcm(root, card.index, p.device, stream, managing.as_deref()),
                });
            }
        }
        out.cards.push(cd);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_card_may_be_a_refused_one() {
        use std::os::unix::fs::PermissionsExt;
        let node = std::env::temp_dir().join(format!("audiocaps-control-{}", std::process::id()));
        std::fs::write(&node, "").unwrap();
        let path = node.to_str().unwrap();
        let errno = |given| hidden_refusal(path, given).and_then(|e| e.raw_os_error());
        assert_eq!(errno(2), None, "it opens, so the card really is missing");
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root may open it anyway.
        if !nix::unistd::geteuid().is_root() {
            assert_eq!(errno(2), Some(13));
            assert_eq!(errno(19), Some(13));
        }
        assert_eq!(errno(5), None, "other errors stay as they are");
        std::fs::remove_file(&node).unwrap();
        assert_eq!(errno(2), None);
    }

    /// A fixture with one card (`id` unique to this test, so the process-wide cache is not shared
    /// with other tests) and an HDMI PCM whose `info` and ELD text the test rewrites.
    struct Card {
        dir: std::path::PathBuf,
    }

    impl Card {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "audiocaps-range-cache-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let card = dir.join("root/proc/asound/card7");
            std::fs::create_dir_all(card.join("pcm3p")).unwrap();
            std::fs::copy(
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../tests/fixtures/htpc/manifest.json"
                ),
                dir.join("manifest.json"),
            )
            .unwrap();
            std::fs::write(card.join("id"), "RangeCacheTest\n").unwrap();
            let c = Self { dir };
            c.free(true);
            c
        }
        fn free(&self, free: bool) {
            std::fs::write(
                self.dir.join("root/proc/asound/card7/pcm3p/info"),
                format!(
                    "card: 7\ndevice: 3\nsubdevices_count: 1\nsubdevices_avail: {}\n",
                    u8::from(free)
                ),
            )
            .unwrap();
        }
        fn pci(&self, device: &str) {
            let dir = self.dir.join("root/sys/class/sound/card7/device");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("device"), device).unwrap();
        }
        fn sink(&self, eld: &str) {
            std::fs::write(self.dir.join("root/proc/asound/card7/eld#0.0"), eld).unwrap();
        }
        fn root(&self) -> SystemRoot {
            SystemRoot::fixture(&self.dir).unwrap()
        }
        fn read(&self, opened: Option<((u32, u32), u32)>) -> PcmResult {
            let root = self.root();
            let sink = signature(&root, 7);
            read_pcm_with(&root, 7, 3, StreamDir::Playback, None, sink, || {
                let (channels, rate_max) = opened.expect("the PCM must not be opened");
                Ok(HwRanges {
                    channels,
                    rate: (32_000, rate_max),
                    ..HwRanges::default()
                })
            })
        }
    }

    impl Drop for Card {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn channels(r: &PcmResult) -> Option<(u32, u32)> {
        match r {
            PcmResult::Ranges(r) => Some(r.channels),
            _ => None,
        }
    }

    /// 1.1.3: an app that probes again and again in one process (IceFin Player) kept the ranges
    /// read with the first HDMI sink attached, so a 2-channel 48 kHz receiver's ranges were
    /// reported for the TrueHD TV that replaced it. The HDMI constraint follows the sink's ELD, so
    /// the cached ranges must too.
    #[test]
    fn cached_ranges_follow_the_hdmi_sink() {
        let c = Card::new();
        c.sink("monitor_present\t\t1\neld_valid\t\t1\nmonitor_name\t\tLPCM-2CH-RECEIVER\n");
        assert_eq!(channels(&c.read(Some(((2, 2), 48_000)))), Some((2, 2)));
        // The same sink: reused, not opened again.
        assert_eq!(channels(&c.read(None)), Some((2, 2)));
        // Another sink: read again, with what the device allows for it.
        c.sink("monitor_present\t\t1\neld_valid\t\t1\nmonitor_name\t\tTRUEHD-TV\n");
        assert_eq!(channels(&c.read(Some(((2, 8), 192_000)))), Some((2, 8)));
        // Another card of the same make comes back under the same index and id, with no watch
        // running: read again.
        c.pci("0x1111");
        assert_eq!(channels(&c.read(Some(((2, 6), 96_000)))), Some((2, 6)));
        c.pci("0x2222");
        assert_eq!(channels(&c.read(Some(((2, 8), 192_000)))), Some((2, 8)));
        // In use now: the ranges read from the free device with this sink are still its own.
        c.free(false);
        assert_eq!(channels(&c.read(None)), Some((2, 8)));
        // In use with a sink never read while free: unknown (busy), never narrowed.
        c.sink("monitor_present\t\t1\neld_valid\t\t1\nmonitor_name\t\tOTHER-TV\n");
        assert!(matches!(
            c.read(None),
            PcmResult::NotOpened {
                reason: NotOpened::Busy,
                ..
            }
        ));
    }
}

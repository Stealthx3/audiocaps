// SPDX-License-Identifier: LGPL-2.1-or-later
//! Change events: a watch keeps its own event sources open and re-probes the watched scope when
//! one fires, then delivers the new snapshot with its diff.
//!
//! Sources, all passive:
//! - the kernel: an inotify watch on `/dev/snd` for device nodes appearing or disappearing
//!   (nothing under `/dev/snd` is opened; only the directory is watched);
//! - PipeWire: the watch's own session, subscribed to node, device and metadata changes;
//! - PulseAudio: a subscription to sink, source, card and server events;
//! - ALSA controls: each card's control interface, subscribed to events, for a sink's ELD or HDMI/DP
//!   jack changing (a receiver waking or going to standby). Only the control interface is opened,
//!   never a PCM, and other control traffic (volume) is drained and ignored.
//!
//! The re-probe reuses the sessions' current server state instead of reconnecting, which keeps
//! event-to-snapshot latency low. Events whose re-probe changes nothing in scope are dropped.
//!
//! A panic doesn't end the watch unseen; see [`follow`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use audiocaps_model::{
    Availability, LayerKind, ProbeScope, SCHEMA_VERSION, Snapshot, SnapshotDiff, SystemLayer,
    UnknownReason,
};
#[cfg(target_os = "linux")]
use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify, WatchDescriptor};

use crate::probe::{Prefilled, probe_inner};
use crate::root::SystemRoot;
use crate::runtime::{ProbeOptions, Shared};
use crate::server::presence;
use crate::server::pulse_live::PulseSession;
use crate::server::pw_live::PwSession;

/// What triggered an update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// The first snapshot of the watch.
    Initial,
    /// Sound device nodes appeared or disappeared (hotplug).
    Kernel,
    /// A PipeWire node, device or setting changed.
    PipeWire,
    /// A PulseAudio sink, source, card or server setting changed.
    PulseAudio,
    /// A sink's ELD or HDMI/DP jack control changed (ALSA control event).
    AlsaControl,
    /// An endpoint was added, removed, changed state or a property, or a default changed
    /// (Windows `IMMNotificationClient`); or the format matrix finished reading in the background.
    WindowsDevice,
}

/// Whether an ALSA control event can change a sink: the `ELD` control, or an HDMI/DP jack.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn sink_control(name: &str) -> bool {
    name == "ELD"
        || (name.ends_with(" Jack") && (name.starts_with("HDMI") || name.starts_with("DP")))
}

/// One card's control interface, subscribed to events.
#[cfg(target_os = "linux")]
struct CtlEvents {
    ctl: alsa::ctl::Ctl,
}

/// No ALSA control interfaces off Linux.
#[cfg(not(target_os = "linux"))]
enum CtlEvents {}

#[cfg(not(target_os = "linux"))]
impl CtlEvents {
    fn open_all() -> Vec<Self> {
        vec![]
    }

    fn drain(&self) -> bool {
        match *self {}
    }
}

/// Sound device nodes appearing or disappearing: an inotify watch on `/dev/snd`.
///
/// The folder itself comes and goes with the first and last card. The kernel doesn't report that while
/// a program still holds one of its deleted nodes open, and a folder that comes back isn't watched. So
/// its identity is compared now and then, and the watch added again.
#[cfg(target_os = "linux")]
struct DevWatch {
    inotify: Inotify,
    dir: std::path::PathBuf,
    /// Device and inode number of the folder when last looked at; `None` when it wasn't there.
    seen: Option<(u64, u64)>,
    /// The watch on that folder, if it could be added.
    wd: Option<WatchDescriptor>,
    next_look: Instant,
}

#[cfg(target_os = "linux")]
impl DevWatch {
    /// Time between two looks at the folder's identity.
    const LOOK: Duration = Duration::from_millis(250);

    fn open() -> Option<Self> {
        Self::on("/dev/snd")
    }

    fn on(dir: impl Into<std::path::PathBuf>) -> Option<Self> {
        let mut w = Self {
            inotify: Inotify::init(InitFlags::IN_NONBLOCK | InitFlags::IN_CLOEXEC).ok()?,
            dir: dir.into(),
            seen: None,
            wd: None,
            next_look: Instant::now(),
        };
        w.look();
        Some(w)
    }

    /// Whether the folder is another one than before, or gone, or back. Watches it if it isn't watched.
    fn look(&mut self) -> bool {
        use std::os::unix::fs::MetadataExt;
        self.next_look = Instant::now() + Self::LOOK;
        let here = std::fs::metadata(&self.dir)
            .ok()
            .map(|m| (m.dev(), m.ino()));
        let changed = here != self.seen;
        if changed && let Some(wd) = self.wd.take() {
            // Fails when the kernel has dropped it already.
            let _ = self.inotify.rm_watch(wd);
        }
        self.seen = here;
        if here.is_some() && self.wd.is_none() {
            let flags = AddWatchFlags::IN_CREATE | AddWatchFlags::IN_DELETE;
            self.wd = self.inotify.add_watch(&self.dir, flags).ok();
        }
        changed
    }

    fn fired(&mut self) -> bool {
        let mut events = false;
        for e in self.inotify.read_events().unwrap_or_default() {
            if !e.mask.contains(AddWatchFlags::IN_IGNORED) {
                events = true;
            } else if self.wd == Some(e.wd) {
                // The kernel dropped the watch with its folder; look at once. (For a watch removed
                // here, this only confirms it.)
                self.wd = None;
                self.seen = None;
                self.next_look = Instant::now();
            }
        }
        let changed = Instant::now() >= self.next_look && self.look();
        events || changed
    }
}

/// No `/dev/snd` off Linux.
#[cfg(not(target_os = "linux"))]
enum DevWatch {}

#[cfg(not(target_os = "linux"))]
impl DevWatch {
    fn open() -> Option<Self> {
        None
    }

    fn fired(&mut self) -> bool {
        match *self {}
    }
}

#[cfg(target_os = "linux")]
impl CtlEvents {
    /// Every card's control interface under `/dev/snd`.
    fn open_all() -> Vec<Self> {
        let Ok(dir) = std::fs::read_dir("/dev/snd") else {
            return vec![];
        };
        let mut cards: Vec<u32> = dir
            .flatten()
            .filter_map(|e| {
                e.file_name()
                    .to_str()?
                    .strip_prefix("controlC")?
                    .parse()
                    .ok()
            })
            .collect();
        cards.sort_unstable();
        cards
            .into_iter()
            .filter_map(|card| {
                let ctl = alsa::ctl::Ctl::new(&format!("hw:{card}"), true).ok()?;
                ctl.subscribe_events(true).ok()?;
                Some(Self { ctl })
            })
            .collect()
    }

    /// Drains the pending events; true if one was about a sink control.
    fn drain(&self) -> bool {
        let mut hit = false;
        // Bounded, so a flood of mixer events can't stall the watch.
        for _ in 0..256 {
            match self.ctl.read() {
                Ok(Some(ev)) => {
                    let id = ev.get_id();
                    if id.get_name().is_ok_and(sink_control) {
                        hit = true;
                    }
                }
                _ => break,
            }
        }
        hit
    }
}

/// One update.
#[derive(Debug, Clone)]
pub struct WatchEvent {
    /// The new snapshot (also published as the runtime's latest). After a failure inside the library
    /// it is the last one read, with its layers unavailable (reason `internal`), and not published.
    pub snapshot: Arc<Snapshot>,
    /// Changes against the previous snapshot of this watch.
    pub diff: SnapshotDiff,
    /// What triggered it.
    pub causes: Vec<Cause>,
    /// Time from noticing the event to the new snapshot.
    pub latency: Duration,
}

/// A running watch. Dropping it stops the watch thread.
pub struct Watch {
    rx: mpsc::Receiver<WatchEvent>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Watch {
    pub(crate) fn start(
        root: SystemRoot,
        scope: ProbeScope,
        opts: ProbeOptions,
        shared: Arc<Shared>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let handle = thread::Builder::new()
            .name("audiocaps-watch".into())
            .spawn(move || run(root, scope, opts, shared, tx, s))?;
        Ok(Self {
            rx,
            stop,
            handle: Some(handle),
        })
    }

    /// Waits for the next update. `None`: the watch has ended, after an update whose diff says so
    /// (`watch_ended`).
    pub fn recv(&self) -> Option<WatchEvent> {
        self.rx.recv().ok()
    }

    /// Waits up to `timeout` for the next update.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<WatchEvent> {
        self.rx.recv_timeout(timeout).ok()
    }

    /// Whether the watch thread has ended. Updates sent before can still be waiting.
    pub fn has_ended(&self) -> bool {
        self.handle.as_ref().is_none_or(|h| h.is_finished())
    }

    /// The next update, if one is waiting.
    pub fn try_recv(&self) -> Option<WatchEvent> {
        self.rx.try_recv().ok()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

const TICK: Duration = Duration::from_millis(1);
const SETUP: Duration = Duration::from_millis(500);

struct Sources {
    inotify: Option<DevWatch>,
    /// Card control interfaces, when the scope has playback endpoints with the sink chain or ALSA.
    ctls: Option<Vec<CtlEvents>>,
    pw: Option<PwSession>,
    pulse: Option<PulseSession>,
    /// MMDevice notifications (Windows).
    devices: Option<crate::wasapi::DeviceEvents>,
    next_retry: Instant,
    /// Servers a snap's confinement refused (PipeWire, PulseAudio): not retried, since every try
    /// logs an AppArmor denial.
    refused: (bool, bool),
}

impl Sources {
    fn open(root: &SystemRoot, scope: &ProbeScope) -> Self {
        let live = matches!(root, SystemRoot::Live);
        let endpoints = !scope.endpoint_classes.is_empty() && !scope.directions.is_empty();
        let inotify = (live && endpoints).then(DevWatch::open).flatten();
        let sinks = live
            && endpoints
            && scope
                .directions
                .includes(&audiocaps_model::Direction::Playback)
            && (scope.layers.includes(&LayerKind::SinkChain)
                || scope.layers.includes(&LayerKind::AlsaUserspace));
        let mut s = Self {
            inotify,
            ctls: sinks.then(CtlEvents::open_all),
            pw: None,
            pulse: None,
            devices: (live
                && (endpoints || scope.layers.includes(&LayerKind::SoundServer))
                && crate::wasapi::source(root))
            .then(crate::wasapi::DeviceEvents::open)
            .flatten(),
            next_retry: Instant::now(),
            refused: (false, false),
        };
        if live && scope.layers.includes(&LayerKind::SoundServer) && !crate::wasapi::source(root) {
            s.connect_servers(root);
        }
        s
    }

    /// (Re)connects server sessions that aren't open, at most once a second.
    fn connect_servers(&mut self, root: &SystemRoot) {
        if Instant::now() < self.next_retry {
            return;
        }
        self.next_retry = Instant::now() + Duration::from_secs(1);
        let snap = crate::sandbox::snap_name().is_some();
        if self.pw.is_none()
            && !self.refused.0
            && let Ok(socket) = presence::pipewire(root)
        {
            let connected = PwSession::connect(&socket);
            self.refused.0 = snap && connected.is_err();
            self.pw = connected.ok().and_then(|mut s| {
                let until = Instant::now() + SETUP;
                loop {
                    match s.step(Duration::from_millis(5)) {
                        Ok(true) => return Some(s),
                        Ok(false) if Instant::now() < until => {}
                        _ => return None,
                    }
                }
            });
        }
        if self.pulse.is_none()
            && !self.refused.1
            && let Ok(server) = presence::pulse(root)
        {
            self.pulse = PulseSession::connect(server.as_deref())
                .ok()
                .and_then(|mut s| {
                    if read_pulse(&mut s) {
                        s.subscribe();
                        Some(s)
                    } else {
                        None
                    }
                });
            // libpulse connects asynchronously: a refused connection shows as a failed read.
            self.refused.1 = snap && self.pulse.is_none();
        }
    }

    /// Waits about one tick and reports what changed.
    fn poll(&mut self, root: &SystemRoot, want_servers: bool) -> Vec<Cause> {
        let mut causes = vec![];
        match &mut self.pw {
            Some(s) => match s.step(TICK) {
                Ok(_) => {
                    if s.take_changed() {
                        causes.push(Cause::PipeWire);
                    }
                }
                Err(_) => {
                    self.pw = None;
                    causes.push(Cause::PipeWire);
                }
            },
            None => thread::sleep(TICK),
        }
        if let Some(s) = &mut self.pulse {
            match s.pump() {
                Ok(()) if s.take_changed() => causes.push(Cause::PulseAudio),
                Ok(()) => {}
                Err(_) => {
                    self.pulse = None;
                    causes.push(Cause::PulseAudio);
                }
            }
        }
        if let Some(i) = &mut self.inotify
            && i.fired()
        {
            causes.push(Cause::Kernel);
            // Cards may have come or gone.
            if self.ctls.is_some() {
                self.ctls = Some(CtlEvents::open_all());
            }
        }
        // Drain every card, not just up to the first hit.
        let mut ctl_hit = false;
        for c in self.ctls.iter().flatten() {
            ctl_hit |= c.drain();
        }
        if ctl_hit {
            causes.push(Cause::AlsaControl);
        }
        if let Some(d) = &self.devices
            && d.fired()
        {
            causes.push(Cause::WindowsDevice);
        }
        if want_servers && (self.pw.is_none() || self.pulse.is_none()) {
            self.connect_servers(root);
        }
        causes
    }

    fn prefilled(&mut self, causes: &[Cause]) -> Prefilled<'_> {
        let requery = causes.contains(&Cause::PulseAudio);
        let pulse = self.pulse.as_ref().map(PulseSession::dump);
        Prefilled {
            pipewire: self.pw.as_ref().map(PwSession::dump),
            pulse: if requery { None } else { pulse },
            pulse_session: if requery { self.pulse.as_mut() } else { None },
        }
    }
}

fn read_pulse(s: &mut PulseSession) -> bool {
    let until = Instant::now() + SETUP;
    loop {
        match s.step(Duration::from_millis(2)) {
            Ok(true) => return true,
            Ok(false) if Instant::now() < until => {}
            _ => return false,
        }
    }
}

/// Runs `f` and turns a panic into its message.
fn guarded<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|e| {
        e.downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| e.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic".into())
    })
}

/// What a watch follows: event sources and the probe they trigger. Tests swap in one that panics.
trait Feed {
    /// Opens the event sources, dropping any that are open.
    fn open(&mut self);
    /// Waits about one tick and reports what changed.
    fn poll(&mut self) -> Vec<Cause>;
    /// Probes the watched scope. A panic comes back as its message.
    fn probe(&mut self, causes: &[Cause], previous: Option<&Snapshot>) -> Result<Snapshot, String>;
}

struct LiveFeed {
    root: SystemRoot,
    scope: ProbeScope,
    opts: ProbeOptions,
    want_servers: bool,
    src: Option<Sources>,
}

impl Feed for LiveFeed {
    fn open(&mut self) {
        self.src = None;
        self.src = Some(Sources::open(&self.root, &self.scope));
    }

    fn poll(&mut self) -> Vec<Cause> {
        match &mut self.src {
            Some(s) => s.poll(&self.root, self.want_servers),
            None => vec![],
        }
    }

    fn probe(&mut self, causes: &[Cause], previous: Option<&Snapshot>) -> Result<Snapshot, String> {
        if causes.contains(&Cause::Kernel) {
            crate::sysfs::invalidate_cache();
            crate::alsa::live::invalidate_cache();
        } else if causes.contains(&Cause::AlsaControl) {
            // The kernel's ELD text changes with the control.
            crate::sysfs::invalidate_cache();
        }
        let result = guarded(|| {
            let pre = match &mut self.src {
                Some(s) => s.prefilled(causes),
                None => Prefilled::default(),
            };
            probe_inner(&self.root, &self.scope, &self.opts, pre, previous)
        });
        if result.is_err()
            && causes.contains(&Cause::PulseAudio)
            && let Some(s) = &mut self.src
        {
            // The probe had this session in hand, so its state is unknown: connect again.
            let old = s.pulse.take();
            let _ = guarded(move || {
                let _closed = old;
            });
        }
        result
    }
}

/// How often in a row the event sources may fail before the watch gives up.
const MAX_FAILURES: u32 = 3;

/// Pause before the event sources are opened again after a failure.
const RETRY: Duration = if cfg!(test) {
    Duration::from_millis(5)
} else {
    Duration::from_secs(1)
};

/// The last snapshot with every layer in scope unavailable because the library failed. Its endpoints
/// are kept, with the values last read.
fn unavailable(
    last: Option<&Snapshot>,
    scope: &ProbeScope,
    generation: u64,
    why: String,
) -> Snapshot {
    let layers = LayerKind::ALL
        .iter()
        .filter(|l| scope.layers.includes(l))
        .map(|&layer| SystemLayer {
            layer,
            availability: Availability::Unknown {
                reason: UnknownReason::Internal,
                detail: Some(why.clone()),
            },
        })
        .collect();
    match last {
        Some(s) => Snapshot {
            generation,
            layers,
            ..s.clone()
        },
        None => Snapshot {
            schema_version: SCHEMA_VERSION.to_string(),
            library_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            generation,
            taken_at_ms: 0,
            source: audiocaps_model::SnapshotSource::Live,
            scope: scope.clone(),
            redaction: audiocaps_model::RedactionPolicy::default(),
            layers,
            environment: None,
            routing: None,
            servers: vec![],
            endpoints: vec![],
            software_codecs: None,
            app_request: None,
            findings: vec![],
        },
    }
}

fn run(
    root: SystemRoot,
    scope: ProbeScope,
    opts: ProbeOptions,
    shared: Arc<Shared>,
    tx: mpsc::Sender<WatchEvent>,
    stop: Arc<AtomicBool>,
) {
    // Linux sound servers; on Windows the audio engine is read through WASAPI and its notifications.
    let want_servers = matches!(root, SystemRoot::Live)
        && scope.layers.includes(&LayerKind::SoundServer)
        && !crate::wasapi::source(&root);
    let mut feed = LiveFeed {
        root,
        scope: scope.clone(),
        opts,
        want_servers,
        src: None,
    };
    follow(&mut feed, &scope, &shared, &tx, &stop);
}

/// The watch loop. A panic never ends it unseen: a probe that panics delivers an update with the
/// layers unavailable (reason `internal`), and the next change probes again. Event sources that panic
/// are opened again; if that keeps failing, the last update says that the watch has ended.
fn follow(
    feed: &mut impl Feed,
    scope: &ProbeScope,
    shared: &Shared,
    tx: &mpsc::Sender<WatchEvent>,
    stop: &AtomicBool,
) {
    let trace = std::env::var_os("AUDIOCAPS_WATCH_TRACE").is_some();
    let mut prev: Option<Arc<Snapshot>> = None;
    let mut open = false;
    // Event source failures in a row, and whether the last probe failed.
    let mut failures = 0;
    let mut failed = false;
    while !stop.load(Ordering::SeqCst) {
        let mut noticed = Instant::now();
        let polled = if open {
            guarded(|| {
                let mut causes = feed.poll();
                if !causes.is_empty() {
                    noticed = Instant::now();
                    // Coalesce a burst (a new node arrives as several events within a millisecond).
                    for c in feed.poll() {
                        if !causes.contains(&c) {
                            causes.push(c);
                        }
                    }
                }
                causes
            })
            .inspect(|_| failures = 0)
        } else {
            // After a failure, changes may have gone unseen: read again as after a hotplug.
            guarded(|| feed.open()).map(|()| match prev {
                None => vec![Cause::Initial],
                Some(_) => vec![Cause::Kernel],
            })
        };
        let causes = match polled {
            Ok(c) => c,
            Err(why) => {
                open = false;
                failures += 1;
                if failures >= MAX_FAILURES {
                    let why = format!("the watch has ended after a failure (a bug): {why}");
                    let snap = unavailable(
                        prev.as_deref(),
                        scope,
                        shared.next_generation(),
                        why.clone(),
                    );
                    let _ = tx.send(WatchEvent {
                        diff: SnapshotDiff {
                            from_generation: prev.map_or(0, |p| p.generation),
                            to_generation: snap.generation,
                            system_changed: true,
                            watch_ended: Some(why),
                            ..SnapshotDiff::default()
                        },
                        snapshot: Arc::new(snap),
                        causes: vec![],
                        latency: noticed.elapsed(),
                    });
                    return;
                }
                let until = Instant::now() + RETRY;
                while Instant::now() < until && !stop.load(Ordering::SeqCst) {
                    thread::sleep(TICK);
                }
                continue;
            }
        };
        open = true;
        if causes.is_empty() {
            continue;
        }
        let coalesced = noticed.elapsed();
        let result = feed.probe(&causes, shared.latest().as_deref());
        let generation = shared.next_generation();
        let failing = result.is_err();
        let snap = match result {
            Ok(mut snap) => {
                snap.generation = generation;
                shared.publish(snap)
            }
            // Not published: the runtime's latest stays the last one that was read.
            Err(why) => Arc::new(unavailable(
                prev.as_deref(),
                scope,
                generation,
                format!("the probe failed inside the library (a bug): {why}"),
            )),
        };
        let mut diff = match &prev {
            Some(p) => snap.diff(p),
            None => SnapshotDiff {
                from_generation: 0,
                to_generation: generation,
                added: snap.endpoints.iter().map(|e| e.id.clone()).collect(),
                ..SnapshotDiff::default()
            },
        };
        diff.system_changed |= failing != failed;
        failed = failing;
        let latency = noticed.elapsed();
        if trace {
            eprintln!(
                "watch: coalesce {:.2} ms, probe {:.2} ms, causes {causes:?}",
                coalesced.as_secs_f64() * 1e3,
                (latency - coalesced).as_secs_f64() * 1e3
            );
        }
        let first = prev.replace(snap.clone()).is_none();
        if diff.is_empty() && !first {
            continue;
        }
        let ev = WatchEvent {
            snapshot: snap,
            diff,
            causes,
            latency,
        };
        if tx.send(ev).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_device_folder_that_comes_back_is_watched_again() {
        let dir = std::env::temp_dir().join(format!("audiocaps-devwatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fires = |w: &mut DevWatch| {
            let until = Instant::now() + Duration::from_secs(2);
            while Instant::now() < until {
                if w.fired() {
                    return true;
                }
                thread::sleep(Duration::from_millis(5));
            }
            false
        };
        // No card yet.
        let mut w = DevWatch::on(&dir).unwrap();
        assert!(!w.fired());
        std::fs::create_dir(&dir).unwrap();
        assert!(fires(&mut w), "the first card");
        std::fs::write(dir.join("controlC0"), "").unwrap();
        assert!(fires(&mut w), "a node in it");
        // The last card goes while a program holds its node open.
        let held = std::fs::File::open(dir.join("controlC0")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(fires(&mut w), "the folder goes");
        thread::sleep(DevWatch::LOOK * 2);
        w.fired();
        assert!(!w.fired(), "and that is told once");
        std::fs::create_dir(&dir).unwrap();
        assert!(fires(&mut w), "it comes back");
        std::fs::write(dir.join("controlC0"), "").unwrap();
        assert!(fires(&mut w), "and is watched again");
        drop(held);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What the fake feed does next.
    #[derive(Clone, Copy, PartialEq)]
    enum Do {
        Change,
        PanicInProbe,
        PanicInPoll,
    }

    struct Fake {
        steps: std::collections::VecDeque<Do>,
        panic_in_probe: bool,
        open_panics: bool,
        opened: u32,
        stop: Arc<AtomicBool>,
    }

    impl Feed for Fake {
        fn open(&mut self) {
            self.opened += 1;
            assert!(!self.open_panics, "no sources");
        }
        fn poll(&mut self) -> Vec<Cause> {
            match self.steps.pop_front() {
                Some(Do::PanicInPoll) => panic!("source exploded"),
                Some(s) => {
                    self.panic_in_probe = s == Do::PanicInProbe;
                    vec![Cause::AlsaControl]
                }
                None => {
                    self.stop.store(true, Ordering::SeqCst);
                    vec![]
                }
            }
        }
        fn probe(&mut self, _: &[Cause], _: Option<&Snapshot>) -> Result<Snapshot, String> {
            guarded(|| {
                assert!(!self.panic_in_probe, "backend exploded");
                let mut s = unavailable(None, &ProbeScope::everything(), 0, String::new());
                s.layers.clear();
                s.taken_at_ms = 7;
                s
            })
        }
    }

    fn watch(steps: &[Do], open_panics: bool) -> (Vec<WatchEvent>, Fake, Shared) {
        let stop = Arc::new(AtomicBool::new(false));
        let mut feed = Fake {
            steps: steps.iter().copied().collect(),
            panic_in_probe: false,
            open_panics,
            opened: 0,
            stop: stop.clone(),
        };
        let shared = Shared::default();
        let (tx, rx) = mpsc::channel();
        follow(&mut feed, &ProbeScope::everything(), &shared, &tx, &stop);
        drop(tx);
        (rx.iter().collect(), feed, shared)
    }

    fn internal(s: &Snapshot) -> bool {
        matches!(
            s.layers.first().map(|l| &l.availability),
            Some(Availability::Unknown {
                reason: UnknownReason::Internal,
                ..
            })
        )
    }

    #[test]
    fn a_watch_survives_a_panicking_probe() {
        // Steps are taken in twos (a change and the burst behind it).
        let (ev, feed, shared) = watch(
            &[
                Do::PanicInProbe,
                Do::PanicInProbe,
                Do::PanicInProbe,
                Do::PanicInProbe,
                Do::Change,
                Do::Change,
            ],
            false,
        );
        // The start, one failure (the second says nothing new), the recovery.
        assert_eq!(ev.len(), 3, "{ev:?}");
        assert!(!internal(&ev[0].snapshot));
        assert!(internal(&ev[1].snapshot) && ev[1].diff.system_changed);
        assert_eq!(ev[1].snapshot.taken_at_ms, 7, "the last snapshot is kept");
        assert!(!internal(&ev[2].snapshot) && ev[2].diff.system_changed);
        assert!(ev.iter().all(|e| e.diff.watch_ended.is_none()));
        assert!(!internal(&shared.latest().unwrap()));
        assert_eq!(feed.opened, 1);
    }

    #[test]
    fn panicking_sources_are_opened_again() {
        let (ev, feed, _) = watch(&[Do::PanicInPoll], false);
        assert_eq!(ev.len(), 1);
        assert_eq!(feed.opened, 2);
    }

    #[test]
    fn a_watch_that_cannot_go_on_says_so() {
        let (ev, feed, _) = watch(&[], true);
        assert_eq!(feed.opened, MAX_FAILURES);
        assert_eq!(ev.len(), 1);
        assert!(internal(&ev[0].snapshot));
        let why = ev[0].diff.watch_ended.as_deref().unwrap();
        assert!(why.contains("no sources"), "{why}");
        let quiet = serde_json::to_value(SnapshotDiff::default()).unwrap();
        assert!(quiet.get("watch_ended").is_none());
    }

    #[test]
    fn only_sink_controls_count() {
        for n in ["ELD", "HDMI/DP,pcm=3 Jack", "HDMI Jack", "DP,pcm=8 Jack"] {
            assert!(sink_control(n), "{n}");
        }
        for n in [
            "Master Playback Volume",
            "Headphone Jack",
            "Front Mic Jack",
            "IEC958 Playback Switch",
            "ELD2",
        ] {
            assert!(!sink_control(n), "{n}");
        }
    }
}

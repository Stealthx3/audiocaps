// SPDX-License-Identifier: LGPL-2.1-or-later
//! The format-matrix cache. The matrix is about 840 `IsFormatSupported` queries per endpoint, so its
//! answers are kept per endpoint while nothing that decides them changes.
//!
//! On an HDMI/DP endpoint the exclusive and passthrough answers follow the attached sink's EDID, and
//! swapping TVs or receivers needn't change the device or mix format (the shape of the 1.1.3 range
//! cache bug on Linux). So the key holds the jack's connection state and the sink the driver
//! describes, as well as the endpoint and its formats. Change events (WS3 11.6) drop an endpoint's
//! entries with [`MatrixCache::forget`]. The key is built here, on every OS, so it is tested from
//! fixtures.
//!
//! Dropping entries never depends on the app running a watch: an entry is kept only while the
//! process listens for change events (`wasapi::notify::keep_watching`).

use std::collections::HashMap;
use std::sync::Mutex;

use super::dump::{EndpointDump, FormatAnswer, WaveFormat};

/// What decides an endpoint's matrix answers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MatrixKey {
    /// Endpoint ID.
    pub id: String,
    /// `PKEY_AudioEngine_DeviceFormat`.
    pub device_format: Option<WaveFormat>,
    /// The engine's mix format.
    pub mix_format: Option<WaveFormat>,
    /// Whether any of the endpoint's jacks is connected (`None`: no jack description).
    pub connected: Option<bool>,
    /// The sink the driver describes: manufacturer ID, product ID, port ID.
    pub sink: Option<(u16, u16, String)>,
}

impl MatrixKey {
    /// The key of an endpoint as read (its jacks and sink information included).
    pub fn of(e: &EndpointDump) -> Self {
        Self {
            id: e.id.clone(),
            device_format: e.device_format.clone(),
            mix_format: e.mix_format.clone(),
            connected: (!e.jacks.is_empty()).then(|| e.jacks.iter().any(|j| j.is_connected)),
            sink: e
                .sink
                .as_ref()
                .map(|s| (s.manufacturer_id, s.product_id, s.port_id.clone())),
        }
    }
}

/// Shared-mode and exclusive-mode answers.
pub type MatrixAnswers = (Vec<FormatAnswer>, Vec<FormatAnswer>);

/// Cached matrix answers by key. The lock is held only to look up, store or drop entries, never
/// while the matrix is asked, so a change callback's [`MatrixCache::forget`] never waits behind a
/// fill.
#[derive(Debug, Default)]
pub struct MatrixCache(Mutex<Inner>);

#[derive(Debug, Default)]
struct Inner {
    map: HashMap<MatrixKey, MatrixAnswers>,
    /// Bumped per endpoint by `forget`, for all by `clear`: a fill that started before a change
    /// doesn't store its answers after it.
    epochs: HashMap<String, u64>,
    all: u64,
}

/// Where an endpoint's entries stood when a fill started (see [`MatrixCache::epoch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Epoch(u64, u64);

impl MatrixCache {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The answers for exactly this key.
    pub fn get(&self, key: &MatrixKey) -> Option<MatrixAnswers> {
        self.inner().map.get(key).cloned()
    }

    /// Where an endpoint's entries stand now; take it before asking the matrix.
    pub fn epoch(&self, id: &str) -> Epoch {
        let i = self.inner();
        Epoch(i.epochs.get(id).copied().unwrap_or(0), i.all)
    }

    /// Keeps answers. Older entries of the same endpoint go: a new sink or format replaces them.
    /// Each insert counts as a fill, so a watch whose last snapshot had the formats pending probes
    /// again.
    pub fn insert(&self, key: MatrixKey, answers: MatrixAnswers) {
        let mut i = self.inner();
        i.map.retain(|k, _| k.id != key.id);
        i.map.insert(key, answers);
        drop(i);
        FILLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Keeps answers read since `since`, unless the endpoint changed (`forget`, `clear`) meanwhile:
    /// then they may describe the device as it was, and the next probe reads again. `watched` says
    /// whether change events reach this cache; without them nothing would ever drop the entry, so it
    /// isn't kept. Returns whether they were kept.
    pub fn insert_since(
        &self,
        key: MatrixKey,
        answers: MatrixAnswers,
        since: Epoch,
        watched: bool,
    ) -> bool {
        if !watched {
            return false;
        }
        let mut i = self.inner();
        let now = Epoch(i.epochs.get(&key.id).copied().unwrap_or(0), i.all);
        if now != since {
            return false;
        }
        i.map.retain(|k, _| k.id != key.id);
        i.map.insert(key, answers);
        drop(i);
        FILLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        true
    }

    /// Drops every entry of an endpoint (a state or property change).
    pub fn forget(&self, id: &str) {
        let mut i = self.inner();
        i.map.retain(|k, _| k.id != id);
        *i.epochs.entry(id.to_string()).or_default() += 1;
    }

    /// Drops everything (a device added or removed).
    pub fn clear(&self) {
        let mut i = self.inner();
        i.map.clear();
        i.all += 1;
    }
}

/// How many times answers were stored, process-wide: the watch re-probes when it moves.
pub static FILLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The process's cache, filled by the live reader.
pub static MATRIX: std::sync::LazyLock<MatrixCache> =
    std::sync::LazyLock::new(MatrixCache::default);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasapi::dump::{Answer, WasapiDump};

    fn hdmi() -> EndpointDump {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/synthetic-win-hdmi-tv/commands/wasapi.json"
        );
        let d: WasapiDump = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        d.endpoints.into_iter().next().unwrap()
    }

    fn answers(e: &EndpointDump) -> MatrixAnswers {
        (e.shared.clone(), e.exclusive.clone())
    }

    #[test]
    fn another_sink_on_the_same_endpoint_and_formats_misses_the_cache() {
        let cache = MatrixCache::default();
        let tv = hdmi();
        let mut avr = tv.clone();
        // A receiver in place of the TV: same endpoint, same device and mix formats.
        let s = avr.sink.as_mut().unwrap();
        s.manufacturer_id = 0x1093; // DON
        s.product_id = 0x0074;
        s.description = "AVR".into();
        for a in &mut avr.exclusive {
            a.answer = Answer::Unsupported;
        }
        assert_eq!(tv.device_format, avr.device_format);
        assert_eq!(tv.mix_format, avr.mix_format);
        cache.insert(MatrixKey::of(&tv), answers(&tv));
        assert!(
            cache.get(&MatrixKey::of(&avr)).is_none(),
            "the TV's answers served for the receiver"
        );
        cache.insert(MatrixKey::of(&avr), answers(&avr));
        assert_eq!(cache.get(&MatrixKey::of(&avr)), Some(answers(&avr)));
        // The receiver's entry replaced the TV's: going back to the TV reads again.
        assert!(cache.get(&MatrixKey::of(&tv)).is_none());
    }

    #[test]
    fn unplugging_or_another_port_changes_the_key() {
        let tv = hdmi();
        let mut off = tv.clone();
        off.jacks[0].is_connected = false;
        assert_ne!(MatrixKey::of(&tv), MatrixKey::of(&off));
        let mut port = tv.clone();
        port.sink.as_mut().unwrap().port_id = "0000000000000002".into();
        assert_ne!(MatrixKey::of(&tv), MatrixKey::of(&port));
    }

    #[test]
    fn a_change_during_a_fill_keeps_its_answers_out() {
        let cache = MatrixCache::default();
        let tv = hdmi();
        let started = cache.epoch(&tv.id);
        // A state or property change arrives while the matrix is being asked.
        cache.forget(&tv.id);
        assert!(!cache.insert_since(MatrixKey::of(&tv), answers(&tv), started, true));
        assert!(cache.get(&MatrixKey::of(&tv)).is_none());
        // A fill that started after the change is kept; another endpoint's change doesn't matter.
        let started = cache.epoch(&tv.id);
        cache.forget("another endpoint");
        assert!(cache.insert_since(MatrixKey::of(&tv), answers(&tv), started, true));
        // clear() also counts as a change.
        let started = cache.epoch(&tv.id);
        cache.clear();
        assert!(!cache.insert_since(MatrixKey::of(&tv), answers(&tv), started, true));
    }

    #[test]
    fn without_change_events_nothing_is_kept() {
        // The shape of the 1.1.3 bug: an app that only probes, with nothing to drop its entries.
        let cache = MatrixCache::default();
        let tv = hdmi();
        let started = cache.epoch(&tv.id);
        assert!(!cache.insert_since(MatrixKey::of(&tv), answers(&tv), started, false));
        assert!(cache.get(&MatrixKey::of(&tv)).is_none());
    }

    #[test]
    fn forget_drops_an_endpoint_and_clear_drops_all() {
        let cache = MatrixCache::default();
        let tv = hdmi();
        cache.insert(MatrixKey::of(&tv), answers(&tv));
        cache.forget("another endpoint");
        assert!(cache.get(&MatrixKey::of(&tv)).is_some());
        cache.forget(&tv.id);
        assert!(cache.get(&MatrixKey::of(&tv)).is_none());
        cache.insert(MatrixKey::of(&tv), answers(&tv));
        cache.clear();
        assert!(cache.get(&MatrixKey::of(&tv)).is_none());
    }
}

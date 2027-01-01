// SPDX-License-Identifier: LGPL-2.1-or-later
//! The runtime: one probe thread that owns every backend, runs the backends of a probe
//! concurrently in small steps with a deadline each, and publishes each result as a new snapshot
//! generation.
//!
//! - **Single-threaded executor.** [`run`] interleaves backend [`Task`]s round-robin on the
//!   calling thread. Each task does one bounded unit of work per step (one PCM, one card, one
//!   file group). A task that passes its backend's deadline is stopped and reports everything it
//!   didn't reach as `unknown` with reason `timeout`; the others carry on.
//! - **Probe thread.** [`Runtime`] owns the system root and runs probes on its own thread, so a
//!   backend call that blocks in the kernel can't stall the application: the caller waits at most
//!   the longest deadline plus a grace period, then gets a snapshot that says which layers timed
//!   out. A panic fails that probe only (reason `internal`), and a thread that is stuck past its
//!   deadline is replaced on the next probe.
//! - **Publishing.** Each completed probe gets the next generation number and replaces the
//!   latest snapshot (an `Arc` swap under a short lock). Queries on a snapshot never lock.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use audiocaps_model::{
    Availability, LayerKind, ProbeScope, SCHEMA_VERSION, Snapshot, SnapshotDiff, SystemLayer,
    UnknownReason,
};

use crate::root::SystemRoot;

/// Default deadline for each backend.
pub const DEFAULT_DEADLINE: Duration = Duration::from_millis(150);

/// Extra time the caller waits for the probe thread beyond the longest deadline.
const GRACE: Duration = Duration::from_millis(250);

/// How many probe threads stuck in a call may be left behind at once.
const MAX_ABANDONED: usize = 4;

/// The backends a probe runs. Deadlines are set per backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Backend {
    /// alsa-lib: PCM ranges, controls, configuration.
    Alsa,
    /// procfs and sysfs: cards, codecs, USB streams, driver state, MIDI.
    Sysfs,
    /// Environment: os-release, kernel, sandbox, servers.
    Environment,
    /// Native PipeWire client.
    PipeWire,
    /// PulseAudio client (native PulseAudio or pipewire-pulse).
    PulseAudio,
    /// BlueZ over D-Bus.
    Bluez,
    /// JACK client (never starts a server).
    Jack,
    /// CEC bus (opt-in).
    Cec,
    /// Software codec check (opt-in).
    Codecs,
    /// Active probe (opt-in).
    Active,
    /// WASAPI: endpoints, the format matrix, topology (Windows).
    Wasapi,
}

/// Probe options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOptions {
    /// Deadline for backends without their own; `None` waits for completion.
    pub default_deadline: Option<Duration>,
    /// Per-backend deadlines.
    pub deadlines: Vec<(Backend, Duration)>,
    /// Opt-in: query the CEC bus (sends query messages on HDMI-CEC). Off by default.
    pub cec: bool,
    /// Extra quirk-pack directories from the application's bundle; they override the bundled
    /// pack and the system directories.
    pub quirk_dirs: Vec<std::path::PathBuf>,
    /// Extra rule-pack directories from the application's bundle (override by code).
    pub rule_dirs: Vec<std::path::PathBuf>,
    /// What the application intends to play (for findings that compare against it).
    pub app: Option<audiocaps_model::AppRequest>,
    /// Opt-in: check which codec libraries the app could load.
    pub software_codecs: bool,
    /// Opt-in: play silence to one idle device to confirm formats.
    pub active_probe: Option<audiocaps_model::ActiveProbeRequest>,
    /// Redaction of sensitive values; `None` is the default policy (serials and Bluetooth
    /// addresses hashed, personal names masked).
    pub redaction: Option<audiocaps_model::RedactionPolicy>,
}

impl Default for ProbeOptions {
    fn default() -> Self {
        Self {
            default_deadline: Some(DEFAULT_DEADLINE),
            deadlines: vec![],
            cec: false,
            quirk_dirs: vec![],
            rule_dirs: vec![],
            app: None,
            software_codecs: false,
            active_probe: None,
            redaction: None,
        }
    }
}

impl ProbeOptions {
    /// No deadlines: every backend runs to completion (fixtures, tests, the capture tool).
    pub fn unbounded() -> Self {
        Self {
            default_deadline: None,
            deadlines: vec![],
            cec: false,
            quirk_dirs: vec![],
            rule_dirs: vec![],
            app: None,
            software_codecs: false,
            active_probe: None,
            redaction: None,
        }
    }

    /// Opts in to CEC queries, with a deadline that allows for slow buses (5 s unless set).
    pub fn with_cec(mut self) -> Self {
        self.cec = true;
        if self.default_deadline.is_some()
            && !self.deadlines.iter().any(|(b, _)| *b == Backend::Cec)
        {
            self.deadlines.push((Backend::Cec, Duration::from_secs(5)));
        }
        self
    }

    /// Opts in to the software codec check.
    pub fn with_software_codecs(mut self) -> Self {
        self.software_codecs = true;
        self
    }

    /// Opts in to an active probe of one endpoint (3 s deadline unless set).
    pub fn with_active_probe(mut self, req: audiocaps_model::ActiveProbeRequest) -> Self {
        self.active_probe = Some(req);
        if self.default_deadline.is_some()
            && !self.deadlines.iter().any(|(b, _)| *b == Backend::Active)
        {
            self.deadlines
                .push((Backend::Active, Duration::from_secs(3)));
        }
        self
    }

    /// Adds an application rule-pack directory.
    pub fn with_rule_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.rule_dirs.push(dir.into());
        self
    }

    /// Says what the application intends to play.
    pub fn with_app(mut self, app: audiocaps_model::AppRequest) -> Self {
        self.app = Some(app);
        self
    }

    /// Adds an application quirk-pack directory.
    pub fn with_quirk_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.quirk_dirs.push(dir.into());
        self
    }

    /// Sets one backend's deadline.
    pub fn with_deadline(mut self, backend: Backend, deadline: Duration) -> Self {
        self.deadlines.retain(|(b, _)| *b != backend);
        self.deadlines.push((backend, deadline));
        self
    }

    /// The deadline for `backend`.
    pub fn deadline(&self, backend: Backend) -> Option<Duration> {
        self.deadlines
            .iter()
            .find(|(b, _)| *b == backend)
            .map(|(_, d)| *d)
            .or(self.default_deadline)
    }

    /// The longest deadline over all backends, or `None` if any backend is unbounded.
    pub fn longest(&self) -> Option<Duration> {
        [
            Backend::Alsa,
            Backend::Sysfs,
            Backend::Environment,
            Backend::PipeWire,
            Backend::PulseAudio,
            Backend::Bluez,
            Backend::Jack,
            Backend::Cec,
            Backend::Codecs,
            Backend::Active,
            Backend::Wasapi,
        ]
        .iter()
        .filter(|b| **b != Backend::Cec || self.cec)
        .filter(|b| **b != Backend::Codecs || self.software_codecs)
        .filter(|b| **b != Backend::Active || self.active_probe.is_some())
        .map(|b| self.deadline(*b))
        .try_fold(Duration::ZERO, |acc, d| d.map(|d| acc.max(d)))
    }
}

/// One backend's work for one probe, done in steps.
pub(crate) trait Task<Out> {
    /// The backend, for its deadline.
    fn backend(&self) -> Backend;
    /// Does one bounded unit of work. Returns `true` when there is nothing left.
    fn step(&mut self) -> bool;
    /// Hands the results over. With `timed_out`, items not reached are reported as timeouts.
    fn finish(self: Box<Self>, out: &mut Out, timed_out: bool);
}

/// Runs tasks round-robin until each is done or past its deadline.
pub(crate) fn run<'a, Out>(
    tasks: Vec<Box<dyn Task<Out> + 'a>>,
    opts: &ProbeOptions,
    out: &mut Out,
) {
    let start = Instant::now();
    let trace = std::env::var_os("AUDIOCAPS_WATCH_TRACE").is_some();
    let mut live: Vec<(Box<dyn Task<Out> + 'a>, Option<Instant>)> = tasks
        .into_iter()
        .map(|t| {
            let d = opts.deadline(t.backend()).map(|d| start + d);
            (t, d)
        })
        .collect();
    while !live.is_empty() {
        let mut i = 0;
        while i < live.len() {
            let expired = live[i].1.is_some_and(|d| Instant::now() >= d);
            if expired {
                let (t, _) = live.swap_remove(i);
                t.finish(out, true);
                continue;
            }
            if live[i].0.step() {
                let (t, _) = live.swap_remove(i);
                if trace {
                    eprintln!(
                        "  task {:?} done at {:.2} ms",
                        t.backend(),
                        start.elapsed().as_secs_f64() * 1e3
                    );
                }
                t.finish(out, false);
                continue;
            }
            i += 1;
        }
    }
}

struct Request {
    /// When the caller stops waiting. Nobody would get the answer to a request taken after that.
    until: Option<Instant>,
    generation: u64,
    scope: ProbeScope,
    opts: ProbeOptions,
    reply: mpsc::SyncSender<Result<Snapshot, String>>,
}

/// How the probe thread probes; tests swap in one that panics or hangs.
type ProbeFn = fn(&SystemRoot, &ProbeScope, &ProbeOptions, Option<&Snapshot>) -> Snapshot;

fn live_probe(
    root: &SystemRoot,
    scope: &ProbeScope,
    opts: &ProbeOptions,
    previous: Option<&Snapshot>,
) -> Snapshot {
    let pre = crate::probe::Prefilled::default();
    crate::probe::probe_inner(root, scope, opts, pre, previous)
}

/// When the probe thread took its current request, and how long that request may take.
type Busy = Arc<Mutex<Option<(Instant, Option<Duration>)>>>;

/// The probe thread and its request channel. Replaced when the thread is found stopped or stuck.
struct Worker {
    tx: mpsc::Sender<Request>,
    /// When the thread took its current request, and how long that request may take.
    busy: Busy,
}

impl Worker {
    fn spawn(root: SystemRoot, shared: Arc<Shared>, probe: ProbeFn) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Request>();
        let busy: Busy = Arc::new(Mutex::new(None));
        let thread_busy = busy.clone();
        // Not joined: a probe stuck in the kernel must not hang the application. Once replaced or
        // dropped, its channel is closed, so it ends after its current probe.
        thread::Builder::new()
            .name("audiocaps-probe".into())
            .spawn(move || {
                for req in rx {
                    if req.until.is_some_and(|t| Instant::now() > t) {
                        continue;
                    }
                    *thread_busy.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((Instant::now(), req.opts.longest()));
                    let previous = shared.latest();
                    // A panicking backend fails this probe only; the thread lives on.
                    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        probe(&root, &req.scope, &req.opts, previous.as_deref())
                    }))
                    .map(|mut snap| {
                        snap.generation = req.generation;
                        snap
                    })
                    .map_err(|e| {
                        let msg = e
                            .downcast_ref::<&str>()
                            .map(|s| s.to_string())
                            .or_else(|| e.downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "a panic".into());
                        format!("the probe failed inside the library (a bug): {msg}")
                    });
                    *thread_busy.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    // The caller may have given up; a late result is dropped.
                    let _ = req.reply.send(out);
                }
            })?;
        Ok(Self { tx, busy })
    }

    /// Whether the thread is still on a request that should have finished by now.
    fn stuck(&self) -> bool {
        self.busy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|(at, limit)| limit.is_some_and(|d| at.elapsed() > d + GRACE))
    }
}

/// Generation counter and latest snapshot, shared by the probe thread and watches.
#[derive(Default)]
pub(crate) struct Shared {
    latest: Mutex<Option<Arc<Snapshot>>>,
    generation: AtomicU64,
}

impl Shared {
    pub(crate) fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Publishes `snap` unless a newer generation is already published.
    pub(crate) fn publish(&self, snap: Snapshot) -> Arc<Snapshot> {
        let snap = Arc::new(snap);
        let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        if latest
            .as_ref()
            .is_none_or(|l| l.generation < snap.generation)
        {
            *latest = Some(snap.clone());
        }
        snap
    }

    pub(crate) fn latest(&self) -> Option<Arc<Snapshot>> {
        self.latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// A probe context: the probe thread, the generation counter and the latest snapshot.
pub struct Runtime {
    worker: Mutex<Option<Worker>>,
    /// Threads given up on that haven't ended yet.
    abandoned: Mutex<Vec<Busy>>,
    shared: Arc<Shared>,
    root: SystemRoot,
    probe_fn: ProbeFn,
}

impl Runtime {
    /// Starts the probe thread for `root`.
    pub fn new(root: SystemRoot) -> std::io::Result<Self> {
        Self::with_probe(root, live_probe)
    }

    fn with_probe(root: SystemRoot, probe_fn: ProbeFn) -> std::io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let worker = Worker::spawn(root.clone(), shared.clone(), probe_fn)?;
        Ok(Self {
            worker: Mutex::new(Some(worker)),
            abandoned: Mutex::new(vec![]),
            shared,
            root,
            probe_fn,
        })
    }

    /// Sends `req` to the probe thread. A thread that has stopped, or is stuck past its deadline on
    /// an earlier probe, is replaced first, at most once per call. A call that never returns would
    /// cost a thread per probe, so past [`MAX_ABANDONED`] of them the last one is waited for.
    fn send(&self, mut req: Request) -> bool {
        let mut w = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(busy) = w.as_ref().filter(|w| w.stuck()).map(|w| w.busy.clone()) {
            let mut old = self.abandoned.lock().unwrap_or_else(|e| e.into_inner());
            old.retain(|b| b.lock().unwrap_or_else(|e| e.into_inner()).is_some());
            if old.len() < MAX_ABANDONED {
                // Abandon it: its channel closes here, and it ends whenever its probe returns.
                old.push(busy);
                *w = None;
            }
        }
        if let Some(worker) = w.as_ref() {
            match worker.tx.send(req) {
                Ok(()) => return true,
                Err(mpsc::SendError(r)) => req = r,
            }
        }
        match Worker::spawn(self.root.clone(), self.shared.clone(), self.probe_fn) {
            Ok(worker) => {
                let ok = worker.tx.send(req).is_ok();
                *w = Some(worker);
                ok
            }
            Err(_) => {
                *w = None;
                false
            }
        }
    }

    /// Probes `scope` and publishes the result as the latest snapshot. Returns within the longest
    /// backend deadline plus a short grace period, even if a backend call blocks.
    pub fn probe(&self, scope: &ProbeScope, opts: &ProbeOptions) -> Arc<Snapshot> {
        let generation = self.shared.next_generation();
        let (reply, rx) = mpsc::sync_channel(1);
        let until = opts.longest().map(|d| Instant::now() + d + GRACE);
        let sent = self.send(Request {
            until,
            generation,
            scope: scope.clone(),
            opts: opts.clone(),
            reply,
        });
        let result = if !sent {
            Err(unanswered(None))
        } else {
            let got = match opts.longest() {
                Some(d) => rx.recv_timeout(d + GRACE).map_err(|e| match e {
                    mpsc::RecvTimeoutError::Timeout => late(),
                    mpsc::RecvTimeoutError::Disconnected => unanswered(until),
                }),
                None => rx.recv().map_err(|_| unanswered(None)),
            };
            got.and_then(|r| r.map_err(|why| (UnknownReason::Internal, why)))
        };
        match result {
            Ok(snap) => self.shared.publish(snap),
            Err((reason, why)) => Arc::new(timed_out(scope, generation, reason, &why)),
        }
    }

    /// The latest published snapshot.
    pub fn latest(&self) -> Option<Arc<Snapshot>> {
        self.shared.latest()
    }

    /// Watches `scope`: delivers a new snapshot and its diff whenever the kernel's sound devices
    /// or a sound server change. Only the watched scope is re-probed.
    pub fn watch(
        &self,
        scope: &ProbeScope,
        opts: &ProbeOptions,
    ) -> std::io::Result<crate::watch::Watch> {
        crate::watch::Watch::start(
            self.root.clone(),
            scope.clone(),
            opts.clone(),
            self.shared.clone(),
        )
    }

    /// Probes and returns the new snapshot with its changes against the previous latest one.
    pub fn probe_diff(
        &self,
        scope: &ProbeScope,
        opts: &ProbeOptions,
    ) -> (Arc<Snapshot>, Option<SnapshotDiff>) {
        let before = self.latest();
        let snap = self.probe(scope, opts);
        let diff = before.map(|b| snap.diff(&b));
        (snap, diff)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // Closing the channel ends the thread once it finishes its current probe. It is not
        // joined: a probe stuck in the kernel must not hang the application on shutdown.
        self.worker
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
}

fn late() -> (UnknownReason, String) {
    (
        UnknownReason::Timeout,
        "the probe thread did not answer in time".to_string(),
    )
}

/// Why a request was dropped without an answer. The caller starts waiting a moment after `until` is
/// set, so it can still be there when the probe thread passes the request over: that is a timeout,
/// not a stopped thread.
fn unanswered(until: Option<Instant>) -> (UnknownReason, String) {
    if until.is_some_and(|t| Instant::now() > t) {
        return late();
    }
    (
        UnknownReason::Internal,
        "the probe thread has stopped".to_string(),
    )
}

/// A snapshot for a probe whose thread didn't answer or failed: every layer in scope is unknown
/// with `reason` (`timeout`, or `internal` for a stopped thread or a panic).
fn timed_out(scope: &ProbeScope, generation: u64, reason: UnknownReason, why: &str) -> Snapshot {
    let layers = LayerKind::ALL
        .iter()
        .filter(|l| scope.layers.includes(l))
        .map(|&layer| SystemLayer {
            layer,
            availability: Availability::Unknown {
                reason,
                detail: Some(why.to_string()),
            },
        })
        .collect();
    Snapshot {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log {
        done: Vec<(&'static str, bool, usize)>,
    }

    struct Fake {
        name: &'static str,
        backend: Backend,
        steps: usize,
        did: usize,
        sleep: Duration,
    }

    impl Task<Log> for Fake {
        fn backend(&self) -> Backend {
            self.backend
        }
        fn step(&mut self) -> bool {
            thread::sleep(self.sleep);
            self.did += 1;
            self.did >= self.steps
        }
        fn finish(self: Box<Self>, out: &mut Log, timed_out: bool) {
            out.done.push((self.name, timed_out, self.did));
        }
    }

    #[test]
    fn slow_backend_times_out_others_complete() {
        let opts = ProbeOptions::default().with_deadline(Backend::Alsa, Duration::from_millis(30));
        let tasks: Vec<Box<dyn Task<Log>>> = vec![
            Box::new(Fake {
                name: "slow",
                backend: Backend::Alsa,
                steps: 1000,
                did: 0,
                sleep: Duration::from_millis(5),
            }),
            Box::new(Fake {
                name: "quick",
                backend: Backend::Sysfs,
                steps: 3,
                did: 0,
                sleep: Duration::ZERO,
            }),
        ];
        let start = Instant::now();
        let mut log = Log::default();
        run(tasks, &opts, &mut log);
        assert!(
            start.elapsed() < Duration::from_millis(150),
            "{:?}",
            start.elapsed()
        );
        let slow = log.done.iter().find(|d| d.0 == "slow").unwrap();
        let quick = log.done.iter().find(|d| d.0 == "quick").unwrap();
        assert!(slow.1, "slow task must time out");
        assert!(slow.2 < 1000);
        assert_eq!((quick.1, quick.2), (false, 3));
    }

    #[test]
    fn unbounded_runs_to_completion() {
        let tasks: Vec<Box<dyn Task<Log>>> = vec![Box::new(Fake {
            name: "a",
            backend: Backend::Alsa,
            steps: 50,
            did: 0,
            sleep: Duration::ZERO,
        })];
        let mut log = Log::default();
        run(tasks, &ProbeOptions::unbounded(), &mut log);
        assert_eq!(log.done, vec![("a", false, 50)]);
    }

    fn quick(_: &SystemRoot, s: &ProbeScope, _: &ProbeOptions, _: Option<&Snapshot>) -> Snapshot {
        timed_out(s, 0, UnknownReason::NotExposed, "fake probe")
    }

    static PANIC_ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    fn panics_once(
        r: &SystemRoot,
        s: &ProbeScope,
        o: &ProbeOptions,
        p: Option<&Snapshot>,
    ) -> Snapshot {
        if PANIC_ONCE.swap(false, Ordering::SeqCst) {
            panic!("backend exploded");
        }
        quick(r, s, o, p)
    }

    static HANG_ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    fn hangs_once(
        r: &SystemRoot,
        s: &ProbeScope,
        o: &ProbeOptions,
        p: Option<&Snapshot>,
    ) -> Snapshot {
        if HANG_ONCE.swap(false, Ordering::SeqCst) {
            thread::sleep(Duration::from_secs(3));
        }
        quick(r, s, o, p)
    }

    fn reason(s: &Snapshot) -> Option<UnknownReason> {
        match s.layers.first().map(|l| &l.availability) {
            Some(Availability::Unknown { reason, .. }) => Some(*reason),
            _ => None,
        }
    }

    #[test]
    fn a_panicking_probe_fails_once_and_the_context_recovers() {
        let rt = Runtime::with_probe(SystemRoot::Live, panics_once).unwrap();
        let o = ProbeOptions::default();
        let first = rt.probe(&ProbeScope::everything(), &o);
        assert_eq!(reason(&first), Some(UnknownReason::Internal));
        let second = rt.probe(&ProbeScope::everything(), &o);
        assert_eq!(reason(&second), Some(UnknownReason::NotExposed));
    }

    #[test]
    fn a_stuck_probe_thread_is_replaced() {
        let rt = Runtime::with_probe(SystemRoot::Live, hangs_once).unwrap();
        let o = ProbeOptions {
            default_deadline: Some(Duration::from_millis(50)),
            deadlines: vec![],
            ..ProbeOptions::default()
        };
        let first = rt.probe(&ProbeScope::everything(), &o);
        assert_eq!(reason(&first), Some(UnknownReason::Timeout));
        // Past the old request's deadline and grace, so the next call replaces the thread.
        thread::sleep(Duration::from_millis(100));
        let t = Instant::now();
        let second = rt.probe(&ProbeScope::everything(), &o);
        assert_eq!(reason(&second), Some(UnknownReason::NotExposed));
        assert!(
            t.elapsed() < Duration::from_secs(1),
            "the new thread answered at once"
        );
    }

    fn short() -> ProbeOptions {
        ProbeOptions {
            default_deadline: Some(Duration::from_millis(1)),
            deadlines: vec![],
            ..ProbeOptions::default()
        }
    }

    #[test]
    fn abandoned_threads_are_limited() {
        fn hangs(
            _: &SystemRoot,
            s: &ProbeScope,
            _: &ProbeOptions,
            _: Option<&Snapshot>,
        ) -> Snapshot {
            thread::sleep(Duration::from_secs(30));
            timed_out(s, 0, UnknownReason::NotExposed, "hung")
        }
        let rt = Runtime::with_probe(SystemRoot::Live, hangs).unwrap();
        for _ in 0..MAX_ABANDONED + 3 {
            let s = rt.probe(&ProbeScope::everything(), &short());
            assert_eq!(reason(&s), Some(UnknownReason::Timeout));
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(rt.abandoned.lock().unwrap().len(), MAX_ABANDONED);
    }

    #[test]
    fn a_request_passed_over_is_a_timeout() {
        let now = Instant::now();
        thread::sleep(Duration::from_millis(2));
        assert_eq!(unanswered(Some(now)).0, UnknownReason::Timeout);
        let later = now + Duration::from_secs(60);
        assert_eq!(unanswered(Some(later)).0, UnknownReason::Internal);
        assert_eq!(unanswered(None).0, UnknownReason::Internal);
    }

    static TAKEN: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn a_request_nobody_waits_for_is_skipped() {
        fn slow_first(
            r: &SystemRoot,
            s: &ProbeScope,
            o: &ProbeOptions,
            p: Option<&Snapshot>,
        ) -> Snapshot {
            if TAKEN.fetch_add(1, Ordering::SeqCst) == 0 {
                thread::sleep(Duration::from_secs(1));
            }
            quick(r, s, o, p)
        }
        let rt = Runtime::with_probe(SystemRoot::Live, slow_first).unwrap();
        let all = ProbeScope::everything();
        thread::scope(|t| {
            // Without a deadline it is never taken for stuck, so the next one queues behind it.
            t.spawn(|| rt.probe(&all, &ProbeOptions::unbounded()));
            while TAKEN.load(Ordering::SeqCst) == 0 {
                thread::sleep(Duration::from_millis(1));
            }
            let s = rt.probe(&all, &short());
            assert_eq!(reason(&s), Some(UnknownReason::Timeout));
        });
        // Answered after the one in the queue was passed over.
        rt.probe(&all, &ProbeOptions::unbounded());
        assert_eq!(TAKEN.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn longest_deadline() {
        assert_eq!(ProbeOptions::unbounded().longest(), None);
        let o = ProbeOptions::default().with_deadline(Backend::Sysfs, Duration::from_millis(400));
        assert_eq!(o.longest(), Some(Duration::from_millis(400)));
        let o = ProbeOptions::unbounded().with_deadline(Backend::Alsa, Duration::from_millis(5));
        assert_eq!(o.longest(), None);
    }
}

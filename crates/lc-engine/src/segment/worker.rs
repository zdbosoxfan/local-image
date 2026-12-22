//! The Object Selection worker thread: it holds the last photo rendered for the model and runs
//! every request (render the model input, embed it, decode clicks and boxes) in turn. The
//! session only sends jobs and receives outcomes over channels, so no thread ever waits on a lock
//! the model holds, and the UI thread never runs the model.
//!
//! Every job runs under `catch_unwind`: a panic becomes an error outcome and leaves the worker
//! ready for the next job. The busy counter is decremented by a drop guard, so it can't stay
//! stuck. SAM 2.1 and its last embedding are kept by `li_seg::sam`.

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use lightcraft_develop::SegMask;

use super::{GRID, NOT_INSTALLED, Tag};
use crate::media::RenderJob;
use crate::quickseg::Model;

/// What to compute.
pub enum Kind {
    /// Load the model and embed the photo (so the first click is fast).
    Prepare,
    /// Clicks and boxes.
    Prompts(Vec<li_seg::sam::Prompt>),
    /// Panics (tests of the worker's recovery).
    #[cfg(test)]
    Panic,
}

/// One request.
pub struct Job {
    pub model: Model,
    /// Which photo and look the request is about (the key of the photo's embedding).
    pub key: u64,
    /// Renders the model input when the worker doesn't hold `key`'s.
    pub render: Option<RenderJob>,
    /// The photo's file, when it is missing on disk (for a clearer error if rendering fails).
    pub missing: Option<String>,
    pub kind: Kind,
    pub tag: Tag,
    pub reply: mpsc::Sender<Outcome>,
}

/// A finished request: the segmentation (`None`: nothing selected / nothing to report).
pub struct Outcome {
    pub tag: Tag,
    pub result: Result<Option<SegMask>, String>,
    /// A newer request for the same selection came in; this one was skipped.
    pub superseded: bool,
}

/// Counters the session reads without locking.
#[derive(Default)]
pub struct Shared {
    /// Requests queued or running.
    pub pending: AtomicUsize,
    /// Loading the model or embedding a photo right now (the slow parts).
    pub encoding: AtomicBool,
}

/// Decrements a counter when dropped (also when unwinding).
struct Done<'a>(&'a AtomicUsize);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        let _ = self.0.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| Some(n.saturating_sub(1)));
    }
}

/// Sets a flag while alive.
struct Flag<'a>(&'a AtomicBool);

impl<'a> Flag<'a> {
    fn raise(f: &'a AtomicBool) -> Self {
        f.store(true, Ordering::SeqCst);
        Flag(f)
    }
}

impl Drop for Flag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// The session's handle on the worker thread (started on the first request, restarted if it
/// ever ends).
#[derive(Default)]
pub struct Worker {
    tx: Option<mpsc::Sender<Job>>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub shared: Arc<Shared>,
}

impl Worker {
    /// Whether the thread has ended (it never should); its counters are then meaningless.
    fn dead(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| t.is_finished())
    }

    pub fn pending(&self) -> usize {
        if self.dead() { 0 } else { self.shared.pending.load(Ordering::SeqCst) }
    }

    pub fn encoding(&self) -> bool {
        !self.dead() && self.shared.encoding.load(Ordering::SeqCst)
    }

    /// Queue `job`; returns at once.
    pub fn submit(&mut self, job: Job) -> Result<(), String> {
        if self.dead() {
            // a thread that ended took its counters' meaning with it
            self.tx = None;
            self.thread = None;
            self.shared = Arc::new(Shared::default());
        }
        self.shared.pending.fetch_add(1, Ordering::SeqCst);
        let job = match &self.tx {
            Some(tx) => match tx.send(job) {
                Ok(()) => return Ok(()),
                Err(mpsc::SendError(job)) => job,
            },
            None => job,
        };
        // (re)start the thread
        let (tx, rx) = mpsc::channel();
        let shared = self.shared.clone();
        match std::thread::Builder::new().name("sam2".into()).spawn(move || run(&rx, &shared)) {
            Ok(t) => {
                self.thread = Some(t);
                self.tx = Some(tx.clone());
                tx.send(job).map_err(|_| "the AI mask worker stopped".to_string())
            }
            Err(e) => {
                let _ = self.shared.pending.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| Some(n.saturating_sub(1)));
                Err(format!("could not start the AI mask worker: {e}"))
            }
        }
    }
}

/// The model input: 8-bit RGBA.
struct Input {
    rgba: Vec<u8>,
    w: usize,
    h: usize,
}

/// The last photo rendered for the model, and the key last embedded.
#[derive(Default)]
struct State {
    input: Option<(u64, Input)>,
    embedded: Option<u64>,
}

/// Whether `later` makes `job` pointless (it asks for the same selection again).
fn supersedes(later: &Job, job: &Job) -> bool {
    match (&later.tag, &job.tag) {
        (Tag::Prepare, Tag::Prepare) => later.key == job.key,
        (Tag::Clicks { photo: a, mask: am, comp: ac, .. }, Tag::Clicks { photo: b, mask: bm, comp: bc, .. }) => (a, am, ac) == (b, bm, bc),
        _ => false,
    }
}

fn run(rx: &mpsc::Receiver<Job>, shared: &Shared) {
    let mut state = State::default();
    let mut queue: VecDeque<Job> = VecDeque::new();
    loop {
        if queue.is_empty() {
            match rx.recv() {
                Ok(j) => queue.push_back(j),
                Err(mpsc::RecvError) => return,
            }
        }
        while let Ok(j) = rx.try_recv() {
            queue.push_back(j);
        }
        let Some(mut job) = queue.pop_front() else { continue };
        let _done = Done(&shared.pending);
        if queue.iter().any(|later| supersedes(later, &job)) {
            let _ = job.reply.send(Outcome { tag: job.tag, result: Ok(None), superseded: true });
            continue;
        }
        let result = match std::panic::catch_unwind(AssertUnwindSafe(|| run_job(&mut state, shared, &mut job))) {
            Ok(r) => r,
            Err(p) => {
                let why = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
                log::error!("Object Selection panicked: {why}");
                state = State::default();
                Err("the AI model failed unexpectedly (it will be tried again on the next click)".to_string())
            }
        };
        if result.is_err() {
            state = State::default();
        }
        let _ = job.reply.send(Outcome { tag: job.tag, result, superseded: false });
    }
}

/// The model input for `job.key`, rendering it when the worker doesn't hold it.
fn input<'a>(state: &'a mut State, job: &mut Job) -> Result<&'a Input, String> {
    if state.input.as_ref().is_none_or(|(k, _)| *k != job.key) {
        state.input = None;
        let r = job.render.take().ok_or("the photo is not available")?.run();
        let img = match r.rendered {
            Ok(r) => r.image,
            Err(e) => {
                return Err(match &job.missing {
                    Some(path) => format!(
                        "This photo's file is missing (moved or deleted), so it can't be analyzed for AI masks: {path}. Library ▸ Find Missing Photos can relink it."
                    ),
                    None => format!("couldn't render the photo for AI masks: {e}"),
                });
            }
        };
        let rgba = img.data.iter().flatten().copied().collect();
        state.input = Some((job.key, Input { rgba, w: img.width, h: img.height }));
    }
    state.input.as_ref().map(|(_, i)| i).ok_or_else(|| "the photo is not available".into())
}

fn run_job(state: &mut State, shared: &Shared, job: &mut Job) -> Result<Option<SegMask>, String> {
    let kind = std::mem::replace(&mut job.kind, Kind::Prepare);
    #[cfg(test)]
    #[allow(clippy::panic)]
    if matches!(kind, Kind::Panic) {
        panic!("a test panic");
    }
    let dir = match &job.model {
        Model::Dir(dir) => dir.clone(),
        #[cfg(any(test, feature = "test-masker"))]
        Model::Test(masker) => {
            return Ok(match kind {
                Kind::Prompts(prompts) => {
                    masker.object_looks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(job.key);
                    Some(masker.object(&prompts))
                }
                _ => None,
            });
        }
    };
    let key = job.key;
    let _busy = (state.embedded != Some(key)).then(|| Flag::raise(&shared.encoding));
    let never = AtomicBool::new(false);
    let Input { rgba, w, h } = input(state, job)?;
    let (w, h) = (*w, *h);
    let out = match kind {
        Kind::Prepare => li_seg::sam::prepare(&dir, key, rgba, w, h, &never).map(|installed| installed.then_some(None)),
        Kind::Prompts(prompts) => li_seg::sam::select(&dir, key, || rgba, w, h, &prompts, &never)
            .map(|prob| prob.map(|prob| Some(crate::quickseg::to_segmask(&prob, w, h, false, GRID)))),
        #[cfg(test)]
        Kind::Panic => Ok(Some(None)),
    };
    let out = out.map_err(|e| format!("{e:#}"))?.ok_or_else(|| NOT_INSTALLED.to_string())?;
    state.embedded = Some(key);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(tag: Tag, reply: &mpsc::Sender<Outcome>) -> Job {
        // an empty folder: the model is not installed there
        let dir = std::env::temp_dir().join(format!("lc-sam2-worker-none-{}", std::process::id()));
        Job { model: Model::Dir(dir), key: 1, render: None, missing: None, kind: Kind::Prepare, tag, reply: reply.clone() }
    }

    #[test]
    fn errors_come_back_and_the_counter_returns_to_zero() {
        let mut w = Worker::default();
        let (tx, rx) = mpsc::channel();
        for _ in 0..3 {
            w.submit(job(Tag::Wait, &tx)).unwrap();
        }
        for _ in 0..3 {
            let o = rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
            assert!(o.result.unwrap_err().contains("not available"));
        }
        let t = std::time::Instant::now();
        while w.pending() > 0 && t.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::yield_now();
        }
        assert_eq!(w.pending(), 0);
        assert!(!w.encoding());
    }

    #[test]
    fn a_panic_in_a_job_is_an_error_and_the_worker_carries_on() {
        let shared = Shared::default();
        let (tx, rx) = mpsc::channel();
        let (jtx, jrx) = mpsc::channel();
        let mut panics = job(Tag::Wait, &tx);
        panics.kind = Kind::Panic;
        jtx.send(panics).unwrap();
        jtx.send(job(Tag::Wait, &tx)).unwrap();
        shared.pending.store(2, Ordering::SeqCst);
        drop(jtx);
        run(&jrx, &shared);
        let first = rx.recv().unwrap();
        assert!(first.result.unwrap_err().contains("failed unexpectedly"));
        let second = rx.recv().unwrap();
        assert!(second.result.is_err(), "the next job still runs");
        assert_eq!(shared.pending.load(Ordering::SeqCst), 0, "counters reset");
        assert!(!shared.encoding.load(Ordering::SeqCst));
    }

    #[test]
    fn a_newer_request_for_the_same_selection_supersedes_a_queued_one() {
        let (tx, rx) = mpsc::channel();
        let (jtx, jrx) = mpsc::channel();
        let clicks = |n: usize| Tag::Clicks {
            photo: lightcraft_catalog::PhotoId(1),
            mask: 1,
            comp: 0,
            hint: vec![lightcraft_geom::Point::new(0.5, 0.5); n],
            exclude: vec![],
            boxes: vec![],
            live: false,
            geometry: String::new(),
        };
        for n in 1..=3 {
            jtx.send(job(clicks(n), &tx)).unwrap();
        }
        drop(jtx);
        let shared = Shared::default();
        shared.pending.store(3, Ordering::SeqCst);
        run(&jrx, &shared);
        let out: Vec<Outcome> = rx.try_iter().collect();
        assert_eq!(out.len(), 3);
        assert!(out[0].superseded && out[1].superseded && !out[2].superseded);
        assert_eq!(shared.pending.load(Ordering::SeqCst), 0);
    }
}

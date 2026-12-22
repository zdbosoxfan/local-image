//! A loaded model kept for the next run, and let go once it has gone unused for [`IDLE`], so the
//! large models (Subject, Sky, Depth, SAM 3, SAM 2.1, LaMa, AI Denoise) do not all stay resident.
//! A run in flight holds its own copy and keeps it until it ends.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Result;

/// How long a model is kept unused.
pub(crate) const IDLE: Duration = Duration::from_secs(5 * 60);

pub(crate) struct Kept<K, V>(Mutex<Slot<K, V>>);

struct Slot<K, V> {
    /// The key it was loaded for, the model and when it was last handed out.
    kept: Option<(K, V, Instant)>,
    /// Whether a thread is waiting to let it go.
    watched: bool,
}

impl<K: PartialEq + Send + 'static, V: Clone + Send + 'static> Kept<K, V> {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(Slot { kept: None, watched: false }))
    }

    fn slot(&self) -> MutexGuard<'_, Slot<K, V>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The model kept for `key`, else what `load` opens, kept in its place. The old one is let go
    /// before `load` runs, so two are never open at once.
    pub(crate) fn get_or_load(&'static self, key: K, load: impl FnOnce() -> Result<V>) -> Result<V> {
        let mut slot = self.slot();
        if let Some((kept, model, used)) = &mut slot.kept
            && *kept == key
        {
            *used = Instant::now();
            return Ok(model.clone());
        }
        slot.kept = None;
        let model = load()?;
        slot.kept = Some((key, model.clone(), Instant::now()));
        if !slot.watched {
            slot.watched = self.watch();
        }
        Ok(model)
    }

    /// Lets the model go (after it is removed).
    pub(crate) fn forget(&self) {
        drop(self.slot().kept.take());
    }

    /// Lets the model go if `stale` picks the key it was loaded for.
    pub(crate) fn forget_if(&self, stale: impl FnOnce(&K) -> bool) {
        drop(self.slot().kept.take_if(|(key, ..)| stale(key)));
    }

    /// Starts the thread that lets the model go once it is idle; whether it started.
    fn watch(&'static self) -> bool {
        let watcher = move || {
            loop {
                std::thread::sleep(IDLE / 4);
                if !self.drop_idle(Instant::now()) {
                    return;
                }
            }
        };
        std::thread::Builder::new().name("model-idle".into()).spawn(watcher).inspect_err(|e| log::warn!("models will stay loaded: {e}")).is_ok()
    }

    /// Lets the model go if it was last used [`IDLE`] or more before `now`. Whether one is still
    /// kept, to watch; when none is, the watch ends here.
    fn drop_idle(&self, now: Instant) -> bool {
        let mut slot = self.slot();
        let idle = slot.kept.as_ref().is_some_and(|(_, _, used)| now.saturating_duration_since(*used) >= IDLE);
        // dropped after the lock: closing a session takes a moment
        let gone = if idle { slot.kept.take() } else { None };
        slot.watched = slot.kept.is_some();
        let watched = slot.watched;
        drop(slot);
        drop(gone);
        watched
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn a_model_unused_for_the_idle_time_is_let_go_and_opened_again() {
        static KEPT: Kept<u32, Arc<u32>> = Kept::new();
        let first = KEPT.get_or_load(1, || Ok(Arc::new(1))).unwrap();
        assert!(Arc::ptr_eq(&first, &KEPT.get_or_load(1, || panic!("kept")).unwrap()));
        assert!(KEPT.drop_idle(Instant::now()), "used just now: kept and watched");
        assert_eq!(Arc::strong_count(&first), 2);

        assert!(!KEPT.drop_idle(Instant::now() + IDLE), "unused for the idle time: let go");
        assert_eq!(Arc::strong_count(&first), 1, "a run still holding it keeps its own");
        let again = KEPT.get_or_load(1, || Ok(Arc::new(1))).unwrap();
        assert!(!Arc::ptr_eq(&first, &again), "opened again");
    }

    #[test]
    fn another_key_lets_the_kept_model_go_before_it_loads() {
        static KEPT: Kept<u32, Arc<u32>> = Kept::new();
        let first = KEPT.get_or_load(1, || Ok(Arc::new(1))).unwrap();
        let second = KEPT.get_or_load(2, || Ok(Arc::new(Arc::strong_count(&first) as u32))).unwrap();
        assert_eq!(*second, 1, "only the caller held the first while the second loaded");
        KEPT.forget();
        assert_eq!(Arc::strong_count(&second), 1);
    }

    #[test]
    fn only_a_model_whose_key_is_picked_is_forgotten() {
        static KEPT: Kept<u32, Arc<u32>> = Kept::new();
        let model = KEPT.get_or_load(1, || Ok(Arc::new(1))).unwrap();
        KEPT.forget_if(|key| *key == 2);
        assert!(Arc::ptr_eq(&model, &KEPT.get_or_load(1, || panic!("kept")).unwrap()));
        KEPT.forget_if(|key| *key == 1);
        assert_eq!(Arc::strong_count(&model), 1);
    }
}

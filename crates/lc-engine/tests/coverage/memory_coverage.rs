use lightcraft_engine::Session;
use lightcraft_engine::memory::{
    WorkGate, cache_share, default_budget, gpu_usage, in_background, is_background, release, work_gate,
};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[test]
fn default_budget_respects_bounds() {
    let b = default_budget();
    assert!(b >= 256 << 20, "budget should be at least 256 MiB, got {b}");
    assert!(b <= 3usize << 29, "budget should be at most 1.5 GiB, got {b}");
}

#[test]
fn cache_share_is_half() {
    assert_eq!(cache_share(100), 50);
    assert_eq!(cache_share(0), 0);
    assert_eq!(cache_share(usize::MAX), usize::MAX / 2);
}

#[test]
fn work_gate_acquire_zero_is_noop() {
    let gate = WorkGate::new(10);
    let p1 = gate.acquire(5);
    let p0 = gate.acquire(0);
    assert_eq!(gate.usage(), (5, 10));
    drop(p0);
    assert_eq!(gate.usage(), (5, 10));
    drop(p1);
    assert_eq!(gate.usage(), (0, 10));
}

#[test]
fn work_gate_set_limit_wakes_waiters() {
    let gate = Arc::new(WorkGate::new(10));
    let first = gate.acquire(8);

    let gate_clone = Arc::clone(&gate);
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let permit = gate_clone.acquire(5); // blocks initially because 8+5 > 10
        tx.send(()).unwrap();
        drop(permit);
    });

    thread::sleep(Duration::from_millis(30));
    assert!(rx.try_recv().is_err(), "worker should still be blocked");

    gate.set_limit(20); // now 8+5=13 <= 20, worker should wake
    rx.recv_timeout(Duration::from_secs(1)).expect("worker should acquire after limit increase");
    handle.join().unwrap();

    drop(first);
    assert_eq!(gate.usage(), (0, 20));
}

#[test]
fn in_background_nested_restores_previous_state() {
    assert!(!is_background());
    let result = in_background(|| {
        assert!(is_background());
        let inner = in_background(|| {
            assert!(is_background());
            7
        });
        assert_eq!(inner, 7);
        assert!(is_background());
        inner + 1
    });
    assert_eq!(result, 8);
    assert!(!is_background());
}

#[test]
fn release_hands_freed_allocator_pages_back() {
    // Free well over the allocator's large-block threshold. After `release()` a second release
    // must find little left (on platforms that unmap large frees both find nothing).
    let blocks: Vec<Vec<u8>> = (1..=16).map(|i| vec![i as u8; 16 << 20]).collect();
    let last_bytes: u64 = blocks.iter().map(|b| u64::from(b[b.len() - 1])).sum();
    assert_eq!(last_bytes, 136);
    drop(blocks);
    release();
    let left = lightcraft_sysmem::release_free_memory();
    assert!(left < 64 << 20, "release() left {left} freed bytes with the allocator");
}

#[test]
fn gpu_usage_fields_are_consistent() {
    let _gpu = crate::gpu_support::lock();
    let g = gpu_usage();
    assert!(g.allocated >= g.pooled + g.retired, "allocated must include pooled and retired: {g:?}");
}

#[test]
fn session_set_memory_budget_updates_report() {
    let mut session = Session::new();
    let requested = 128 << 20; // 128 MiB
    let actual = session.set_memory_budget(requested);
    assert!(actual >= 64 << 20, "budget must be at least 64 MiB");
    assert_eq!(actual, requested, "requested budget should be accepted");

    let report = session.memory_report();
    assert_eq!(report.budget, actual);
    assert_eq!(report.cache_budget, cache_share(actual));
    assert_eq!(report.work_limit, actual / 4);
    let sum = report.thumb_sources.bytes + report.preview_sources.bytes + report.full_source.bytes + report.rendered.bytes;
    assert_eq!(report.engine_bytes, sum);
}

#[test]
fn work_gate_static_limit_matches_budget_quarter() {
    let b = lightcraft_engine::memory::budget();
    assert_eq!(work_gate().usage().1, b / 4);
}

use super::{refill_zeroed, zeroed};

/// Zeroing a large buffer on a pool with many workers and small stacks: the work is split
/// into a bounded number of pieces, so no worker's stack fills up with nested splits.
#[test]
fn zeroing_on_a_wide_pool_with_small_stacks_completes() {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(256).stack_size(256 << 10).build().unwrap();
    let v = pool.install(|| zeroed(64 << 20)).unwrap();
    assert!(v.len() == 64 << 20 && v.iter().all(|&b| b == 0));
    let mut v = v;
    v.fill(7);
    let v = pool.install(|| refill_zeroed(v, 48 << 20)).unwrap();
    assert!(v.len() == 48 << 20 && v.iter().all(|&b| b == 0));
}

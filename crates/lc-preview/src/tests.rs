use std::sync::Arc;

use li_raster::Rgba8;

use super::*;

#[test]
fn cleared_generation_cannot_read_or_repopulate_memory_or_disk() {
    let dir = std::env::temp_dir().join(format!("lc-thumbnail-generation-{}-{}", std::process::id(), next_tick()));
    let cache = Arc::new(PreviewCache::with_disk(1 << 20, &dir, 1 << 20));
    let key = hash_bytes(b"same-key");
    let old = cache.generation();
    let wrong = Arc::new(gradient(8, 8, 255));
    let correct = Arc::new(gradient(8, 8, 0));
    cache.put_at(old, key, wrong.clone());
    assert!(cache.get_at(old, key).is_some());
    cache.clear();
    assert!(cache.get(key).is_none());
    assert!(cache.get_at(old, key).is_none());
    cache.put_at(old, key, wrong.clone());
    cache.put_deferred_at(old, key, wrong);
    assert!(cache.get(key).is_none());
    assert!(cache.disk().unwrap().get(key).is_none());
    cache.put_at(cache.generation(), key, correct.clone());
    assert_eq!(cache.get(key).unwrap().as_bytes(), correct.as_bytes());
    cache.clear();
}

#[test]
fn retired_cache_keeps_its_files_but_refuses_every_read_and_write() {
    let dir = temp_dir("retire");
    let old = Arc::new(PreviewCache::with_disk(1 << 20, &dir, 1 << 20));
    let (kept, late) = (hash_bytes(b"kept"), hash_bytes(b"late"));
    let img = Arc::new(gradient(8, 8, 7));
    let generation = old.generation();
    old.put_at(generation, kept, img.clone());
    old.retire();
    assert_ne!(old.generation(), generation);
    assert!(old.get_at(generation, kept).is_none());
    assert!(old.get(kept).is_none());
    old.put_at(generation, late, img.clone());
    old.put_deferred_at(generation, late, img.clone());
    old.put(late, img.clone());
    old.put_deferred(late, img.clone());
    old.clear();
    // a replacement for the same directory still finds the valid file, and only that
    let new = PreviewCache::with_disk(1 << 20, &dir, 1 << 20);
    assert_eq!(new.get(kept).map(|i| (i.width, i.height)), Some((8, 8)), "the disk file stays (JPEG: lossy)");
    assert!(new.get(late).is_none());
    new.clear();
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-preview-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn gradient(w: usize, h: usize, seed: u8) -> Rgba8 {
    let data = (0..w * h).map(|i| [((i % w) * 255 / w) as u8, ((i / w) * 255 / h) as u8, seed, 255]).collect();
    Rgba8 { width: w, height: h, data }
}

#[test]
fn hashes_are_stable_and_distinct() {
    let a = hash_bytes(b"hello");
    assert_eq!(a, hash_bytes(b"hello"));
    assert_ne!(a, hash_bytes(b"hellp"));
    assert_eq!(Hash128::parse(&a.to_string()), Some(a));
    assert_ne!(Hasher128::new().str("ab").str("c").finish(), Hasher128::new().str("a").str("bc").finish());
    // streaming == one shot
    assert_eq!(Hasher128::new().update(b"hel").update(b"lo").finish(), a);
}

/// Golden: the content identity is standard BLAKE3 (the editor's linked-source hash,
/// published test vectors), and streaming and parsing agree with the one-shot form. The SipHash
/// cache key of the same bytes is unchanged (cache file names are derived from it).
#[test]
fn content_identity_is_blake3() {
    // BLAKE3 reference vectors (empty input, "abc")
    assert_eq!(ContentId::of(b"").to_string(), "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262");
    assert_eq!(ContentId::of(b"abc").to_string(), "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85");
    let bytes: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let id = ContentId::of(&bytes);
    // the editor's linked-source string for the same bytes
    assert_eq!(id.to_string(), blake3::hash(&bytes).to_hex().to_string());
    // cache key (golden): stable, and never taken for an identity
    assert_eq!(hash_bytes(b"hello").to_string(), SIPHASH_HELLO);
    assert_eq!(ContentId::parse(SIPHASH_HELLO), None);
    // parse round trips; junk is not an identity
    assert_eq!(ContentId::parse(&id.to_string()), Some(id));
    assert_eq!(ContentId::parse(&id.to_string().to_uppercase()), Some(id));
    for junk in ["", "hash123", "ephemeral:00", &"g".repeat(64), &"+".repeat(32)] {
        assert_eq!(ContentId::parse(junk), None, "{junk}");
    }
    // streaming in uneven chunks == one shot
    let mut h = ContentHasher::new();
    for chunk in bytes.chunks(7919) {
        h.update(chunk);
    }
    assert_eq!(h.finish(), id);
    assert_eq!(ContentHasher::new().update(b"hel").update(b"lo").finish(), ContentId::of(b"hello"));
}

const SIPHASH_HELLO: &str = "53c495508d545b11b066c30b5fc951c1";

#[test]
fn lru_evicts_least_recent_by_cost() {
    let mut l = Lru::new(10);
    l.insert(1, "a", 4);
    l.insert(2, "b", 4);
    assert_eq!(l.get(&1), Some(&"a")); // 1 is now most recent
    l.insert(3, "c", 4); // over budget: evicts 2
    assert!(l.contains(&1) && !l.contains(&2) && l.contains(&3));
    assert_eq!(l.cost(), 8);
    l.insert(4, "huge", 50); // alone over budget: kept, everything else evicted
    assert_eq!((l.len(), l.cost()), (1, 50));
    l.insert(4, "small", 1);
    assert_eq!((l.len(), l.cost()), (1, 1));
    l.retain(|k| *k != 4);
    assert!(l.is_empty());
}

#[cfg(unix)]
#[test]
fn disk_cache_misses_a_fifo_without_a_writer() {
    let dir = temp_dir("fifo");
    let cache = DiskCache::new(&dir, 40_000);
    let key = hash_bytes(b"fifo");
    let hex = key.to_string();
    let shard = dir.join(&hex[..2]);
    std::fs::create_dir_all(&shard).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(shard.join(format!("{hex}.jpg"))).status().unwrap().success());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(cache.get(key).is_none()));
    let missed = rx.recv_timeout(std::time::Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(missed, Ok(true), "a FIFO is a miss, not waited on");
}

#[test]
fn disk_cache_roundtrip_and_prune() {
    let dir = temp_dir("disk");
    let d = DiskCache::new(&dir, 40_000);
    let img = gradient(160, 100, 7);
    let k = hash_bytes(b"k1");
    assert!(d.get(k).is_none());
    d.put(k, &img);
    let back = d.get(k).expect("hit");
    assert_eq!((back.width, back.height), (160, 100));
    let err: i64 = img.data.iter().zip(&back.data).map(|(a, b)| (a[0] as i64 - b[0] as i64).abs() + (a[1] as i64 - b[1] as i64).abs()).max().unwrap();
    assert!(err < 24, "JPEG error {err}");
    assert!(back.data.iter().all(|p| p[3] == 255));
    // fill past the budget: the oldest entries go, the newest stay
    let keys: Vec<_> = (0..40u8).map(|i| hash_bytes(&[i, 1])).collect();
    for (i, k) in keys.iter().enumerate() {
        d.put(*k, &gradient(160, 100, i as u8));
    }
    assert!(d.size() <= 40_000, "{}", d.size());
    assert!(d.get(*keys.last().unwrap()).is_some());
    assert!(d.get(keys[0]).is_none());
    // a corrupt file is a miss and gets removed
    let k2 = hash_bytes(b"corrupt");
    d.put(k2, &img);
    let hex = k2.to_string();
    let p = dir.join(&hex[..2]).join(format!("{hex}.jpg"));
    std::fs::write(&p, b"not a jpeg").unwrap();
    assert!(d.get(k2).is_none());
    assert!(!p.exists());
    d.clear();
    assert_eq!(d.size(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn preview_cache_memory_then_disk() {
    let dir = temp_dir("pc");
    let k = hash_bytes(b"x");
    {
        let c = PreviewCache::with_disk(1 << 20, &dir, 1 << 24);
        c.put(k, Arc::new(gradient(64, 48, 1)));
        assert_eq!(c.mem_usage().0, 1);
        assert!(c.get(k).is_some());
    }
    // a new process: memory is empty, disk serves it
    let c = PreviewCache::with_disk(1 << 20, &dir, 1 << 24);
    assert_eq!(c.mem_usage().0, 0);
    assert_eq!(c.get(k).map(|i| i.width), Some(64));
    assert_eq!(c.mem_usage().0, 1);
    assert_eq!(c.disk().unwrap().hits.load(std::sync::atomic::Ordering::Relaxed), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pool_priorities_dedupe_and_drop() {
    let mut p: JobPool<u32, u32> = JobPool::new(1);
    // One worker, held busy by a gate job while the others queue up.
    let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let g = gate.clone();
    p.submit(
        999,
        0,
        1000,
        Box::new(move || {
            let (m, cv) = &*g;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            999
        }),
    );
    // wait until the worker took the gate job
    while p.queued() > 0 {
        std::thread::yield_now();
    }
    p.submit(1, 1, 5, Box::new(|| 1)); // off-screen thumb
    p.submit(2, 1, 10, Box::new(|| 2)); // visible thumb
    p.submit(3, 1, 100, Box::new(|| 3)); // loupe
    p.submit(2, 2, 10, Box::new(|| 22)); // newer request for slot 2 replaces the queued one
    p.submit(4, 1, 5, Box::new(|| 4));
    assert_eq!(p.queued(), 4);
    let dropped = p.reprioritize(|s, pr| if *s == 4 { None } else { Some(pr) });
    assert_eq!(dropped, vec![4]);
    {
        let (m, cv) = &*gate;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    let mut order = Vec::new();
    while order.len() < 4 {
        if let Some(d) = p.try_recv() {
            order.push((d.slot, d.key, d.result));
        } else {
            std::thread::yield_now();
        }
    }
    assert_eq!(order, vec![(999, 0, 999), (3, 1, 3), (2, 2, 22), (1, 1, 1)]);
}

#[test]
fn pool_runs_inline() {
    // No workers: run_inline drains the queue on the caller's thread (the wasm path).
    let mut p: JobPool<u8, u8> = JobPool::new(0);
    p.submit(1, 0, 1, Box::new(|| 1));
    p.submit(2, 0, 9, Box::new(|| 2));
    assert_eq!(p.run_inline(1), 1);
    assert_eq!(p.try_recv().map(|d| d.result), Some(2));
    assert_eq!(p.run_inline(10), 1);
    assert_eq!(p.try_recv().map(|d| d.result), Some(1));
}

#[test]
fn disk_cache_never_touches_foreign_files() {
    // issue #98: a library opened on a folder that already has a `thumbs/` folder
    let dir = temp_dir("foreign");
    let foreign = [
        dir.join("readme.txt"),
        dir.join("ab").join("holiday.jpg"),
        dir.join("ab").join("0123456789abcdef0123456789abcdef.jpg"), // wrong shard
        dir.join("small").join("0123456789abcdef0123456789abcdef.jpg"),
        dir.join("01").join("0123456789ABCDEF0123456789ABCDEF.jpg"), // upper case
        dir.join("01").join("0123456789abcdef0123456789abcdef.jpeg"),
        dir.join("01").join("0123456789abcdef0123456789abcdef.tmp"),
        // staging name of builds before the shared writer: not this cache's any more
        dir.join("01").join("0123456789abcdef0123456789abcdef.tmpThreadId9"),
    ];
    for p in &foreign {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![7u8; 50_000]).unwrap();
    }
    // a stale temp file of our own is cleaned up
    let own_tmp = dir.join("01").join(".lightcraft-4242-7.0123456789abcdef0123456789abcdef.jpg.pcsave.tmp");
    std::fs::write(&own_tmp, b"partial").unwrap();
    let d = DiskCache::new(&dir, 40_000);
    assert_eq!(d.size(), 7, "only the cache's own temp file counts");
    // fill past the budget (forces prunes), then clear
    for i in 0..40u8 {
        d.put(hash_bytes(&[i, 2]), &gradient(160, 100, i));
    }
    assert!(d.size() <= 40_000);
    d.clear();
    assert_eq!(d.size(), 0);
    assert!(!own_tmp.exists());
    for p in &foreign {
        assert!(p.exists(), "foreign file deleted: {}", p.display());
    }
    assert!(disk::is_cache_file("01", "0123456789abcdef0123456789abcdef.jpg"));
    assert!(!disk::is_cache_file("01", "0123456789abcdef0123456789abcdef.jpg.bak"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A shard directory that is a symlink to a folder outside the cache is neither listed, cleared,
/// pruned, read nor written.
#[cfg(unix)]
#[test]
fn disk_cache_ignores_symlinked_shard_directories() {
    let dir = temp_dir("symlink-shard");
    let outside = temp_dir("symlink-outside");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let key = hash_bytes(&[9, 9]);
    let hex = key.to_string();
    let sentinel = outside.join(format!("{hex}.jpg"));
    std::fs::write(&sentinel, vec![7u8; 50_000]).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join(&hex[..2])).unwrap();
    let d = DiskCache::new(&dir, 10);
    assert_eq!(d.size(), 0, "files behind the link are not the cache's");
    d.prune();
    assert!(sentinel.exists(), "prune followed the link");
    assert!(d.get(key).is_none(), "get read through the link");
    d.put(key, &gradient(16, 16, 1));
    assert_eq!(std::fs::metadata(&sentinel).unwrap().len(), 50_000, "put wrote through the link");
    d.clear();
    assert!(sentinel.exists(), "clear followed the link");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&outside);
}

/// Dropping a pool waits for the jobs running right now (a worker still inside a GPU render when
/// the process exits crashes NVIDIA's driver: SIGSEGV in libnvidia-glcore + Xid 13) and discards
/// the queued ones.
#[test]
fn dropping_a_pool_waits_for_running_jobs() {
    use std::sync::atomic::{AtomicU32, Ordering};
    let started = Arc::new(AtomicU32::new(0));
    let finished = Arc::new(AtomicU32::new(0));
    let ran_queued = Arc::new(AtomicU32::new(0));
    {
        let mut p: JobPool<u32, ()> = JobPool::new(1);
        let (s, f) = (started.clone(), finished.clone());
        p.submit(
            1,
            0,
            10,
            Box::new(move || {
                s.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(300));
                f.fetch_add(1, Ordering::SeqCst);
            }),
        );
        while started.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        let q = ran_queued.clone();
        p.submit(
            2,
            0,
            1,
            Box::new(move || {
                q.fetch_add(1, Ordering::SeqCst);
            }),
        );
    }
    assert_eq!(finished.load(Ordering::SeqCst), 1, "the running job finished before the pool was gone");
    assert_eq!(ran_queued.load(Ordering::SeqCst), 0, "queued jobs are discarded");
}

#[test]
fn pool_size_follows_the_compute_budget() {
    // 2-core laptop, 4c/8t laptop (C = 3), 9800X3D (C = 7), M4 Max (C = 15), Threadripper (C = 31)
    for (compute, workers) in [(0, 2), (1, 2), (2, 2), (3, 3), (7, 7), (15, 8), (31, 8)] {
        assert_eq!(JobPool::<u8, u8>::threads_for(compute), workers, "C = {compute}");
    }
}

/// Deferred disk writes go through one writer with a byte budget: a burst of big renders can't queue more than the
/// budget, and what was queued reaches disk.
#[test]
fn deferred_writes_are_bounded_and_drain_to_disk() {
    let dir = temp_dir("deferred-budget");
    let cache = Arc::new(PreviewCache::with_disk(1 << 30, &dir, 1 << 31));
    let big = Arc::new(gradient(4096, 2048, 3)); // 32 MiB each
    let keys: Vec<Hash128> = (0..24u32).map(|i| hash_bytes(&i.to_le_bytes())).collect();
    for key in &keys {
        cache.put_deferred(*key, big.clone());
        assert!(cache.queued_bytes() <= MAX_QUEUED_BYTES, "{} bytes queued", cache.queued_bytes());
    }
    let t = std::time::Instant::now();
    while cache.queued_bytes() > 0 && t.elapsed() < std::time::Duration::from_secs(120) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(cache.queued_bytes(), 0, "the queue drains");
    assert!(cache.disk().unwrap().get(keys[0]).is_some(), "the first write reached disk");
    // every image is still in memory, written to disk or not
    assert!(keys.iter().all(|k| cache.get(*k).is_some()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Dropping the cache waits for a deferred write in progress and skips the queued ones, so the
/// owner can remove the folder at once without the writer putting a file back.
#[test]
fn dropping_the_cache_stops_its_deferred_writes() {
    let dir = temp_dir("deferred-drop");
    let cache = Arc::new(PreviewCache::with_disk(1 << 30, &dir, 1 << 31));
    let big = Arc::new(gradient(4096, 2048, 5)); // 32 MiB each
    for i in 0..3u32 {
        cache.put_deferred(hash_bytes(&i.to_le_bytes()), big.clone());
    }
    let queued = cache.queued.clone();
    drop(cache);
    let _ = std::fs::remove_dir_all(&dir);
    let t = std::time::Instant::now();
    while queued.load(Ordering::Relaxed) > 0 && t.elapsed() < std::time::Duration::from_secs(120) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(queued.load(Ordering::Relaxed), 0, "the writer finishes its queue");
    assert!(!dir.exists(), "no deferred write lands after the cache is dropped");
}

/// A full-size render (an A1 frame is ~200 MB of RGBA) is bigger than the whole memory budget:
/// it goes to disk only, so it can't push every thumbnail out of memory.
#[test]
fn one_huge_view_never_evicts_the_thumbnails() {
    let dir = temp_dir("huge-view");
    let cache = Arc::new(PreviewCache::with_disk(128 << 20, &dir, 1 << 31));
    let thumbs: Vec<Hash128> = (0..8u32).map(|i| hash_bytes(&(i + 100).to_le_bytes())).collect();
    for key in &thumbs {
        cache.put(*key, Arc::new(gradient(512, 341, 1)));
    }
    let in_memory = |cache: &PreviewCache| thumbs.iter().all(|k| cache.mem.lock().unwrap().contains(k));
    let key = hash_bytes(b"full-size view");
    cache.put(key, Arc::new(gradient(9000, 6000, 2)));
    assert!(in_memory(&cache), "the thumbnails stay in memory");
    assert_eq!(cache.get(key).map(|i| (i.width, i.height)), Some((9000, 6000)), "the view is still there, from disk");
    assert!(in_memory(&cache), "reading it back keeps them too");
    assert_eq!(cache.max_image_bytes(), 64 << 20);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Previews built ahead go to disk only (a batch never pushes what is on screen out of memory),
/// and are read back like any other; without a disk they are kept in memory.
#[test]
fn previews_built_ahead_skip_memory_when_there_is_a_disk() {
    let dir = temp_dir("ahead");
    let cache = PreviewCache::with_disk(128 << 20, &dir, 1 << 31);
    let thumb = hash_bytes(b"thumb");
    cache.put(thumb, Arc::new(gradient(512, 341, 1)));
    let built = hash_bytes(b"built view");
    cache.put_ahead_at(cache.generation(), built, Arc::new(gradient(2048, 1365, 2)));
    assert_eq!(cache.mem_usage().0, 1, "only the thumbnail is in memory");
    assert_eq!(cache.get(built).map(|i| (i.width, i.height)), Some((2048, 1365)), "the built view is read from disk");
    let stale = cache.generation();
    cache.clear();
    cache.put_ahead_at(stale, built, Arc::new(gradient(64, 64, 3)));
    assert!(cache.get(built).is_none(), "a build from before Discard Previews is not kept");
    let memory = PreviewCache::memory(128 << 20);
    memory.put_ahead_at(memory.generation(), built, Arc::new(gradient(64, 64, 3)));
    assert!(memory.get(built).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// While the gate says no (the library's path leads to another folder), the cache changes nothing
/// in its folder: no write, no removal of an unreadable file, no prune, no clear. Reads go on.
#[test]
fn a_closed_gate_leaves_the_cache_folder_as_it_is() {
    let dir = temp_dir("gate");
    let d = DiskCache::new(&dir, 1 << 20);
    let open = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let gate = open.clone();
    d.set_gate(Arc::new(move || gate.load(Ordering::Relaxed)));
    let (kept, corrupt, late) = (hash_bytes(b"kept"), hash_bytes(b"corrupt"), hash_bytes(b"late"));
    let img = gradient(16, 16, 3);
    d.put(kept, &img);
    d.put(corrupt, &img);
    let file = |k: Hash128| {
        let hex = k.to_string();
        dir.join(&hex[..2]).join(format!("{hex}.jpg"))
    };
    std::fs::write(file(corrupt), b"not a jpeg").unwrap();

    open.store(false, Ordering::Relaxed);
    d.put(late, &img);
    assert!(!file(late).exists(), "nothing is written");
    assert!(d.get(kept).is_some(), "a read is not gated");
    assert!(d.get(corrupt).is_none());
    assert!(file(corrupt).exists(), "an unreadable file stays");
    d.set_budget(0);
    d.prune();
    d.clear();
    assert!(file(kept).exists(), "nothing is pruned or cleared");

    open.store(true, Ordering::Relaxed);
    d.set_budget(1 << 20);
    d.put(late, &img);
    assert!(file(late).exists(), "the folder is back: writing goes on");
    d.clear();
    assert!(!file(kept).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cached_image_header_past_the_pixel_cap_is_refused_before_decoding() {
    let mut jpeg = encode_jpeg(&gradient(8, 8, 3)).unwrap();
    assert!(decode_jpeg(&jpeg).is_some());
    // the frame header's height and width, patched to 16384 x 16384: the decoder's own limit per side
    let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    jpeg[sof + 5..sof + 9].copy_from_slice(&[0x40, 0x00, 0x40, 0x00]);
    assert!(decode_jpeg(&jpeg).is_none());
}

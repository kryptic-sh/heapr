//! Property tests of the range allocator: random sequences against a model of what is live.
//!
//! A failure message carries the seed. Set `HEAPR_SEED=<n>` to run that one case.

use std::vec::Vec;

use rngr::XorShift64;

use super::*;

/// Cases per property; Miri is slow, and these tests are not what it is there for.
const CASES: u64 = if cfg!(miri) { 2 } else { 300 };
const STEPS: usize = if cfg!(miri) { 60 } else { 400 };

fn seeds() -> Vec<u64> {
    match std::env::var("HEAPR_SEED") {
        Ok(seed) => std::vec![seed.parse().expect("HEAPR_SEED is a number")],
        Err(_) => (0..CASES).collect(),
    }
}

/// The free gaps a model of live ranges leaves in `0..capacity`, as `(start, end)`.
fn gaps(live: &[Region], capacity: u64) -> Vec<(u64, u64)> {
    let mut sorted: Vec<(u64, u64)> = live.iter().map(|r| (r.offset, r.offset + r.size)).collect();
    sorted.sort_unstable();
    let mut gaps = Vec::new();
    let mut at = 0;
    for (start, end) in sorted {
        if start > at {
            gaps.push((at, start));
        }
        at = end;
    }
    if at < capacity {
        gaps.push((at, capacity));
    }
    gaps
}

/// The structure's own invariants: the chain tiles the block, free neighbours are merged, every
/// free node is in the list and bit of its class, and the counters match.
fn check_invariants(range: &TlsfRange, seed: u64, step: usize) {
    let ctx = std::format!("seed {seed} step {step}");
    let mut at = 0;
    let mut cursor = if range.nodes.is_empty() {
        NIL
    } else {
        first_node(range)
    };
    let (mut free_bytes, mut free_ranges, mut live) = (0, 0, 0);
    let mut prev = NIL;
    let mut prev_free = false;
    while cursor != NIL {
        let n = &range.nodes[cursor as usize];
        assert_eq!(n.offset, at, "{ctx}: the chain has a hole or an overlap");
        assert_eq!(n.prev_phys, prev, "{ctx}: a back link is wrong");
        assert!(n.size > 0, "{ctx}: an empty node");
        assert!(
            !(n.free && prev_free),
            "{ctx}: two free ranges were left unmerged"
        );
        if n.free {
            free_bytes += n.size;
            free_ranges += 1;
            assert!(
                listed(range, cursor),
                "{ctx}: a free node is not in its class list"
            );
        } else {
            live += 1;
        }
        at += n.size;
        prev_free = n.free;
        prev = cursor;
        cursor = n.next_phys;
    }
    assert_eq!(
        at, range.capacity,
        "{ctx}: the chain does not cover the block"
    );
    assert_eq!(free_bytes, range.free_bytes, "{ctx}: free bytes");
    assert_eq!(free_ranges, range.free_ranges, "{ctx}: free ranges");
    assert_eq!(live, range.live, "{ctx}: live count");
    for (class, &head) in range.heads.iter().enumerate() {
        let bit = (range.bitmap[class / 64] >> (class % 64)) & 1 == 1;
        assert_eq!(bit, head != NIL, "{ctx}: bitmap bit of class {class}");
    }
    for (word, &bits) in range.bitmap.iter().enumerate() {
        assert_eq!(
            (range.summary >> word) & 1 == 1,
            bits != 0,
            "{ctx}: summary bit of word {word}"
        );
    }
}

/// The node at offset 0: the one with no predecessor.
fn first_node(range: &TlsfRange) -> u32 {
    let mut cursor = 0;
    loop {
        let prev = range.nodes[cursor as usize].prev_phys;
        if prev == NIL {
            return cursor;
        }
        cursor = prev;
    }
}

fn listed(range: &TlsfRange, idx: u32) -> bool {
    let mut cursor = range.heads[class_of(range.nodes[idx as usize].size)];
    while cursor != NIL {
        if cursor == idx {
            return true;
        }
        cursor = range.nodes[cursor as usize].next_free;
    }
    false
}

/// A request size: mostly small, sometimes most of the block.
fn pick_size(rng: &mut XorShift64, capacity: u64) -> u64 {
    match rng.below(10) {
        0..=5 => 1 + rng.below(64),
        6..=8 => 1 + rng.below(capacity / 16),
        _ => 1 + rng.below(capacity / 2),
    }
}

fn pick_align(rng: &mut XorShift64) -> u64 {
    1 << rng.below(13)
}

/// Run a random sequence, checking every property after each step.
fn run_case(seed: u64) {
    let mut rng = XorShift64::from_mixed(seed);
    let capacity = 1000 + rng.below(1 << 20);
    let mut range = TlsfRange::new(capacity);
    let mut live: Vec<Region> = Vec::new();
    let mut aligns: Vec<u64> = Vec::new();
    check_invariants(&range, seed, 0);

    for step in 1..=STEPS {
        let ctx = std::format!("seed {seed} step {step}");
        if live.is_empty() || rng.below(100) < 60 {
            let (size, align) = (pick_size(&mut rng, capacity), pick_align(&mut rng));
            let model_gaps = gaps(&live, capacity);
            let fits_somewhere = model_gaps.iter().any(|&(start, end)| {
                let aligned = start.next_multiple_of(align);
                aligned + size <= end
            });
            let predicted = range.fits(size, align);
            match range.alloc(size, align) {
                Some(region) => {
                    assert!(predicted, "{ctx}: fits said no, alloc said yes");
                    assert_eq!(region.size, size, "{ctx}: size changed");
                    assert_eq!(
                        region.offset % align,
                        0,
                        "{ctx}: region misaligned: {region:?}"
                    );
                    assert!(
                        region.offset + region.size <= capacity,
                        "{ctx}: outside block"
                    );
                    live.push(region);
                    aligns.push(align);
                }
                None => {
                    assert!(!predicted, "{ctx}: fits said yes, alloc said no");
                    // The property: failure only if no free range holds the size at its aligned
                    // offset.
                    assert!(
                        !fits_somewhere,
                        "{ctx}: alloc({size}, {align}) failed with gaps {model_gaps:?}"
                    );
                }
            }
        } else {
            let at = rng.below(live.len() as u64) as usize;
            range.free(live.swap_remove(at));
            aligns.swap_remove(at);
        }

        // No two live regions overlap (the model's gaps are built from sorted regions, so check
        // pairwise on the sorted list), and the statistics are the sums over live regions.
        let mut sorted = live.clone();
        sorted.sort_by_key(|r| r.offset);
        for pair in sorted.windows(2) {
            assert!(
                pair[0].offset + pair[0].size <= pair[1].offset,
                "{ctx}: overlap {pair:?}"
            );
        }
        let stats = range.stats();
        let used: u64 = live.iter().map(|r| r.size).sum();
        assert_eq!(stats.used, used, "{ctx}: used");
        assert_eq!(stats.free, capacity - used, "{ctx}: free");
        assert_eq!(stats.live, live.len(), "{ctx}: live");
        let model_gaps = gaps(&live, capacity);
        assert_eq!(stats.free_ranges, model_gaps.len(), "{ctx}: free ranges");
        let largest = model_gaps.iter().map(|&(s, e)| e - s).max().unwrap_or(0);
        assert_eq!(stats.largest_free, largest, "{ctx}: largest free");
        check_invariants(&range, seed, step);
    }

    // Freeing everything, in a random order, leaves one maximal free range.
    while !live.is_empty() {
        let at = rng.below(live.len() as u64) as usize;
        range.free(live.swap_remove(at));
    }
    let stats = range.stats();
    assert_eq!(stats.used, 0, "seed {seed}: used after freeing everything");
    assert_eq!(
        stats.free_ranges, 1,
        "seed {seed}: not one free range after freeing everything"
    );
    assert_eq!(
        stats.largest_free, capacity,
        "seed {seed}: the free range is not the whole block"
    );
    check_invariants(&range, seed, STEPS + 1);
    // And it all fits again, exactly.
    assert!(
        range.alloc(capacity, 1).is_some(),
        "seed {seed}: the whole block is not allocatable"
    );
}

#[test]
fn random_sequences_keep_every_property() {
    for seed in seeds() {
        // The seed goes out with every failure, whatever its message says.
        if let Err(failure) = std::panic::catch_unwind(|| run_case(seed)) {
            std::eprintln!("failing seed: {seed} (rerun with HEAPR_SEED={seed})");
            std::panic::resume_unwind(failure);
        }
    }
}

#[test]
fn a_range_that_fits_only_by_the_luck_of_its_offset_is_found() {
    let mut range = TlsfRange::new(1024);
    let a = range.alloc(256, 1).unwrap();
    let b = range.alloc(256, 1).unwrap();
    let _c = range.alloc(256, 1).unwrap();
    let _d = range.alloc(256, 1).unwrap();
    range.free(b);
    // The one free range is [256, 512), 256 bytes at an offset aligned to 256: a request of the
    // whole range fits though its worst-case size (256 + 255) does not.
    assert_eq!(range.stats().free_ranges, 1);
    let again = range
        .alloc(256, 256)
        .expect("an exactly fitting aligned range is used");
    assert_eq!(again.offset, 256);
    range.free(a);
}

#[test]
fn a_stale_region_is_refused() {
    let mut range = TlsfRange::new(100);
    let region = range.alloc(10, 1).unwrap();
    range.free(region);
    let caught = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| range.free(region)));
    assert!(caught.is_err(), "a double free went through");
    // And after the slot is used by another region, the old handle still does not match.
    let again = range.alloc(10, 1).unwrap();
    let caught = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| range.free(region)));
    assert!(caught.is_err(), "a stale handle freed a live range");
    range.free(again);
}

#[test]
fn class_rounding_guarantees_the_fit() {
    for size in (1..5000u64).chain([1 << 20, (1 << 20) + 1, u64::MAX / 2, u64::MAX - 1]) {
        let class = class_of(size);
        let Some(up) = class_up(size) else {
            // Only a size within one class width of u64::MAX has no rounding.
            assert!(
                size > u64::MAX - (u64::MAX >> SLI),
                "size {size} has no class"
            );
            continue;
        };
        assert!(up >= class, "size {size}");
        // The smallest size that lands in class `up` is at least `size`.
        let mut lo = 0u64;
        let mut hi = u64::MAX;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if class_of(mid) >= up {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        assert!(lo >= size, "class {up} starts at {lo}, below {size}");
    }
    assert_eq!(class_up(u64::MAX), None);
}

#[test]
fn a_region_of_another_range_is_refused() {
    let (mut one, mut two) = (TlsfRange::new(100), TlsfRange::new(100));
    // The same offset, size, node and generation in both: only the range's identity differs.
    let a = one.alloc(10, 1).unwrap();
    let b = two.alloc(10, 1).unwrap();
    let caught = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| two.free(a)));
    assert!(caught.is_err(), "a range freed a foreign region");
    assert_eq!(two.stats().live, 1, "a refused free changed the range");
    two.free(b);
    one.free(a);
}

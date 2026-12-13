//! The heap over a mock backend: no GPU. A failure message carries the seed; set
//! `HEAPR_SEED=<n>` to run that one case of the random test.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use heapr::{Allocation, BadRequest, BlockId, Commit, Heap, HeapBackend, HeapErr, Policy, Request};
use rngr::XorShift64;

const MIB: u64 = 1 << 20;

/// A block of the mock: counts its own drops, so a test can tell destroyed from forgotten.
struct MockBlock {
    handle: u64,
    size: u64,
    drops: Rc<Cell<u32>>,
}

impl Drop for MockBlock {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[derive(Default)]
struct Mock {
    next: u64,
    /// (memory type, size, dedicated value) of each block made, in order.
    created: Vec<(u32, u64, Option<u32>)>,
    destroyed: Vec<u64>,
    fail: bool,
    drops: Rc<Cell<u32>>,
}

impl HeapBackend for Mock {
    type Block = MockBlock;
    type Err = &'static str;
    type DedicatedTo = u32;

    fn create_block(
        &mut self,
        memory_type: u32,
        size: u64,
        dedicated: Option<&u32>,
    ) -> Result<MockBlock, &'static str> {
        if self.fail {
            return Err("device lost");
        }
        self.created.push((memory_type, size, dedicated.copied()));
        self.next += 1;
        Ok(MockBlock {
            handle: self.next,
            size,
            drops: self.drops.clone(),
        })
    }

    fn destroy_block(&mut self, block: MockBlock) {
        self.destroyed.push(block.handle);
    }

    fn mapped_ptr(&self, block: &MockBlock) -> Option<*mut u8> {
        Some(core::ptr::without_provenance_mut(
            block.handle as usize * 0x10_0000,
        ))
    }
}

#[derive(Clone, Copy)]
enum Retain {
    Always,
    Never,
    /// gpu-allocator's rule: keep an emptied block only if it is the type's last.
    LastOfType,
}

/// Blocks of `base << min(open, 3)`; what happens to an emptied block is a field.
struct Schedule {
    base: u64,
    retain: Retain,
    /// The arguments of every `retain_empty` call.
    asked: RefCell<Vec<(u32, u64, usize, u64)>>,
}

impl Schedule {
    fn new(base: u64, retain: Retain) -> Self {
        Self {
            base,
            retain,
            asked: RefCell::default(),
        }
    }
}

impl Policy for Schedule {
    fn block_size(&self, _: u32, open_blocks: usize, _: u64) -> u64 {
        self.base << open_blocks.min(3)
    }

    fn retain_empty(&self, memory_type: u32, block_size: u64, open: usize, empty: u64) -> bool {
        self.asked
            .borrow_mut()
            .push((memory_type, block_size, open, empty));
        match self.retain {
            Retain::Always => true,
            Retain::Never => false,
            Retain::LastOfType => open == 1,
        }
    }
}

fn ok(_: &Commit) -> Result<(), ()> {
    Ok(())
}

fn seeds() -> Vec<u64> {
    match std::env::var("HEAPR_SEED") {
        Ok(seed) => vec![seed.parse().expect("HEAPR_SEED is a number")],
        Err(_) => (0..120).collect(),
    }
}

/// A slot of the test's model: empty, or (backend handle, shared, size).
type ModelSlot = Option<(u64, bool, u64)>;

/// One random sequence of requests and frees over two memory types, dedicated ones among them.
fn run_case(seed: u64) {
    let mut rng = XorShift64::from_mixed(seed);
    let retain = [Retain::Always, Retain::Never, Retain::LastOfType][rng.below(3) as usize];
    let mut heap = Heap::new(Mock::default(), Schedule::new(4096, retain));
    let mut live: Vec<Allocation> = Vec::new();
    // The test's own model of the slots, from the allocations it was handed: per memory type,
    // each slot is empty or holds (backend handle, shared, size). A block leaves its slot when
    // the backend has destroyed it.
    let mut slots: BTreeMap<u32, Vec<ModelSlot>> = BTreeMap::new();
    let mut seen_destroyed = 0;

    for step in 0..250 {
        let ctx = format!("seed {seed} step {step}");
        if live.is_empty() || rng.below(100) < 60 {
            let memory_type = rng.below(2) as u32;
            let size = match rng.below(10) {
                0..=6 => 1 + rng.below(512),
                7..=8 => 1 + rng.below(4000),
                _ => 1 + rng.below(20_000),
            };
            let req = if rng.below(10) == 0 {
                Request::dedicated(memory_type, size, rng.below(1000) as u32)
            } else {
                Request::shared(memory_type, size, 1 << rng.below(10))
            };
            let before_created = heap.backend().created.len();
            let known: Vec<BlockId> = live.iter().map(Allocation::block_id).collect();
            let planned = heap.plan(&req).expect("a valid request");
            // The model's own answer, with gpu-allocator's slot rules: a dedicated block takes the
            // first empty slot; a shared request goes to the last slot whose block has a free gap
            // that holds it at its aligned offset; failing that, a new block takes the last
            // empty slot. A slot past the end means a new one is added.
            let model = slots.entry(memory_type).or_default().clone();
            let first_empty = model
                .iter()
                .position(Option::is_none)
                .unwrap_or(model.len());
            let last_empty = model
                .iter()
                .rposition(Option::is_none)
                .unwrap_or(model.len());
            let fitting = model.iter().enumerate().rev().find(|(i, slot)| {
                let Some((_, true, block_size)) = slot else {
                    return false;
                };
                let mut spans: Vec<(u64, u64)> = live
                    .iter()
                    .filter(|a| a.memory_type() == memory_type && a.block_id().slot() == *i)
                    .map(|a| (a.offset(), a.offset() + a.size()))
                    .collect();
                spans.sort_unstable();
                spans.push((*block_size, *block_size));
                let mut at = 0;
                spans.iter().any(|&(start, end)| {
                    let gap = (at, start);
                    at = end;
                    gap.0.next_multiple_of(req.align) + req.size <= gap.1
                })
            });
            let (expected, expected_slot) = if req.dedicated.is_some() {
                ("Own", first_empty)
            } else if let Some((i, _)) = fitting {
                ("InOpenBlock", i)
            } else {
                ("NewBlock", last_empty)
            };
            let got = match planned {
                Commit::Own(_) => "Own",
                Commit::InOpenBlock => "InOpenBlock",
                Commit::NewBlock { .. } => "NewBlock",
            };
            assert_eq!(got, expected, "{ctx}: plan {planned:?} for {req:?}");
            let seen = Cell::new(None);
            let alloc = heap
                .alloc(&req, |commit| {
                    seen.set(Some(*commit));
                    Ok::<(), ()>(())
                })
                .unwrap_or_else(|e| panic!("{ctx}: alloc failed: {e:?}"));
            // `admit` saw the plan, and what was committed is the plan.
            assert_eq!(
                seen.get(),
                Some(planned),
                "{ctx}: admit saw another commit than plan"
            );
            let created = &heap.backend().created[before_created..];
            match planned {
                Commit::Own(n) => {
                    assert!(alloc.is_dedicated(), "{ctx}: plan Own, alloc shared");
                    assert_eq!(
                        created,
                        &[(memory_type, n, req.dedicated)],
                        "{ctx}: Own block"
                    );
                }
                Commit::InOpenBlock => {
                    assert!(
                        created.is_empty(),
                        "{ctx}: plan InOpenBlock, but a block was made"
                    );
                    assert!(
                        !alloc.is_dedicated(),
                        "{ctx}: plan InOpenBlock, alloc dedicated"
                    );
                }
                Commit::NewBlock {
                    block_size,
                    request,
                } => {
                    assert_eq!(request, size, "{ctx}: request");
                    assert_eq!(
                        created,
                        &[(memory_type, block_size, None)],
                        "{ctx}: new block"
                    );
                    assert!(
                        !known.contains(&alloc.block_id()),
                        "{ctx}: a block id was reused"
                    );
                }
            }
            assert_eq!(
                alloc.block_id().slot(),
                expected_slot,
                "{ctx}: the block is in the wrong slot"
            );
            if !matches!(planned, Commit::InOpenBlock) {
                let block = heap.block(&alloc);
                let entry = Some((block.handle, !alloc.is_dedicated(), block.size));
                let model = slots.get_mut(&memory_type).unwrap();
                if expected_slot == model.len() {
                    model.push(entry);
                } else {
                    model[expected_slot] = entry;
                }
            }
            assert_eq!(alloc.size(), size, "{ctx}: size");
            assert_eq!(alloc.offset() % req.align, 0, "{ctx}: misaligned {alloc:?}");
            assert!(
                alloc.offset() + alloc.size() <= heap.block(&alloc).size,
                "{ctx}: outside its block: {alloc:?}"
            );
            live.push(alloc);
        } else {
            let at = rng.below(live.len() as u64) as usize;
            heap.free(live.swap_remove(at));
            for handle in &heap.backend().destroyed[seen_destroyed..] {
                let slot = slots
                    .values_mut()
                    .flat_map(|t| t.iter_mut())
                    .find(|s| s.is_some_and(|(h, ..)| h == *handle))
                    .expect("a destroyed block was in the model");
                *slot = None;
            }
            seen_destroyed = heap.backend().destroyed.len();
        }

        // No two live allocations of one block overlap.
        let mut by_block: BTreeMap<BlockId, Vec<(u64, u64)>> = BTreeMap::new();
        for a in &live {
            by_block
                .entry(a.block_id())
                .or_default()
                .push((a.offset(), a.offset() + a.size()));
        }
        for spans in by_block.values_mut() {
            spans.sort_unstable();
            for pair in spans.windows(2) {
                assert!(pair[0].1 <= pair[1].0, "{ctx}: overlap {pair:?}");
            }
        }
        let used: u64 = live.iter().map(Allocation::size).sum();
        assert_eq!(heap.stats().used_bytes, used, "{ctx}: stats used bytes");
    }

    // Free everything: every block is empty, and trimming destroys each exactly once.
    for a in live.drain(..) {
        heap.free(a);
    }
    let stats = heap.stats();
    assert_eq!(
        stats.used_bytes, 0,
        "seed {seed}: used after freeing everything"
    );
    assert_eq!(
        stats.empty_blocks, stats.blocks,
        "seed {seed}: a block is still in use"
    );
    let kept = stats.block_bytes;
    assert_eq!(
        heap.trim(),
        kept,
        "seed {seed}: trim freed another amount than was kept"
    );
    assert_eq!(
        heap.stats().blocks,
        0,
        "seed {seed}: blocks left after trim"
    );
    let mock = heap.destroy_all();
    let mut destroyed = mock.destroyed.clone();
    destroyed.sort_unstable();
    assert_eq!(
        destroyed,
        (1..=mock.created.len() as u64).collect::<Vec<_>>(),
        "seed {seed}: some block was destroyed twice or never"
    );
}

#[test]
fn random_sequences_commit_their_plan_and_keep_every_property() {
    for seed in seeds() {
        // The seed goes out with every failure, whatever its message says.
        if let Err(failure) = std::panic::catch_unwind(|| run_case(seed)) {
            eprintln!("failing seed: {seed} (rerun with HEAPR_SEED={seed})");
            std::panic::resume_unwind(failure);
        }
    }
}

#[test]
fn an_admit_refusal_makes_nothing() {
    let mut heap = Heap::new(Mock::default(), Schedule::new(4096, Retain::Never));
    let calls = Cell::new(0);

    // A refused new block.
    let err = heap
        .alloc(&Request::shared(0, 100, 1), |c| {
            calls.set(calls.get() + 1);
            assert_eq!(
                *c,
                Commit::NewBlock {
                    block_size: 4096,
                    request: 100
                }
            );
            Err("over budget")
        })
        .unwrap_err();
    assert_eq!(err, HeapErr::Refused("over budget"));
    assert_eq!(calls.get(), 1, "admit runs once");
    assert!(
        heap.backend().created.is_empty(),
        "a refused plan made a block"
    );
    assert_eq!((heap.stats().blocks, heap.open_blocks(0)), (0, 0));

    // A refused dedicated block.
    let err = heap
        .alloc(&Request::dedicated(0, 1 << 20, 9), |_| Err("no"))
        .unwrap_err();
    assert_eq!(err, HeapErr::Refused("no"));
    assert!(
        heap.backend().created.is_empty(),
        "a refused dedicated plan made a block"
    );

    // A refused range in an open block leaves the block's ranges as they were.
    let first = heap.alloc(&Request::shared(0, 100, 1), ok).unwrap();
    let used = heap.stats().used_bytes;
    let err = heap
        .alloc(&Request::shared(0, 100, 1), |c| {
            assert_eq!(*c, Commit::InOpenBlock);
            Err("no")
        })
        .unwrap_err();
    assert_eq!(err, HeapErr::Refused("no"));
    assert_eq!(heap.stats().used_bytes, used, "a refused range was taken");
    assert_eq!(heap.backend().created.len(), 1);
    heap.free(first);
}

#[test]
fn a_bad_request_is_refused_before_admit() {
    let mut heap = Heap::new(Mock::default(), Schedule::new(4096, Retain::Never));
    let never = |_: &Commit| -> Result<(), ()> { panic!("admit ran for a bad request") };
    for (size, align, why) in [
        (0, 1, BadRequest::ZeroSize),
        (8, 0, BadRequest::BadAlign),
        (8, 3, BadRequest::BadAlign),
    ] {
        let req = Request::shared(0, size, align);
        assert_eq!(heap.plan(&req), Err(why));
        assert_eq!(heap.alloc(&req, never).unwrap_err(), HeapErr::Invalid(why));
    }
    assert_eq!(heap.stats().blocks, 0);
}

#[test]
fn a_backend_error_is_kept_apart_and_changes_nothing() {
    let failing = Mock {
        fail: true,
        ..Mock::default()
    };
    let mut heap = Heap::new(failing, Schedule::new(4096, Retain::Never));
    let err = heap.alloc(&Request::shared(0, 10, 1), ok).unwrap_err();
    assert_eq!(err, HeapErr::Backend("device lost"));
    assert_eq!(heap.stats().blocks, 0);
    let err = heap.alloc(&Request::dedicated(0, 10, 1), ok).unwrap_err();
    assert_eq!(err, HeapErr::Backend("device lost"));
    assert_eq!(heap.stats().blocks, 0);
}

#[test]
fn an_emptied_block_is_kept_or_destroyed_by_the_policy_and_trim_destroys_the_kept() {
    // Never: destroyed on the spot.
    let mut heap = Heap::new(Mock::default(), Schedule::new(4096, Retain::Never));
    let a = heap.alloc(&Request::shared(0, 100, 1), ok).unwrap();
    heap.free(a);
    assert_eq!(heap.stats().blocks, 0);
    assert_eq!(heap.backend().destroyed, [1]);
    assert_eq!(heap.policy().asked.borrow()[..], [(0, 4096, 1, 4096)]);

    // Always: kept, reused, and only trim destroys it.
    let mut heap = Heap::new(Mock::default(), Schedule::new(4096, Retain::Always));
    let a = heap.alloc(&Request::shared(0, 100, 1), ok).unwrap();
    let id = a.block_id();
    heap.free(a);
    assert_eq!((heap.stats().blocks, heap.stats().empty_blocks), (1, 1));
    assert!(heap.backend().destroyed.is_empty());
    let b = heap.alloc(&Request::shared(0, 100, 1), ok).unwrap();
    assert_eq!(b.block_id(), id, "the kept block was not reused");
    assert_eq!(heap.backend().created.len(), 1);
    heap.free(b);
    assert_eq!(heap.trim(), 4096);
    assert_eq!(heap.backend().destroyed, [1]);
    assert_eq!(heap.trim(), 0, "a second trim found something");
    assert_eq!(heap.stats().blocks, 0);

    // Last of type: of two empty blocks the first is destroyed and the last kept.
    let mut heap = Heap::new(Mock::default(), Schedule::new(4096, Retain::LastOfType));
    let a = heap.alloc(&Request::shared(0, 3000, 1), ok).unwrap();
    let b = heap.alloc(&Request::shared(0, 3000, 1), ok).unwrap();
    assert_eq!(heap.open_blocks(0), 2);
    heap.free(a);
    assert_eq!(
        heap.open_blocks(0),
        1,
        "an emptied block that was not the last was kept"
    );
    assert_eq!(heap.backend().destroyed, [1]);
    heap.free(b);
    assert_eq!(
        heap.open_blocks(0),
        1,
        "the last block of the type was destroyed"
    );
    // The arguments said so: block 1 was one of two, block 2 the only one.
    assert_eq!(
        heap.policy().asked.borrow()[..],
        [(0, 4096, 2, 4096), (0, 8192, 1, 8192)]
    );
}

#[test]
fn leak_walks_away_and_destroy_all_destroys_every_block() {
    let build = || {
        let mut heap = Heap::new(Mock::default(), Schedule::new(4096, Retain::Never));
        let a = heap.alloc(&Request::shared(0, 100, 1), ok).unwrap();
        let b = heap.alloc(&Request::dedicated(1, 64, 5), ok).unwrap();
        (heap, a, b)
    };

    let (heap, _a, _b) = build();
    let drops = heap.backend().drops.clone();
    let mock = heap.destroy_all();
    assert_eq!(mock.destroyed.len(), 2, "destroy_all missed a block");
    assert_eq!(drops.get(), 2);

    let (heap, _a, _b) = build();
    let drops = heap.backend().drops.clone();
    let mock = heap.leak();
    assert!(
        mock.destroyed.is_empty(),
        "leak destroyed a block that may be in use"
    );
    assert_eq!(drops.get(), 0, "leak dropped a block");

    // Dropping a heap destroys nothing either (there is no destroying `Drop`), but it does drop
    // the host-side block values.
    let (heap, _a, _b) = build();
    let drops = heap.backend().drops.clone();
    drop(heap);
    assert_eq!(
        drops.get(),
        2,
        "dropping the heap leaks the host-side block values"
    );
}

/// The policy sizes a block to the request when the memory that is left cannot hold a whole one,
/// and the `admit` closure holds the budget: the core has none.
struct NearBudget<'a> {
    remaining: &'a Cell<u64>,
}

const WHOLE_BLOCK: u64 = 128 * MIB;

impl Policy for NearBudget<'_> {
    fn block_size(&self, _: u32, _: usize, request: u64) -> u64 {
        if self.remaining.get() < WHOLE_BLOCK {
            request
        } else {
            WHOLE_BLOCK
        }
    }

    fn retain_empty(&self, _: u32, _: u64, _: usize, _: u64) -> bool {
        false
    }
}

#[test]
fn a_policy_can_size_a_block_to_the_request_near_the_budget() {
    let remaining = Cell::new(2048 * MIB);
    let mut heap = Heap::new(
        Mock::default(),
        NearBudget {
            remaining: &remaining,
        },
    );
    let admit = |c: &Commit| {
        if c.new_bytes() <= remaining.get() {
            remaining.set(remaining.get() - c.new_bytes());
            Ok(())
        } else {
            Err("over the budget")
        }
    };

    // Plenty left: a whole block, most of which a big buffer takes.
    let big = heap
        .alloc(&Request::shared(0, 120 * MIB, 256), admit)
        .unwrap();
    assert_eq!(heap.backend().created.last(), Some(&(0, WHOLE_BLOCK, None)));
    remaining.set(40 * MIB);

    // Near the budget, a 29 MiB buffer does not fit the 8 MiB left in the block. A whole block
    // would be refused; one sized to the need is admitted.
    let req = Request::shared(0, 29 * MIB, 256);
    assert_eq!(
        heap.plan(&req),
        Ok(Commit::NewBlock {
            block_size: 29 * MIB,
            request: 29 * MIB
        })
    );
    let small = heap.alloc(&req, admit).unwrap();
    assert_eq!(heap.backend().created.last(), Some(&(0, 29 * MIB, None)));
    assert_eq!((small.offset(), remaining.get()), (0, 11 * MIB));

    // The same request with the default whole-block answer is what the budget would refuse.
    remaining.set(WHOLE_BLOCK - 1);
    let mut plain = Heap::new(Mock::default(), Schedule::new(WHOLE_BLOCK, Retain::Never));
    let err = plain.alloc(&req, admit).unwrap_err();
    assert_eq!(err, HeapErr::Refused("over the budget"));
    assert!(plain.backend().created.is_empty());

    heap.free(big);
    heap.free(small);

    // The other way out: the caller asks for a block of its own.
    let own = heap.alloc(&Request::dedicated(0, 20 * MIB, 3), |c| {
        assert_eq!(*c, Commit::Own(20 * MIB));
        Ok::<(), ()>(())
    });
    assert_eq!(heap.backend().created.last(), Some(&(0, 20 * MIB, Some(3))));
    heap.free(own.unwrap());
}

#[test]
fn a_block_is_at_least_as_big_as_the_request_whatever_the_policy_says() {
    struct Tiny;
    impl Policy for Tiny {
        fn block_size(&self, _: u32, _: usize, _: u64) -> u64 {
            1
        }
        fn retain_empty(&self, _: u32, _: u64, _: usize, _: u64) -> bool {
            false
        }
    }
    let mut heap = Heap::new(Mock::default(), Tiny);
    // Alignment needs no room: a new block starts aligned.
    let a = heap.alloc(&Request::shared(0, 100, 4096), ok).unwrap();
    assert_eq!(heap.backend().created, [(0, 100, None)]);
    assert_eq!((a.offset(), heap.block(&a).size), (0, 100));
    heap.free(a);
}

#[test]
fn the_dedicated_value_reaches_the_backend_and_the_block_is_the_allocation() {
    let mut heap = Heap::new(Mock::default(), Schedule::new(4096, Retain::Always));
    let a = heap.alloc(&Request::dedicated(2, 1000, 42), ok).unwrap();
    assert_eq!(heap.backend().created, [(2, 1000, Some(42))]);
    assert_eq!((a.is_dedicated(), a.offset(), a.size()), (true, 0, 1000));
    heap.free(a);
    // A dedicated block is never kept, whatever the policy says about emptied shared blocks.
    assert_eq!(heap.backend().destroyed, [1]);
    assert_eq!(heap.stats().blocks, 0);
    assert!(heap.policy().asked.borrow().is_empty());
}

#[test]
fn a_mapped_pointer_is_the_block_mapping_moved_on_by_the_offset() {
    let mut heap = Heap::new(Mock::default(), Schedule::new(4096, Retain::Never));
    let _first = heap.alloc(&Request::shared(0, 100, 1), ok).unwrap();
    let second = heap.alloc(&Request::shared(0, 100, 64), ok).unwrap();
    assert_eq!(second.offset(), 128);
    let base = heap.block(&second).handle as usize * 0x10_0000;
    assert_eq!(
        heap.mapped_ptr(&second).map(|p| p as usize),
        Some(base + 128)
    );
}

#[test]
fn blocks_take_slots_the_way_gpu_allocator_does() {
    let mut heap = Heap::new(Mock::default(), Schedule::new(4096, Retain::Never));
    let slot = |a: &Allocation| a.block_id().slot();

    let a = heap.alloc(&Request::shared(0, 3000, 1), ok).unwrap();
    let b = heap.alloc(&Request::shared(0, 3000, 1), ok).unwrap();
    let d = heap.alloc(&Request::dedicated(0, 64, 1), ok).unwrap();
    let c = heap.alloc(&Request::shared(0, 7000, 1), ok).unwrap();
    assert_eq!([slot(&a), slot(&b), slot(&d), slot(&c)], [0, 1, 2, 3]);

    // Search is newest slot first: a small request lands in the last shared block with room
    // (slot 3, 8192 bytes less 7000), not the older one (slot 0).
    let small = heap.alloc(&Request::shared(0, 100, 1), ok).unwrap();
    assert_eq!(slot(&small), 3, "the search did not start at the last slot");

    // A dedicated block takes the first empty slot; a new shared block takes the last.
    heap.free(a);
    heap.free(d);
    assert_eq!(heap.backend().destroyed.len(), 2);
    let d2 = heap.alloc(&Request::dedicated(0, 64, 2), ok).unwrap();
    assert_eq!(
        slot(&d2),
        0,
        "a dedicated block did not take the first empty slot"
    );
    let d2_id = d2.block_id();
    heap.free(d2);
    let big = heap.alloc(&Request::shared(0, 20_000, 1), ok).unwrap();
    assert_eq!(
        slot(&big),
        2,
        "a new shared block did not take the last empty slot"
    );
    // Slot 0 is still empty, so the next dedicated block goes there, and with none empty a
    // new slot is added.
    let d3 = heap.alloc(&Request::dedicated(0, 64, 3), ok).unwrap();
    let d4 = heap.alloc(&Request::dedicated(0, 64, 4), ok).unwrap();
    assert_eq!([slot(&d3), slot(&d4)], [0, 4]);
    // A reused slot is a different block: ids differ though the slot is the same.
    assert_ne!(d3.block_id(), d2_id);
    for x in [b, c, small, big, d3, d4] {
        heap.free(x);
    }
}

#[test]
fn an_allocation_of_another_heap_is_refused() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let new = || Heap::new(Mock::default(), Schedule::new(4096, Retain::Never));
    let (mut h1, mut h2) = (new(), new());
    // Both heaps number their blocks the same way, so only the heap's own identity tells these
    // two allocations apart.
    let a1 = h1.alloc(&Request::shared(0, 100, 1), ok).unwrap();
    let a2 = h2.alloc(&Request::shared(0, 100, 1), ok).unwrap();
    assert_eq!(a1.block_id().slot(), a2.block_id().slot());
    let o1 = h1.alloc(&Request::dedicated(1, 100, 1), ok).unwrap();
    let o2 = h2.alloc(&Request::dedicated(1, 100, 1), ok).unwrap();

    assert!(
        catch_unwind(AssertUnwindSafe(|| h2.block(&a1))).is_err(),
        "block took a foreign one"
    );
    assert!(
        catch_unwind(AssertUnwindSafe(|| h2.mapped_ptr(&a1))).is_err(),
        "mapped_ptr too"
    );
    let before = h2.stats();
    let r = catch_unwind(AssertUnwindSafe(|| h2.free(a1)));
    assert!(r.is_err(), "free took a foreign allocation");
    let r = catch_unwind(AssertUnwindSafe(|| h2.free(o1)));
    assert!(r.is_err(), "free took a foreign dedicated allocation");
    assert_eq!(h2.stats(), before, "a refused free changed the heap");
    assert!(
        h2.backend().destroyed.is_empty(),
        "a refused free destroyed a block"
    );

    h2.free(a2);
    h2.free(o2);
}

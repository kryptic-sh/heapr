# Backlog

Open work only. Delete an entry when it ships.

## Not measured

- The cost of `TlsfRange::alloc`'s second search. When no class guaranteed to
  fit exists, `find` scans the free lists from the request's own class to the
  class of `size + align - 1`. It is O(free ranges in those lists) and runs only
  where the call would otherwise fail, which on a heap is where a new block
  opens. It was chosen so a failure is exact (a spurious failure opens a whole
  block); no timing was taken, because low compute mode refuses `gatr perf`.
  Bench it with a fragmented range and small sizes with large alignments, in
  normal mode.
- `Heap::alloc` searches the slots of a type from the last, calling `fits` on
  each shared block: O(slots of the type), as in gpu-allocator. Fine for the
  handful a GPU heap has; a big count would want a per-type summary of the
  largest free range.

## Not verified

- The Miri job in `cron.yml` has not run yet (`gh run list --workflow cron.yml`
  lists no runs).
- `cargo +nightly miri test --lib` passed locally. The doctests and `tests/`
  have not run under Miri (CI's `cron.yml` runs `--lib` and `--doc` only), and
  no sanitizer ran; the crate forbids `unsafe`.

## For infr's plan 36

- The sketch there differs from what was built: `Heap` takes the policy as a
  type parameter; `plan` returns a `Result` (`BadRequest`); `HeapErr` has the
  backend error as a second type parameter and an `Invalid` variant;
  `Policy::retain_empty` takes
  `(memory_type, block_size, open_blocks, empty_bytes)`, so gpu-allocator's
  keep-the-last-block rule is `open_blocks == 1`; `Commit::NewBlock` is
  `{ block_size, request }`; a `Region` is a handle with the offset and size
  public; `HeapBackend::create_block` takes `kind: BlockKind<'_, DedicatedTo>`
  (plan 36 still says `dedicated: Option<&Self::DedicatedTo>`); `Commit` has a
  `Personal(u64)` variant; `Allocation::kind()` returns an `AllocationKind`; and
  `Heap::type_stats` and `Heap::types` give a `TypeStats` per memory type.
  Update the plan when S2 starts.
- S1 settled the good-fit question: `alloc` fails only when no free range holds
  the size at its aligned offset, at a cost not measured (see above). Plan 36's
  S1 property text still describes the class-rounded failure rule and needs
  restating.
- The slot model is copied from gpu-allocator 0.28.0 (`src/vulkan/mod.rs`,
  `MemoryType::allocate` and `free`). The personal-block test is copied
  (`Commit::Personal`); the block schedule is policy and waits for S2.
- `Heap` is a plain value: the caller holds the lock that makes `admit` run
  under it.

## Left out of v0.1.0

- Pools, size classes and granularity for images, and the Vulkan adapter. Each
  comes in with infr's plan 36 (S2 onward); `Policy::on_pressure` is declined
  (below).

## Project pages on kryptic.sh

The `homepage` field points at https://www.kryptic.sh/projects/heapr/, which is
a 404, as is rngr's page. The kryptic.sh site needs project pages for heapr and
rngr; until then crates.io shows these links.

## Release environment

`CARGO_REGISTRY_TOKEN` is an org secret visible to all repos; there is no copy
in this repo. The `release` environment now exists (created by the v0.1.0 tag
run) with no protection rules and no deployment branch policy, so it gates
nothing. A tag-only deployment policy is a possible hardening, for the owner to
decide.

## Considered and declined

- `Policy::on_pressure` (an eviction hook): it would run under the heap lock and
  evict back into the same heap. A refusal returns to the caller, which frees
  and retries outside the lock.
- A destroying `Drop` on `Heap`: a hung device must not have its memory
  destroyed, so teardown is explicit (`destroy_all`, `leak`).

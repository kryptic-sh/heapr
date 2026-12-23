# Backlog

Open work only. Delete an entry when it ships.

## Opt in to the refused memory types, deferred

`VkBackend` refuses `PROTECTED` and `DEVICE_COHERENT_AMD` types, and types in a
`TILE_MEMORY_QCOM` heap, also for a caller who enabled the matching feature.
When someone needs one, add it back without a breaking change: an `unsafe fn`
builder on `VkBackend`, for example `with_device_coherent_memory(self)`, whose
`# Safety` asks for the enabled feature.

## `next_owner` wraps before it panics

`next_owner` in `src/tlsf/mod.rs` adds with `fetch_add` and asserts afterwards,
so the call that panics has already wrapped the counter to 0, and a caller that
catches the panic gets owners again that are in use. Found by reading; it takes
`usize::MAX` calls. `next_owner` in `heapr-vulkan/src/backend.rs` has the fix, a
compare-exchange loop: `fetch_update` is deprecated from Rust 1.99, and
`try_update` needs 1.95, above the MSRV. Plan 02's slice 2 moves the function,
so fix it in a commit of its own.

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

- When infr upgrades `heapr-vulkan`, its `SAFETY` comments must cover what the
  constructors newly ask: `VkBackend::new`, the `maxMemoryAllocationCount` rule
  (in infr's `Pool::new` `# Safety` too) and a device made from one physical
  device; `DedicatedBuffer::new`, a non-sparse buffer.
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
  `Heap::type_stats` and `Heap::types` give a `TypeStats` per memory type. S2
  settled more that the plan should say: `heapr-vulkan`'s `DedicatedTo` is a
  `DedicatedBuffer { buffer, size }` built through an `unsafe` constructor (the
  backend refuses a dedicated block whose size is not the buffer's requirement
  size), the backend refuses any block bigger than its type's heap
  (`VkErr::HeapTooSmall`, permanent for the type), and `VkPolicy` caps its block
  size at the type's heap size, both beyond gpu-allocator. Update the plan.
- S1 settled the good-fit question: `alloc` fails only when no free range holds
  the size at its aligned offset, at a cost not measured (see above). Plan 36's
  S1 property text still describes the class-rounded failure rule and needs
  restating.
- The slot model is copied from gpu-allocator 0.28.0 (`src/vulkan/mod.rs`,
  `MemoryType::allocate` and `free`). The personal-block test is copied
  (`Commit::Personal`); the block schedule is `heapr-vulkan`'s `VkPolicy`, which
  differs from gpu-allocator's as listed above.
- `Heap` is a plain value: the caller holds the lock that makes `admit` run
  under it.

## Left out of heapr and heapr-vulkan 0.1

- Pools, size classes, and granularity and image memory classes for images
  (`heapr-vulkan` makes buffer memory only: no `bufferImageGranularity`, no
  linear/optimal split). Each comes in with infr's plan 36 (S3 onward);
  `Policy::on_pressure` is declined (below).
- A lock. `heapr-vulkan` documents that there is none; the caller wraps the
  `Heap` in the lock its `admit` closure should run under.

## heapr-vulkan: not verified

- The GPU tests have not run since `VkBackend` began refusing memory types and
  other backends' blocks, so `a_block_of_another_backend_is_refused` has never
  run. Run the ignored suite with `VK_LAYER_KHRONOS_validation`.
- `VkBackend::create_block`'s chaining of `MemoryAllocateFlagsInfo` and
  `MemoryDedicatedAllocateInfo`, and a leak in `destroy_block`, are not
  observable on the GPU tests without the validation layers or a memory-budget
  query: mutating them out left the GPU tests green. Run the tests with
  `VK_LAYER_KHRONOS_validation` once to cover them.
- The `HEAPR_VK_DEVICE` GPU tests ran on the RX 9060 XT and the Ryzen 7600 iGPU
  (Windows). No NVIDIA, Intel or Linux device, and no layout with a non-coherent
  host type, ran; those layouts are covered by synthetic memory properties only.
- `cargo +1.85.0` was not run for the workspace (no such toolchain here); cargo
  locked ash's dependencies to versions that declare Rust 1.85 or older.
  `cargo deny`, `cargo machete` and `cargo audit` were not run locally either.

## Project pages on kryptic.sh

heapr has no page on kryptic.sh (https://www.kryptic.sh/projects/heapr/ is a
404, as is rngr's), so neither crate sets `homepage` and crates.io links the
repository only. Once the site has a heapr page, add `homepage` to
`[workspace.package]` and `homepage.workspace = true` to each member.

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

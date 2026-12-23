# 02 — Refactor: file seams, names and Rust idiom

## Status

Planned, 2026-12-23, asked for by the owner. Nothing has landed. The owner has
approved slice 0, which is being done on `fix/vk-checks` and stays here until it
lands; nothing else starts until the owner says so. The rules are in
[AGENTS.md](../../AGENTS.md).

## Survey

The tree has 2,550 lines of production Rust and 2,578 of test Rust (inline test
modules and `tests/`). It has no other code besides the two workflows, which are
within the limits. No file is past 1,500 production or 3,000 test lines.

| File              | Prod / test | Verdict                                                                |
| ----------------- | ----------- | ---------------------------------------------------------------------- |
| `src/heap.rs`     | 1,045 / 0   | split into `heap/`: it holds more than one responsibility (below)      |
| `src/tlsf/mod.rs` | 543 / 0     | move `next_owner` to `owner.rs`: it also numbers heaps. The rest stays |
| `tests/heap.rs`   | 0 / 1,119   | leave: one subject, `Heap` over a mock backend, far under the limit    |

`src/heap.rs` holds the contract a GPU adapter implements (two traits), the
words of a request and its answer, its errors, the handle a caller keeps, the
statistics, the slot table of a memory type, and `Heap` itself. Each can be
named alone, so it is split:

| New file             | Owns                                                                                             |
| -------------------- | ------------------------------------------------------------------------------------------------ |
| `heap/mod.rs`        | `Heap`: place, free, trim, tear down. `open_blocks`, `block`, `mapped_ptr` and `check` stay here |
| `heap/backend.rs`    | `HeapBackend`, `BlockKind`                                                                       |
| `heap/policy.rs`     | `Policy`                                                                                         |
| `heap/request.rs`    | `Request`, `Commit`                                                                              |
| `heap/error.rs`      | `HeapErr`, `BadRequest`                                                                          |
| `heap/allocation.rs` | `Allocation`, `AllocationKind`, `BlockId`                                                        |
| `heap/stats.rs`      | `HeapStats`, `TypeStats`, `Heap::{stats, types, type_stats, empty_bytes}`                        |
| `heap/slots.rs`      | `TypeSlots`, `Slot`, `Block`, `Shared`, `Own`                                                    |

The form is `heap/mod.rs` because the repository already uses `tlsf/mod.rs`.

All production files were read in full. So were the tests of `src/tlsf/` and
`heapr-vulkan`. Of `tests/heap.rs`, the first 380 lines were read and the rest
skimmed. The other files are one responsibility each and are not split.

## Long functions

| Function                                  | Lines | Cut at                                                                                         | Slice |
| ----------------------------------------- | ----- | ---------------------------------------------------------------------------------------------- | ----- |
| `Heap::alloc`                             | 103   | one method per `Commit` arm; the `Own` and `Personal` methods merge in a later commit          | 3     |
| `VkBackend::create_block`                 | 79    | allocate (check, chain, `vkAllocateMemory`), then map the block whole                          | 5     |
| `run_case` in `tests/heap.rs`             | 278   | the model's expected commit and slot; the checks of one allocation; the checks after each step | 6     |
| `run_case` in `src/tlsf/tests.rs`         | 94    | one allocation step against the model; the checks after each step                              | 6     |
| `exercise` in `heapr-vulkan/tests/gpu.rs` | 115   | check the reports; bind and read the address; round trip the mapping; free and destroy         | 5     |
| `Ctx::new` in `heapr-vulkan/tests/gpu.rs` | 86    | make the instance; make the device                                                             | 5     |

## Names

No config key, flag or data format exists, and both environment variables carry
`HEAPR_`. So no old name can be silently ignored: every public rename below is a
compile error for a user who has the old one, a required trait method included.
The only consumer among the sibling checkouts' `Cargo.toml` files is `infr` (the
workspace manifest and `crates/infr-vulkan`). It pins `heapr = "0.2"` and
`heapr-vulkan = "0.2"`, so it changes only when it moves to 0.3. File names in
the last column are under `crates/infr-vulkan/src/` on its `main`.

| Old                                                                 | New                                | Kind, users see it                     | infr follows in                                        |
| ------------------------------------------------------------------- | ---------------------------------- | -------------------------------------- | ------------------------------------------------------ |
| `HeapBackend::Err`                                                  | `HeapBackend::Error`               | associated type, yes                   | `pool.rs`, `pool/pool_tests.rs`                        |
| `HeapErr`                                                           | `HeapError`                        | type, yes                              | `pool.rs`, `pool/pool_tests.rs`                        |
| `VkErr`                                                             | `VkError`                          | type, yes                              | `pool.rs`, `pool/pool_tests.rs`                        |
| `Commit::Own`                                                       | `Commit::Dedicated`                | variant, yes                           | `pool.rs`, `pool/pool_tests.rs`                        |
| `Commit::NewBlock { block_size, request }`                          | `{ block_bytes, request_bytes }`   | fields, yes                            | `pool.rs`, `pool/pool_tests.rs`                        |
| `Policy::block_size`                                                | `Policy::new_block_bytes`          | trait method, yes                      | `pool.rs`, `pool/pool_tests.rs`                        |
| `AllocationSizes::block_size`                                       | `AllocationSizes::new_block_bytes` | method, yes                            | `pool/gpu_tests.rs`                                    |
| `AllocationSizes::{device,host}_{min,max}`                          | `…_bytes`                          | fields, yes                            | `pool.rs`                                              |
| `Request::size`, `Region::size`                                     | `size_bytes`                       | fields, yes                            | none found                                             |
| `Allocation::size()`                                                | `size_bytes()`                     | method, yes                            | `lib.rs`, `pool.rs`, `recycle.rs`, `pool/gpu_tests.rs` |
| `VkBlock::size()`                                                   | `size_bytes()`                     | method, yes                            | `pool/gpu_tests.rs`                                    |
| `DedicatedBuffer::size()`                                           | `size_bytes()`                     | method, yes                            | none found                                             |
| `max_allocation_size` in `VkPolicy`                                 | `max_allocation_bytes`             | parameter of `new`, in its docs; field | none                                                   |
| `RangeStats::{capacity,used,free,largest_free}`                     | `…_bytes`                          | fields, yes                            | none                                                   |
| `TlsfRange::{capacity,used}()`                                      | `capacity_bytes`, `used_bytes`     | methods, yes                           | none                                                   |
| `TypeStats::shared_used`                                            | `shared_used_bytes`                | field, yes                             | `pool.rs`                                              |
| `Heap::open_blocks`                                                 | `shared_blocks`                    | method, yes                            | `pool/pool_tests.rs`                                   |
| `MemoryTypeSel`                                                     | `MemoryTypeSelector`               | type, yes                              | `pool.rs`                                              |
| `Placed::first_type`                                                | `first_memory_type`                | field, yes                             | none found                                             |
| `heapr-vulkan/src/adapter.rs`                                       | `placement.rs`                     | file, no                               | none                                                   |
| `Own<B>`, `Block::Own`                                              | `Whole<B>`, `Block::Dedicated`     | private types, no                      | none                                                   |
| `gen_` in `Region` and `Node`                                       | `generation`                       | private fields, no                     | none                                                   |
| `TypeInfo::heap_size`, `limits::heap_size`                          | `heap_bytes`                       | private, no                            | none                                                   |
| `dedicated_size`                                                    | `dedicated_bytes`                  | private, no                            | none                                                   |
| `size` in `Allocation`, `Own`, `VkBlock`, `DedicatedBuffer`, `Node` | `size_bytes`                       | private fields, no                     | none                                                   |
| `TlsfRange`'s `capacity` field                                      | `capacity_bytes`                   | private field, no                      | none                                                   |
| `WHOLE_BLOCK`                                                       | `WHOLE_BLOCK_BYTES`                | test constant, no                      | none                                                   |

Why: the guidelines say `Error`, not `Err`. A bare number holding a size names
its unit. `new_block_bytes`, not `block_bytes`, because `HeapStats::block_bytes`
already means the bytes of every open block. `Own` means "dedicated" in
`Commit`, and both "dedicated" and "personal" in the struct. `Heap::open_blocks`
counts only shared blocks, which `TypeStats` already calls `shared_blocks`.
`adapter.rs` sits in a crate that is all adapter. The `open_blocks`, `size` and
`block_size` parameters follow their renamed method or field.
`Policy::retain_empty`'s `block_size` is the emptied block's size, so it becomes
`block_bytes`, not `new_block_bytes`. `offset` and `align` are not sizes and
stay.

## Rust idiom

- **Lints not adopted.** There is no `[workspace.lints.clippy]`, and neither
  member has `lints.workspace = true`. `redundant_pub_crate` has candidates:
  `grep -rn 'pub(crate)' src heapr-vulkan/src` gives 10 lines. What the other
  lints find is not known, as clippy was not run.
- **Error sources.** `HeapErr` and `VkErr` implement `Error` without `source`.
  `VkErr::Map` and `VkErr::Vk` return their `vk::Result`. What `HeapErr` returns
  is decision 2. Messages stay as they are, since a caller that prints only the
  top error would otherwise lose the cause; a printer that walks the chain then
  shows the cause twice.
- **Sentinel.** `NIL` in `src/tlsf/mod.rs` marks "no node" in the links of
  `Node` and in `heads`. It becomes `Option<NodeId>`, with `NodeId` a newtype
  over `NonZeroU32`, so `Node` does not grow.
- **Repeated code.**
  - `Heap::{block, destroy_all, leak}` each match `Block` to reach its backing:
    `Block::backing` and `Block::into_backing`.
  - `BlockId` is built twice, with `u32::try_from` in `TypeSlots::place` and
    with `as u32` in `Heap::alloc`: one constructor on `TypeSlots`.
  - The clamp of `memory_type_count` or `memory_heap_count` to the array is
    written 5 times
    (`grep -rnE '(memory_type_count|memory_heap_count) as usize\)\.min' heapr-vulkan/src`):
    two functions in `limits.rs`. Not ash's `memory_types_as_slice`, which
    panics on a count past the array.
  - `test_props` lives in `location.rs`, and the flag constants are declared 12
    times over four test modules
    (`grep -rnE 'const (DL|HV|HC|CA|ALL):' heapr-vulkan/src`): a `test_util.rs`.
- **Nothing found** for: `allow`s, `unwrap` on input in production code, clones
  that quiet the borrow checker, bool pairs, `static mut`, missing `# Safety`.

The MSRV is 1.85. No slice may use a later feature, `let` chains included.

## Slices, in build order

The fixes come first, then moves, cuts, renames and idiom. Slice 2 also holds an
idiom change, as both its parts are in `src/tlsf/`. Each slice is one coder and
one review. A move or a cut is one commit each.

0. **Close the `VkBackend` gaps** in the [backlog](../backlog.md). No new
   `VkErr` variant, so this is a patch release.
   - `create_block` asserts `size > 0`, under `# Panics`. The assert sits in
     `check_block`, so a test without a GPU covers it.
   - `VkBlock` keeps the id of the backend that made it, from a counter in
     `heapr-vulkan`, and `destroy_block` asserts it, under `# Panics`. A device
     handle would not tell two backends on one device apart, and their counts
     would go wrong. The GPU test matches the panic message: without the assert,
     a debug build also panics, on the count, after the free. The refused block
     is dropped unfreed, so the test saves `block.memory()` first and frees it
     by hand.
   - `check_block` refuses `PROTECTED` and `DEVICE_COHERENT_AMD` types with
     `NoCompatibleMemoryType`, and `find_type` skips them, so no `Location`
     picks one. A caller who enabled either feature loses those types, as the
     backend cannot know which features are on.
   - `VkBackend::new`'s `# Safety` asks the caller to stay under
     `maxMemoryAllocationCount`, counting allocations made elsewhere.
   - Docs: a `heapr-vulkan` changelog entry (both asserts, the refused types,
     the new `# Safety` line), and the docs that would then be wrong:
     `memory_type_for`, "Two departures from gpu-allocator" in `lib.rs`,
     `VkErr::NoCompatibleMemoryType`, and `MemoryTypeSel::Explicit`, which says
     a type is taken whatever its properties.
   - Add `/AGENTS.md` to `exclude` in the root `Cargo.toml`, which keeps only
     `/.github/` and `/docs/` out of the package today.

   It releases `heapr` 0.2.3 and `heapr-vulkan` 0.2.1. The tag follows `heapr`,
   and the publish fails if a changed crate keeps its published version.

1. **Move `src/heap.rs` into `heap/`.** First commit: `git mv` to `heap/mod.rs`,
   and `src/heap.rs` becomes `src/heap/` in AGENTS.md. Then one commit per
   child: `backend`, `policy`, `request`, `error`, `allocation`, `slots`,
   `stats`. `mod.rs` re-exports, so `lib.rs` does not change. Private fields and
   methods that now cross files become `pub(super)`, never more. A doc link to
   an item that is now elsewhere becomes a `crate::…` path, not a `use` added
   only for it. The two `impl TypeSlots` blocks move as they are.
2. **`src/tlsf/`: move, then replace `NIL`.** `next_owner` and `NEXT_OWNER` go
   to `src/owner.rs`, which AGENTS.md then names. In a later commit `NIL` goes,
   in `mod.rs` and in `tests.rs`, which walks the links. The property tests and
   Miri (`--lib`) prove it. No benchmark exists, so no speed claim is made
   either way.
3. **Cut `Heap::alloc`**, one method per `Commit` arm. A later commit merges the
   `Own` and `Personal` methods. `admit` still runs once, before any backend
   call, and the heap stays unchanged when the backend fails.
4. **Remove the repeated code in `heapr`:** `Block`'s backing and the `BlockId`
   constructor.
5. **Cut `VkBackend::create_block`, and `exercise` and `Ctx::new`** in `gpu.rs`.
   After slice 0, what `check_block` refuses and what `VkBackend::new` and
   `DedicatedBuffer::new` ask of the caller cover the allocation, so that step
   can be a safe function that calls `check_block` itself. Before slice 0 they
   do not. The mapping step cannot enforce its conditions, so it is an
   `unsafe fn` with `# Safety`. Every `// SAFETY:` comment is checked again, and
   a mapping failure still frees the memory. CI never runs this `unsafe`, so the
   slice waits for normal mode and a GPU run.
6. **Cut the two `run_case` tests.** Same test names, same seeds, same checks in
   the same order, so each seed replays the same case.
7. **Rename, all but the units,** one commit each: `HeapError`, `VkError`,
   `HeapBackend::Error`, `Commit::Dedicated` with `Block::Dedicated` and
   `Whole`, `shared_blocks`, `MemoryTypeSelector`, `first_memory_type`,
   `generation`, `placement.rs`.
8. **Add the units:** every row of the table that adds `_bytes`, one commit per
   type, each with every caller in both crates.
9. **Adopt the lints** and fix what they find.
10. **Add the error sources** (decision 2), with a test per variant seen to fail
    first.
11. **Remove the repeated code in `heapr-vulkan`:** the two clamp functions. The
    move of `test_props` and the flag constants to `test_util.rs` is its own
    commit.

Proof of a move or cut is the one AGENTS.md gives: the line comparison, the list
of test names before and after, and the pieces of a cut put back side by side.
Renames and idiom slices are proven by the gate, and by grepping for the old
name outside the changelogs.

Slices 7, 8 and 10 break the public API. Both crates then release as 0.3.0, in
one cut after the last of them, with `heapr-vulkan`'s pin on `heapr` moved to
`0.3`.

## What breaks silently here

- AGENTS.md's project section names `src/heap.rs` (slice 1) and must name
  `src/owner.rs` (slice 2).
- Doc links in moved docs resolve in the new module's scope. The rustdoc step
  with `-D warnings` catches a broken one.
- Doctest names carry the file path and the item path, so compare them by item.
- Unit tests under `adapter::tests` become `placement::tests` (slice 7). No
  filter names them.
- Both READMEs, the crate docs, each `CHANGELOG.md` (`Breaking`) and the
  [backlog](../backlog.md) entry that lists the API's names change with the
  renames. Released changelog sections keep the old names.
- `ci.yml` reads the package names, not file paths: nothing to change.

## Checks

Each slice runs the gate in AGENTS.md. What a local Linux run does not prove:

- Windows, macOS and the 1.85 `msrv` job: CI only.
- The publish rehearsal runs only on `main`, so it is first seen after landing
  (it matters for slice 0).
- GPU tests: CI has no GPU. Run them for slices 0, 5, 7, 8 and 11 with
  `VK_LAYER_KHRONOS_validation`, and read the output for `skipped:`.
- Miri runs weekly on `heapr` only. Run `--lib` and `--doc` by hand for slice 2.

## Order against other plans and branches

Plan 01 is done. `git branch -r` shows only `main`, and `gh pr list` shows no
open pull request. Slice 0 is being done on `fix/vk-checks`. Slices 5, 7, 8 and
11 wait for it, since they touch the same `heapr-vulkan` files.

## Left alone

- `src/tlsf/mod.rs` after slice 2: the block chain and the free lists are one
  structure, changed together by `alloc` and `free`.
- `heapr-vulkan/src/backend.rs`: its types all serve `VkBackend`.
- `SL`, `SLI`: the names TLSF is described with. `Location` and its variants,
  `AllocationSizes`: gpu-allocator's words for the same things.
- The hand-written `Clone`, `Copy` and `Debug` of `BlockKind` and `Request`: a
  derive would put bounds on the type parameter.
- The asserts in `TlsfRange::{alloc, fits}`: documented preconditions, which
  `Heap` checks first.
- `VkPolicy::new` taking `u64::MAX` for "no cap": it is the natural identity of
  a ceiling, and Vulkan always reports one.

## Decisions for the owner

1. **Unit suffixes.** (a) every `_bytes` row above; (b) only the unclear ones
   (`shared_used`, `request`, the `AllocationSizes` fields); (c) none.
   Recommended: (a). It is the rule, there is one consumer, and it only gets
   dearer.
2. **`HeapErr::source`** needs tighter bounds than today's `Debug + Display`.
   (a) `B` and `E` are `Error + 'static`. `HeapErr` then stops being an `Error`
   for `&str`, `String`, `anyhow::Error` and `Box<dyn Error>` refusals, and the
   crate's own example uses `&str`. (b) keep the bounds and have no source. (c)
   bound only `B`, and return no source for `Refused`: any refusal type keeps
   working, and `Refused` is a recorded exception to the rule. Under (a) and (c)
   a backend error must be an `Error`, and a printer that walks the chain shows
   the cause twice. Recommended: (c).
3. **A `MemoryType` newtype** for the `u32` memory type. (a) leave it: it is
   Vulkan's `memoryTypeIndex`, tested against `memory_type_bits`, and the core
   knows no API; (b) add it. Recommended: (a).

# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Breaking

- `HeapBackend::create_block` takes `kind: BlockKind<'_, Self::DedicatedTo>` in
  place of `dedicated: Option<&Self::DedicatedTo>`. `BlockKind` is `Shared`,
  `Personal` or `Dedicated(&D)`, so a backend can tell a personal block from a
  shared one; a caller-requested dedicated block is `Dedicated` with the value
  that `Option` carried as `Some`.
- `Commit` has a new variant, `Personal(u64)`, and is not `non_exhaustive`: a
  `match` over it needs an arm.
- `Heap::plan` and `Heap::alloc` ask `Policy::block_size` for every shared
  request, before they search the open blocks, and a request bigger than the
  answer gets a personal block. The heap no longer raises the answer to the
  request size, since an answer below the request now means "personal". A policy
  that answered less than a request to get a block of the request's size gets
  one, now counted as personal and not in `open_blocks`.

### Added

- `heapr-vulkan` 0.1.0, a new workspace member: the Vulkan adapter over ash
  0.38. `Location` (`GpuOnly`, `CpuToGpu`, `GpuToCpu`) and `memory_type_for`
  pick a memory type as gpu-allocator 0.28 does (preferred flags, then required
  flags, in index order, within `memory_type_count`). `VkBackend` is the
  `HeapBackend`: it chains the device-address flag when asked, chains the buffer
  for dedicated blocks only, maps host-visible blocks whole, and counts live
  blocks per type and kind (`live_blocks`, `BlockCounts`); `VkBackend::new` is
  `unsafe`, and so is `DedicatedBuffer::new`, which pairs a dedicated block's
  buffer with its requirement size (a block of another size is refused,
  `VkErr::DedicatedSizeMismatch`). `VkPolicy` and `AllocationSizes` are the
  `Policy`: 4 MiB blocks doubling to 256 MiB for device memory and 64 MiB for
  host-visible memory, at most `maxMemoryAllocationSize` and at most the size of
  the type's memory heap (beyond gpu-allocator), keeping the last empty block of
  a type. `allocate` does one buffer's allocation through a `Heap`, with the
  heap-size check and gpu-allocator's `CpuToGpu` retry in host memory, except
  that the backend refuses any block bigger than its type's heap
  (`VkErr::HeapTooSmall`) where gpu-allocator's retry would call the driver.
  `VkErr` names the failures. It has no lock and no images, granularity or
  pools. The repository's one changelog covers both crates.
- Personal blocks, as gpu-allocator makes them: a shared request whose size is
  strictly greater than `Policy::block_size(memory_type, open_blocks, size)`
  gets a block of its own size (`Commit::Personal`, `new_bytes` is the size). It
  takes the first empty slot, is not counted in `open_blocks`, is never searched
  or kept by `retain_empty`, and is destroyed when its allocation is freed.
- `Allocation::kind()` returns an `AllocationKind` (`Shared`, `Personal` or
  `Dedicated`). `Allocation::is_dedicated()` stays true only for blocks the
  caller asked for with `Request::dedicated`, not for personal ones, as in
  gpu-allocator.
- `Heap::type_stats(memory_type)` returns a `TypeStats` (`shared_blocks`,
  `empty_blocks`, `shared_bytes`, `shared_used`, `personal_blocks`,
  `personal_bytes`, `dedicated_blocks`, `dedicated_bytes`), and `Heap::types()`
  lists the memory types the heap has slots for. `Heap::stats` is these summed
  over `types()`.

## [0.1.0] - 2026-12-13

First release: a GPU memory sub-allocator core that knows nothing of any GPU
API. A `HeapBackend` makes and destroys the blocks, a `Policy` sizes them, and
the `Heap` carves them into ranges. The crate is `#![no_std]` (it needs
`alloc`), has no dependencies and forbids `unsafe`.

### Added

- `TlsfRange`, `Region` and `RangeStats`: a TLSF range allocator over the
  offsets `0..capacity` of one block, which it never touches
  (`TlsfRange::new(capacity)`). `alloc(size, align)` splits exactly (no size is
  rounded up) and returns `None` only when no free range can hold `size` at its
  aligned offset; it panics on a zero size or an alignment that is not a power
  of two. `free` merges free neighbours on both sides and panics on a `Region`
  that is stale (freed already) or from another range. `fits` is the dry run of
  `alloc` and cannot disagree with it. `capacity`, `used` and `live` read the
  counters in O(1); `stats` returns a `RangeStats` (`capacity`, `used`, `free`,
  `live`, `free_ranges`, `largest_free`). A `Region` carries a public `offset`
  and `size`.
- `Heap`, `Request`, `Allocation`, `BlockId`, `Commit` and `HeapStats`: blocks
  per memory type, in slots that follow gpu-allocator 0.28's rules: a shared
  request is tried from the last slot to the first, a new shared block takes the
  last empty slot, a dedicated block the first. A `BlockId` is the slot with its
  generation (`slot()` reads the index), so a reused slot is a different id.
  Every heap and every `TlsfRange` has an identity: giving an `Allocation` or a
  `Region` to another heap or range panics, as does giving back an allocation
  whose block is gone.
- `Request` has the public fields `size`, `align`, `memory_type` and
  `dedicated`. `Request::shared(memory_type, size, align)` asks to sit in a
  shared block; `Request::dedicated(memory_type, size, dedicated)` asks for a
  block of its own, made with a `DedicatedTo` value the heap hands to the
  backend untouched and never reads. A dedicated request has alignment 1 and its
  allocation sits at offset 0 of its block.
- `Heap::plan` reports what `alloc` will commit as a `Commit` (`Own`,
  `InOpenBlock` or `NewBlock { block_size, request }`; `Commit::new_bytes` is
  what a budget check would count). `Heap::alloc` runs the caller's `admit`
  closure on that plan before anything is created, and a refusal makes no block.
  `free` destroys a dedicated block and leaves a shared one to the policy;
  `trim` destroys every empty shared block, kept ones included, and returns the
  bytes freed; `block` returns the backend's block of an allocation;
  `mapped_ptr` returns the block's mapping moved on by the offset; `open_blocks`
  counts the shared blocks of a memory type; `stats` returns a `HeapStats`
  (`blocks`, `empty_blocks`, `block_bytes`, `used_bytes`); `backend` and
  `policy` read the two values the heap owns. `Allocation::block_id`,
  `memory_type`, `offset`, `size` and `is_dedicated` read an allocation, which
  is not `Clone` so it is freed once.
- `HeapBackend` (`create_block`, `destroy_block`, `mapped_ptr`; the associated
  types `Block`, `Err` and `DedicatedTo`) and `Policy` (`block_size`,
  `retain_empty`). A policy may answer a block size equal to the request; a
  block is never smaller than the request it was opened for. `retain_empty` sees
  the emptied block's size, the open shared blocks of the type and the bytes
  held by the type's empty blocks, so keeping the last block of a type is
  `open_blocks == 1`.
- `HeapErr` keeps `Invalid`, `Refused` (from `admit`) and `Backend` errors
  apart, and the heap is unchanged after each; `BadRequest` (`ZeroSize`,
  `BadAlign`) names a zero size or an alignment that is not a power of two.
  `BadRequest` implements `Display` and `core::error::Error`; `HeapErr<B, E>`
  does when `B` and `E` implement `Display` and `Debug`.
- `Heap::destroy_all` destroys every block, in use or not, on the clean path and
  returns the backend; `Heap::leak` forgets the backend's block values without
  destroying or dropping them, for a device that may still be using the memory.
  Dropping a heap destroys nothing.

[Unreleased]: https://github.com/kryptic-sh/heapr/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/kryptic-sh/heapr/releases/tag/v0.1.0

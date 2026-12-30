# Changelog

All notable changes to this crate will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

The workspace is released under one `v*` tag named for `heapr`'s version; each
version heading below links to the tag that ships it. `heapr`'s own changes are
in the [root changelog](../CHANGELOG.md).

## [Unreleased]

## [0.2.1] - 2026-12-31

### Added

- `host_sysmem_type` picks a `HOST_VISIBLE | HOST_COHERENT` memory type in
  system RAM while excluding `DEVICE_LOCAL` when such a type exists (avoiding
  ReBAR VRAM windows), falling back to any non-feature-gated
  `HOST_VISIBLE | HOST_COHERENT` type on unified-memory devices.

### Changed

- The `heapr-vulkan` package no longer sets a `homepage`: it pointed at
  https://www.kryptic.sh/projects/heapr/, which does not exist. crates.io links
  the repository only.

### Fixed

Safe code could make invalid Vulkan calls after `VkBackend::new`:

- `create_block` passed a size of 0 to `vkAllocateMemory` when called directly.
  It now panics; `Heap::alloc` already refused a size of 0.
- `destroy_block` freed a block made by another `VkBackend`, possibly on another
  device. It now panics and frees nothing: give each block back to the backend
  that made it.
- `PROTECTED` and `DEVICE_COHERENT_AMD` memory types, and types in a
  `TILE_MEMORY_QCOM` heap, could be allocated from, which Vulkan forbids without
  the matching device feature. The backend now refuses them
  (`VkErr::NoCompatibleMemoryType`), and `memory_type_for` and `allocate` never
  pick them. This holds even with the feature enabled, so a caller who relied on
  such a type has no way to use it through this crate now.
- Two `# Safety` sections left out conditions the caller has to meet, so check
  that yours do. For `VkBackend::new`: the device is made from one physical
  device, not a group, and stays within `maxMemoryAllocationCount`, counting
  allocations made elsewhere. For `DedicatedBuffer::new`: the buffer is made
  without `VK_BUFFER_CREATE_SPARSE_BINDING_BIT`.

## [0.2.0] - 2026-12-15

### Added

- `MemoryTypeSel`, `Location(Location)` or `Explicit(u32)`, and `allocate` takes
  it: `Explicit(ty)` allocates in exactly memory type `ty`, with no fallback and
  no `CpuToGpu` retry. A `ty` the device does not have, or one
  `reqs.memory_type_bits` excludes, is `VkErr::NoCompatibleMemoryType` with no
  Vulkan call; the heap-size check and the mapping rule (mapped exactly when the
  type is host-visible) are unchanged. `Location` converts into the selector, so
  `allocate(.., Location::GpuOnly, ..)` compiles as before.

### Breaking

- `allocate`'s second parameter is `impl Into<MemoryTypeSel>` where it was a
  `Location`. A call that passes a `Location` compiles as before, but an
  argument whose type used to be inferred from that parameter now fails with
  "type annotations needed": an unannotated closure parameter or `x.into()`.

## [0.1.0] - 2026-12-14

First release: the Vulkan adapter for heapr over ash 0.38.

### Added

- `Location` (`GpuOnly`, `CpuToGpu`, `GpuToCpu`) and `memory_type_for`, which
  pick a memory type as gpu-allocator 0.28 does (preferred flags, then required
  flags, in index order, within `memory_type_count`).
- `VkBackend`, the `heapr::HeapBackend`: it chains the device-address flag when
  asked, chains the buffer for dedicated blocks only, maps host-visible blocks
  whole, and counts live blocks per type and kind (`live_blocks`,
  `BlockCounts`). `VkBackend::new` is `unsafe`, and so is
  `DedicatedBuffer::new`, which pairs a dedicated block's buffer with its
  requirement size (a block of another size is refused,
  `VkErr::DedicatedSizeMismatch`).
- `VkPolicy` and `AllocationSizes`, the `heapr::Policy`: 4 MiB blocks doubling
  to 256 MiB for device memory and 64 MiB for host-visible memory, at most
  `maxMemoryAllocationSize` and at most the size of the type's memory heap
  (beyond gpu-allocator), keeping the last empty block of a type.
- `allocate`, one buffer's allocation through a `heapr::Heap`, with the
  heap-size check and gpu-allocator's `CpuToGpu` retry in host memory, except
  that the backend refuses any block bigger than its type's heap
  (`VkErr::HeapTooSmall`) where gpu-allocator's retry would call the driver.
- `VkBlock`, the backend's block (`memory`, `size`, `memory_type`, `kind`), and
  `Placed`, what `allocate` returns (`allocation`, `first_type`, `memory_type`).
- `VkPolicy::with_sizes` sets another `AllocationSizes` schedule.
  `VkBackend::memory_properties`, `VkBackend::device` and
  `VkBackend::live_total` read the backend; `BlockCounts::total` sums the three
  kinds.
- `VkErr` names the failures: `OutOfMemory`, `NoCompatibleMemoryType`,
  `HeapTooSmall`, `DedicatedSizeMismatch`, `Map(vk::Result)` and
  `Vk(vk::Result)`. The crate has no lock and no images, granularity or pools.

[Unreleased]: https://github.com/kryptic-sh/heapr/compare/v0.2.3...HEAD
[0.2.1]: https://github.com/kryptic-sh/heapr/releases/tag/v0.2.3
[0.2.0]: https://github.com/kryptic-sh/heapr/releases/tag/v0.2.1
[0.1.0]: https://github.com/kryptic-sh/heapr/releases/tag/v0.2.0

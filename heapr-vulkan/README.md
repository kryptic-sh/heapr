# heapr-vulkan

The Vulkan adapter for [heapr](https://github.com/kryptic-sh/heapr), the GPU
memory sub-allocator core. It builds on [ash](https://crates.io/crates/ash) and
follows gpu-allocator 0.28's rules for picking and sizing device memory.

- `Location`, `memory_type_for` and `host_sysmem_type`: pick a memory type
  (`GpuOnly`, `CpuToGpu`, `GpuToCpu`) from a buffer's requirements, preferred
  flags first, or a non-`DEVICE_LOCAL` host-coherent system-memory type (with
  UMA fallback), never a type that needs a device feature.
- `VkBackend`: the `heapr::HeapBackend`. It allocates `VkDeviceMemory` blocks
  (chaining the device-address flag and, for a dedicated block, the buffer),
  maps host-visible blocks whole, frees them, and counts the live blocks per
  type and kind. It refuses the types that need a device feature: `PROTECTED`,
  `DEVICE_COHERENT_AMD`, or in a `TILE_MEMORY_QCOM` heap.
- `VkPolicy` and `AllocationSizes`: the block schedule (4 MiB doubling to 256
  MiB for device memory and 64 MiB for host-visible memory, by default) and
  keeping the last empty block of a type.
- `DedicatedBuffer`: a buffer with its requirement size, for a dedicated block;
  built through an `unsafe` constructor, and the backend refuses a mismatch.
- `allocate`: one buffer's memory through a `heapr::Heap`, with the heap-size
  check and the `CpuToGpu` retry in host memory that gpu-allocator makes. It
  takes a `Location` or a `MemoryTypeSel`, whose `Explicit(ty)` allocates in
  exactly that memory type (no fallback; an unknown or masked-out type is
  `VkErr::NoCompatibleMemoryType`).

It has no lock, and it does not handle images, buffer-image granularity or
pools. `VkBackend::new` and `DedicatedBuffer::new` are `unsafe`: see each
constructor's `# Safety` section for what the caller guarantees. The unit tests
need no GPU; the tests in `tests/` are ignored and run on one with
`cargo test -p heapr-vulkan -- --ignored --test-threads 1` (`HEAPR_VK_DEVICE`
picks the device).

## Changelog

See [CHANGELOG.md](CHANGELOG.md).

## Minimum Rust version

1.85, as heapr's.

## License

MIT, see [LICENSE](LICENSE).

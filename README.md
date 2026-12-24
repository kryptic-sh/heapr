# heapr

A GPU memory sub-allocator core: TLSF ranges over blocks that a backend owns.
`#![no_std]` (it needs `alloc`), `#![forbid(unsafe_code)]`, and no GPU API and
no dependencies in it.

heapr carves the device memory blocks you already allocate into ranges, with
O(1) allocate and free inside a block. It never touches a GPU: a small backend
trait makes and destroys the blocks, and a policy trait sizes them and decides
which emptied ones to keep.

## What is in it

- `TlsfRange`: a two-level segregated fit allocator over the offsets of one
  block. Ranges are split exactly and merged on free, an alignment is met by
  over-reserving and splitting off the head, and `alloc` fails only when no free
  range can hold the size at its aligned offset.
- `Heap`: blocks per memory type, in slots that follow gpu-allocator 0.28's
  rules (newest slot searched first, a new shared block in the last empty slot,
  a dedicated block in the first). A heap tells its own allocations from
  another's. `plan` is a dry run of what `alloc` commits; `alloc` takes a
  per-call `admit` closure that sees the plan before anything is made and can
  refuse it, so a budget guard needs no mirror of the heap. `free`, `trim`,
  `destroy_all` and `leak` end allocations and blocks.
- `HeapBackend` and `Policy`: the two traits a GPU adapter implements. A policy
  may answer a block size equal to the request, so a small buffer near the end
  of a memory budget does not open a whole block; a shared request bigger than
  the policy's block size gets a personal block of its own size, as in
  gpu-allocator, and a request may also ask for a dedicated block. The backend
  is told which of the three (`BlockKind`) each block is for.

```rust
use heapr::TlsfRange;

let mut range = TlsfRange::new(1 << 20);
let a = range.alloc(100, 256).unwrap();
assert_eq!(a.offset % 256, 0);
range.free(a);
assert_eq!(range.stats().free_ranges, 1);
```

The Vulkan adapter is the [`heapr-vulkan`](heapr-vulkan) crate in this
repository. Not in either yet: pools, per-size slabs and memory classes for
images. Each waits for a user that needs it. An eviction hook is declined: it
would run under the heap lock and evict back into the same heap.

## Minimum Rust version

1.85, the first release with edition 2024. CI builds and tests it.

## License

MIT, see [LICENSE](LICENSE).

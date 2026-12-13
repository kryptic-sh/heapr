# 01 Core

The first slice (S1 of infr's plan 36): the allocator core and its property
tests, with a mock backend and no GPU.

## What it builds

- `TlsfRange` with `Region`, `RangeStats`, `alloc`, `fits`, `free`, `stats`.
- `Heap<A: HeapBackend, P: Policy>` with `plan`, `alloc` (per-call `admit`),
  `free`, `trim`, `destroy_all`, `leak`, `block`, `mapped_ptr`, `stats`.
- Property tests of the range against a model of live regions, and of the heap
  over a mock backend: no overlap, in-block and aligned, one range after freeing
  everything, `stats` equal to the live sum, `plan` equal to the commit, failure
  only when no free range holds the request at its aligned offset.

## What it leaves out

Pools, classes and granularity for images, an eviction hook and the Vulkan
adapter. infr's plan 36 says where each comes in.

## Done when

The last review finds nothing and the full gate is green. Then close the phase:
move what is left to the backlog, delete this file, and mark the index line done
without the link.

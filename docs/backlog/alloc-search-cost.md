# Measure the searches behind `alloc`

2026-12-13

Neither cost has been timed, and the repository has no benchmark.

- `TlsfRange::alloc`'s second search. When no class guaranteed to fit exists,
  `find` walks the free lists from the request's own class to the class of
  `size + align - 1`, O(free ranges in those lists). It runs whenever no range
  is guaranteed to fit: where the call fails, and on a heap on every full block
  that `Heap::plan` tries, from the last back, before one with room. It was
  chosen so that a failure is exact: a spurious one opens a whole block. Bench a
  fragmented range with small sizes and large alignments. `README.md` says
  allocation inside a block is O(1) and does not mention this case.
- `Heap::plan` and `Heap::alloc` try the shared blocks from the last slot to the
  first, O(slots of the type), as in gpu-allocator. Fine for the handful of
  blocks a GPU heap has; a large count would want a per-type summary of the
  largest free range.

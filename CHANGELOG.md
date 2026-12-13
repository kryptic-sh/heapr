# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `TlsfRange`, `Region` and `RangeStats`: a TLSF range allocator over the
  offsets of one block. `alloc(size, align)` splits exactly, `free` merges free
  neighbours, `fits` is the dry run of `alloc`, `capacity`, `used` and `live`
  read the counters in O(1), and a stale `Region` is refused on `free`. `alloc`
  returns `None` only when no free range can hold `size` at its aligned offset.
- `Heap`, `Request`, `Allocation`, `BlockId`, `Commit` and `HeapStats`: blocks
  per memory type, in slots that follow gpu-allocator 0.28's rules: a shared
  request is tried from the last slot to the first, a new shared block takes the
  last empty slot, a dedicated block the first. A `BlockId` is the slot with its
  generation (`slot()` reads the index), so a reused slot is a different id.
  Every heap and every `TlsfRange` has an identity: giving an `Allocation` or a
  `Region` to another heap or range panics. `plan` reports what `alloc` will
  commit (`Own`, `InOpenBlock` or `NewBlock`); `alloc` runs the caller's `admit`
  closure on that plan before anything is created, and a refusal makes no block.
  `free`, `trim`, `block`, `mapped_ptr`, `open_blocks`, `stats`, `backend` and
  `policy` round out the heap; `Allocation::block_id`, `memory_type`, `offset`,
  `size` and `is_dedicated` read an allocation. A request may be dedicated, with
  a `DedicatedTo` value the heap hands to the backend untouched.
- `HeapBackend` (`create_block`, `destroy_block`, `mapped_ptr`) and `Policy`
  (`block_size`, `retain_empty`). A policy may answer a block size equal to the
  request; a block is never smaller than the request it was opened for.
- `HeapErr` keeps `Invalid`, `Refused` (from `admit`) and `Backend` errors
  apart; `BadRequest` names a zero size or an alignment that is not a power of
  two.
- `Heap::destroy_all` destroys every block on the clean path; `Heap::leak`
  forgets the backend's block values without destroying them, for a device that
  may still be using the memory. Dropping a heap destroys nothing.

[Unreleased]: https://github.com/kryptic-sh/heapr/commits/main

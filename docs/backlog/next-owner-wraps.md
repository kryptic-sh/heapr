# `next_owner` wraps before it panics

2026-12-23

`next_owner` in `src/tlsf/mod.rs` adds with `fetch_add` and asserts afterwards,
so the call that panics has already wrapped the counter to 0, and a caller that
catches the panic gets owners again that are in use. Found by reading; it takes
`usize::MAX` calls.

`next_owner` in `heapr-vulkan/src/backend.rs` has the fix, a compare-exchange
loop: `fetch_update` is deprecated from Rust 1.99, and `try_update` needs 1.95,
above the MSRV. A test needs the counter passed in. Slice 2 of the
[refactor plan](../plan/refactor.md) moves the function, so fix it in a commit
of its own.

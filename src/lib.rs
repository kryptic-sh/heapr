//! A GPU memory sub-allocator core: [TLSF](TlsfRange) ranges over blocks that a backend owns.
//!
//! The crate knows nothing of any GPU API. A [`HeapBackend`] creates and destroys the blocks
//! (a `VkDeviceMemory`, say); a [`Policy`] sizes them and decides which emptied ones to keep; the
//! [`Heap`] carves the blocks into ranges. Large, long-lived buffers ask for a block of their own
//! (a [dedicated](Request::dedicated) request), and so does a shared request bigger than the
//! policy's block size (a [personal](Commit::Personal) block); the heap does not pack either.
//!
//! ```
//! use heapr::{BlockKind, Commit, Heap, HeapBackend, Policy, Request};
//!
//! struct Blocks;
//! impl HeapBackend for Blocks {
//!     type Block = u64; // the size, standing in for a device memory handle
//!     type Err = std::convert::Infallible;
//!     type DedicatedTo = ();
//!     fn create_block(
//!         &mut self,
//!         _: u32,
//!         size: u64,
//!         _: BlockKind<'_, ()>,
//!     ) -> Result<u64, Self::Err> {
//!         Ok(size)
//!     }
//!     fn destroy_block(&mut self, _: u64) {}
//!     fn mapped_ptr(&self, _: &u64) -> Option<*mut u8> {
//!         None
//!     }
//! }
//!
//! struct Fixed;
//! impl Policy for Fixed {
//!     fn block_size(&self, _: u32, _: usize, _: u64) -> u64 {
//!         1 << 20
//!     }
//!     fn retain_empty(&self, _: u32, _: u64, _: usize, _: u64) -> bool {
//!         false
//!     }
//! }
//!
//! let mut heap = Heap::new(Blocks, Fixed);
//! let request = Request::<Blocks>::shared(0, 4096, 256);
//! // `admit` sees what the call will commit before anything is created, and may refuse it.
//! let alloc = heap.alloc(&request, |commit| match commit {
//!     Commit::NewBlock { block_size, .. } if *block_size > 4 << 20 => Err("over budget"),
//!     _ => Ok(()),
//! })?;
//! assert_eq!(alloc.offset() % 256, 0);
//! heap.free(alloc);
//! assert_eq!(heap.stats().blocks, 0);
//! # Ok::<(), heapr::HeapErr<std::convert::Infallible, &str>>(())
//! ```
//!
//! The crate is `#![no_std]` (it needs `alloc`) and forbids `unsafe` code.

#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod heap;
mod tlsf;

pub use heap::{
    Allocation,
    AllocationKind,
    BadRequest,
    BlockId,
    BlockKind,
    Commit,
    Heap,
    HeapBackend,
    HeapErr,
    HeapStats,
    Policy,
    Request,
    TypeStats,
};
pub use tlsf::{
    RangeStats,
    Region,
    TlsfRange,
};

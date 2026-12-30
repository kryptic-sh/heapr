//! The Vulkan adapter for [`heapr`]: it picks memory types, makes and destroys `VkDeviceMemory`
//! blocks, and sizes them the way gpu-allocator 0.28 does, so a [`heapr::Heap`] can sub-allocate
//! them. The device and its buffers stay the caller's.
//!
//! - [`Location`], [`memory_type_for`] and [`host_sysmem_type`] choose a memory type from a
//!   buffer's requirements.
//! - [`VkBackend`] is the [`heapr::HeapBackend`]: it allocates, maps (host-visible types are
//!   mapped whole) and frees blocks, and counts the live ones per type and kind.
//! - [`VkPolicy`] is the [`heapr::Policy`]: the block-size schedule of [`AllocationSizes`] and
//!   keeping the last empty block of a type.
//! - [`DedicatedBuffer`] wraps a buffer and its requirement size for a dedicated block, built
//!   through an `unsafe` constructor, so the backend can refuse a size that does not match.
//! - [`allocate`] ties them together for one buffer: type selection, the heap-size check and the
//!   `CpuToGpu` retry that gpu-allocator makes. A [`MemoryTypeSel::Explicit`] names the memory type
//!   instead of a [`Location`]: no other type is tried.
//!
//! Departures from gpu-allocator 0.28, for code that mirrors its rules:
//!
//! - The backend refuses any block bigger than its type's memory heap ([`VkErr::HeapTooSmall`]),
//!   so the oversized `CpuToGpu` fallback that gpu-allocator sends to the driver fails here without
//!   a Vulkan call.
//! - [`VkPolicy`] caps its block size at the type's heap size, which gpu-allocator's schedule never
//!   does.
//! - A `PROTECTED` or `DEVICE_COHERENT_AMD` memory type, or one in a `TILE_MEMORY_QCOM` heap, is
//!   never picked, and is refused ([`VkErr::NoCompatibleMemoryType`]) when named: allocating from
//!   one needs a device feature.
//!
//! There is no lock: the [`heapr::Heap`] is a plain value, and the caller wraps it in the lock its
//! `admit` closure should run under. Images, buffer-image granularity and pools are not handled.
//!
//! ```no_run
//! use ash::vk;
//! use heapr::Heap;
//! use heapr_vulkan::{Location, VkBackend, VkPolicy, allocate};
//!
//! # fn demo(
//! #     device: ash::Device,
//! #     props: vk::PhysicalDeviceMemoryProperties,
//! #     buffer: vk::Buffer,
//! # ) -> Result<(), Box<dyn std::error::Error>> {
//! // SAFETY: the device outlives the heap, is Vulkan 1.1 or later and was made from one physical
//! // device, `props` are that device's, the bufferDeviceAddress feature is not enabled, the GPU
//! // is done with the memory before it is freed, trimmed or destroyed (below), nothing else frees
//! // the blocks, and the device stays within maxMemoryAllocationCount.
//! let backend = unsafe { VkBackend::new(device.clone(), props, false) };
//! let mut heap = Heap::new(backend, VkPolicy::new(&props, u64::MAX));
//!
//! // SAFETY: `buffer` is a valid buffer of `device`.
//! let reqs = unsafe { device.get_buffer_memory_requirements(buffer) };
//! let placed = allocate(&mut heap, Location::GpuOnly, reqs, None, |_commit| Ok::<(), std::convert::Infallible>(()))?;
//! let block = heap.block(&placed.allocation);
//! // SAFETY: the block is `buffer`'s memory type and the offset meets its alignment.
//! unsafe { device.bind_buffer_memory(buffer, block.memory(), placed.allocation.offset())? };
//!
//! // ...use the buffer, destroy it, then give the memory back:
//! heap.free(placed.allocation);
//! heap.destroy_all();
//! # Ok(())
//! # }
//! ```

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

mod adapter;
mod backend;
mod error;
mod limits;
mod location;
mod policy;

pub use adapter::{
    MemoryTypeSel,
    Placed,
    allocate,
};
pub use backend::{
    BlockCounts,
    DedicatedBuffer,
    VkBackend,
    VkBlock,
};
pub use error::VkErr;
pub use location::{
    Location,
    host_sysmem_type,
    memory_type_for,
};
pub use policy::{
    AllocationSizes,
    VkPolicy,
};

use core::ptr::NonNull;
use core::sync::atomic::{
    AtomicUsize,
    Ordering,
};

use ash::vk;
use heapr::{
    AllocationKind,
    BlockKind,
    HeapBackend,
};

use crate::error::VkErr;
use crate::limits::check_block;

/// The owner the next [`VkBackend`] takes: it tells one backend's blocks from another's, which the
/// device cannot when both are on the same one.
static NEXT_OWNER: AtomicUsize = AtomicUsize::new(0);

/// Take a number no other call has been given. The counter stops at its end, so it never wraps and
/// repeats one. A loop by hand: `fetch_update` is deprecated, and `try_update` is newer than the
/// crate's `rust-version`.
fn next_owner() -> usize {
    let mut owner = NEXT_OWNER.load(Ordering::Relaxed);
    loop {
        let next = owner
            .checked_add(1)
            .expect("heapr-vulkan: the owner counter ran out");
        match NEXT_OWNER.compare_exchange_weak(owner, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return owner,
            Err(now) => owner = now,
        }
    }
}

/// A mapped pointer that may cross threads, as gpu-allocator's `SendSyncPtr` (`vulkan/mod.rs`) is:
/// the wrapper marks the pointer, not the block that holds it.
#[derive(Clone, Copy, Debug)]
struct SendSyncPtr(NonNull<u8>);

// SAFETY: the pointer is where `vkMapMemory` mapped the block and never changes, so sending it
// to another thread is no different from sending the address. Dereferencing it is `unsafe`
// for whoever gets it from `HeapBackend::mapped_ptr`, and that is where the data-race rules are
// theirs to keep.
unsafe impl Send for SendSyncPtr {}
// SAFETY: as for `Send`; the wrapper exposes no mutation through `&self`.
unsafe impl Sync for SendSyncPtr {}

/// One `VkDeviceMemory` made by [`VkBackend`], with its mapping when the type is host-visible.
#[derive(Debug)]
pub struct VkBlock {
    memory: vk::DeviceMemory,
    mapped: Option<SendSyncPtr>,
    size: u64,
    memory_type: u32,
    kind: AllocationKind,
    /// The [`VkBackend`] that made the block.
    owner: usize,
}

impl VkBlock {
    /// The device memory, to bind buffers to at an allocation's offset.
    #[must_use]
    pub fn memory(&self) -> vk::DeviceMemory {
        self.memory
    }

    /// The block's size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The memory type index the block was made in.
    #[must_use]
    pub fn memory_type(&self) -> u32 {
        self.memory_type
    }

    /// What the block is for.
    #[must_use]
    pub fn kind(&self) -> AllocationKind {
        self.kind
    }
}

/// The live blocks of one memory type, by kind: what [`VkBackend::live_blocks`] reads.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BlockCounts {
    /// Blocks shared ranges are carved from.
    pub shared: usize,
    /// Blocks made for a request bigger than the policy's block size.
    pub personal: usize,
    /// Blocks made for one buffer the caller asked for.
    pub dedicated: usize,
}

impl BlockCounts {
    /// All three kinds together.
    #[must_use]
    pub fn total(&self) -> usize {
        self.shared + self.personal + self.dedicated
    }

    fn slot(&mut self, kind: AllocationKind) -> &mut usize {
        match kind {
            AllocationKind::Shared => &mut self.shared,
            AllocationKind::Personal => &mut self.personal,
            AllocationKind::Dedicated => &mut self.dedicated,
        }
    }
}

/// A buffer a dedicated block is made for, with the size its memory must have.
///
/// A block made for a [dedicated](heapr::Request::dedicated) request chains the buffer in
/// `VkMemoryDedicatedAllocateInfo`, which needs a valid, unbound buffer and an allocation size equal
/// to the buffer's requirement size (VUID-VkMemoryDedicatedAllocateInfo-buffer-02965). A raw
/// `vk::Buffer` carries neither fact, so the value is built through an `unsafe` constructor that
/// asks the caller for both, and [`VkBackend`] refuses a block whose size differs from `size`
/// ([`VkErr::DedicatedSizeMismatch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DedicatedBuffer {
    buffer: vk::Buffer,
    size: u64,
}

impl DedicatedBuffer {
    /// `buffer` with `size`, the `size` of its `vk::MemoryRequirements`.
    ///
    /// # Safety
    ///
    /// `buffer` is a valid buffer of the device of the [`VkBackend`] it is used with, made without
    /// `VK_BUFFER_CREATE_SPARSE_BINDING_BIT`, not yet bound to memory and not destroyed before
    /// every block made with this value or a copy of it is made (`allocate` reuses it for its
    /// retry), and `size` is the `size` the device reported for it in
    /// `vkGetBufferMemoryRequirements`.
    #[must_use]
    pub unsafe fn new(buffer: vk::Buffer, size: u64) -> Self {
        Self { buffer, size }
    }

    /// The buffer.
    #[must_use]
    pub fn buffer(&self) -> vk::Buffer {
        self.buffer
    }

    /// The size its dedicated memory must have.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }
}

/// The [`HeapBackend`] over a Vulkan device: `vkAllocateMemory`, `vkMapMemory` and their undoing.
///
/// A block is chained with `VkMemoryAllocateFlagsInfo(DEVICE_ADDRESS)` when the backend was made
/// with `buffer_device_address`, and with `VkMemoryDedicatedAllocateInfo` for the buffer of a
/// [dedicated](BlockKind::Dedicated) block only. Every block of a host-visible type is mapped whole
/// for its life. A `PROTECTED` or `DEVICE_COHERENT_AMD` type, or one in a `TILE_MEMORY_QCOM` heap,
/// is refused ([`VkErr::NoCompatibleMemoryType`]), as allocating from one needs a device feature.
/// No lock is held: the heap that owns the backend is the caller's to lock.
pub struct VkBackend {
    device: ash::Device,
    props: vk::PhysicalDeviceMemoryProperties,
    buffer_device_address: bool,
    live: Vec<BlockCounts>,
    owner: usize,
}

impl VkBackend {
    /// A backend that makes memory on `device`.
    ///
    /// # Safety
    ///
    /// Nothing here can check these, and every block the backend makes relies on them:
    ///
    /// - `device` is a valid device that outlives the backend and every block it made: destroy the
    ///   blocks ([`Heap::destroy_all`](heapr::Heap::destroy_all)) before the device.
    /// - `device` was made on Vulkan 1.1 or later, or with `VK_KHR_device_group` and
    ///   `VK_KHR_dedicated_allocation` enabled: the allocation chains
    ///   `VkMemoryAllocateFlagsInfo` and `VkMemoryDedicatedAllocateInfo`.
    /// - `device` was made from one physical device, not a group of several: memory with an
    ///   instance on each cannot be mapped (VUID-vkMapMemory-memory-00683).
    /// - `props` are the memory properties of the physical device `device` was made from.
    /// - `buffer_device_address` is `true` only if the `bufferDeviceAddress` feature is enabled on
    ///   `device`: the flag is chained into every allocation.
    /// - The GPU is done with a block's memory (no submitted work uses it) before the block is
    ///   freed, destroyed by [`Heap::trim`](heapr::Heap::trim) or
    ///   [`Heap::destroy_all`](heapr::Heap::destroy_all).
    /// - Nothing else frees or unmaps the blocks.
    /// - At every block the backend makes, `device` has fewer than `maxMemoryAllocationCount`
    ///   (`VkPhysicalDeviceLimits`) live memory allocations, those made elsewhere included: nothing
    ///   here counts them against the limit.
    ///
    /// # Panics
    ///
    /// If the process has made as many backends as a `usize` can count.
    #[must_use]
    pub unsafe fn new(
        device: ash::Device,
        props: vk::PhysicalDeviceMemoryProperties,
        buffer_device_address: bool,
    ) -> Self {
        let count = (props.memory_type_count as usize).min(props.memory_types.len());
        Self {
            device,
            props,
            buffer_device_address,
            live: vec![BlockCounts::default(); count],
            owner: next_owner(),
        }
    }

    /// The memory properties the backend was made with.
    #[must_use]
    pub fn memory_properties(&self) -> &vk::PhysicalDeviceMemoryProperties {
        &self.props
    }

    /// The device blocks are made on.
    #[must_use]
    pub fn device(&self) -> &ash::Device {
        &self.device
    }

    /// The blocks of `memory_type` that exist now (made and not yet destroyed); zeros for a type
    /// the device does not have.
    #[must_use]
    pub fn live_blocks(&self, memory_type: u32) -> BlockCounts {
        self.live
            .get(memory_type as usize)
            .copied()
            .unwrap_or_default()
    }

    /// The blocks of every type that exist now, by kind.
    #[must_use]
    pub fn live_total(&self) -> BlockCounts {
        self.live
            .iter()
            .fold(BlockCounts::default(), |sum, c| BlockCounts {
                shared: sum.shared + c.shared,
                personal: sum.personal + c.personal,
                dedicated: sum.dedicated + c.dedicated,
            })
    }
}

impl HeapBackend for VkBackend {
    type Block = VkBlock;
    type Err = VkErr;
    type DedicatedTo = DedicatedBuffer;

    /// Allocate a block, and map it when its type is host-visible.
    ///
    /// # Panics
    ///
    /// If `size` is 0.
    fn create_block(
        &mut self,
        memory_type: u32,
        size: u64,
        kind: BlockKind<'_, DedicatedBuffer>,
    ) -> Result<VkBlock, VkErr> {
        // What the driver would call invalid usage, and can be seen from here, is refused or
        // asserted here, for every caller (the `CpuToGpu` retry, a direct `Heap::alloc` and a
        // direct `create_block` included).
        let dedicated_size = match kind {
            BlockKind::Dedicated(dedicated) => Some(dedicated.size()),
            BlockKind::Shared | BlockKind::Personal => None,
        };
        let host_visible = check_block(&self.props, memory_type, size, dedicated_size)?
            .contains(vk::MemoryPropertyFlags::HOST_VISIBLE);

        let mut flags_info =
            vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
        let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default();
        let mut info = vk::MemoryAllocateInfo::default()
            .allocation_size(size)
            .memory_type_index(memory_type);
        if self.buffer_device_address {
            info = info.push_next(&mut flags_info);
        }
        if let BlockKind::Dedicated(dedicated) = kind {
            dedicated_info = dedicated_info.buffer(dedicated.buffer());
            info = info.push_next(&mut dedicated_info);
        }

        // SAFETY: `VkBackend::new`'s contract makes `self.device` valid, new enough for the chained
        // structs, and `buffer_device_address` true only with the feature enabled; `info` and the
        // structs chained to it outlive the call; `memory_type` is below the type count and `size`
        // is within the type's heap (both checked above); a dedicated buffer is valid, unbound and
        // not sparse and `size` is its requirement size by `DedicatedBuffer::new`'s contract and
        // the check above; `size` is above 0 and the type needs no feature (both checked above),
        // and the allocation count is within its limit by `VkBackend::new`'s contract.
        let memory = unsafe { self.device.allocate_memory(&info, None) }.map_err(|e| match e {
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY => VkErr::OutOfMemory,
            e => VkErr::Vk(e),
        })?;

        let mapped = if host_visible {
            // SAFETY: `memory` was just made on this device, is of a host-visible type, has one
            // instance by `VkBackend::new`'s contract, is not mapped yet, and is mapped whole.
            let ptr = unsafe {
                self.device
                    .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
            };
            let ptr = match ptr {
                Ok(p) => NonNull::new(p.cast::<u8>()).ok_or(vk::Result::ERROR_MEMORY_MAP_FAILED),
                Err(e) => Err(e),
            };
            match ptr {
                Ok(p) => Some(SendSyncPtr(p)),
                Err(e) => {
                    // SAFETY: `memory` is this device's and not bound to anything. It is
                    // mapped only when the pointer was null, and `vkFreeMemory` unmaps
                    // implicitly.
                    unsafe { self.device.free_memory(memory, None) };
                    return Err(VkErr::Map(e));
                }
            }
        } else {
            None
        };

        let kind = match kind {
            BlockKind::Shared => AllocationKind::Shared,
            BlockKind::Personal => AllocationKind::Personal,
            BlockKind::Dedicated(_) => AllocationKind::Dedicated,
        };
        *self.live[memory_type as usize].slot(kind) += 1;
        Ok(VkBlock {
            memory,
            mapped,
            size,
            memory_type,
            kind,
            owner: self.owner,
        })
    }

    /// Unmap and free a block.
    ///
    /// # Panics
    ///
    /// If another [`VkBackend`] made the block, on the same device or not. Nothing is freed, and
    /// the block's memory stays allocated.
    fn destroy_block(&mut self, block: VkBlock) {
        assert!(
            block.owner == self.owner,
            "heapr-vulkan: a block of another backend"
        );
        if block.mapped.is_some() {
            // SAFETY: the block's memory is this device's and was mapped by `create_block`, once.
            unsafe { self.device.unmap_memory(block.memory) };
        }
        // SAFETY: this backend made the block (asserted above), so the memory is this device's,
        // and the block is taken by value, so it is live; `VkBackend::new`'s contract says the GPU
        // is done with it by the time it is freed.
        unsafe { self.device.free_memory(block.memory, None) };
        let count = self.live[block.memory_type as usize].slot(block.kind);
        *count -= 1;
    }

    fn mapped_ptr(&self, block: &VkBlock) -> Option<*mut u8> {
        block.mapped.map(|p| p.0.as_ptr())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::test_props;

    /// A backend over a device with no function loaded, so that no Vulkan call can succeed.
    fn backend() -> VkBackend {
        // SAFETY: nothing is loaded, so nothing is asked of the null handle.
        let device = unsafe { ash::Device::load_with(|_| core::ptr::null(), vk::Device::null()) };
        let props = test_props(&[vk::MemoryPropertyFlags::DEVICE_LOCAL]);
        // SAFETY: the device is not a valid one, which is sound only as long as no call reaches it:
        // the block the test hands over is refused before any.
        unsafe { VkBackend::new(device, props, false) }
    }

    #[test]
    #[should_panic(expected = "a block of another backend")]
    fn another_backends_block_is_refused_before_any_vulkan_call() {
        let maker = backend();
        let mut other = backend();
        other.destroy_block(VkBlock {
            memory: vk::DeviceMemory::null(),
            mapped: None,
            size: 1,
            memory_type: 0,
            kind: AllocationKind::Shared,
            owner: maker.owner,
        });
    }
}

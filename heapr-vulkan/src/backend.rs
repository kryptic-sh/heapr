use core::ptr::NonNull;

use ash::vk;
use heapr::{AllocationKind, BlockKind, HeapBackend};

use crate::error::VkErr;
use crate::limits::check_block;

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
    /// `buffer` is a valid buffer of the device of the [`VkBackend`] it is used with, not yet bound
    /// to memory and not destroyed before every block made with this value or a copy of it is made
    /// (`allocate` reuses it for its retry), and `size` is the `size` the device
    /// reported for it in `vkGetBufferMemoryRequirements`.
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
/// for its life. No lock is held: the heap that owns the backend is the caller's to lock.
pub struct VkBackend {
    device: ash::Device,
    props: vk::PhysicalDeviceMemoryProperties,
    buffer_device_address: bool,
    live: Vec<BlockCounts>,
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
    /// - `props` are the memory properties of the physical device `device` was made from.
    /// - `buffer_device_address` is `true` only if the `bufferDeviceAddress` feature is enabled on
    ///   `device`: the flag is chained into every allocation.
    /// - The GPU is done with a block's memory (no submitted work uses it) before the block is
    ///   freed, destroyed by [`Heap::trim`](heapr::Heap::trim) or
    ///   [`Heap::destroy_all`](heapr::Heap::destroy_all).
    /// - Nothing else frees or unmaps the blocks.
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

    fn create_block(
        &mut self,
        memory_type: u32,
        size: u64,
        kind: BlockKind<'_, DedicatedBuffer>,
    ) -> Result<VkBlock, VkErr> {
        // Everything the driver would call invalid usage is refused here, for every caller (the
        // `CpuToGpu` retry and a direct `Heap::alloc` included).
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
        // is within the type's heap (both checked above); a dedicated buffer is valid and unbound
        // and `size` is its requirement size by `DedicatedBuffer::new`'s contract and the check
        // above.
        let memory = unsafe { self.device.allocate_memory(&info, None) }.map_err(|e| match e {
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY => VkErr::OutOfMemory,
            e => VkErr::Vk(e),
        })?;

        let mapped = if host_visible {
            // SAFETY: `memory` was just made on this device, is of a host-visible type, is not
            // mapped yet, and is mapped whole.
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
        })
    }

    fn destroy_block(&mut self, block: VkBlock) {
        if block.mapped.is_some() {
            // SAFETY: the block's memory is this device's and was mapped by `create_block`, once.
            unsafe { self.device.unmap_memory(block.memory) };
        }
        // SAFETY: the heap calls this once per block, so the memory is this device's and live;
        // `VkBackend::new`'s contract says the GPU is done with it by the time the heap frees,
        // trims or destroys it.
        unsafe { self.device.free_memory(block.memory, None) };
        let count = self.live[block.memory_type as usize].slot(block.kind);
        *count -= 1;
    }

    fn mapped_ptr(&self, block: &VkBlock) -> Option<*mut u8> {
        block.mapped.map(|p| p.0.as_ptr())
    }
}

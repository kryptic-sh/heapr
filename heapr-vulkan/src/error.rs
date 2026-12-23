use core::fmt;

use ash::vk;

/// Why a Vulkan memory request failed.
///
/// `HeapTooSmall` is its own variant, where gpu-allocator folds it into `OutOfMemory`: callers
/// react to the two differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VkErr {
    /// `vkAllocateMemory` returned `VK_ERROR_OUT_OF_DEVICE_MEMORY`. Only that code is mapped, as
    /// gpu-allocator does; `VK_ERROR_OUT_OF_HOST_MEMORY` is a [`Vk`](Self::Vk) error. Freeing
    /// memory may let a retry succeed.
    OutOfMemory,
    /// No memory type accepts the buffer and has the properties the location needs, a memory type
    /// index (or its heap index) is one the device does not have, or the backend refuses the type:
    /// a `PROTECTED` or `DEVICE_COHERENT_AMD` one, or one in a `TILE_MEMORY_QCOM` heap.
    NoCompatibleMemoryType,
    /// The request is bigger than the memory heap of the type chosen for it, and no Vulkan call
    /// was made. It is permanent for that type: freeing memory cannot make the heap bigger, so
    /// retrying the same request in the same type is futile, unlike
    /// [`OutOfMemory`](Self::OutOfMemory).
    HeapTooSmall,
    /// A dedicated block's size is not the size its
    /// [`DedicatedBuffer`](crate::DedicatedBuffer) was made with (the buffer's requirement size),
    /// and no Vulkan call was made.
    DedicatedSizeMismatch,
    /// Mapping the block failed: the Vulkan result, or `VK_ERROR_MEMORY_MAP_FAILED` for a null
    /// pointer. The block's memory was freed.
    Map(vk::Result),
    /// Any other result of `vkAllocateMemory`.
    Vk(vk::Result),
}

impl fmt::Display for VkErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfMemory => f.write_str("out of device memory"),
            Self::NoCompatibleMemoryType => f.write_str("no compatible memory type"),
            Self::HeapTooSmall => f.write_str("the request is bigger than the memory heap"),
            Self::DedicatedSizeMismatch => {
                f.write_str("a dedicated block's size is not its buffer's requirement size")
            }
            Self::Map(e) => write!(f, "vkMapMemory failed: {e}"),
            Self::Vk(e) => write!(f, "vkAllocateMemory failed: {e}"),
        }
    }
}

impl core::error::Error for VkErr {}

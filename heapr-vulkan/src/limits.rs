use ash::vk;

use crate::error::VkErr;

/// The property flags of a memory type that may be allocated from only with a device feature
/// enabled (`protectedMemory`, `deviceCoherentMemory`).
const GATED_PROPERTIES: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::from_raw(
    vk::MemoryPropertyFlags::PROTECTED.as_raw()
        | vk::MemoryPropertyFlags::DEVICE_COHERENT_AMD.as_raw(),
);

/// `VK_MEMORY_HEAP_TILE_MEMORY_BIT_QCOM`, which ash 0.38 has no name for: a type in such a heap
/// may be allocated from only with the `tileMemoryHeap` feature enabled.
const TILE_MEMORY_HEAP: vk::MemoryHeapFlags = vk::MemoryHeapFlags::from_raw(1 << 3);

/// The memory type `memory_type`, if the device has it (only the first `memory_type_count`
/// entries of `props` exist).
fn memory_type(
    props: &vk::PhysicalDeviceMemoryProperties,
    memory_type: u32,
) -> Option<&vk::MemoryType> {
    let count = (props.memory_type_count as usize).min(props.memory_types.len());
    props.memory_types[..count].get(memory_type as usize)
}

/// The memory heap `memory_type` is in; `None` when the device has no such type, or the type
/// names a heap it does not have (only the first `memory_heap_count` entries exist).
fn memory_heap(
    props: &vk::PhysicalDeviceMemoryProperties,
    memory_type_index: u32,
) -> Option<&vk::MemoryHeap> {
    let ty = memory_type(props, memory_type_index)?;
    let count = (props.memory_heap_count as usize).min(props.memory_heaps.len());
    props.memory_heaps[..count].get(ty.heap_index as usize)
}

/// The size of the memory heap `memory_type` is in; `None` as for [`memory_heap`].
pub(crate) fn heap_size(
    props: &vk::PhysicalDeviceMemoryProperties,
    memory_type_index: u32,
) -> Option<u64> {
    memory_heap(props, memory_type_index).map(|heap| heap.size)
}

/// Whether the memory type may be allocated from only with a device feature enabled, by its own
/// flags or its heap's. The backend cannot know which features are on, so no such type is picked
/// or allocated from. `false` for a type the device does not have.
pub(crate) fn is_feature_gated(
    props: &vk::PhysicalDeviceMemoryProperties,
    memory_type_index: u32,
) -> bool {
    memory_type(props, memory_type_index)
        .is_some_and(|ty| ty.property_flags.intersects(GATED_PROPERTIES))
        || memory_heap(props, memory_type_index)
            .is_some_and(|heap| heap.flags.intersects(TILE_MEMORY_HEAP))
}

/// What `VkBackend::create_block` checks before it calls the driver, over the device's memory
/// properties alone, and returns the type's property flags on success:
///
/// - the device has the memory type and the heap it is in
///   ([`VkErr::NoCompatibleMemoryType`]);
/// - `size` is within that heap, as VUID-vkAllocateMemory-pAllocateInfo-01713 asks
///   ([`VkErr::HeapTooSmall`]);
/// - the type needs no device feature ([`is_feature_gated`]), as
///   VUID-VkMemoryAllocateInfo-memoryTypeIndex-01872,
///   VUID-vkAllocateMemory-deviceCoherentMemory-02790 and
///   VUID-vkAllocateMemory-tileMemoryHeap-10976 ask ([`VkErr::NoCompatibleMemoryType`]);
/// - a dedicated block's `size` is the size its buffer was made with, as
///   VUID-VkMemoryDedicatedAllocateInfo-buffer-02965 asks ([`VkErr::DedicatedSizeMismatch`]).
///
/// # Panics
///
/// If `size` is 0 (VUID-VkMemoryAllocateInfo-allocationSize-07897).
pub(crate) fn check_block(
    props: &vk::PhysicalDeviceMemoryProperties,
    memory_type_index: u32,
    size: u64,
    dedicated_size: Option<u64>,
) -> Result<vk::MemoryPropertyFlags, VkErr> {
    assert!(size > 0, "heapr-vulkan: a block of zero bytes");
    let ty = memory_type(props, memory_type_index).ok_or(VkErr::NoCompatibleMemoryType)?;
    let heap_size = heap_size(props, memory_type_index).ok_or(VkErr::NoCompatibleMemoryType)?;
    if size > heap_size {
        return Err(VkErr::HeapTooSmall);
    }
    if is_feature_gated(props, memory_type_index) {
        return Err(VkErr::NoCompatibleMemoryType);
    }
    if dedicated_size.is_some_and(|dedicated| dedicated != size) {
        return Err(VkErr::DedicatedSizeMismatch);
    }
    Ok(ty.property_flags)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::test_props;

    const DL: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
    const HV: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::HOST_VISIBLE;

    /// Three types: type `i` is in heap `(i + 1) % 3`, whose size is `(i + 1)` MiB, so neither the
    /// heap index nor its size can be mistaken for the type index.
    fn layout() -> vk::PhysicalDeviceMemoryProperties {
        let mut p = test_props(&[DL, HV, DL | HV]);
        for i in 0..3 {
            let heap = (i + 1) % 3;
            p.memory_types[i].heap_index = heap as u32;
            p.memory_heaps[heap].size = (i as u64 + 1) << 20;
        }
        p.memory_heap_count = 3;
        p
    }

    #[test]
    fn a_types_heap_is_the_one_its_heap_index_names() {
        let p = layout();
        assert_eq!(
            [0, 1, 2].map(|t| heap_size(&p, t)),
            [Some(1 << 20), Some(2 << 20), Some(3 << 20)]
        );
    }

    #[test]
    fn a_type_or_heap_the_device_does_not_have_has_no_heap_size() {
        let mut p = layout();
        assert_eq!(heap_size(&p, 3), None);
        // Type 3 is in the array, past `memory_type_count`.
        p.memory_types[3].heap_index = 0;
        assert_eq!(heap_size(&p, 3), None);
        // Heap 3 is in the array, past `memory_heap_count`.
        p.memory_types[0].heap_index = 3;
        p.memory_heaps[3].size = u64::MAX;
        assert_eq!(heap_size(&p, 0), None);
    }

    #[test]
    fn a_block_within_its_heap_passes_and_returns_the_type_flags() {
        let p = layout();
        assert_eq!(check_block(&p, 1, 2 << 20, None), Ok(HV));
        assert_eq!(check_block(&p, 2, 1, None), Ok(DL | HV));
    }

    #[test]
    fn a_block_over_its_own_types_heap_is_too_big() {
        let p = layout();
        // Type 0's heap is 1 MiB and type 2's is 3 MiB; each is judged by its own.
        assert_eq!(
            check_block(&p, 0, (1 << 20) + 1, None),
            Err(VkErr::HeapTooSmall)
        );
        assert_eq!(check_block(&p, 0, 1 << 20, None), Ok(DL));
        assert_eq!(check_block(&p, 2, 2 << 20, None), Ok(DL | HV));
        assert_eq!(
            check_block(&p, 2, (3 << 20) + 1, None),
            Err(VkErr::HeapTooSmall)
        );
    }

    #[test]
    fn a_type_or_heap_the_device_does_not_have_is_no_compatible_type() {
        let mut p = layout();
        assert_eq!(
            check_block(&p, 3, 1, None),
            Err(VkErr::NoCompatibleMemoryType)
        );
        p.memory_types[0].heap_index = 3;
        assert_eq!(
            check_block(&p, 0, 1, None),
            Err(VkErr::NoCompatibleMemoryType)
        );
    }

    #[test]
    #[should_panic(expected = "a block of zero bytes")]
    fn a_block_of_zero_bytes_panics() {
        let _ = check_block(&layout(), 1, 0, None);
    }

    #[test]
    fn a_type_that_needs_a_device_feature_is_refused() {
        for flag in [
            vk::MemoryPropertyFlags::PROTECTED,
            vk::MemoryPropertyFlags::DEVICE_COHERENT_AMD,
        ] {
            let mut p = layout();
            p.memory_types[2].property_flags |= flag;
            assert_eq!(
                check_block(&p, 2, 1, None),
                Err(VkErr::NoCompatibleMemoryType),
                "{flag:?}"
            );
        }
    }

    #[test]
    fn a_type_in_a_tile_memory_heap_is_refused() {
        let mut p = layout();
        // Type 2 is in heap 0; `VK_MEMORY_HEAP_TILE_MEMORY_BIT_QCOM` is bit 3.
        p.memory_heaps[0].flags = vk::MemoryHeapFlags::from_raw(1 << 3);
        assert_eq!(
            check_block(&p, 2, 1, None),
            Err(VkErr::NoCompatibleMemoryType)
        );
        assert_eq!(check_block(&p, 1, 1, None), Ok(HV));
    }

    #[test]
    fn a_dedicated_block_must_have_its_buffers_size() {
        let p = layout();
        assert_eq!(check_block(&p, 2, 4096, Some(4096)), Ok(DL | HV));
        assert_eq!(
            check_block(&p, 2, 4096, Some(4097)),
            Err(VkErr::DedicatedSizeMismatch)
        );
        assert_eq!(
            check_block(&p, 2, 4096, Some(4095)),
            Err(VkErr::DedicatedSizeMismatch)
        );
    }

    #[test]
    fn the_heap_check_comes_before_the_dedicated_size_check() {
        let p = layout();
        assert_eq!(
            check_block(&p, 0, 2 << 20, Some(1)),
            Err(VkErr::HeapTooSmall)
        );
    }
}

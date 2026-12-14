use ash::vk;
use heapr::Policy;

use crate::limits::heap_size;

const MIB: u64 = 1 << 20;

/// The block schedule of [`VkPolicy`]: a type's first block is the minimum, and each further open
/// block doubles it, up to the maximum, as gpu-allocator's `AllocationSizes` does. The values are
/// taken as given (gpu-allocator clamps them to 4 to 256 MiB, in multiples of 4 MiB).
///
/// The default is infr's: 4 MiB growing to 256 MiB for device memory and to 64 MiB for
/// host-visible memory. gpu-allocator 0.28's own default is fixed blocks of 256 MiB and 64 MiB.
///
/// ```
/// use heapr_vulkan::AllocationSizes;
///
/// let sizes = AllocationSizes::default();
/// assert_eq!(sizes.block_size(false, 0), 4 << 20);
/// assert_eq!(sizes.block_size(false, 3), 32 << 20);
/// assert_eq!(sizes.block_size(true, 9), 64 << 20);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllocationSizes {
    /// The first block of a device-memory type.
    pub device_min: u64,
    /// The largest block of a device-memory type.
    pub device_max: u64,
    /// The first block of a host-visible type.
    pub host_min: u64,
    /// The largest block of a host-visible type.
    pub host_max: u64,
}

impl Default for AllocationSizes {
    fn default() -> Self {
        Self {
            device_min: 4 * MIB,
            device_max: 256 * MIB,
            host_min: 4 * MIB,
            host_max: 64 * MIB,
        }
    }
}

impl AllocationSizes {
    /// `(min << open_blocks.min(7)).min(max)` for the pair of a host-visible or a device type.
    #[must_use]
    pub fn block_size(&self, host_visible: bool, open_blocks: usize) -> u64 {
        let (min, max) = if host_visible {
            (self.host_min, self.host_max)
        } else {
            (self.device_min, self.device_max)
        };
        // The shift is capped at 7, as in gpu-allocator; the multiply saturates where it cannot
        // rely on the 4 to 256 MiB clamp.
        min.saturating_mul(1 << open_blocks.min(7)).min(max)
    }
}

/// The [`Policy`] for [`VkBackend`](crate::VkBackend): the block schedule of [`AllocationSizes`],
/// capped at the device's `maxMemoryAllocationSize` and at the size of the type's memory heap, and
/// the last block of a type is kept when it empties, as in gpu-allocator.
///
/// A type is host-visible when its flags say `HOST_VISIBLE`.
///
/// # Differences from gpu-allocator 0.28
///
/// - The block size is capped at the type's heap size, which gpu-allocator's schedule never does:
///   a small request in a tiny heap gets a block that fits the heap, not one the driver would
///   refuse. A request bigger than the capped size is personal, as always.
/// - The `maxMemoryAllocationSize` cap is also an addition.
/// - Where the backend refuses a block over its heap's size, gpu-allocator's `CpuToGpu` retry
///   would have called the driver; see [`allocate`](crate::allocate).
#[derive(Debug, Clone)]
pub struct VkPolicy {
    types: Vec<TypeInfo>,
    sizes: AllocationSizes,
    max_allocation_size: u64,
}

/// What the policy needs to know of one memory type.
#[derive(Debug, Clone, Copy)]
struct TypeInfo {
    host_visible: bool,
    /// The size of the heap the type is in; `0` for a heap the device does not have.
    heap_size: u64,
}

impl VkPolicy {
    /// A policy for a device with memory `props` and the default [`AllocationSizes`].
    /// `max_allocation_size` is `maxMemoryAllocationSize` of `VkPhysicalDeviceMaintenance3Properties`
    /// (`u64::MAX` for none): no block size is above it.
    #[must_use]
    pub fn new(props: &vk::PhysicalDeviceMemoryProperties, max_allocation_size: u64) -> Self {
        let type_count = (props.memory_type_count as usize).min(props.memory_types.len());
        let types = props.memory_types[..type_count]
            .iter()
            .enumerate()
            .map(|(i, t)| TypeInfo {
                host_visible: t
                    .property_flags
                    .contains(vk::MemoryPropertyFlags::HOST_VISIBLE),
                heap_size: heap_size(props, i as u32).unwrap_or(0),
            })
            .collect();
        Self {
            types,
            sizes: AllocationSizes::default(),
            max_allocation_size,
        }
    }

    /// The same policy with another schedule.
    #[must_use]
    pub fn with_sizes(mut self, sizes: AllocationSizes) -> Self {
        self.sizes = sizes;
        self
    }
}

impl Policy for VkPolicy {
    fn block_size(&self, memory_type: u32, open_blocks: usize, _request: u64) -> u64 {
        // A type the device does not have is a device type with no heap to cap it.
        let info = self.types.get(memory_type as usize);
        self.sizes
            .block_size(info.is_some_and(|t| t.host_visible), open_blocks)
            .min(self.max_allocation_size)
            .min(info.map_or(u64::MAX, |t| t.heap_size))
    }

    fn retain_empty(&self, _: u32, _: u64, open_blocks: usize, _: u64) -> bool {
        open_blocks == 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::test_props;

    const DL: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
    const HV: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::HOST_VISIBLE;

    /// Every type is in heap 0, which is as big as can be.
    fn policy(max: u64) -> VkPolicy {
        let mut props = test_props(&[DL, HV, DL | HV]);
        props.memory_heap_count = 1;
        props.memory_heaps[0].size = u64::MAX;
        VkPolicy::new(&props, max)
    }

    #[test]
    fn a_device_type_doubles_from_4_mib_to_256_mib() {
        let p = policy(u64::MAX);
        let sizes: Vec<u64> = (0..10).map(|n| p.block_size(0, n, 1) / MIB).collect();
        assert_eq!(sizes, [4, 8, 16, 32, 64, 128, 256, 256, 256, 256]);
    }

    #[test]
    fn a_host_visible_type_stops_at_64_mib() {
        let p = policy(u64::MAX);
        for ty in [1, 2] {
            let sizes: Vec<u64> = (0..9).map(|n| p.block_size(ty, n, 1) / MIB).collect();
            assert_eq!(sizes, [4, 8, 16, 32, 64, 64, 64, 64, 64], "type {ty}");
        }
    }

    #[test]
    fn the_device_allocation_limit_caps_the_answer() {
        let p = policy(16 * MIB);
        assert_eq!(p.block_size(0, 0, 1), 4 * MIB);
        assert_eq!(p.block_size(0, 6, 1), 16 * MIB);
    }

    #[test]
    fn the_answer_is_capped_at_the_size_of_the_types_heap() {
        // Type 0 and 2 are in heap 0 (8 MiB), type 1 is in heap 1 (1 GiB).
        let mut props = test_props(&[DL, HV, DL | HV]);
        props.memory_types[1].heap_index = 1;
        props.memory_heap_count = 2;
        props.memory_heaps[0].size = 8 * MIB;
        props.memory_heaps[1].size = 1 << 30;
        let p = VkPolicy::new(&props, u64::MAX);
        assert_eq!(p.block_size(0, 0, 1), 4 * MIB);
        assert_eq!(p.block_size(0, 5, 1), 8 * MIB);
        assert_eq!(p.block_size(2, 5, 1), 8 * MIB);
        assert_eq!(p.block_size(1, 5, 1), 64 * MIB);
    }

    #[test]
    fn a_type_in_a_heap_the_device_does_not_have_gets_no_block() {
        let mut props = test_props(&[DL]);
        props.memory_types[0].heap_index = 3;
        props.memory_heap_count = 1;
        props.memory_heaps[3].size = u64::MAX;
        assert_eq!(VkPolicy::new(&props, u64::MAX).block_size(0, 0, 1), 0);
    }

    #[test]
    fn a_type_the_device_does_not_have_is_a_device_type() {
        let p = policy(u64::MAX);
        assert_eq!(p.block_size(3, 7, 1), 256 * MIB);
        assert_eq!(p.block_size(40, 7, 1), 256 * MIB);
    }

    #[test]
    fn the_schedule_can_be_replaced() {
        let sizes = AllocationSizes {
            device_min: MIB,
            device_max: 2 * MIB,
            host_min: 3 * MIB,
            host_max: 3 * MIB,
        };
        let p = policy(u64::MAX).with_sizes(sizes);
        assert_eq!(p.block_size(0, 0, 1), MIB);
        assert_eq!(p.block_size(0, 5, 1), 2 * MIB);
        assert_eq!(p.block_size(1, 5, 1), 3 * MIB);
    }

    #[test]
    fn the_doubling_stops_after_seven_shifts() {
        let sizes = AllocationSizes {
            device_min: MIB,
            device_max: u64::MAX,
            ..AllocationSizes::default()
        };
        assert_eq!(sizes.block_size(false, 6), 64 * MIB);
        assert_eq!(sizes.block_size(false, 7), 128 * MIB);
        assert_eq!(sizes.block_size(false, 100), 128 * MIB);
    }

    #[test]
    fn a_huge_minimum_saturates_instead_of_overflowing() {
        let sizes = AllocationSizes {
            device_min: u64::MAX / 2 + 1,
            device_max: u64::MAX,
            ..AllocationSizes::default()
        };
        assert_eq!(sizes.block_size(false, 7), u64::MAX);
    }

    #[test]
    fn only_the_last_open_block_of_a_type_is_kept() {
        let p = policy(u64::MAX);
        assert!(p.retain_empty(0, 4 * MIB, 1, 4 * MIB));
        assert!(!p.retain_empty(0, 4 * MIB, 2, 8 * MIB));
        assert!(!p.retain_empty(0, 4 * MIB, 0, 0));
    }
}

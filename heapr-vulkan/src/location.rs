use ash::vk;

use crate::limits::is_feature_gated;

/// Where a buffer's memory should live, as gpu-allocator's `MemoryLocation` says it.
///
/// ```
/// use heapr_vulkan::Location;
///
/// assert_ne!(Location::GpuOnly, Location::CpuToGpu);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    /// Device-local memory the host does not touch (weights, activations).
    GpuOnly,
    /// Host-written memory the GPU reads (staging, uniforms): device-local too where there is such
    /// a type.
    CpuToGpu,
    /// Host-read memory the GPU writes (read-back): cached too where there is such a type.
    GpuToCpu,
}

const HOST_VISIBLE_COHERENT: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::from_raw(
    vk::MemoryPropertyFlags::HOST_VISIBLE.as_raw()
        | vk::MemoryPropertyFlags::HOST_COHERENT.as_raw(),
);

impl Location {
    /// The flags tried first.
    fn preferred(self) -> vk::MemoryPropertyFlags {
        match self {
            Self::GpuOnly => vk::MemoryPropertyFlags::DEVICE_LOCAL,
            Self::CpuToGpu => HOST_VISIBLE_COHERENT | vk::MemoryPropertyFlags::DEVICE_LOCAL,
            Self::GpuToCpu => HOST_VISIBLE_COHERENT | vk::MemoryPropertyFlags::HOST_CACHED,
        }
    }

    /// The flags tried when no type has the preferred ones.
    fn required(self) -> vk::MemoryPropertyFlags {
        match self {
            Self::GpuOnly => vk::MemoryPropertyFlags::DEVICE_LOCAL,
            Self::CpuToGpu | Self::GpuToCpu => HOST_VISIBLE_COHERENT,
        }
    }
}

/// The first memory type, in index order, that `type_bits` allows, whose flags contain
/// `required` and none of `excluded`, and which needs no device feature ([`is_feature_gated`]).
/// Only the first `memory_type_count` entries of `props` exist.
fn find_type_with(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    required: vk::MemoryPropertyFlags,
    excluded: vk::MemoryPropertyFlags,
) -> Option<u32> {
    let count = (props.memory_type_count as usize).min(props.memory_types.len());
    (0..count)
        .find(|&i| {
            // A type index is below 32 (`VK_MAX_MEMORY_TYPES`), so the shift cannot overflow.
            let prop_flags = props.memory_types[i].property_flags;
            type_bits & (1 << i) != 0
                && prop_flags.contains(required)
                && !prop_flags.intersects(excluded)
                && !is_feature_gated(props, i as u32)
        })
        .map(|i| i as u32)
}

/// The first memory type, in index order, that `type_bits` allows and whose flags contain `flags`
/// and which needs no device feature ([`is_feature_gated`]). Only the first `memory_type_count`
/// entries of `props` exist.
fn find_type(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    flags: vk::MemoryPropertyFlags,
) -> Option<u32> {
    find_type_with(props, type_bits, flags, vk::MemoryPropertyFlags::empty())
}

/// The memory type for `loc` among those `type_bits` (from `vk::MemoryRequirements`) allows: the
/// first type, in index order, whose flags contain the location's preferred flags, else the first
/// whose flags contain its required flags, as gpu-allocator 0.28 picks. Unlike gpu-allocator, a
/// `PROTECTED` or `DEVICE_COHERENT_AMD` type, or one in a `TILE_MEMORY_QCOM` heap, is never picked:
/// allocating from one needs a device feature, and [`VkBackend`](crate::VkBackend) refuses it.
///
/// | location | preferred | required |
/// | --- | --- | --- |
/// | `GpuOnly` | `DEVICE_LOCAL` | `DEVICE_LOCAL` |
/// | `CpuToGpu` | `HOST_VISIBLE \| HOST_COHERENT \| DEVICE_LOCAL` | `HOST_VISIBLE \| HOST_COHERENT` |
/// | `GpuToCpu` | `HOST_VISIBLE \| HOST_COHERENT \| HOST_CACHED` | `HOST_VISIBLE \| HOST_COHERENT` |
///
/// ```
/// use ash::vk;
/// use heapr_vulkan::{Location, memory_type_for};
///
/// let mut props = vk::PhysicalDeviceMemoryProperties::default();
/// props.memory_type_count = 1;
/// props.memory_types[0].property_flags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
/// assert_eq!(memory_type_for(&props, Location::GpuOnly, 1), Some(0));
/// assert_eq!(memory_type_for(&props, Location::CpuToGpu, 1), None);
/// ```
#[must_use]
pub fn memory_type_for(
    props: &vk::PhysicalDeviceMemoryProperties,
    loc: Location,
    type_bits: u32,
) -> Option<u32> {
    find_type(props, type_bits, loc.preferred())
        .or_else(|| find_type(props, type_bits, loc.required()))
}

/// The first type `type_bits` allows that is `HOST_VISIBLE | HOST_COHERENT`: where a
/// [`CpuToGpu`](Location::CpuToGpu) allocation goes when its first attempt fails.
pub(crate) fn host_coherent_type(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
) -> Option<u32> {
    find_type(props, type_bits, HOST_VISIBLE_COHERENT)
}

/// A `HOST_VISIBLE | HOST_COHERENT` memory type in system RAM among those `type_bits` (from
/// `vk::MemoryRequirements`) allows: the first type, in index order, that is `HOST_VISIBLE |
/// HOST_COHERENT` and not `DEVICE_LOCAL`, or, when every host-visible coherent type is also
/// `DEVICE_LOCAL` (as on unified-memory devices), the first `HOST_VISIBLE | HOST_COHERENT` type.
///
/// Unlike [`memory_type_for`] with [`Location::CpuToGpu`], this avoids a ReBAR `DEVICE_LOCAL`
/// window when non-device-local host-coherent RAM exists, keeping host-backed allocations out of
/// VRAM. As in [`memory_type_for`], a `PROTECTED` or `DEVICE_COHERENT_AMD` type, or one in a
/// `TILE_MEMORY_QCOM` heap, is never picked: allocating from one needs a device feature, and
/// [`VkBackend`](crate::VkBackend) refuses it.
///
/// ```
/// use ash::vk;
/// use heapr_vulkan::host_sysmem_type;
///
/// let mut props = vk::PhysicalDeviceMemoryProperties::default();
/// props.memory_type_count = 2;
/// props.memory_types[0].property_flags = vk::MemoryPropertyFlags::DEVICE_LOCAL
///     | vk::MemoryPropertyFlags::HOST_VISIBLE
///     | vk::MemoryPropertyFlags::HOST_COHERENT;
/// props.memory_types[1].property_flags =
///     vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
/// assert_eq!(host_sysmem_type(&props, u32::MAX), Some(1));
/// ```
#[must_use]
pub fn host_sysmem_type(props: &vk::PhysicalDeviceMemoryProperties, type_bits: u32) -> Option<u32> {
    find_type_with(
        props,
        type_bits,
        HOST_VISIBLE_COHERENT,
        vk::MemoryPropertyFlags::DEVICE_LOCAL,
    )
    .or_else(|| host_coherent_type(props, type_bits))
}

/// Synthetic memory properties whose types have `types` as their flags, in order.
#[cfg(test)]
pub(crate) fn test_props(types: &[vk::MemoryPropertyFlags]) -> vk::PhysicalDeviceMemoryProperties {
    let mut p = vk::PhysicalDeviceMemoryProperties {
        memory_type_count: types.len() as u32,
        ..Default::default()
    };
    for (i, flags) in types.iter().enumerate() {
        p.memory_types[i].property_flags = *flags;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    const DL: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
    const HV: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::HOST_VISIBLE;
    const HC: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::HOST_COHERENT;
    const CA: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::HOST_CACHED;

    const ALL: u32 = u32::MAX;

    /// Device-local, host-visible and coherent (system RAM), a ReBAR window, host-cached RAM.
    fn discrete() -> vk::PhysicalDeviceMemoryProperties {
        test_props(&[DL, HV | HC, DL | HV | HC, HV | HC | CA])
    }

    #[test]
    fn a_discrete_layout_picks_vram_staging_in_rebar_and_cached_readback() {
        let p = discrete();
        assert_eq!(memory_type_for(&p, Location::GpuOnly, ALL), Some(0));
        assert_eq!(memory_type_for(&p, Location::CpuToGpu, ALL), Some(2));
        assert_eq!(memory_type_for(&p, Location::GpuToCpu, ALL), Some(3));
    }

    #[test]
    fn a_unified_layout_takes_the_first_type_with_the_flags() {
        let p = test_props(&[DL, DL | HV | HC, DL | HV | HC | CA]);
        assert_eq!(memory_type_for(&p, Location::GpuOnly, ALL), Some(0));
        assert_eq!(memory_type_for(&p, Location::CpuToGpu, ALL), Some(1));
        assert_eq!(memory_type_for(&p, Location::GpuToCpu, ALL), Some(2));
    }

    #[test]
    fn without_host_cached_a_readback_falls_back_to_the_required_flags() {
        let p = test_props(&[DL, DL | HV | HC, HV | HC]);
        assert_eq!(memory_type_for(&p, Location::GpuToCpu, ALL), Some(1));
    }

    #[test]
    fn without_a_device_local_host_type_staging_falls_back_to_host_memory() {
        let p = test_props(&[DL, HV | HC | CA, HV | HC]);
        assert_eq!(memory_type_for(&p, Location::CpuToGpu, ALL), Some(1));
    }

    #[test]
    fn a_host_type_that_is_not_coherent_is_never_chosen() {
        let p = test_props(&[DL, HV, HV | CA]);
        assert_eq!(memory_type_for(&p, Location::CpuToGpu, ALL), None);
        assert_eq!(memory_type_for(&p, Location::GpuToCpu, ALL), None);
    }

    #[test]
    fn type_bits_mask_the_candidates() {
        let p = discrete();
        assert_eq!(memory_type_for(&p, Location::CpuToGpu, 0b0010), Some(1));
        assert_eq!(memory_type_for(&p, Location::GpuOnly, 0b0100), Some(2));
        assert_eq!(memory_type_for(&p, Location::GpuOnly, 0b0010), None);
        assert_eq!(memory_type_for(&p, Location::GpuOnly, 0), None);
    }

    #[test]
    fn entries_past_memory_type_count_do_not_exist() {
        let mut p = discrete();
        // Type 4 would match `GpuOnly` if the array were read whole.
        p.memory_types[4].property_flags = DL;
        p.memory_type_count = 4;
        assert_eq!(memory_type_for(&p, Location::GpuOnly, 0b1_0000), None);
        p.memory_type_count = 5;
        assert_eq!(memory_type_for(&p, Location::GpuOnly, 0b1_0000), Some(4));
    }

    #[test]
    fn a_type_that_needs_a_device_feature_is_never_picked() {
        for flag in [
            vk::MemoryPropertyFlags::PROTECTED,
            vk::MemoryPropertyFlags::DEVICE_COHERENT_AMD,
        ] {
            let p = test_props(&[DL | HV | HC | flag, DL | HV | HC]);
            for loc in [Location::GpuOnly, Location::CpuToGpu, Location::GpuToCpu] {
                assert_eq!(memory_type_for(&p, loc, ALL), Some(1), "{loc:?} {flag:?}");
                assert_eq!(memory_type_for(&p, loc, 0b01), None, "{loc:?} {flag:?}");
            }
            assert_eq!(host_coherent_type(&p, ALL), Some(1), "{flag:?}");
            assert_eq!(host_coherent_type(&p, 0b01), None, "{flag:?}");
        }
    }

    #[test]
    fn a_type_in_a_tile_memory_heap_is_never_picked() {
        let mut p = test_props(&[DL | HV | HC, DL | HV | HC]);
        p.memory_types[1].heap_index = 1;
        p.memory_heap_count = 2;
        // `VK_MEMORY_HEAP_TILE_MEMORY_BIT_QCOM` is bit 3.
        p.memory_heaps[0].flags = vk::MemoryHeapFlags::from_raw(1 << 3);
        for loc in [Location::GpuOnly, Location::CpuToGpu, Location::GpuToCpu] {
            assert_eq!(memory_type_for(&p, loc, ALL), Some(1), "{loc:?}");
            assert_eq!(memory_type_for(&p, loc, 0b01), None, "{loc:?}");
        }
        assert_eq!(host_coherent_type(&p, ALL), Some(1));
        assert_eq!(host_coherent_type(&p, 0b01), None);
    }

    #[test]
    fn the_host_coherent_fallback_skips_a_host_type_that_is_not_coherent() {
        let p = test_props(&[HV, HV | HC]);
        assert_eq!(host_coherent_type(&p, ALL), Some(1));
    }

    #[test]
    fn the_host_coherent_fallback_ignores_device_local_and_cached() {
        let p = discrete();
        assert_eq!(host_coherent_type(&p, ALL), Some(1));
        assert_eq!(host_coherent_type(&p, 0b1000), Some(3));
        assert_eq!(host_coherent_type(&p, 0b0001), None);
    }

    #[test]
    fn a_discrete_rebar_layout_skips_device_local_and_picks_host_coherent_sysmem() {
        let p = test_props(&[DL, DL | HV | HC, HV | HC, HV | HC | CA]);
        assert_eq!(memory_type_for(&p, Location::CpuToGpu, ALL), Some(1));
        assert_eq!(host_sysmem_type(&p, ALL), Some(2));
    }

    #[test]
    fn a_uma_layout_falls_back_to_device_local_host_coherent_memory() {
        let p = test_props(&[DL, DL | HV | HC, DL | HV | HC | CA]);
        assert_eq!(host_sysmem_type(&p, ALL), Some(1));
    }

    #[test]
    fn host_sysmem_type_respects_type_bits_and_memory_type_count() {
        let mut p = test_props(&[DL, DL | HV | HC, HV | HC, HV | HC | CA]);
        assert_eq!(host_sysmem_type(&p, 0b0010), Some(1));
        assert_eq!(host_sysmem_type(&p, 0b1000), Some(3));
        assert_eq!(host_sysmem_type(&p, 0b0001), None);
        assert_eq!(host_sysmem_type(&p, 0), None);

        // Type 2 and 3 are outside `memory_type_count = 2`, so only ReBAR type 1 exists.
        p.memory_type_count = 2;
        assert_eq!(host_sysmem_type(&p, ALL), Some(1));
        assert_eq!(host_sysmem_type(&p, 0b0100), None);
        p.memory_type_count = 3;
        assert_eq!(host_sysmem_type(&p, ALL), Some(2));
    }

    #[test]
    fn host_sysmem_type_skips_non_coherent_and_feature_gated_types() {
        let non_coherent = test_props(&[DL, HV, HV | CA, HV | HC]);
        assert_eq!(host_sysmem_type(&non_coherent, ALL), Some(3));
        let none_coherent = test_props(&[DL, HV, HV | CA]);
        assert_eq!(host_sysmem_type(&none_coherent, ALL), None);

        for flag in [
            vk::MemoryPropertyFlags::PROTECTED,
            vk::MemoryPropertyFlags::DEVICE_COHERENT_AMD,
        ] {
            let p = test_props(&[HV | HC | flag, DL | HV | HC, HV | HC]);
            assert_eq!(host_sysmem_type(&p, ALL), Some(2), "{flag:?}");
            assert_eq!(host_sysmem_type(&p, 0b001), None, "{flag:?}");

            let uma_fallback = test_props(&[DL | HV | HC | flag, DL | HV | HC]);
            assert_eq!(host_sysmem_type(&uma_fallback, ALL), Some(1), "{flag:?}");
            assert_eq!(host_sysmem_type(&uma_fallback, 0b01), None, "{flag:?}");
        }
    }

    #[test]
    fn host_sysmem_type_skips_a_tile_memory_heap() {
        let mut p = test_props(&[HV | HC, DL | HV | HC, HV | HC]);
        p.memory_types[1].heap_index = 1;
        p.memory_types[2].heap_index = 1;
        p.memory_heap_count = 2;
        // `VK_MEMORY_HEAP_TILE_MEMORY_BIT_QCOM` is bit 3.
        p.memory_heaps[0].flags = vk::MemoryHeapFlags::from_raw(1 << 3);

        assert_eq!(host_sysmem_type(&p, ALL), Some(2));
        assert_eq!(host_sysmem_type(&p, 0b001), None);
        assert_eq!(host_sysmem_type(&p, 0b011), Some(1));
    }
}

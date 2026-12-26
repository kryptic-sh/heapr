use ash::vk;
use heapr::{
    Allocation,
    Commit,
    Heap,
    HeapErr,
    Policy,
    Request,
};

use crate::backend::{
    DedicatedBuffer,
    VkBackend,
};
use crate::error::VkErr;
use crate::limits::heap_size;
use crate::location::{
    Location,
    host_coherent_type,
    memory_type_for,
};

/// How [`allocate`] chooses the memory type: by [`Location`], or the exact type the caller names.
///
/// A [`Location`] converts into the first (`allocate(&mut heap, Location::GpuOnly, ..)` reads as it
/// always did). Policy stays with the caller: [`Explicit`](Self::Explicit) honours the type it is
/// given and decides nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryTypeSel {
    /// [`memory_type_for`] picks the type, and [`Location::CpuToGpu`] retries in host memory.
    Location(Location),
    /// Exactly this memory type index: no other type is tried. A type the device does not have,
    /// or one `reqs.memory_type_bits` excludes, is [`VkErr::NoCompatibleMemoryType`] and calls
    /// nothing. The backend refuses a `PROTECTED` or `DEVICE_COHERENT_AMD` type, or one in a
    /// `TILE_MEMORY_QCOM` heap, with the same error and no Vulkan call, unless the request is over
    /// the heap's size ([`VkErr::HeapTooSmall`]). Any other type is used whatever its properties.
    Explicit(u32),
}

impl From<Location> for MemoryTypeSel {
    fn from(loc: Location) -> Self {
        Self::Location(loc)
    }
}

/// Where [`allocate`] put an allocation.
#[derive(Debug)]
pub struct Placed {
    /// What the heap returned.
    pub allocation: Allocation,
    /// The memory type chosen first: [`memory_type_for`]'s for a [`Location`], the named type for
    /// [`MemoryTypeSel::Explicit`].
    pub first_type: u32,
    /// The memory type the allocation is in: `first_type`, or the host-coherent type of the
    /// retry (never for [`MemoryTypeSel::Explicit`]).
    pub memory_type: u32,
}

/// What [`place`] decided, around whatever one attempt returned: the seam the unit tests use in
/// place of a heap.
#[derive(Debug)]
pub(crate) struct Chosen<T> {
    pub(crate) value: T,
    pub(crate) first_type: u32,
    pub(crate) memory_type: u32,
}

/// The decisions of [`allocate`] without the heap: pick the type, check the heap size, try, and for
/// [`Location::CpuToGpu`] retry in a host-visible coherent type. `attempt` stands for one
/// `Heap::alloc` call in the type it is given.
pub(crate) fn place<T, E>(
    props: &vk::PhysicalDeviceMemoryProperties,
    sel: impl Into<MemoryTypeSel>,
    reqs: &vk::MemoryRequirements,
    mut attempt: impl FnMut(u32) -> Result<T, HeapErr<VkErr, E>>,
) -> Result<Chosen<T>, HeapErr<VkErr, E>> {
    let no_type = || HeapErr::Backend(VkErr::NoCompatibleMemoryType);
    let (first, loc) = match sel.into() {
        MemoryTypeSel::Location(loc) => (
            memory_type_for(props, loc, reqs.memory_type_bits).ok_or_else(no_type)?,
            Some(loc),
        ),
        MemoryTypeSel::Explicit(ty) => {
            // `heap_size` below refuses a type past `memory_type_count`; the bit test is for the
            // buffer's own mask, and a shift of 32 or more is a type no mask can hold.
            let allowed = 1u32
                .checked_shl(ty)
                .is_some_and(|bit| reqs.memory_type_bits & bit != 0);
            if !allowed {
                return Err(no_type());
            }
            (ty, None)
        }
    };

    // As gpu-allocator does, so a request no heap could hold makes no Vulkan call.
    let heap_size = heap_size(props, first).ok_or_else(no_type)?;
    let outcome = if reqs.size > heap_size {
        Err(HeapErr::Backend(VkErr::HeapTooSmall))
    } else {
        attempt(first)
    };

    // A refusal by `admit` is the caller's budget talking, and a bad request fails again: neither
    // is a failure to allocate, so neither is retried.
    let retry = loc == Some(Location::CpuToGpu) && matches!(outcome, Err(HeapErr::Backend(_)));
    if !retry {
        return outcome.map(|value| Chosen {
            value,
            first_type: first,
            memory_type: first,
        });
    }

    // No heap-size check here (`VkBackend` makes its own), and the retry runs even when it is the
    // type that just failed.
    let fallback = host_coherent_type(props, reqs.memory_type_bits).ok_or_else(no_type)?;
    attempt(fallback).map(|value| Chosen {
        value,
        first_type: first,
        memory_type: fallback,
    })
}

/// Allocate `reqs` in `heap` at `sel` (a [`Location`] or a [`MemoryTypeSel`]): a dedicated block
/// for `dedicated` when it is `Some`, else a shared range of `reqs.alignment`.
///
/// For a [`Location`] the memory type is [`memory_type_for`]`(loc, reqs.memory_type_bits)`. For
/// [`MemoryTypeSel::Explicit`] it is the type named: nothing else is tried and there is no retry,
/// and the type is refused with [`VkErr::NoCompatibleMemoryType`] when the device does not have it
/// or `reqs.memory_type_bits` excludes it; the backend refuses a `PROTECTED` or
/// `DEVICE_COHERENT_AMD` type, or one in a `TILE_MEMORY_QCOM` heap, the same way, unless the
/// request is over the heap's size. The heap-size check and the mapping rule (a block is mapped
/// exactly when its type is host-visible) are the same for both. A request bigger than the chosen
/// type's memory heap fails with [`VkErr::HeapTooSmall`] and calls nothing. For
/// [`Location::CpuToGpu`], any failure of that first attempt is retried once in the first type the
/// buffer accepts with `HOST_VISIBLE | HOST_COHERENT` that needs no device feature (staging memory
/// falls back from the device-local window to host memory), even when that is the type that failed.
/// A [`Refused`](HeapErr::Refused) by `admit` is not a failure to allocate and is returned at once,
/// as is a [bad request](HeapErr::Invalid). Both attempts run `admit`, and each `Heap::alloc` call
/// commits exactly its own plan.
///
/// The allocation's [kind](Allocation::kind) is the core's: shared, personal (the request is
/// bigger than the policy's block size) or dedicated (`dedicated` is `Some`).
///
/// # Differences from gpu-allocator 0.28
///
/// - gpu-allocator's `CpuToGpu` retry skips the heap-size check and calls the driver, whatever the
///   size. Here the backend refuses any block bigger than its type's heap
///   ([`VkErr::HeapTooSmall`]) before it calls the driver, so an oversized fallback fails without
///   a Vulkan call; the retry itself still happens.
/// - [`VkPolicy`](crate::VkPolicy) caps its block size at the type's heap size, which
///   gpu-allocator's schedule never does.
/// - A `PROTECTED` or `DEVICE_COHERENT_AMD` memory type, or one in a `TILE_MEMORY_QCOM` heap, is
///   never picked, and is refused when named: allocating from one needs a device feature.
///
/// # Errors
///
/// The core's [`HeapErr`]; its backend errors are [`VkErr`], including
/// [`NoCompatibleMemoryType`](VkErr::NoCompatibleMemoryType) and
/// [`HeapTooSmall`](VkErr::HeapTooSmall) (permanent for that type: do not retry it).
pub fn allocate<P: Policy, E>(
    heap: &mut Heap<VkBackend, P>,
    sel: impl Into<MemoryTypeSel>,
    reqs: vk::MemoryRequirements,
    dedicated: Option<DedicatedBuffer>,
    mut admit: impl FnMut(&Commit) -> Result<(), E>,
) -> Result<Placed, HeapErr<VkErr, E>> {
    let props = *heap.backend().memory_properties();
    let chosen = place(&props, sel, &reqs, |memory_type| {
        let request = match dedicated {
            Some(dedicated) => Request::dedicated(memory_type, reqs.size, dedicated),
            None => Request::shared(memory_type, reqs.size, reqs.alignment),
        };
        heap.alloc(&request, &mut admit)
    })?;
    Ok(Placed {
        allocation: chosen.value,
        first_type: chosen.first_type,
        memory_type: chosen.memory_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::test_props;

    const DL: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
    const HV: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::HOST_VISIBLE;
    const HC: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::HOST_COHERENT;

    type Res = Result<u32, HeapErr<VkErr, &'static str>>;
    type Outcome = Result<Chosen<u32>, HeapErr<VkErr, &'static str>>;

    /// Types: 0 VRAM, 1 host RAM, 2 ReBAR window; `type_heap_sizes[i]` is the size of the heap
    /// type `i` is in. Type `i` is in heap `(i + 1) % 3`, so a type index is never its heap
    /// index.
    fn discrete(type_heap_sizes: [u64; 3]) -> vk::PhysicalDeviceMemoryProperties {
        let mut p = test_props(&[DL, HV | HC, DL | HV | HC]);
        for (i, size) in type_heap_sizes.iter().enumerate() {
            let heap = (i + 1) % 3;
            p.memory_types[i].heap_index = heap as u32;
            p.memory_heaps[heap].size = *size;
        }
        p.memory_heap_count = 3;
        p
    }

    fn reqs(size: u64) -> vk::MemoryRequirements {
        vk::MemoryRequirements {
            size,
            alignment: 256,
            memory_type_bits: u32::MAX,
        }
    }

    /// Run `place` with `results` as the outcome of each attempt in turn; return the outcome and
    /// the types attempted.
    fn run(
        props: &vk::PhysicalDeviceMemoryProperties,
        loc: Location,
        size: u64,
        results: Vec<Res>,
    ) -> (Outcome, Vec<u32>) {
        let mut results = results.into_iter();
        let mut calls = Vec::new();
        let out = place(props, loc, &reqs(size), |ty| {
            calls.push(ty);
            results.next().expect("more attempts than the test planned")
        });
        (out, calls)
    }

    fn oom() -> Res {
        Err(HeapErr::Backend(VkErr::OutOfMemory))
    }

    #[test]
    fn a_cpu_to_gpu_failure_is_retried_in_host_memory() {
        let p = discrete([1 << 30; 3]);
        let (out, calls) = run(&p, Location::CpuToGpu, 4096, vec![oom(), Ok(7)]);
        let placed = out.unwrap();
        assert_eq!(calls, [2, 1]);
        assert_eq!(
            (placed.value, placed.first_type, placed.memory_type),
            (7, 2, 1)
        );
    }

    #[test]
    fn every_backend_error_is_retried_for_cpu_to_gpu() {
        let p = discrete([1 << 30; 3]);
        for err in [
            VkErr::OutOfMemory,
            VkErr::HeapTooSmall,
            VkErr::NoCompatibleMemoryType,
            VkErr::Map(vk::Result::ERROR_MEMORY_MAP_FAILED),
            VkErr::Vk(vk::Result::ERROR_OUT_OF_HOST_MEMORY),
        ] {
            let (out, calls) = run(
                &p,
                Location::CpuToGpu,
                64,
                vec![Err(HeapErr::Backend(err)), Ok(1)],
            );
            assert!(out.is_ok(), "{err:?}");
            assert_eq!(calls, [2, 1], "{err:?}");
        }
    }

    #[test]
    fn the_error_of_the_retry_is_the_one_returned() {
        let p = discrete([1 << 30; 3]);
        let (out, calls) = run(
            &p,
            Location::CpuToGpu,
            64,
            vec![
                oom(),
                Err(HeapErr::Backend(VkErr::Vk(vk::Result::ERROR_UNKNOWN))),
            ],
        );
        assert_eq!(
            out.unwrap_err(),
            HeapErr::Backend(VkErr::Vk(vk::Result::ERROR_UNKNOWN))
        );
        assert_eq!(calls, [2, 1]);
    }

    #[test]
    fn a_refusal_by_admit_is_not_retried() {
        let p = discrete([1 << 30; 3]);
        let (out, calls) = run(
            &p,
            Location::CpuToGpu,
            64,
            vec![Err(HeapErr::Refused("budget"))],
        );
        assert_eq!(out.unwrap_err(), HeapErr::Refused("budget"));
        assert_eq!(calls, [2]);
    }

    #[test]
    fn a_bad_request_is_not_retried() {
        let p = discrete([1 << 30; 3]);
        let bad = Err(HeapErr::Invalid(heapr::BadRequest::BadAlign));
        let (out, calls) = run(&p, Location::CpuToGpu, 64, vec![bad]);
        assert!(matches!(out, Err(HeapErr::Invalid(_))));
        assert_eq!(calls, [2]);
    }

    #[test]
    fn gpu_only_and_gpu_to_cpu_are_not_retried() {
        let p = discrete([1 << 30; 3]);
        for (loc, first) in [(Location::GpuOnly, 0), (Location::GpuToCpu, 1)] {
            let (out, calls) = run(&p, loc, 64, vec![oom()]);
            assert_eq!(
                out.unwrap_err(),
                HeapErr::Backend(VkErr::OutOfMemory),
                "{loc:?}"
            );
            assert_eq!(calls, [first], "{loc:?}");
        }
    }

    #[test]
    fn a_request_bigger_than_the_heap_makes_no_call_and_cpu_to_gpu_falls_back() {
        // Type 2, the ReBAR window, is in a 256 MiB heap (heap 0, as `discrete` lays types out); type
        // 1, host RAM, is in a large one.
        let p = discrete([1 << 30, 1 << 30, 256 << 20]);
        let (out, calls) = run(&p, Location::CpuToGpu, 512 << 20, vec![Ok(9)]);
        let placed = out.unwrap();
        assert_eq!(calls, [1], "the first type is never attempted");
        assert_eq!((placed.first_type, placed.memory_type), (2, 1));
    }

    #[test]
    fn a_request_bigger_than_the_heap_fails_for_the_other_locations() {
        let p = discrete([256 << 20, 256 << 20, 256 << 20]);
        for loc in [Location::GpuOnly, Location::GpuToCpu] {
            let (out, calls) = run(&p, loc, 512 << 20, vec![]);
            assert_eq!(
                out.unwrap_err(),
                HeapErr::Backend(VkErr::HeapTooSmall),
                "{loc:?}"
            );
            assert!(calls.is_empty(), "{loc:?}");
        }
    }

    #[test]
    fn the_heap_check_is_for_the_first_attempt_only() {
        // Every heap is smaller than the request; the retry still reaches the backend.
        let p = discrete([1 << 20; 3]);
        let (out, calls) = run(
            &p,
            Location::CpuToGpu,
            2 << 20,
            vec![Err(HeapErr::Backend(VkErr::OutOfMemory))],
        );
        assert_eq!(out.unwrap_err(), HeapErr::Backend(VkErr::OutOfMemory));
        assert_eq!(calls, [1]);
    }

    #[test]
    fn the_retry_runs_even_when_it_is_the_same_type() {
        // One host-visible coherent type, so the fallback is the type that failed.
        let mut p = test_props(&[DL | HV | HC]);
        p.memory_heap_count = 1;
        p.memory_heaps[0].size = 1 << 30;
        let (out, calls) = run(&p, Location::CpuToGpu, 64, vec![oom(), Ok(3)]);
        let placed = out.unwrap();
        assert_eq!(calls, [0, 0]);
        assert_eq!((placed.first_type, placed.memory_type), (0, 0));
    }

    #[test]
    fn no_compatible_type_makes_no_call() {
        let p = discrete([1 << 30; 3]);
        let mut r = reqs(64);
        r.memory_type_bits = 0;
        let mut calls = 0;
        let out: Result<Chosen<u32>, HeapErr<VkErr, ()>> = place(&p, Location::GpuOnly, &r, |_| {
            calls += 1;
            Ok(0)
        });
        assert_eq!(
            out.unwrap_err(),
            HeapErr::Backend(VkErr::NoCompatibleMemoryType)
        );
        assert_eq!(calls, 0);
    }

    #[test]
    fn a_request_the_size_of_the_heap_is_still_tried() {
        let p = discrete([1 << 20; 3]);
        let (out, calls) = run(&p, Location::GpuOnly, 1 << 20, vec![Ok(4)]);
        assert!(out.is_ok());
        assert_eq!(calls, [0]);
    }

    #[test]
    fn a_heap_index_the_device_does_not_have_is_no_compatible_type() {
        let mut p = discrete([1 << 30; 3]);
        // Heap 3 has room in the array but is past `memory_heap_count`.
        p.memory_types[0].heap_index = 3;
        p.memory_heaps[3].size = u64::MAX;
        let (out, calls) = run(&p, Location::GpuOnly, 64, vec![]);
        assert_eq!(
            out.unwrap_err(),
            HeapErr::Backend(VkErr::NoCompatibleMemoryType)
        );
        assert!(calls.is_empty());
    }

    #[test]
    fn a_success_on_the_first_attempt_is_one_call() {
        let p = discrete([1 << 30; 3]);
        let (out, calls) = run(&p, Location::CpuToGpu, 64, vec![Ok(5)]);
        let placed = out.unwrap();
        assert_eq!(calls, [2]);
        assert_eq!((placed.first_type, placed.memory_type), (2, 2));
    }

    fn explicit(
        props: &vk::PhysicalDeviceMemoryProperties,
        ty: u32,
        bits: u32,
        size: u64,
        results: Vec<Res>,
    ) -> (Outcome, Vec<u32>) {
        let mut results = results.into_iter();
        let mut calls = Vec::new();
        let mut r = reqs(size);
        r.memory_type_bits = bits;
        let out = place(props, MemoryTypeSel::Explicit(ty), &r, |t| {
            calls.push(t);
            results.next().expect("more attempts than the test planned")
        });
        (out, calls)
    }

    #[test]
    fn an_explicit_type_is_honoured_even_when_a_preferred_type_exists() {
        let p = discrete([1 << 30; 3]);
        // For `GpuOnly` the preferred type is 0 (VRAM); naming 1 (host RAM) must win.
        let (by_loc, _) = run(&p, Location::GpuOnly, 64, vec![Ok(0)]);
        assert_eq!(by_loc.unwrap().first_type, 0);
        for ty in 0..3 {
            let (out, calls) = explicit(&p, ty, u32::MAX, 64, vec![Ok(6)]);
            let placed = out.unwrap();
            assert_eq!(calls, [ty]);
            assert_eq!((placed.first_type, placed.memory_type), (ty, ty));
        }
    }

    #[test]
    fn an_explicit_type_is_not_retried_in_another() {
        let p = discrete([1 << 30; 3]);
        let (out, calls) = explicit(&p, 2, u32::MAX, 64, vec![oom()]);
        assert_eq!(out.unwrap_err(), HeapErr::Backend(VkErr::OutOfMemory));
        assert_eq!(calls, [2]);
    }

    #[test]
    fn an_explicit_type_the_device_does_not_have_is_refused() {
        let p = discrete([1 << 30; 3]);
        for ty in [3, 31, 32, 1000, u32::MAX] {
            let (out, calls) = explicit(&p, ty, u32::MAX, 64, vec![]);
            assert_eq!(
                out.unwrap_err(),
                HeapErr::Backend(VkErr::NoCompatibleMemoryType),
                "{ty}"
            );
            assert!(calls.is_empty(), "{ty}");
        }
    }

    #[test]
    fn an_explicit_type_outside_the_memory_type_bits_is_refused() {
        let p = discrete([1 << 30; 3]);
        let (out, calls) = explicit(&p, 1, 0b101, 64, vec![]);
        assert_eq!(
            out.unwrap_err(),
            HeapErr::Backend(VkErr::NoCompatibleMemoryType)
        );
        assert!(calls.is_empty());
        let (out, calls) = explicit(&p, 2, 0b101, 64, vec![Ok(1)]);
        assert!(out.is_ok());
        assert_eq!(calls, [2]);
    }

    #[test]
    fn an_explicit_type_keeps_the_heap_size_check() {
        let p = discrete([1 << 30, 1 << 30, 256 << 20]);
        let (out, calls) = explicit(&p, 2, u32::MAX, 512 << 20, vec![]);
        assert_eq!(out.unwrap_err(), HeapErr::Backend(VkErr::HeapTooSmall));
        assert!(calls.is_empty());
    }

    #[test]
    fn a_location_converts_to_its_selector() {
        assert_eq!(
            MemoryTypeSel::from(Location::GpuToCpu),
            MemoryTypeSel::Location(Location::GpuToCpu)
        );
    }
}

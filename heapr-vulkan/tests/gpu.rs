//! Allocations on a real Vulkan device. Every test is ignored, as CI has no GPU; run them one at a
//! time (`cargo test -p heapr-vulkan -- --ignored --test-threads 1`). `HEAPR_VK_DEVICE` is the
//! index of the physical device (default 0).

use std::convert::Infallible;
use std::panic::{
    AssertUnwindSafe,
    catch_unwind,
};

use ash::vk;
use heapr::{
    AllocationKind,
    BlockKind,
    Commit,
    Heap,
    HeapBackend,
    HeapErr,
    Request,
};
use heapr_vulkan::{
    DedicatedBuffer,
    Location,
    MemoryTypeSel,
    VkBackend,
    VkErr,
    VkPolicy,
    allocate,
    memory_type_for,
};

const MIB: u64 = 1 << 20;
const LOCATIONS: [Location; 3] = [Location::GpuOnly, Location::CpuToGpu, Location::GpuToCpu];

type VkHeap = Heap<VkBackend, VkPolicy>;

/// A device, destroyed with its instance when the test ends. Every heap and buffer of a test is
/// gone before this drops: it is declared first in each test, so it drops last.
struct Ctx {
    _entry: ash::Entry,
    instance: ash::Instance,
    device: ash::Device,
    props: vk::PhysicalDeviceMemoryProperties,
    max_allocation_size: u64,
    bda: bool,
}

impl Ctx {
    /// A context on the device `HEAPR_VK_DEVICE` names, or `None` (with a message on stderr, and
    /// the test returns without checking anything) when this machine has no Vulkan loader or no
    /// such device.
    fn new() -> Option<Self> {
        // SAFETY: loads the system Vulkan loader; nothing else runs in this process meanwhile.
        let entry = match unsafe { ash::Entry::load() } {
            Ok(entry) => entry,
            Err(e) => {
                eprintln!("skipped: no Vulkan loader: {e}");
                return None;
            }
        };

        // SAFETY: a plain query on a loaded entry.
        let supported = unsafe { entry.try_enumerate_instance_version() }
            .expect("instance version")
            .unwrap_or(vk::API_VERSION_1_0);
        if supported < vk::API_VERSION_1_1 {
            eprintln!("skipped: the loader is older than Vulkan 1.1");
            return None;
        }
        let api = supported.min(vk::API_VERSION_1_3);

        let app = vk::ApplicationInfo::default().api_version(api);
        let info = vk::InstanceCreateInfo::default().application_info(&app);
        // SAFETY: `info` and `app` outlive the call.
        let instance = unsafe { entry.create_instance(&info, None) }.expect("create_instance");

        let index: usize = std::env::var("HEAPR_VK_DEVICE")
            .ok()
            .map_or(0, |v| v.parse().expect("HEAPR_VK_DEVICE is an index"));
        // SAFETY: `instance` is valid for every call below; the physical device is one it listed;
        // each chained struct outlives the call it is chained to.
        unsafe {
            let devices = instance
                .enumerate_physical_devices()
                .expect("enumerate_physical_devices");
            let Some(&physical) = devices.get(index) else {
                eprintln!("skipped: no physical device {index} (HEAPR_VK_DEVICE)");
                instance.destroy_instance(None);
                return None;
            };
            let device_props = instance.get_physical_device_properties(physical);
            if device_props.api_version < vk::API_VERSION_1_1 {
                eprintln!("skipped: device {index} is older than Vulkan 1.1");
                instance.destroy_instance(None);
                return None;
            }
            eprintln!(
                "device {index}: {:?} (Vulkan {}.{})",
                device_props.device_name_as_c_str().unwrap_or_default(),
                vk::api_version_major(device_props.api_version),
                vk::api_version_minor(device_props.api_version)
            );

            let mut maint3 = vk::PhysicalDeviceMaintenance3Properties::default();
            let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut maint3);
            instance.get_physical_device_properties2(physical, &mut props2);
            let max_allocation_size = maint3.max_memory_allocation_size;

            let bda = device_props.api_version >= vk::API_VERSION_1_2 && {
                let mut v12 = vk::PhysicalDeviceVulkan12Features::default();
                let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut v12);
                instance.get_physical_device_features2(physical, &mut f2);
                v12.buffer_device_address == vk::TRUE
            };

            let priorities = [1.0];
            let queues = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(0)
                .queue_priorities(&priorities)];
            let mut v12 = vk::PhysicalDeviceVulkan12Features::default().buffer_device_address(bda);
            let create = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .push_next(&mut v12);
            let device = instance
                .create_device(physical, &create, None)
                .expect("create_device");

            Some(Self {
                props: instance.get_physical_device_memory_properties(physical),
                _entry: entry,
                instance,
                device,
                max_allocation_size,
                bda,
            })
        }
    }

    fn backend(&self, bda: bool) -> VkBackend {
        // SAFETY: the device outlives the backend (the context drops last), the properties are its
        // physical device's, the feature is enabled when `bda` is (the callers check `self.bda`),
        // the device is Vulkan 1.1 or later (`Ctx::new` skips older ones) and made from that one
        // physical device, no test frees by hand a block a backend will still free, nor any before
        // the GPU is idle, and the tests make a handful of allocations, far within
        // `maxMemoryAllocationCount`.
        unsafe { VkBackend::new(self.device.clone(), self.props, bda) }
    }

    fn heap(&self, bda: bool) -> VkHeap {
        Heap::new(
            self.backend(bda),
            VkPolicy::new(&self.props, self.max_allocation_size),
        )
    }

    fn buffer(&self, size: u64, bda: bool) -> (vk::Buffer, vk::MemoryRequirements) {
        let mut usage = vk::BufferUsageFlags::STORAGE_BUFFER
            | vk::BufferUsageFlags::TRANSFER_SRC
            | vk::BufferUsageFlags::TRANSFER_DST;
        if bda {
            usage |= vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
        }
        let info = vk::BufferCreateInfo::default().size(size).usage(usage);
        // SAFETY: valid device and create info.
        unsafe {
            let buffer = self
                .device
                .create_buffer(&info, None)
                .expect("create_buffer");
            (buffer, self.device.get_buffer_memory_requirements(buffer))
        }
    }

    fn host_visible(&self, memory_type: u32) -> bool {
        self.props.memory_types[memory_type as usize]
            .property_flags
            .contains(vk::MemoryPropertyFlags::HOST_VISIBLE)
    }
}

impl Drop for Ctx {
    fn drop(&mut self) {
        // SAFETY: the test freed every object made on the device before this runs.
        unsafe {
            self.device.device_wait_idle().expect("device_wait_idle");
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// How a test asks for memory.
#[derive(Clone, Copy, Debug)]
enum Mode {
    Shared,
    /// Bigger than the policy's first block, so the heap makes a block of its own.
    Personal,
    Dedicated,
}

impl Mode {
    fn size(self) -> u64 {
        match self {
            Self::Shared | Self::Dedicated => 64 * 1024,
            Self::Personal => 5 * MIB,
        }
    }

    fn kind(self) -> AllocationKind {
        match self {
            Self::Shared => AllocationKind::Shared,
            Self::Personal => AllocationKind::Personal,
            Self::Dedicated => AllocationKind::Dedicated,
        }
    }
}

/// Allocate one buffer's memory, bind it, check what the heap and the backend report, use the
/// mapping when there is one, then free and destroy everything.
fn exercise(ctx: &Ctx, loc: Location, mode: Mode, bda: bool) {
    let label = format!("{loc:?} {mode:?} bda={bda}");
    let mut heap = ctx.heap(bda);
    let (buffer, reqs) = ctx.buffer(mode.size(), bda);
    let dedicated = matches!(mode, Mode::Dedicated).then(|| {
        // SAFETY: `buffer` is a live, unbound, non-sparse buffer of this device and `reqs` is its
        // requirements.
        unsafe { DedicatedBuffer::new(buffer, reqs.size) }
    });

    let mut commits = Vec::new();
    let placed = allocate(&mut heap, loc, reqs, dedicated, |commit| {
        commits.push(*commit);
        Ok::<(), Infallible>(())
    })
    .unwrap_or_else(|e| panic!("{label}: {e}"));
    let alloc = placed.allocation;
    let ty = placed.memory_type;

    assert_eq!(commits.len(), 1, "{label}: one core call, one admit");
    assert_eq!(alloc.kind(), mode.kind(), "{label}");
    assert_eq!(alloc.memory_type(), ty, "{label}");
    assert_eq!(
        placed.first_type, ty,
        "{label}: nothing failed, so no retry"
    );
    assert_ne!(
        reqs.memory_type_bits & (1 << ty),
        0,
        "{label}: the buffer accepts the type"
    );
    assert_eq!(alloc.offset() % reqs.alignment, 0, "{label}");
    match mode {
        Mode::Shared => assert!(matches!(commits[0], Commit::NewBlock { .. }), "{label}"),
        Mode::Personal => assert_eq!(commits[0], Commit::Personal(reqs.size), "{label}"),
        Mode::Dedicated => assert_eq!(commits[0], Commit::Own(reqs.size), "{label}"),
    }

    let block = heap.block(&alloc);
    assert_eq!(
        (block.memory_type(), block.kind()),
        (ty, mode.kind()),
        "{label}"
    );
    let counts = heap.backend().live_blocks(ty);
    let expect = |kind| usize::from(kind == mode.kind());
    assert_eq!(counts.shared, expect(AllocationKind::Shared), "{label}");
    assert_eq!(counts.personal, expect(AllocationKind::Personal), "{label}");
    assert_eq!(
        counts.dedicated,
        expect(AllocationKind::Dedicated),
        "{label}"
    );
    assert_eq!(
        heap.backend().live_total(),
        counts,
        "{label}: no other type has a block"
    );

    // SAFETY: the buffer and memory are this device's, the memory is of a type the buffer
    // accepts, and the offset meets the buffer's alignment (asserted above).
    unsafe {
        ctx.device
            .bind_buffer_memory(buffer, block.memory(), alloc.offset())
            .unwrap_or_else(|e| panic!("{label}: bind_buffer_memory: {e}"));
    }

    if bda {
        let info = vk::BufferDeviceAddressInfo::default().buffer(buffer);
        // SAFETY: the buffer has SHADER_DEVICE_ADDRESS usage, is bound, and the device has the
        // feature enabled (`bda` is only set when `ctx.bda` is).
        let address = unsafe { ctx.device.get_buffer_device_address(&info) };
        assert_ne!(address, 0, "{label}");
        assert_eq!(address % reqs.alignment, 0, "{label}");
    }

    let ptr = heap.mapped_ptr(&alloc);
    assert_eq!(
        ptr.is_some(),
        ctx.host_visible(ty),
        "{label}: mapped iff host-visible"
    );
    if let Some(ptr) = ptr {
        let pattern: Vec<u8> = (0..reqs.size.min(4096))
            .map(|i| (i * 7 + 3) as u8)
            .collect();
        let mut read = vec![0u8; pattern.len()];
        // SAFETY: the block is mapped whole and coherent for its life, the range
        // `offset..offset + size` is this allocation's, and `pattern` is no longer than it.
        unsafe {
            std::ptr::copy_nonoverlapping(pattern.as_ptr(), ptr, pattern.len());
            std::ptr::copy_nonoverlapping(ptr, read.as_mut_ptr(), read.len());
        }
        assert_eq!(read, pattern, "{label}: read back through the mapping");
    }

    // SAFETY: nothing uses the buffer.
    unsafe { ctx.device.destroy_buffer(buffer, None) };
    heap.free(alloc);
    let after = heap.backend().live_blocks(ty);
    match mode {
        // The last shared block of a type is kept for the next request.
        Mode::Shared => assert_eq!((after.shared, after.total()), (1, 1), "{label}"),
        Mode::Personal | Mode::Dedicated => assert_eq!(after.total(), 0, "{label}"),
    }

    let backend = heap.destroy_all();
    assert_eq!(
        backend.live_total().total(),
        0,
        "{label}: destroy_all leaves no block"
    );
    for t in 0..ctx.props.memory_type_count {
        assert_eq!(backend.live_blocks(t).total(), 0, "{label}: type {t}");
    }
}

#[test]
#[ignore = "requires a Vulkan GPU"]
fn shared_allocations_work_on_every_location() {
    let Some(ctx) = Ctx::new() else { return };
    for loc in LOCATIONS {
        exercise(&ctx, loc, Mode::Shared, false);
    }
}

#[test]
#[ignore = "requires a Vulkan GPU"]
fn personal_allocations_get_a_block_of_their_own_on_every_location() {
    let Some(ctx) = Ctx::new() else { return };
    for loc in LOCATIONS {
        exercise(&ctx, loc, Mode::Personal, false);
    }
}

#[test]
#[ignore = "requires a Vulkan GPU"]
fn dedicated_allocations_chain_the_buffer_on_every_location() {
    let Some(ctx) = Ctx::new() else { return };
    for loc in LOCATIONS {
        exercise(&ctx, loc, Mode::Dedicated, false);
    }
}

#[test]
#[ignore = "requires a Vulkan GPU"]
fn blocks_carry_the_device_address_flag_when_asked() {
    let Some(ctx) = Ctx::new() else { return };
    if !ctx.bda {
        eprintln!("bufferDeviceAddress is not supported here: nothing to check");
        return;
    }
    for loc in LOCATIONS {
        for mode in [Mode::Shared, Mode::Personal, Mode::Dedicated] {
            exercise(&ctx, loc, mode, true);
        }
    }
}

#[test]
#[ignore = "requires a Vulkan GPU"]
fn shared_requests_share_one_block_and_keep_their_ranges_apart() {
    let Some(ctx) = Ctx::new() else { return };
    let mut heap = ctx.heap(false);
    let mut live = Vec::new();
    for _ in 0..3 {
        let (buffer, reqs) = ctx.buffer(64 * 1024, false);
        let placed = allocate(&mut heap, Location::GpuOnly, reqs, None, |_| {
            Ok::<(), Infallible>(())
        })
        .expect("allocate");
        live.push((buffer, placed.allocation, reqs));
    }
    let ty = live[0].1.memory_type();
    assert_eq!(heap.backend().live_blocks(ty).shared, 1);
    assert_eq!(heap.backend().live_total().total(), 1);
    let mut ranges: Vec<(u64, u64)> = live.iter().map(|(_, a, r)| (a.offset(), r.size)).collect();
    ranges.sort_unstable();
    assert!(
        ranges.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0),
        "{ranges:?}"
    );
    for (buffer, alloc, _) in live {
        // SAFETY: the buffer was never bound or used.
        unsafe { ctx.device.destroy_buffer(buffer, None) };
        heap.free(alloc);
    }
    assert_eq!(heap.trim(), 4 * MIB, "the kept block is the policy's first");
    assert_eq!(heap.backend().live_total().total(), 0);
    let backend = heap.destroy_all();
    assert_eq!(backend.live_total().total(), 0);
}

#[test]
#[ignore = "requires a Vulkan GPU"]
fn a_refusal_by_admit_makes_no_block_and_is_not_retried() {
    let Some(ctx) = Ctx::new() else { return };
    let mut heap = ctx.heap(false);
    let (buffer, reqs) = ctx.buffer(4096, false);
    for loc in LOCATIONS {
        let mut calls = 0;
        let err = allocate(&mut heap, loc, reqs, None, |_| {
            calls += 1;
            Err("over budget")
        })
        .expect_err("refused");
        assert_eq!(err, HeapErr::Refused("over budget"), "{loc:?}");
        assert_eq!(calls, 1, "{loc:?}: one attempt, no retry");
        assert_eq!(heap.backend().live_total().total(), 0, "{loc:?}");
    }
    // SAFETY: the buffer was never bound or used.
    unsafe { ctx.device.destroy_buffer(buffer, None) };
    heap.destroy_all();
}

#[test]
#[ignore = "requires a Vulkan GPU"]
fn a_request_bigger_than_every_heap_fails_before_the_driver_on_every_location() {
    let Some(ctx) = Ctx::new() else { return };
    let mut heap = ctx.heap(false);
    let (buffer, mut reqs) = ctx.buffer(4096, false);
    reqs.size = u64::MAX / 2;
    for loc in LOCATIONS {
        let mut admitted = 0;
        let err = allocate(&mut heap, loc, reqs, None, |_| {
            admitted += 1;
            Ok::<(), Infallible>(())
        })
        .expect_err("too big");
        assert_eq!(err, HeapErr::Backend(VkErr::HeapTooSmall), "{loc:?}");
        // `CpuToGpu` is retried: its first attempt stops at the heap check, before `admit`, and the
        // retry reaches the backend, which refuses without a Vulkan call.
        assert_eq!(admitted, usize::from(loc == Location::CpuToGpu), "{loc:?}");
    }
    assert_eq!(heap.backend().live_total().total(), 0);
    // SAFETY: the buffer was never bound or used.
    unsafe { ctx.device.destroy_buffer(buffer, None) };
    heap.destroy_all();
}

#[test]
#[ignore = "requires a Vulkan GPU"]
fn a_direct_heap_alloc_bigger_than_the_heap_is_refused_by_the_backend() {
    let Some(ctx) = Ctx::new() else { return };
    let mut heap = ctx.heap(false);
    for ty in 0..ctx.props.memory_type_count {
        let heap_index = ctx.props.memory_types[ty as usize].heap_index as usize;
        let request =
            Request::<VkBackend>::shared(ty, ctx.props.memory_heaps[heap_index].size + 1, 1);
        let err = heap
            .alloc(&request, |_| Ok::<(), Infallible>(()))
            .expect_err("over the heap");
        assert_eq!(err, HeapErr::Backend(VkErr::HeapTooSmall), "type {ty}");
        assert_eq!(heap.backend().live_total().total(), 0, "type {ty}");
    }
    heap.destroy_all();
}

#[test]
#[ignore = "requires a Vulkan GPU"]
fn a_dedicated_block_of_the_wrong_size_is_refused_by_the_backend() {
    let Some(ctx) = Ctx::new() else { return };
    let mut heap = ctx.heap(false);
    let (buffer, reqs) = ctx.buffer(64 * 1024, false);
    let ty = memory_type_for(&ctx.props, Location::GpuOnly, reqs.memory_type_bits)
        .expect("a type for the buffer");
    // SAFETY: the buffer is live, unbound and not sparse, and `reqs.size` is its requirement size.
    // The request below asks for another size, which the backend must catch before the driver sees
    // it.
    let dedicated = unsafe { DedicatedBuffer::new(buffer, reqs.size) };
    let request = Request::<VkBackend>::dedicated(ty, reqs.size + reqs.alignment, dedicated);
    let err = heap
        .alloc(&request, |_| Ok::<(), Infallible>(()))
        .expect_err("wrong size");
    assert_eq!(err, HeapErr::Backend(VkErr::DedicatedSizeMismatch));
    assert_eq!(heap.backend().live_total().total(), 0);
    // SAFETY: the buffer was never bound or used.
    unsafe { ctx.device.destroy_buffer(buffer, None) };
    heap.destroy_all();
}

#[test]
#[ignore = "requires a Vulkan GPU"]
fn a_block_of_another_backend_is_refused() {
    let Some(ctx) = Ctx::new() else { return };
    let mut maker = ctx.backend(false);
    let mut other = ctx.backend(false);
    let ty = memory_type_for(&ctx.props, Location::GpuOnly, u32::MAX).expect("a device-local type");
    let block = maker
        .create_block(ty, MIB, BlockKind::Shared)
        .expect("create_block");
    // The refused block is dropped unfreed, so keep its memory to free by hand.
    let memory = block.memory();

    let panic = catch_unwind(AssertUnwindSafe(|| other.destroy_block(block)))
        .expect_err("another backend's block");
    // The message, as a backend that freed the block would panic too, on its count.
    assert_eq!(
        panic.downcast_ref::<&str>(),
        Some(&"heapr-vulkan: a block of another backend")
    );
    // SAFETY: the memory is this device's, nothing was bound to it, and the block that held it is
    // gone without freeing it.
    unsafe { ctx.device.free_memory(memory, None) };
}

#[test]
#[ignore = "requires a Vulkan GPU"]
fn an_explicit_type_is_mapped_exactly_when_it_is_host_visible() {
    let Some(ctx) = Ctx::new() else { return };
    let (buffer, reqs) = ctx.buffer(64 * 1024, false);
    let count = ctx.props.memory_type_count;
    let accepted = |ty: &u32| reqs.memory_type_bits & (1 << ty) != 0;
    let flags = |ty: u32| ctx.props.memory_types[ty as usize].property_flags;
    let host_visible = (0..count).filter(accepted).find(|&ty| ctx.host_visible(ty));
    let device_only = (0..count).filter(accepted).find(|&ty| {
        !ctx.host_visible(ty) && flags(ty).contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
    });
    let (Some(host_visible), Some(device_only)) = (host_visible, device_only) else {
        eprintln!("skipped: the device lacks a host-visible type or a device-local-only type");
        // SAFETY: the buffer was never bound or used.
        unsafe { ctx.device.destroy_buffer(buffer, None) };
        return;
    };

    for (ty, mapped) in [(host_visible, true), (device_only, false)] {
        let mut heap = ctx.heap(false);
        let placed = allocate(&mut heap, MemoryTypeSel::Explicit(ty), reqs, None, |_| {
            Ok::<(), Infallible>(())
        })
        .unwrap_or_else(|e| panic!("type {ty}: {e}"));
        let alloc = placed.allocation;
        assert_eq!(
            (placed.first_type, placed.memory_type, alloc.memory_type()),
            (ty, ty, ty)
        );
        assert_eq!(heap.mapped_ptr(&alloc).is_some(), mapped, "type {ty}");
        assert_eq!(heap.backend().live_blocks(ty).total(), 1, "type {ty}");
        assert_eq!(
            heap.backend().live_total().total(),
            1,
            "no other type: {ty}"
        );
        heap.free(alloc);
        // The policy keeps the emptied shared block, and `Heap` has no destroying `Drop`.
        let backend = heap.destroy_all();
        assert_eq!(backend.live_total().total(), 0, "type {ty}: destroy_all");
    }
    // SAFETY: the buffer was never bound or used.
    unsafe { ctx.device.destroy_buffer(buffer, None) };
}

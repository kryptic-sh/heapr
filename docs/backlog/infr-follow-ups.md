# What infr still has to take from heapr

2026-12-13

Checked against infr's `main` at `a3921475`.

- When infr upgrades to the `heapr-vulkan` release with the `VkBackend` checks,
  its safety comments must cover what the constructors newly ask. For
  `VkBackend::new`, in `Pool::new`'s `# Safety` and where it is called: a device
  made from one physical device, within `maxMemoryAllocationCount`. For
  `DedicatedBuffer::new`: a non-sparse buffer.
- infr's plan 36 still states, under slice S1, that allocation fails when no
  free range of the class-rounded size exists. `TlsfRange::alloc` fails only
  when no free range holds the size at its aligned offset.

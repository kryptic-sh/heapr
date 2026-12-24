# Run the GPU tests, then land the `VkBackend` fix

2026-12-14

The fix `fix(vulkan): refuse blocks Vulkan does not allow` (f5730f8, branch
`fix/vk-checks`) is reviewed and its CI run passed, but CI has no GPU, and the
GPU tests have not run since it. It stays off `main` until one run on a real GPU
passes. Of its refusals the GPU tests reach only another backend's block
(`a_block_of_another_backend_is_refused`, never run); the rest of the run checks
for regressions.

On the fix, or on the docs commit on top of it, with `vulkan-validation-layers`
and `vulkan-tools` (Arch) installed:

```bash
vulkaninfo --summary # the index of each device
VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation VK_LOADER_DEBUG=layer \
  HEAPR_VK_DEVICE=0 gatr job --what "heapr GPU tests" -- \
  cargo test -p heapr-vulkan -- --ignored --test-threads 1 --nocapture
```

The maintainer's Linux machine has a Radeon RX 7900 XTX, expected at index 0,
and the layer. A software device such as llvmpipe does not count. An NVIDIA card
(driver in `nvidia-utils`) is the second run, not needed to land: the first
recorded one on NVIDIA.

It passes when:

- every test in `heapr-vulkan/tests/gpu.rs` passes, and the output has no
  `skipped:` and no `nothing to check`, since a test that cannot run still
  passes;
- the loader's messages show the layer loaded, and no `VUID-…` error is printed:
  no test fails on one. A panic message `a block of another backend` is
  expected, from the test that catches it.

See both checks fail once, then restore the code: without the owner assert in
`destroy_block`, `a_block_of_another_backend_is_refused` fails; without the
`MemoryAllocateFlagsInfo` chain in `create_block`, the layer should print a
`VUID-…` error while the tests stay green, which shows that it is watching.

Then rebase the fix and the docs commit on `main`, which has moved since the fix
was made, wait for CI on the new sha, and land them. In the same change delete
this item, and drop Linux (and NVIDIA, if run) from the unrun devices in
`gpu-test-coverage.md`.

# What the GPU tests have not covered

2026-12-14

- The recorded runs are on an RX 9060 XT and a Ryzen 7600 iGPU under Windows,
  and on an RX 7900 XTX and a Ryzen 9 9950X3D Raphael iGPU under Linux (RADV,
  Vulkan 1.4, with `VK_LAYER_KHRONOS_validation`, 11/11 passed, 0 VUID errors).
  No NVIDIA or Intel device, and no layout with a non-coherent host type, has
  run; those layouts are covered by synthetic memory properties only.
- No GPU test asks for a feature-gated memory type at a size its heap can hold,
  or calls `create_block` with 0 bytes. Only unit tests in `limits.rs` and
  `location.rs` cover those refusals.
- No test sees whether `VkBackend::create_block` chains
  `MemoryDedicatedAllocateInfo`: removing it left the GPU tests green. Where the
  buffer does not require a dedicated allocation, leaving it out is valid
  Vulkan, so the validation layer is not expected to report it. It needs an
  observation of its own.

# Let a caller opt in to the refused memory types

2026-12-23

`VkBackend` refuses `PROTECTED` and `DEVICE_COHERENT_AMD` types, and types in a
`TILE_MEMORY_QCOM` heap, also for a caller who enabled the matching feature.
Deferred until someone needs one. It can be added without a breaking change: an
`unsafe fn` builder on `VkBackend`, for example `with_device_coherent_memory`,
whose `# Safety` asks for the enabled feature.

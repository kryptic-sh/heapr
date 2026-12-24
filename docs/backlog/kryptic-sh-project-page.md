# Project page on kryptic.sh

2026-12-13

heapr has no page on kryptic.sh (https://www.kryptic.sh/projects/heapr/ is a
404, as is rngr's, 2026-12-24), so neither crate sets `homepage`. The published
`heapr` 0.2.2 and `heapr-vulkan` 0.2.0 still link the missing page: the removal
is not released yet.

Once the site has a heapr page, add `homepage` to `[workspace.package]` and
`homepage.workspace = true` to each member.

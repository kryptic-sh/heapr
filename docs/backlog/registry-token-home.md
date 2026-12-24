# Where `CARGO_REGISTRY_TOKEN` lives

2026-12-13

`publish-crates` in `ci.yml` reads `CARGO_REGISTRY_TOKEN`, an organisation
secret visible to all repositories; this repository has no copy. The `release`
environment has a `v*` tag policy and holds no secret (`gh api`, 2026-12-24).

Two recorded decisions on where publish secrets live contradict each other, and
the actions repository's backlog ("Publish secrets: the `release` environment or
the organisation") asks the owner once for all repositories. It is neither
decided nor done.

- **Move it into the `release` environment.** The owner, who holds the value,
  runs `gh secret set CARGO_REGISTRY_TOKEN --env release -R kryptic-sh/heapr`
  and, once a release has proven that value, removes or narrows the
  organisation's copy (a separate step with its own go-ahead).
- **Keep it on the organisation.** Nothing to do here, and the key is rotated in
  one place for every repository.

Recommendation: move it, and narrow the organisation's copy. An environment
secret is given only to a job that names the environment, and the tag policy
limits those jobs to `v*` tags; that gains nothing while the organisation's copy
stays visible to every repository.

# Coxia

- Read the spec (`docs/superpowers/specs/2026-12-07-coxia-design.md`) before planning.
- English everywhere: code, identifiers, messages, docs.
- No comments in the code.
- Layout: `main.rs` holds only `main`; `lib.rs` only declares modules; one module per subject, which becomes a folder with `mod.rs`, `types.rs` and `constants.rs` as it grows; each subject module owns its `thiserror` error enum; CLI commands live in `src/cli/commands/<name>_cmd.rs` with `<Name>Args` and `async fn <name>_cmd(app_args, args) -> Result<...>`.
- Conventional Commits, enforced by the `commit-msg` hook (`make hooks` sets `core.hooksPath`).
- Check every dependency on crates.io before adding it.
- Run `make check` before calling work done.

<!-- prerelease:start -->
<!-- prerelease:remove-when: first version tag -->
## No release or users yet

Coxia has no release and no users besides the owner. Large rewrites and deletions are fine: reshape modules, CLI commands, config fields, the Lua API and the state files without a compatibility layer. Don't keep transition code, and don't drop a change because it breaks the owner's local state. Pick the best solution, not the one that breaks the least.

**Remove this section with the first version tag.** From then on, state files and the Lua API need compatibility handling.
<!-- prerelease:end -->

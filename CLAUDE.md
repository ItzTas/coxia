# Coxia

- Read the spec (`docs/superpowers/specs/2026-12-07-coxia-design.md`) before planning.
- English everywhere: code, identifiers, messages, docs.
- No comments in the code.
- Layout: `main.rs` holds only `main`; `lib.rs` only declares modules; one module per subject, which becomes a folder with `mod.rs`, `types.rs` and `constants.rs` as it grows; each subject module owns its `thiserror` error enum; CLI commands live in `src/cli/commands/<name>_cmd.rs` with `<Name>Args` and `async fn <name>_cmd(app_args, args) -> Result<...>`.
- Conventional Commits, enforced by the `commit-msg` hook (`make hooks` sets `core.hooksPath`).
- Check every dependency on crates.io before adding it.
- Run `make check` before calling work done.
- Released versions are in use: changes to the state files and the Lua API need compatibility handling.
- To release, set `version` in `Cargo.toml`, commit, and push the tag `v<version>`. `.github/workflows/release.yml` builds the GitHub release and publishes the crate and the AUR packages from `packaging/aur`. A version with a `-` goes to `coxia-nightly` and skips crates.io.

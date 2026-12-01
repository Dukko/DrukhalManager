# Repository Guidelines for DrukhalManager

## Architecture
- `core/` (`drukhal-core`): All non-UI logic (mod discovery, load order state, Paradox launcher DB, conflict scanning, merging, AI providers, platform paths). **Must remain free of UI toolkits** (`iced`, `winit`, `wgpu`, `gtk4`, `libadwaita`, `glib` — enforced in CI).
- `src/` (`drukhal-manager`): `iced` desktop UI and app orchestration (`library.rs`, `main.rs`, `*_view.rs`).

## Invariants
1. **Validate before write**: Any AI-generated or hand-edited script/file merge must pass validation (`core/src/merge/validate.rs`) before being written to the patch folder. Use atomic writes (`tmp` + `platform::rename`).
2. **Patch paths & load order**: Each collection owns its merged patch folder (`core/src/merge/patch.rs`, `collections.json`). Keep the active patch pinned last in load order via `State::pin_patch()`.
3. **Platform paths**: Never hardcode `~/.local/share` or `~/.config`. Always use `core/src/platform.rs` (`data_dir()`, `config_dir()`, `paradox_dir()`, etc.), which handles Flatpak `HOST_XDG_*` and Windows folders.
4. **Translation flow**: Wrap user-facing UI strings in `t!`, `tf!`, or `tnf!` (`gettext-rs`). When adding or changing translated strings, regenerate `po/drukhal-manager.pot` and verify `po/check-pot.sh` and `po/check-placeholders.sh`.
5. **Packaging sync**: Whenever `Cargo.lock` changes, regenerate `flatpak/cargo-sources.json` using `flatpak/generate-cargo-sources.py` (enforced in CI).

## Verification
Before committing or opening a PR, run:
```bash
cargo fmt --all --check
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```

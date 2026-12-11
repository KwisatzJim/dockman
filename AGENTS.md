# Contributor guidance

The Rust workspace contains the shared types in `dockman-core` and the Tauri backend in `dockman-gui/src-tauri`. The Svelte frontend lives in `dockman-gui/src`.

Run `cargo test --workspace --locked` at the repository root and `npm run build` in `dockman-gui`. Use disposable host configuration fixtures for state tests. Verify remote commands with fixtures or stub runners before using a real host.

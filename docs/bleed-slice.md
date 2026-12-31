# Bleed synthetic slice

[Issue #5](https://github.com/ther12k/rednow/issues/5) stacks on [draft PR #3](https://github.com/ther12k/rednow/pull/3). The slice is disabled by default and limited to Linux, one generated rectangle, and a temporary Rednow IDE scratch buffer. There is no project chooser, workspace mount, import into a real file, external font, or raw MCP interface.

## Reproduce

Use a rootless, local Podman installation at `/usr/bin/podman` with cgroup v2 limits available. Supply the full `sha256:` image ID of a trusted local build of Bleed [`46a7ee1`](https://github.com/anomalyco/bleed/tree/46a7ee187729c632f7897ec7bdc5651c9be128c8) with Blood `0.0.25`. The operator verifies the local build and image provenance; Rednow validates the full immutable image ID and never builds or pulls an image. A tag or the short ID from the Oracle report is not enough.

```sh
export REDNOW_BLEED_IMAGE_ID="$(podman image inspect rednow-bleed-spike --format '{{.Id}}')"
export REDNOW_BLEED_SYNTHETIC=1
npm run tauri dev
```

Open **Bleed**, inspect the card and CPU preview, preview a fill change, and approve it in the native prompt. Reopen the staged result before reviewing the SVG replacement. Import has its own native prompt. Undo restores the previous Bleed archive in this Rednow process; it does not revert scratch. Scratch and the design session are not persisted across app exit.

CI runs the JS/Svelte contract tests, type checks, build, and Rust checks/tests without obtaining or running Bleed. With the local image installed, run the separate real-container contract:

```sh
npm run build
cargo test --locked --manifest-path src-tauri/Cargo.toml real_container_round_trip -- --ignored
```

## Boundaries

- The local `main` Tauri capability grants only the typed Bleed entry point; it does not grant the dialog plugin to web content. Read, read-back/render, fixture bootstrap, and an exact fill update are the only engine operations. Paths, CLI verbs, images, and arbitrary engine arguments cannot be supplied over IPC.
- Podman runs offline, rootless, with no workspace mount, inherited container proxy, published port, or healthcheck, and with bounded resources and a read-only root. Only a private tmpfs and bounded stdin/stdout carry synthetic data. The local Podman installation and the configured image are trusted inputs, not general-purpose untrusted code isolation.
- Native consent follows the host's immutable review record, never an IPC approval boolean or an agent response. A review can be consumed once and expires when superseded or the design revision changes. A cancelled or failed stage cannot publish. Scratch verifies the reviewed SHA-256 and revision in the same critical section that installs the replacement; stale reviews do not overwrite newer edits.

## Oracle Evidence And Inventory

- [Day 1](https://github.com/ther12k/rednow/issues/4#issuecomment-8263506904): one arm64 clean build (38m 09s), offline CLI and read-only MCP smoke, stable CPU PNG across five renders, and initial license inventory.
- [Day 2](https://github.com/ther12k/rednow/issues/4#issuecomment-8263768636): offline single-card adapter round trip, 13/13 spike contracts and one upstream archive test. These are upstream spike results, not CI results for this Rust/Svelte lift.
- This draft ships source only and adds no engine, image, model, font, icon pack, or upstream binary. `src-tauri/Cargo.lock` records the Rust additions (native dialog support, Base64, SHA-256 and UUID use). To inventory the slice dependency closure locally, use `cargo metadata --locked --format-version 1 --manifest-path src-tauri/Cargo.toml` for Rust package names/versions/licenses and `npm sbom --sbom-format cyclonedx` for npm.
- A runtime SBOM belongs to the selected image, not to the Rednow lockfiles. Before any redistribution, capture the full content-addressed image SBOM with an approved local scanner, review Ubuntu packages and the Bleed/Blood, fonts/icons, and model notices (including U2-Netp Apache license/NOTICE and asset provenance), and correlate it with the image ID. No release claim or authorization is implied by this draft. License remains **HOLD**; final Astra/Dot Gate95 and browser/font parity remain separate.

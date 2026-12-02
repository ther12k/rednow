# Rednow

A local-first desktop IDE and agent studio, built with Tauri 2, Rust, and Svelte 5.
Inspired by [Wonder](https://wonder.design/) and implemented independently.

## What it does

- **Editor** — CodeMirror 6 with multi-tab editing and dirty-state tracking.
- **Terminal** — PTY-backed shell via `portable-pty` and xterm.js.
- **Agent Studio** — runs installed agent CLIs (Claude Code) over `stream-json`,
  with a local keyword-based assistant as the fallback. Prompts carry up to ten
  workspace memory notes.
- **Git** — status, diffs, log, commit, worktrees (create / switch / remove /
  rename branch / discard changes), and a refcounted file-change watcher.
- **GitHub** — read-only repo and PR inspection via `gh`, plus a guarded
  "publish this repository" flow that verifies the confirmed commit and scans
  reachable history before creating a remote.
- **Preview** — embedded dev-server preview on macOS/Windows. On Linux project
  pages open in the system browser instead; WebKitGTK cannot reliably separate
  iframe-originated IPC from the privileged app window.
- **Capture inspector** — reads clean-room captures (screenshots, layout, tokens,
  accessibility outline) produced by [craft-anything](https://github.com/storytold/craft-anything).
- **Workspace memory** — durable, workspace-scoped notes in bundled SQLite.
- **Clone & open** — clone a repository into a chosen parent directory and open it,
  staged so a failed clone never leaves a partial checkout behind.

## Requirements

- Rust (edition 2024) and Cargo
- Node.js 20+ and npm
- Tauri system dependencies for your OS
- Optional, detected at runtime:
  - `claude` — Claude Code CLI, for real agent turns
  - `gh` — GitHub CLI, for repository and PR views plus publishing
  - `craft-anything-cli` — 0.4.0+, for reverse-engineering tools and capture
  - `git` — required for all VCS features

Agent providers and CLIs are supervised as external processes. Rednow does not
bundle them and does not implement its own model runtime.

## Development

```bash
npm install
npm run tauri dev
```

Production build:

```bash
npm run tauri build
```

Checks:

```bash
npx tsc --noEmit
cd src-tauri && cargo test
cargo fmt --check
```

## Configuration

No API keys are stored in this repository and none are read from it. Provider
credentials come from the environment of the CLI you point Rednow at, using that
tool's own configuration (for example Claude Code's `ANTHROPIC_BASE_URL` /
`ANTHROPIC_AUTH_TOKEN`, or `gh auth login` for GitHub).

Application state lives in the platform data directory, normally
`~/.local/share/rednow/rednow.db`, and per-workspace artifacts live under
`<workspace>/.rednow/`, which is git-ignored.

## Platform notes

- Linux: project preview is external by design (see above). Capture runs in a
  restricted `craft-anything` MCP session limited to web open + capture for that
  process only; it does not change saved builder approvals.
- Windows clone install uses a no-replace move; macOS uses `renamex_np`, Linux
  `renameat2`. These paths are exercised by tests on Linux; the Windows and macOS
  branches are review-verified rather than CI-verified.

## Status

Early. The feature set above works and has unit coverage for the data-integrity
paths (Git porcelain parsing, watcher digests, worktree revert, clone install,
publish scanning, memory scoping). Native GUI flows are not yet covered by
automated end-to-end tests.

## Documentation

- [`REDNOW_PLAN.md`](REDNOW_PLAN.md) — architecture decision record and scope.
- [`docs/re-wonder/FINDINGS.md`](docs/re-wonder/FINDINGS.md) — reverse-engineering evidence.
- [`docs/re-wonder/PARITY.md`](docs/re-wonder/PARITY.md) — capability inventory and open gaps.

## License

No license has been chosen yet. Until one is added, the default is
all rights reserved.

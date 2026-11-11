# Rednow: lightweight IDE and agent-studio plan

**Date:** 2026-11-11  
**Status:** Architecture recommendation for discussion; not an approved implementation commitment.  
**Scope:** Local-first desktop IDE / agent studio inspired by Wonder, independently implemented.  
**Review basis:** Static review of Velqu View `main` at `8f6f87d54dc5b43c1e56795eb84d246e2749f887`, selected Wonder artifacts, and current official runtime/provider documentation. No application was built or benchmarked for this review.

## 1. Recommendation

**Build the first usable Rednow IDE with Tauri 2 + a UI-independent Rust core + Svelte 5. Evaluate Velqu View with a bounded native-shell prototype, not by immediately turning it into a browser engine.**

This gives Rednow a lean native backend and access to mature editing/terminal components without shipping Electron or requiring Rednow's own Node runtime. Node/Vite may be used at build time; user projects and installed agent tools can still have their own runtime dependencies.

Velqu is a meaningful alternative, but it solves a different problem: it is a custom native HTML/CSS renderer, not a system-webview wrapper. It should be evaluated as a **native UI platform investment**, not a drop-in Tauri replacement.

If the strongest priority becomes developing Velqu itself rather than shipping an integrated IDE, choose a smaller **Velqu-native agent workbench** first: project list, conversations, approval UI, run status, read-only file/diff views, and external editor/browser launch. Defer a full native editor and terminal until their interaction requirements are met.

### Decision table

| Approach | Main benefit | Main cost | Recommendation |
|---|---|---|---|
| Tauri 2 + Rust + Svelte | System webview plus mature browser UI components; less desktop plumbing to own | Webview memory/behavior varies by OS; embedded previews need a platform test | Preferred first product |
| Velqu-native UI + Rust | Control over the renderer and opportunity to avoid a webview for the main UI | Own advanced text editing, terminal rendering, accessibility, IME, platform integration, and packaging | Focused alternative prototype |
| Velqu UI plus embedded system webview | Potential native main UI plus real web content | Two rendering systems, focus/compositing problems, and duplicated integration work | Not the starting architecture |
| Custom Wry shell | Potentially thinner framework surface than Tauri | Must supply the capability boundary, updater, packaging, window integration, and other desktop plumbing | No demonstrated advantage yet |

**Important:** Sharing the Rust core does not make the UIs interchangeable. A Svelte/CodeMirror/xterm UI would not run unchanged on Velqu; a native Velqu UI would be a separate implementation.

## 2. What the Velqu review changes

### Seen in the repository

- Rust workspace with custom HTML/CSS processing, Taffy layout, fontdue-based CPU text/raster rendering, and winit/softbuffer window presentation.
- Embedded QuickJS powers a bounded reactive `vx-*` UI model; it is not a full browser DOM/runtime contract.
- Text input has useful foundations: selection, grapheme-aware navigation/deletion, clipboard operations, multiline editing, and IME preedit/commit handling. Real candidate-window behavior still needs platform qualification.
- The editor has no undo stack. Current text measurement is a limited text/shaping implementation, not evidence of a production multilingual IDE editor; control layout/rendering processes all lines rather than virtualizing visible ones.
- Some reactive directives have deferred semantics; the inspected event pump explicitly documents that compiled keyboard/submit handlers do not yet have input-event sources.
- The native shell is centered around a single view/window. Existing wake/watch hooks provide a starting point for host-driven updates.
- Rust libraries are declared MIT OR Apache-2.0, with separate bundled-font licensing. Reviewed CI passed on Ubuntu; cross-platform product qualification, installers, signing, and updates are not established.

### Engineering implications, not benchmark results

- Browser libraries such as CodeMirror and xterm.js cannot be assumed to work unchanged. They require browser DOM/event/editing APIs beyond simply executing JavaScript.
- Current text input is not equivalent to a full code editor: undo/redo, IME/composition, large-file virtualization, rich selections, diagnostics, accessibility, and complex text shaping require explicit acceptance tests.
- A native terminal needs an ANSI/VT parser, screen/scrollback model, renderer, selection, keyboard handling, and PTY lifecycle. A PTY crate alone is not a terminal widget.
- Rendering arbitrary modern web applications is not a reasonable Rednow requirement to add to Velqu. Use an actual browser/webview for product previews.
- The review does not establish a measured RAM, startup, or installation-size advantage for either option.

## 3. Corrections to the previous Wonder-derived plan

The earlier plan was a useful feature inventory but overstated several conclusions:

1. **Worktrees are not security sandboxes.** Static code supports multiple conversation-home types, not a universal one-chat/one-worktree rule. Separate conversations, checkouts, and permission policies in Rednow.
2. **Secret file copying is not continuous secret synchronization.** Rednow should never copy `.env` or credentials automatically without explicit, scoped, revocable permission.
3. **Wonder's main frontend is hosted.** The desktop shell loads `app.wonder.so`. Rednow should instead bundle its own frontend for local availability and a smaller remote-trust boundary.
4. **Dependencies do not prove UX or data schemas.** Pixi/Yjs/CodeMirror packages do not establish that every chat/editor/terminal is a canvas node, that Yjs synchronizes conversations, or that three-way merge exists.
5. **Codex integration should use its supported application interface.** Selected Wonder code invokes `codex app-server`; a bundled `codex-code-mode-host` filename is not proof of the main integration entrypoint.
6. **Do not promise universal subscription reuse.** Runtime authentication, application authentication, and MCP authorization are distinct. Verify each provider's supported integration and terms.

Therefore: reproduce the useful workflow, not every dependency or inferred internal detail. Do not reuse the earlier illustrative hard-reset/automatic-secret-copy code as a production implementation.

## 4. Product scope: agent workbench first, spatial studio second

### First usable release

- Open a local repository or folder.
- Browse files and edit/save source files.
- View Git status and a two-way diff.
- Create conversations and assign them to a project or optional task worktree.
- Run one supported installed agent runtime; stream structured messages/tool activity.
- Show permission requests and reliably stop/resume supported sessions.
- Open an integrated terminal on demand.
- Run a user-approved development command and open its URL externally.
- Keep conversations, settings, and session references locally.

### Deliberately excluded from the first release

- Full Figma-like vector editor or DOM-to-editable-vector conversion.
- Arbitrary websites rendered by Velqu.
- Multiplayer/Yjs/cloud account infrastructure.
- VS Code extension compatibility.
- A custom general-purpose LLM tool-execution engine.
- Bundling every provider, Git, Node, browser, and toolchain in the installer.
- Autonomous pushes, PR publication, deployments, or destructive Git operations.
- Unlimited concurrent agents, terminals, previews, or watchers.

## 5. Proposed stack

| Layer | Choice | Why / boundary |
|---|---|---|
| Desktop application | Tauri 2, native Rust commands and event channels | System webview; framework-supported desktop integration and capabilities |
| UI | Svelte 5 + TypeScript + CSS variables | Compact application UI; no large component suite required initially |
| UI build tooling | Vite | Build-time tooling, not a shipped background service |
| Editor | CodeMirror 6, lazy language modules | Mature editing/selection/IME foundation; no Monaco/VS Code host initially |
| Terminal UI | xterm.js, loaded when needed | Mature terminal interactions; benchmark renderer options rather than enabling WebGL everywhere |
| PTY/processes | Rust `portable-pty` plus platform-aware child/job management | Avoid a separate Node process for terminal hosting |
| Persistence | SQLite via `rusqlite`, owned by a dedicated storage worker | Local metadata, migrations, batched events; no database server or ORM initially |
| Git | Installed Git CLI through structured argument vectors | Avoid implementing Git; check availability and version |
| File watching | `notify` with debouncing and bounded active scopes | Avoid recursive watchers over every project/cache/worktree |
| Agent integration | Rust subprocess adapters to official CLI/application protocols | Reuse provider agent engines rather than rebuilding them |
| Initial provider | Codex app-server reference adapter, subject to user/provider preference | Documented bidirectional stdio protocol; no JS client required |
| Additional provider | Claude native CLI adapter or isolated official SDK helper if required | Capability/permission/auth compatibility must be verified; SDK helper would be optional |
| Preview v1 | User-approved URL in an external browser | Avoids making unstable/platform-specific embedding a prerequisite |
| Canvas later | DOM/SVG storyboard with lazy screenshots and spatial cards | Validate workflow before buying the cost of a vector scene engine |

### Runtime distribution policy

Detect installed agent executables first, allow the user to select a trusted executable, show its version, and validate its supported capabilities. Do not download/execute arbitrary provider binaries silently. A future optional installer must verify source, integrity, licenses, platform support, and update policy.

Do not scrape provider credential files. Prefer supported login flows and provider-owned credential storage; keep Rednow-owned API secrets in OS credential storage rather than SQLite or logs.

## 6. Architecture and boundaries

```text
Rednow UI — local bundled assets
  project tree | editor | conversation | approvals | terminal | changes
                         |
                 typed commands/events
                         |
Thin Tauri adapter — windowing, capabilities, notifications, dialogs
                         |
rednow-core (Rust library; no Tauri/Velqu UI dependency)
  project & workspace service
  provider runtime supervisor
  process / PTY / dev-command supervisor
  Git / file / diff service
  permission and resource policy
  SQLite storage + bounded event stream
                         |
     Git | provider CLIs | shells | user dev servers

Optional later: Velqu-native UI -> its own thin host adapter -> same core
Optional later: session-scoped MCP bridge -> authorized core tools
```

### Keep modules coarse at first

```text
crates/rednow-core/
  project/   runtime/   process/   terminal/
  git/       files/     policy/    storage/   events/
apps/desktop/
  src-tauri/             # Thin desktop adapter
  ui/                    # Svelte interface
experiments/velqu-shell/  # Only if the comparison prototype is pursued
```

Do not start with microservices, a permanently running daemon, many tiny crates, or a dynamic plugin host. Extract modules into additional crates only when a real build/test/reuse boundary appears.

### Core data model

- **Project:** a repository or folder.
- **Workspace:** a directory assignment; optionally a Git worktree. Multiple conversations may share it.
- **Conversation:** user-visible history, not an implicit checkout allocation.
- **Run:** one agent execution with provider/session references and an explicit lifecycle.
- **Terminal / dev process:** managed child resources tied to a workspace.
- **Artifact:** a file, diff, screenshot, or reference; not necessarily copied into the database.
- **Approval:** a scoped decision tied to a run/tool/action, with expiry/revocation semantics.

Default to one writer run per workspace. Parallel write tasks should use separate worktrees or an explicit coordination policy. A worktree still runs under the user's OS identity unless another sandbox layer is actually enabled.

### Runtime adapter contract

Expose capabilities and a normalized event stream, not a provider-specific UI protocol. Needed concepts include availability/version, session creation/resume, prompt submission, text/tool/progress events, approval request/response, interrupt, exit status, and cleanup.

Keep provider-specific session IDs and approval semantics intact underneath the normalized model. Do not advertise a permission or resume feature that the selected provider adapter cannot enforce.

Use structured JSON protocols, not scraping ANSI terminal output. Record sequence numbers and stable run/event IDs; support idempotent replay. Batch UI updates, bound queues/scrollback, virtualize transcripts, and keep large binary/image payloads out of JSON event streams.

## 7. Preview is a separate architectural decision

Electron's Chromium CDP technique does not transfer unchanged to Tauri. Tauri uses WebView2 on Windows and WebKit-family engines on macOS/Linux; there is no single portable Chromium debugging contract.

### Staged approach

1. **First release:** supervise the approved dev command, show logs/status, and open the approved local URL in the external browser.
2. **Native-preview prototype:** test a separate zero-native-permission preview window/webview. Integrated child-webview layout must pass platform and security tests before adoption; Tauri 2's reviewed child/multi-webview builder APIs are gated behind `unstable`.
3. **Optional browser tools:** when agent screenshot/click/inspect tools are needed, use an explicitly enabled isolated browser session with a supported automation transport. Prefer no publicly reachable debugging endpoint. Do not attach to the user's ordinary browser profile or assume a Chromium instance is free in the memory budget.
4. **Canvas interaction later:** display cached screenshot cards while panning/zooming; activate at most one live preview in a docked/interactive position. Native webviews are not ordinary CSS-transformable canvas children.

**Critical Linux boundary:** Tauri documents that it cannot reliably distinguish iframe-originated IPC from window-originated IPC on Linux. Do not place arbitrary project pages inside an iframe in the privileged application UI. Keep untrusted preview content in a separate view/window with no granted application commands or use the external browser.

A native preview can be useful without portable browser automation. Treat viewing and agent automation as separate capabilities, with fallbacks.

## 8. Security and trust requirements

- Serve the main UI from bundled local assets with a restrictive CSP; avoid remotely hosted privileged application code.
- Enforce narrowly scoped commands/capabilities in the host. Tauri's reviewed documentation says custom `invoke_handler` commands are callable across app windows/webviews by default unless restricted through `AppManifest::commands` and permissions; merely omitting remote plugin permissions is insufficient. Test that preview-origin calls to every privileged command are denied. Validate payloads and canonicalized paths, including symlink behavior, at the core boundary.
- Treat repository configuration, hooks, dependency scripts, preview pages, and generated files as untrusted until the user grants the relevant action. Opening a folder must not execute it.
- Prefer explicit argument vectors for Git/provider process invocation; only enter a shell for an approved shell command.
- Scope environment inheritance; never copy the entire environment into previews, logs, or every child process without considering credentials.
- Keep copied secrets explicit, opt-in, destination-scoped, and revocable. No continuous `.env` synchronization by default.
- Enforce policy on Rednow-owned tools. External agents' native filesystem/shell tools also need their provider-supported permission/sandbox controls. Rednow's UI or working-directory assignment alone cannot confine them.
- Use process groups/jobs and bounded output; stop/interrupt must terminate the intended children without killing unrelated user processes.
- Keep diagnostics local/redacted by default; crash reporting and transcript upload require explicit consent.
- A future MCP gateway must authenticate/scoped-authorize each session/tool call. Do not expose an unauthenticated global filesystem/terminal server on localhost.
- Use independent implementation, assets, names, and branding; review all redistribution licenses. Reverse-engineering evidence is not a source-code license.

## 9. Resource policy: lightweight by design and measurement

### Default behavior

- One main resident webview, not one renderer per conversation/tab.
- Do not start a provider, terminal, dev server, preview browser, or tool bridge at launch.
- Lazy editor/terminal/language loading and bounded inactive-view retention.
- Virtualized file trees/transcripts; batched stream updates; bounded terminal scrollback.
- Watch active workspace scopes only, with coalescing and ignore rules.
- Cap concurrent runs/previews and expose resource state to the user.
- No multiplayer stack, cloud database, always-on localhost API, or bundled browser in the baseline.

### Benchmarks, not marketing comparisons

Measure release builds on the same host and workload. Report:

1. compressed installer and installed Rednow-owned files;
2. required OS/runtime dependencies separately, including whether already installed;
3. cold/warm launch to usable project UI;
4. idle CPU and whole-application process-tree memory;
5. editor, terminal, agent, and browser-preview incremental costs;
6. responsiveness under long transcripts, large files/trees, and sustained output;
7. child-process cleanup and resource recovery after closing a workspace.

On Linux use PSS where available to avoid summing shared-memory RSS twice; include webview helper processes. Report external agent/browser/dev-server cost both separately and in the total workflow. Use appropriate native metrics on other OSes rather than comparing them as identical values.

**Provisional goals, not observed results:** under 150 MiB total idle Linux app PSS and under 2 seconds warm launch on a recorded reference machine, with no running agent/dev-server child at idle. Validate or revise these after the initial release-build prototype. A feature-incomplete Velqu demo is not a fair performance win over a complete editing/terminal workload.

## 10. Delivery phases and acceptance gates

### Phase 0 — evidence-based stack decision

- Build a small Tauri local shell and a bounded Velqu sample against the same Rust event service.
- Exercise streaming transcript updates, a large file list, selection/clipboard, resizing, async wakeups, and process lifecycle.
- Tauri sample: one editable file, one PTY-backed terminal, and external dev-preview launch.
- Velqu sample: validate actual native editing/terminal-widget feasibility; clearly mark missing interactions instead of comparing unequal feature sets.
- Test Linux X11 and Wayland. Current development session is X11; that is not evidence of Wayland portability.
- Check IME/composition, accessibility, keyboard routing, text shaping, packaging/license readiness, and measured resource costs.

**Exit:** choose one production UI path with recorded measurements, missing features, and maintenance cost. Default recommendation is Tauri; no production commitment to dual UIs.

### Phase 1 — local workspace vertical slice

- Project picker/tree, lazy CodeMirror editor, save/dirty-state protection, Git status/two-way diff.
- On-demand Rust PTY + terminal; SQLite migrations and basic settings.
- Stable core commands/events and an executable/dependency health check. Do not assume a GUI-launched application's PATH matches an interactive shell; support explicit executable selection and explain missing tools without silently running shell startup scripts.

**Exit:** edit a real repository, run a command, inspect a diff, restart without losing metadata, and close without orphaned children. No paid model integration is required yet.

### Phase 2 — one reliable agent

- One provider adapter and version/capability negotiation.
- Structured streaming, stop/interrupt, supported resume, approvals, errors, and session persistence.
- Project/workspace assignment; optional worktree creation with explicit secret-file policy.
- One writer per workspace by default; tests for slow consumers, oversized output, and provider crash.

**Exit:** ask the agent to modify a real project, observe its activity, answer a permission request, interrupt/restart safely, and review the resulting diff. This is the first useful agent-studio release.

### Phase 3 — preview and review workflow

- User-approved dev profiles, lifecycle/logging, safe port-conflict handling, external preview.
- Separate native-preview feasibility test and optional isolated-browser tools.
- Screenshot/reference attachments, selected-file/line context, diff review, and explicit commit actions.
- Add a minimal session-scoped MCP bridge only when native agent tools cannot provide the required preview/workspace actions.

**Exit:** prompt -> edit -> run -> preview -> inspect -> review works end to end, with a documented fallback when embedding/automation is unavailable.

### Phase 4 — a lightweight spatial studio

- Storyboard cards for screenshots, notes, references, artifacts, and agent attempts.
- DOM/SVG pan/zoom, lazy image decoding, selection, persistence, and context handoff.
- Read-only reviewer runs and bounded parallel tasks in separate workspaces.
- Add language-server navigation/diagnostics if user demand establishes the need.

**Exit:** spatial organization helps a real workflow without requiring a full graphics editor or multiplying live browser instances.

### Phase 5 — expand only after measured need

- Additional provider adapters, optional MCP integrations, deeper IDE capabilities, or collaboration.
- Add Pixi/WebGPU only if a measured scene complexity requires it.
- Add Yjs only for a defined shared document model; keep local execution/secret state out of shared documents.
- Treat DOM-to-editable-design and source-code round-tripping as a separate fidelity project, not a small capture feature.

## 11. Useful Velqu improvements if the native path continues

1. **Typed host event/command boundary:** capability-checked actions, bounded background event channels, and wake-driven UI updates. Do not add an unrestricted JavaScript-to-Rust escape hatch.
2. **Text correctness:** undo/redo, IME/preedit, shaping/fallback/bidi, selection semantics, accessibility, and keyboard/focus tests before IDE promises.
3. **Large-list/transcript performance:** virtualization, selective invalidation, output batching, and input-latency measurements.
4. **Native component seam:** a way to host a purpose-built editor/terminal widget without emulating the full browser DOM.
5. **Native terminal investment:** use an established VT parser/model where appropriate, then implement/test the cell renderer and input behavior. Keep this separable from PTY spawning.
6. **Distribution maturity:** explicit license, platform CI, release artifacts, signing/update threat model, and app-level crash-recovery tests.

The Rust project/runtime/storage/policy core is the primary reusable investment between Rednow's possible frontends. Do not freeze speculative framework abstractions before the first working vertical slice.

## 12. Sources and confidence

- Velqu repository revision: https://github.com/ther12k/velqu-view/tree/8f6f87d54dc5b43c1e56795eb84d246e2749f887
- Official provider integration: https://learn.chatgpt.com/docs/app-server — stdio JSON-RPC lifecycle, streaming, approvals, schemas, and experimental capabilities.
- Official provider authentication: https://learn.chatgpt.com/docs/auth — documented local sign-in/API-key paths; not blanket permission to redistribute or repackage subscription access.
- Claude CLI integration: https://code.claude.com/docs/en/headless — print/JSON/streaming/session and permission behavior varies by CLI release.
- Claude native installation: https://code.claude.com/docs/en/setup — native executable does not itself invoke Node; installation routes have separate prerequisites.
- Claude SDK overview: https://code.claude.com/docs/en/agent-sdk/overview — SDK language/runtime integration and third-party authentication restrictions. Current guidance does not permit offering claude.ai login/rate limits through third-party products without prior approval.

### Velqu source anchors (immutable reviewed revision)

| Evidence | Source |
|---|---|
| Workspace, dependencies, license | [Cargo.toml:1–59](https://github.com/ther12k/velqu-view/blob/8f6f87d54dc5b43c1e56795eb84d246e2749f887/Cargo.toml#L1-L59) |
| CPU raster rendering | [painter.rs:22–64](https://github.com/ther12k/velqu-view/blob/8f6f87d54dc5b43c1e56795eb84d246e2749f887/crates/velqu-view/src/painter.rs#L22-L64) |
| Single-window shell ownership | [velqu-shell/lib.rs:290–350](https://github.com/ther12k/velqu-view/blob/8f6f87d54dc5b43c1e56795eb84d246e2749f887/crates/velqu-shell/src/lib.rs#L290-L350) |
| Bounded QuickJS and installed globals | [runtime.rs:207–254](https://github.com/ther12k/velqu-view/blob/8f6f87d54dc5b43c1e56795eb84d246e2749f887/crates/velqu-reactive/src/runtime.rs#L207-L254) |
| Reactive event boundary and deferred event sources | [velqu-view/lib.rs:2450–2493](https://github.com/ther12k/velqu-view/blob/8f6f87d54dc5b43c1e56795eb84d246e2749f887/crates/velqu-view/src/lib.rs#L2450-L2493) |
| String/selection editing primitives | [editor.rs:9–84](https://github.com/ther12k/velqu-view/blob/8f6f87d54dc5b43c1e56795eb84d246e2749f887/crates/velqu-view/src/editor.rs#L9-L84) |
| Text shaping/measurement limits | [text.rs:1–46](https://github.com/ther12k/velqu-view/blob/8f6f87d54dc5b43c1e56795eb84d246e2749f887/crates/velqu-view/src/text.rs#L1-L46) |
| Full-line control measurement and clipped output | [control.rs:342–375](https://github.com/ther12k/velqu-view/blob/8f6f87d54dc5b43c1e56795eb84d246e2749f887/crates/velqu-view/src/control.rs#L342-L375), [control.rs:514–529](https://github.com/ther12k/velqu-view/blob/8f6f87d54dc5b43c1e56795eb84d246e2749f887/crates/velqu-view/src/control.rs#L514-L529) |
| Ubuntu CI coverage | [ci.yml:17–78](https://github.com/ther12k/velqu-view/blob/8f6f87d54dc5b43c1e56795eb84d246e2749f887/.github/workflows/ci.yml#L17-L78) |

### Tauri and platform source anchors

- [Tauri capabilities / remote access](https://v2.tauri.app/security/capabilities/#remote-api-access): Linux/Android iframe-origin attribution limitation and custom app-command restrictions.
- [Tauri `Window::add_child`](https://docs.rs/tauri/latest/tauri/window/struct.Window.html#method.add_child): reviewed API is gated behind `unstable`.
- [Tauri `WebviewWindow`](https://docs.rs/tauri/latest/tauri/webview/struct.WebviewWindow.html): ordinary full-window webview path; not equivalent to child views in one window.
- [Wry `WebViewBuilder`](https://docs.rs/wry/latest/wry/struct.WebViewBuilder.html): child view and GTK integration platform caveats; direct native-child embedding is X11-only on Linux, with a separate GTK-container integration route for Wayland.
- [Tauri AppImage guidance](https://v2.tauri.app/distribute/appimage/): distribution/dependency baseline and GUI environment issues.
- [WebView2 distribution](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution): runtime installation/update responsibility.
- [WebView2 process model](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/process-model): controls and processes do not map one-to-one.
- [WebView2 CDP support](https://learn.microsoft.com/en-us/microsoft-edge/webview2/how-to/chromium-devtools-protocol): Windows capability, not a cross-WebKit automation contract.
- [CSP `frame-ancestors`](https://www.w3.org/TR/CSP3/#directive-frame-ancestors): target pages can prevent iframe embedding; CORS is not an override.
- [RFC 8252](https://www.rfc-editor.org/rfc/rfc8252): native-application OAuth patterns.
- [WebKit licensing](https://webkit.org/licensing-webkit/): engine/dependency compliance is separate from Tauri/Wry's own license.

### Selected Wonder evidence behind corrections

These are local static-research artifacts, not product implementation code:

- `/tmp/re/wonder/asar/dist-electron/main.js:9`: production hosted app URL and environment selector `bs()`.
- `/tmp/re/wonder/asar/dist-electron/main.js:15`: `Q_e` accepts different conversation-home kinds.
- `/tmp/re/wonder/asar/dist-electron/main.js:286`: supplied Codex binary launched with `app-server`.
- `/tmp/re/wonder/asar/dist-electron/main.js:3534`: default `filesToCopy:[]` and `secretFilesAnswered:!1`.
- `/tmp/re/wonder/asar/dist-electron/main.js:3541`: selected/admitted secret-file copying and remembered settings.

**Confidence labels:** repository and document observations are static evidence; architecture and resource policies are recommendations; performance outcomes and cross-platform acceptance remain untested. The local workspace now contains this plan only, not an implemented Rednow application. No changes were made to the Velqu repository.

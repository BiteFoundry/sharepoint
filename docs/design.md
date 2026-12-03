# `sharepoint` Engineering Design

This document describes the architecture, verified runtime invariants, design tradeoffs, explicit non-goals, security model, and terminal compatibility contract of `@bitefoundry/sharepoint` (`BiteFoundry/sharepoint`).

---

## 1. Architecture Overview

`@bitefoundry/sharepoint` compiles into a single native binary (`sharepoint`, also launched as `bitefoundry-onedrive`) that shares one authentication layer, one Microsoft Graph client, one bundled SQLite WAL + FTS5 local cache, and one adaptive real-time sync engine across four user and agent interfaces: interactive 3-pane TUI, scriptable CLI, local Axum HTTP JSON API (`127.0.0.1:8790`), and stdio MCP server.

```mermaid
flowchart LR
    subgraph Auth["Auth & Credentials (src/auth/)"]
        KR["OS Keychain (keyring)<br/>+ atomic 0600 credentials.json"]
        EXT["External Token Brokers<br/>SHAREPOINT_ACCESS_TOKEN /<br/>TOKEN_FILE / REFRESH_CMD"]
        OAUTH["OAuth 2.0 PKCE / Device Code /<br/>Client Credentials"]
        M365["Shared M365 Bootstrap<br/>(optional teams-cli session)"]
    end

    subgraph Cloud["Microsoft Cloud"]
        GRAPH["Microsoft Graph v1.0<br/>(Sites, Drives, DriveItems,<br/>Versions, Lists, Delta, Upload Sessions)"]
        SIO["Socket.IO v4 Push<br/>(/root/subscriptions/socketIo)"]
    end

    subgraph Core["Local Core (Single Dual-Persona Binary)"]
        HTTP["reqwest + rustls<br/>(OS + Mozilla Roots /<br/>SHAREPOINT_EXTRA_CA_PEM)"]
        SYNC["Adaptive Sync Engine (src/sync.rs)<br/>Socket.IO Push + Delta Catch-Up +<br/>Site/Library Discovery / IPC Daemon"]
        DB["SQLite WAL + 4-Reader Pool<br/>FTS5 trigram/unicode61 + LIKE fallback<br/>sync_cursors & download baselines"]
    end

    subgraph Surfaces["4-in-1 Interfaces (sharepoint / bitefoundry-onedrive)"]
        TUI["3-Pane Minimal-Chrome TUI<br/>(src/tui.rs, src/ui/)<br/>Ratatui 0.30 + bitefoundry-tui-chrome"]
        CLI["Scriptable CLI (src/cli/)<br/>--json / -p --print / --pager"]
        API["Local HTTP JSON API (src/serve.rs)<br/>Axum 0.8 on 127.0.0.1:8790"]
        MCP["MCP Server (src/mcp/)<br/>stdio JSON-RPC 2.0 (20 tools)"]
    end

    KR --> HTTP
    EXT --> HTTP
    OAUTH --> KR
    M365 --> KR
    HTTP <--> GRAPH
    HTTP <--> SIO
    HTTP <--> SYNC
    SYNC <--> DB
    DB <--> TUI
    DB <--> CLI
    DB <--> API
    DB <--> MCP
    SYNC --> TUI
    SYNC --> API
```

---

## 2. Measured Footprint & Performance Characteristics

All claims below separate **code-verified invariants** (enforced by automated tests) from **reproducible local measurements** (no fabricated benchmark numbers).

### Verified Runtime & Rendering Invariants

- **Zero-wakeup idle loop (`0.0%` steady-state idle UI CPU)**:
  - Terminal input is read on a dedicated OS-blocking `EventReader` (`bitefoundry_tui_chrome::EventReader`, `src/tui.rs`) feeding an `mpsc` channel instead of polling crossterm on a fixed timer.
  - `next_ui_deadline(app, ui, now)` returns `None` whenever no sync/task spinner (`SPINNER_TICK_INTERVAL`), toast expiry, or `which-key` leader timeout (`WHICH_KEY_TIMEOUT`) is active, allowing `tokio::select!` to block via `std::future::pending::<()>().await` with zero periodic wakeups until the next input or sync event. Verified by `tui::tests::next_ui_deadline_returns_none_when_idle_and_earliest_when_active`.
- **Bounded active-item preview cache**:
  - `src/ui/app/cache.rs` and `src/ui/app/state.rs` retain only the single active text preview (`text_previews: Option<(String, String)>`) keyed by `(drive_id, item_id)` and content revision (`e_tag`/`c_tag`) with a monotonic `text_preview_gen` counter for `O(1)` markup cache invalidation. Switching selection immediately drops the prior item's preview buffer.
  - Raw image bytes are bounded in `raw_image_bytes` (`VecDeque<(String, Arc<[u8]>)>`) by both `MAX_RAW_IMAGE_ENTRIES = 8` and `img_preview::MAX_IMAGE_CACHE_BYTES` via LRU eviction (`cache_raw_image`), while `inflight_raw_images` deduplicates concurrent inline and modal downloads for the same item revision.
  - Local HTML serving (`NativeHtmlServer`) is initialized lazily (`0 MB` idle until `H` is pressed on an HTML file) and shut down cleanly on TUI exit.
- **Bounded frame pacing & allocation-free layout invalidation**:
  - `FramePacer` (`bitefoundry_tui_chrome::FramePacer`) paces rendering while dual-bounded event draining (`BATCH_EVENT_CAP = 4096`, `BATCH_TIME_CAP = 16ms`) coalesces `MouseEventKind::Moved` storms (`coalesce_pushed_event`) and stops draining immediately when a click, scroll, resize, or layout transition invalidates the hitmap.
  - `LayoutSnapshot` is `Copy` (statically checked via `assert_copy::<LayoutSnapshot>()` in `tui::tests::layout_snapshot_is_copy_and_detects_layout_changes`), so per-event layout invalidation performs zero heap allocations.
  - Terminal writes are assembled in a 64 KiB `BufWriter` (`TERMINAL_WRITE_BUFFER`) and flushed once per frame.
- **Minimal CLI runtime overhead**:
  - `try_fast_help_or_version()` in `src/cli/args.rs` serves `-V` / `--version` before constructing a Tokio runtime or installing a TLS crypto provider.
  - `needs_multi_thread_runtime()` in `src/main.rs` selects `tokio::runtime::Builder::new_current_thread()` for one-shot CLI commands (`ls`, `info`, `cat`, `upload`, `download`, `search`, etc.) and spawns a multi-thread runtime only for long-lived interactive or server modes (`tui`, `serve`, `mcp`, `daemon run`).

### Reproducible Local Measurement Commands

```sh
# 1. Verify zero-wakeup idle deadline, Copy LayoutSnapshot, and mouse coalescing invariants
cargo nextest run --all-targets -E 'test(next_ui_deadline) | test(layout_snapshot) | test(coalesces_burst)'

# 2. Measure stripped release binary size (opt-level="s", lto="fat", codegen-units=1, panic="abort")
cargo build --release --locked
ls -lh target/release/sharepoint   # or: (Get-Item target\release\sharepoint.exe).Length

# 3. Observe steady-state idle CPU & RSS of the TUI
# Launch `sharepoint` (or `bitefoundry-onedrive`), let initial sync settle (~5s), then inspect
# with `ps -o pid,%cpu,rss,comm -p "$(pgrep -n sharepoint)"` or `Get-Process sharepoint`.
```

---

## 3. Core Design Tradeoffs

| Decision | Chosen Design | Alternative Rejected | Rationale |
| --- | --- | --- | --- |
| **Dual-persona single binary** | One native executable (`sharepoint` / `bitefoundry-onedrive`) selects its default workspace persona from `argv[0]` (`Persona::detect_from` in `src/config.rs`), `SHAREPOINT_PERSONA`, or `tui --persona` | Two separate crates/binaries with duplicated Graph, auth, and cache layers | Shares one credential store, one SQLite cache, one sync daemon, and one release archive/npm package while keeping personal OneDrive and SharePoint site workflows one command apart. |
| **Streaming chunked upload & download** | Files `< 4 MiB` (`SIMPLE_UPLOAD_MAX_BYTES`) without conditional preconditions use single-request `PUT .../content`; files `>= 4 MiB` or conditional replacements (`--item-id` + `--if-match`) stream via resumable upload sessions (`POST .../createUploadSession`) in `3.2 MiB` chunks (`10 * 320 KiB`, aligned to Graph's `320 KiB` granularity). Downloads stream directly to disk and record `local_download_baselines` (`e_tag`/`c_tag`). | Buffering whole files in RAM or using simple `PUT` for all uploads | Keeps memory bounded on large binaries, satisfies Graph's `4 MiB` upload threshold and `320 KiB` chunk alignment, and enables ETag-checked safe overwrites at any file size. |
| **Embedded SQLite WAL metadata cache** | Bundled `rusqlite` in WAL mode (`PRAGMA journal_mode = WAL`, `synchronous = NORMAL`, `mmap_size = 64 MiB`, `cache_size = -8000` writer / `-4000` readers) with a 4-reader connection pool (`MAX_READER_POOL_SIZE = 4`), `FTS5` `trigram` (fallback `unicode61`) + `LIKE` hybrid search, persisted `sync_cursors`, and `local_download_baselines` (`src/storage/db.rs`) | External search daemon or online-only Graph queries | Zero-dependency single binary, instant `--offline` / `--cached` reads, concurrent TUI reads without blocking background sync writes, and accurate CJK/Korean substring matching. |
| **Socket.IO push + delta fallback** | Direct Socket.IO v4 WebSocket push for the active drive paired with per-drive `driveItem: delta` catch-up, HTTP `410 Gone` resync, quiet background site/library discovery, and automatic delta polling fallback when WebSockets are blocked (`src/sync.rs`) | Fixed-interval full-folder polling on every library | Near-instant file updates on active libraries while bounding Graph API quota usage and gracefully surviving corporate proxies that block WebSocket upgrades. |
| **Crash & binary size profile** | Release builds enable `panic = "abort"`, `opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `strip = "symbols"`, paired with `TerminalGuard` + `install_panic_hook()` calling `restore_terminal_best_effort()`, keyboard enhancement pop, and Kitty graphics deletion (`src/tui.rs`) | `panic = "unwind"` with large unwind tables | Smaller static binary without leaving the user's terminal stuck in raw mode, alternate screen, or mouse-capture mode on a panic. |
| **Single `SHAREPOINT_ACTIONS` registry** | Static `SHAREPOINT_ACTION_DESCRIPTORS` (`src/ui/action/registry.rs`) drives `?` Help, docked `which-key` leader popups (`g`, `y`), scoped footer hints, and Command Palette; verified against `README.md` by `tests/docs_sync.rs` | Separate hand-maintained keymaps, help text, and README tables | Prevents keybinding and documentation drift across TUI overlays and docs. |

---

## 4. Explicit Non-Goals

- **No WYSIWYG Office editor**: `sharepoint` previews text, Markdown, YAML, JSON, HTML, images, metadata, and version history in the terminal, but does not render or co-edit proprietary binary `.docx`, `.xlsx`, or `.pptx` layouts.
- **No continuous local filesystem mirror / FUSE mount**: `sharepoint` does not replace the OS OneDrive sync folder or mount remote libraries as a virtual filesystem. Downloads and uploads are explicit, scriptable, and ETag-checked.
- **No silent background auto-updater**: `sharepoint` never replaces its own binary automatically on startup; upgrades happen only when the user explicitly runs `sharepoint update` (with SHA-256 verification) or upgrades through their package manager (`brew`, `npm`, `cargo-binstall`).
- **No telemetry or usage analytics**: No analytics SDKs, crash-report uploads, or phone-home beacons exist anywhere in the codebase.

---

## 5. Security & Privacy Model

- **Zero telemetry & redirect token isolation**:
  - Outbound network connections target only Microsoft Entra ID / Microsoft Graph / OneDrive / SharePoint endpoints (plus GitHub Releases exclusively when the user invokes `sharepoint update`).
  - File downloads strip the Bearer `Authorization` header before following pre-authenticated storage redirect URLs (`@microsoft.graph.downloadUrl`).
- **Credential storage & corporate TLS (`src/auth/`, `src/net.rs`)**:
  - OAuth tokens are stored in the native OS keychain via `keyring` (Windows Credential Manager, macOS Keychain, Linux Secret Service with an `800ms` D-Bus timeout guard), with atomic `0600` file fallback (`credentials.json`).
  - Supports external token brokers (`SHAREPOINT_ACCESS_TOKEN`, `SHAREPOINT_TOKEN_FILE`, `SHAREPOINT_TOKEN_REFRESH_CMD`), keyring opt-out (`SHAREPOINT_DISABLE_KEYRING=1`), and optional shared `teams-cli` Microsoft 365 session bootstrap (`SHAREPOINT_SHARE_M365_AUTH`).
  - TLS trusts OS native root certificates plus bundled Mozilla roots, and supports corporate TLS-inspecting proxies via `SHAREPOINT_EXTRA_CA_PEM` (alias `ONEDRIVE_EXTRA_CA_PEM`), `SSL_CERT_FILE`, and `NODE_EXTRA_CA_CERTS`.
- **Hardened local HTTP JSON API (`sharepoint serve`, default `127.0.0.1:8790`)**:
  - Binds to loopback `127.0.0.1:8790` (`config::DEFAULT_SERVE_PORT`) by default. Non-loopback `--bind` strictly requires `--api-key`; `--allow-keyless` is rejected on non-loopback binds.
  - Every `/v1` route requires `Authorization: Bearer <key>` by default; when `--api-key` is omitted on loopback, a random per-process key is generated and printed once to `stderr`.
  - Enforces a `Host` header DNS-rebinding guard (`403` on every route including `/health`; reverse-proxy names must be explicitly allowlisted via `--allowed-host`) and exact-match CORS (`loopback` origins plus explicit `--cors-origin`).
  - In `--allow-keyless` mode, server-side filesystem paths (`local_path` uploads and `dir` downloads) return `403` unless `--allow-local-paths` is explicitly set.
- **Intentional destructive friction & optimistic concurrency**:
  - Irreversible remote actions require explicit confirmation on every surface: TUI item deletion (`x` / `Del`) and remote file overwrite on upload open a `ConfirmFriction::DestructiveUppercaseY` modal (`src/ui/overlays/confirm.rs`, `src/ui/action/mutations.rs`) displaying blast-radius rows where `Enter` and lowercase `y` are ignored and only `Shift+Y` (or Korean `Shift+ㅛ`) dispatches the mutation.
  - MCP `delete_item` rejects any call lacking literal JSON boolean `"confirm": true` before contacting Graph; CLI `rm --json` requires `--yes`.
  - Conditional file uploads (`upload --item-id --if-match` / MCP `upload_file` `if_match`) and SharePoint List updates (`lists set-field --if-match` / MCP `update_list_item_field` `if_match`) enforce Graph ETag preconditions (`412 Precondition Failed` on stale ETags).
- **Supply-chain & CI hardening**:
  - `#![cfg_attr(not(test), deny(clippy::unwrap_used))]` is enforced on library and binary crate roots.
  - Release binaries are built with `cargo auditable` (`cargo auditable build` / `cargo auditable zigbuild` targeting Linux GLIBC `<= 2.28`, smoke-tested on AlmaLinux 8) to embed dependency SBOM metadata, and published with GitHub SLSA Build Provenance (`actions/attest-build-provenance`), `SHA256SUMS.txt`, and npm Trusted Publishing (`--provenance`).
  - Dependencies are checked with `cargo deny` (`advisories`, `licenses`, `sources`) and `cargo machete`.
  - Every GitHub Action in `.github/workflows/` is pinned to a full 40-character commit SHA with minimal `permissions`, enforced by `actionlint`, `pinact`, and `zizmor` (`persona: "pedantic"`).

---

## 6. Terminal Compatibility Contract

- **Theme & 4-tier color degradation**:
  - Resolution precedence: `NO_COLOR` (non-empty) > `--theme <name>` > persisted `config.theme_name` > `ThemePreset::Auto` (OSC 11 background luminance and terminal color-tier detection via `bitefoundry-theme`).
  - Quantizes cleanly across **TrueColor (24-bit)** → **ANSI 256** → **ANSI 16** → **`NO_COLOR`**, attaching SharePoint Teal `SHAREPOINT_BRAND` (`#038387` light / `#2DD4BF` dark) on neutral presets while preserving full colored palettes verbatim.
- **Synchronized frames (DEC Mode 2026)**:
  - Every TUI frame wraps terminal writes in `SyncGuard::begin()` (`CSI ? 2026 h` … `CSI ? 2026 l`) with RAII drop restoration to prevent partial-frame tearing on modern emulators while degrading cleanly where unsupported.
- **Pure ASCII & non-interactive print modes**:
  - `--no-nerd-fonts`, `BITEFOUNDRY_ASCII=1`, or `TERM=dumb` switches `IconSet` to pure 7-bit ASCII glyphs.
  - `sharepoint info -p` / `sharepoint cat -p` (`--print`) and `--pager` render styled ANSI output outside alternate-screen raw mode (respecting `NO_COLOR=1`).
- **Inline & fullscreen terminal graphics**:
  - Active capability probing (`150ms` budget before alternate screen / mouse capture) degrades across **Kitty** → **iTerm2 (`OSC 1337`)** → **Sixel (`DCS q`)** → **24-bit Unicode Half-Blocks (`▀`)**.
  - `PixelLayerTracker` enforces overlay Z-order guards (suppressing inline pixels under modals), reserves the bottom status row against Sixel scroll overflow, and marks erased cell rects with `CellDiffOption::AlwaysUpdate` for partial repainting without full-screen flicker.
- **Windows ConPTY & European AltGr safety**:
  - `bitefoundry_tui_chrome::TerminalGuard` snapshots and restores the original Windows console mode (preventing QuickEdit freezes) across enter, exit, and panic. On Windows resize, `EventReader` pauses while refreshing cell pixel size and restores ConPTY mouse capture before resuming.
  - `is_actionable_key` filters duplicate `KeyEventKind::Release` events emitted by Windows ConPTY.
  - `printable_text_char` preserves Windows European AltGr symbols (`@`, `€`, `\`, `{`, `}`, `[`, `]`) in text inputs.
  - VT SGR mouse reporting (`bitefoundry-tui-mouse`) provides consistent hover, drag, wheel, and click behavior across Windows Terminal, ConPTY, and Unix terminals.
- **Korean 2-beolsik IME normalization**:
  - In command modes, `which-key` leader chords (`g`, `y`), and destructive confirmation modals (`Shift+ㅛ` → `Shift+Y`), Hangul 2-beolsik jamo are normalized to their physical QWERTY keystrokes (`src/ui/event.rs`, `src/ui/overlays/confirm.rs`), while text-input overlays (`Search`, `CommandPalette`, `FilePicker`, `QuickInput`, `ThemePicker` filter, `HtmlPreview` inputs) pass Korean input through unmodified.

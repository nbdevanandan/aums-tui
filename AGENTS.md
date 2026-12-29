# AGENTS.md — aums-cli

Rust CLI & 3-line inline interactive TUI for Amrita University AUMS (CAS + Sakai).

## Goals
- Attendance tracking (`aums a` / `aums attendance`, or Attendance tab in TUI)
- Pending assignments segregated into **Pending**, **Late OK** (overdue but late submission allowed), and **Overdue** (closed), with **time to submit**
- Login with OS keyring credential storage (`keyring` crate) + cached session cookies (`session.json`, `0600`) so the user is never prompted for a password on subsequent runs
- Interactive **3-line inline TUI** (`ratatui` `Viewport::Inline(3)`) below the cursor
- Standard CLI UX:
  - `aums` -> assignments (3-line inline TUI in TTY, or table with `--plain`/`--json`)
  - `aums a` / `aums attendance` -> attendance info
  - `aums -h` / `aums --help` -> help
  - `aums login`, `aums logout`, `aums courses`, `aums doctor`
- Handle AUMS quirks: CAS login retries with fresh cookie jar, `ErrMultipleWindow` (`windowname` + `?task=off`), `authorized_token` JS cookie extraction, `/portal/login` Sakai iframe settlement (`SAKAI2SESSIONID`), per-site `/direct/site/<id>.json` resolution, concurrent tool-page scraping for submission status, GET/HEAD connection-reset retries, and transparent portal-expiry re-login.

## Progress Log
- [x] Initialized `aums-cli` git repo and Cargo workspace (`Cargo.toml`, `.gitignore`)
- [x] Implemented `src/config.rs` (XDG dirs, TOML config, OS keyring via `keyring`, `0600` session/site/tool_url/status caches)
- [x] Implemented `src/models.rs` (assignments, `AssignmentBucket` segregation: `Pending` / `LateAllowed` / `Overdue`, `time_to_submit`, filtering)
- [x] Implemented `src/attendance.rs` (exact `Frac` rational math, `can_miss` / `must_attend`, HTML form & table parser)
- [x] Implemented `src/client.rs` (async `AumsClient` with CAS retries, `ErrMultipleWindow`, `authorized_token`, `/portal/login`, concurrent submission status scraping, attendance with `PortalExpired` detection)
- [x] Implemented `src/render.rs` (CLI table & JSON renderers)
- [x] Implemented `src/tui.rs` (3-line inline interactive Ratatui TUI with `Viewport::Inline(3)`)
- [x] Implemented `src/main.rs` (`clap` CLI with `aums`, `aums a` / `attendance`, `login`, `logout`, `courses`, `doctor`)
- [x] Added `README.md` and unit tests (`cargo test` — 4/4 passing, `cargo clippy -- -D warnings` — 0 warnings, `cargo build --release` — clean)
- [x] Polished 3-line inline TUI with minimal icons & contextual controls, trimmed Cargo dependencies, and refactored to idiomatic Rust 2024 (`let`-chains, `AssignmentFilter`, shared `fetch_assignments_enriched`)
- [x] Upgraded TUI to `fzf`-style 9-line inline drawer (`Viewport::Inline(9)`) with transparent background (`Color::Reset`), selection highlight bar, natural phrases (`can miss N classes`, `due in ...`), and overall attendance margin (`overall_summary`)
- [x] Added `--notify` (`notify-send`), `aums schedule`, and TUI `s` keybind for daily notification scheduling
- [x] Added Amrita campus auto-detection from roll number prefix (`AM`/`CB`/`BL`/`CH`/`KH`/`AV`) + `c` keybind / `--campus` override, and routed `-v` TUI logs to `~/.local/state/aums-cli/aums.log`

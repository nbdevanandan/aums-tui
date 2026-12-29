# AGENTS.md — aums-cli Engineering Guide

Fast Rust CLI and `fzf`-style inline TUI for Amrita University AUMS (CAS + Sakai).
Edition: **Rust 2024**. Binary name: **`aums`**.

## Quick Commands
```bash
cargo clippy --all-targets -- -D warnings   # Lint (must pass with 0 warnings)
cargo test                                  # Unit tests
cargo build --release                       # Optimized binary at target/release/aums
cp target/release/aums ~/.local/bin/aums    # Install locally
```

## Architecture
| File | Responsibility |
| --- | --- |
| `src/main.rs` | `clap` CLI entrypoint, subcommands (`assignments`, `attendance`/`a`, `marks`/`m`, `grades`/`g`, `courses`/`c`, `login`, `logout`, `doctor`, `schedule`), and `-v` log routing (`~/.local/state/aums-cli/aums.log` in TUI mode, `stderr` otherwise). |
| `src/tui.rs` | `ratatui` `Viewport::Inline(9)` drawer with transparent background (`Color::Reset`), `fzf`-style selection bar (`Color::Indexed(236)`), 7 tabs (`Pending`, `Late OK`, `Overdue`, `Attendance`, `Schedule`, `Marks`, `Grades`), compact tab fallback on narrow terminals, and inline prompts for login/campus/schedule. |
| `src/client.rs` | Async `AumsClient` (`reqwest` + `reqwest_cookie_store`), CAS login with retries, Sakai session settlement, concurrent submission-status scraping, and attendance/marks/grades fetching for the current semester. |
| `src/models.rs` | `Site`, `Assignment`, `AssignmentBucket` (`Pending`, `LateAllowed`, `Overdue`, `Submitted`, `Closed`), `time_to_submit`, and `AssignmentFilter`. |
| `src/attendance.rs` | `AttendanceRecord`, exact `Frac` rational math (`can_miss`, `must_attend`, `overall_summary`), and HTML form/table parsers (`scraper`). |
| `src/grades.rs` | Current-semester marks matrix and grades/GPA reports (`MarksReport`, `GradesReport`) with AUMS form/table parsers and tests. |
| `src/config.rs` | XDG dirs, TOML config, campus auto-detection (`AM`/`CB`/`BL`/`CH`/`KH`/`AV`), OS keyring (`keyring` crate + `AUMS_PASSWORD` env fallback), and `0600` JSON caches. |
| `src/render.rs` | Plain table & JSON CLI output (assignments, attendance, marks, grades), plus `notify-send` desktop notifications (`notify_assignments`, `notify_attendance`). |
| `src/schedule.rs` | `systemd --user` timer (`aums-notify.timer` / `aums-notify.service`) management with silenced `stdout`/`stderr` so TUI rendering is never corrupted. |

## Engineering Invariants
1. **Never write to `stderr` while TUI is active**: Any subprocess (e.g. `systemctl`) called from TUI paths must silence `stdout`/`stderr` or capture `.output()`. Tracing logs in TUI mode go to `~/.local/state/aums-cli/aums.log`.
2. **Preserve terminal transparency**: Keep `BG_TRANSPARENT = Color::Reset` for the TUI backdrop; only highlight the active `▸` row.
3. **Never prompt unnecessarily**: Reuse `~/.cache/aums-cli/session.json` first, then silently re-login using the OS keyring password (`keyring_get_password`). Only prompt if both are missing.
4. **Exact attendance math**: Always use `Frac` (never `f64`) for `can_miss`, `must_attend`, and `overall_summary`, and exclude `IAM` rows (`!rec.counted()`).
5. **Modern Rust 2024**: Use `let`-chains, `let ... else`, `OnceLock`, and keep `clippy --all-targets -- -D warnings` clean.

## AUMS & Sakai Quirks Handled in `src/client.rs`
- **CAS login instability**: `login_with_retries` retries up to 3 times with a fresh cookie jar and backoff; aborts immediately on DNS failure.
- **`ErrMultipleWindow`**: Sets `windowname=aums-cli` cookie and hits `service_url?task=off`.
- **`authorized_token`**: Extracted via regex from dashboard HTML and mirrored into the cookie jar.
- **Sakai `SAKAI2SESSIONID`**: Must `GET /portal/login` after CAS login; otherwise `/direct/*` returns empty anonymous collections.
- **Missing current-semester sites**: `/direct/site.json` omits current courses, so `resolve_sites` fetches `/direct/site/<id>.json` and caches in `sites.json`.
- **Hidden submission status**: `/direct/assignment/my.json` hides student submission state, so `apply_submission_statuses` scrapes each course's Assignments tool page concurrently (max 3) and caches `tool_urls.json` + `submission_statuses.json`.
- **Connection resets**: `request_with_retry` retries `GET`/`HEAD` up to 3 times; never retries `POST`.
- **Portal expiry on attendance**: `get_attendance` detects missing `htmlPageTopContainer_selectSem` and returns `AumsError::PortalExpired` so callers can re-login transparently.
- **Current-semester marks/grades**: AUMS student marks (`ViewPublishedMark.jsp`) and grades (`StudentPerformanceWithSurvey.jsp`) are portal JSPs, not Sakai `/direct/gbng` (instructor-only). The marks selector stops at the current term (grades lists future terms too), so the current semester is the highest marks option; `0.0` placeholder CGPA and blank SGPA are treated as absent.

## Available Sakai Endpoints for Future Features
Verified on `aumsam.amrita.edu/direct/describe`:
- `/direct/announcement/describe` — Course announcements
- `/direct/gbng/describe` — Gradebook Next Gen (instructor-only; student marks/grades use AUMS portal JSPs)
- `/direct/sam_pub/describe` — Samigo online quizzes & tests
- `/direct/calendar/describe` — Calendar events & deadlines
- `/direct/content/describe` — Course resources / lecture slides
- `/opac/biblio/opacSearch?searchYN=N` — Library OPAC search

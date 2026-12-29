# aums-cli

Fast Rust CLI & 3-line inline interactive TUI for Amrita University AUMS (CAS + Sakai).

## Features
- **3-line inline TUI** (`ratatui` `Viewport::Inline(3)`): renders directly below the cursor without taking over the screen.
- **Assignment segregation**: `Pending`, `Late OK` (past due, late submission still allowed), and `Overdue` (closed), with exact time-to-submit countdowns.
- **Attendance tracking**: `can miss N` / `must attend N` margins using exact rational math, ignoring `IAM` rows.
- **Remembered login**: stores password in the OS keyring (`keyring` crate) and caches session cookies (`0600`) in `~/.cache/aums-cli/session.json`. Automatically re-logins silently when sessions expire.
- **AUMS quirk handling**: CAS login retries with fresh cookie jar, `ErrMultipleWindow` (`windowname` + `?task=off`), `authorized_token` JS cookie extraction, `/portal/login` Sakai iframe settlement, concurrent course tool-page status scraping, and portal-expiry auto-relogin.

## Usage

```bash
aums                 # Pending/Late/Overdue assignments (3-line inline TUI in TTY)
aums a               # Attendance info (or `aums attendance`)
aums -h              # Help
aums --plain         # Plain table output instead of TUI
aums --json          # JSON output
aums login           # Log in and save credentials in OS keyring
aums logout          # Clear cached session (--forget-password to also clear keyring)
aums courses         # List courses and assignment counts
aums doctor          # Check config, OS keyring, and session status
```

## Build & Install

```bash
cargo install --path .
```

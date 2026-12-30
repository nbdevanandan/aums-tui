# aums-tui

Fast Rust CLI and 9-line inline interactive TUI for Amrita University AUMS (CAS + Sakai).

## Features

- **9-line inline TUI** (`ratatui` `Viewport::Inline(9)`): renders directly below the cursor without taking over the screen.
- **Assignment tracking**: `Pending`, `Late OK` (past due, late submission still allowed), and `Overdue` (closed), with exact time-to-submit countdowns.
- **Attendance tracking**: current and previous semesters with `can miss N` / `must attend N` margins using exact rational math, ignoring `IAM` rows.
- **Marks and grades**: current-semester published marks matrix, plus current and previous semester grades with SGPA/CGPA (when available), in CLI tables/JSON and TUI tabs.
- **Course overview**: list current courses with assignment counts.
- **Remembered login**: stores password in the OS keyring (`keyring` crate) and caches session cookies (`0600`) in `~/.cache/aums-cli/session.json`. Automatically re-logins silently when sessions expire.
- **Daily notifications**: manage a systemd user timer for assignment and attendance notifications at 17:30 IST.
- **Diagnostics**: check configuration, keyring, cached session, and AUMS connectivity.
- **AUMS quirk handling**: CAS login retries with fresh cookie jar, `ErrMultipleWindow` (`windowname` + `?task=off`), `authorized_token` JS cookie extraction, `/portal/login` Sakai iframe settlement, concurrent course tool-page status scraping, and portal-expiry auto-relogin.

## Usage

```bash
aums                        # Pending, late-allowed, and overdue assignments (TUI in a TTY)
aums assignments             # Same as default [alias: as]
aums attendance              # Attendance and how many classes you can miss [alias: a]
aums attendance -s 4         # Attendance for a specific/previous semester
aums marks                   # Current-semester published marks [alias: m]
aums grades                  # Current-semester grades and GPA [alias: g]
aums grades -s 4             # Grades and GPA for a specific/previous semester
aums courses                 # Courses and assignment counts [alias: c]
aums login                   # Log in, save keyring credentials, and cache session
aums logout                  # Clear cached session; --forget-password also removes keyring password
aums doctor                  # Check configuration, keyring, session, and AUMS connectivity
aums schedule status         # Show daily notification timer status
aums schedule enable         # Enable daily notification timers
aums schedule disable        # Disable and remove daily notification timers
aums --plain                 # Print table output instead of the TUI
aums --json                  # Output JSON instead of TUI/table
aums --config ./config.toml  # Use a specific config file
aums --reuse-only            # Reuse cached session; never log in
aums --notify                # Send a desktop notification (via notify-send)
aums -v                      # Enable verbose debug logging
aums -h                      # Print command help
```

`--plain`, `--json`, `--config`, `--reuse-only`, `--notify`, and `-v` are global options and can be used with subcommands. In non-interactive output contexts, the CLI prints tables unless `--json` is selected. In the TUI, press `s` on the Attendance or Grades tab to open the semester picker with available semesters, or use `[` / `]` to step to the previous/next semester.

## Build & Install

```bash
cargo install --path .
```

Licensed under the GNU General Public License v3.0 or later. See [LICENSE](LICENSE).

Tagged versions are built for Linux x86_64, macOS arm64, and Windows x86_64. Download the matching archive and checksum file from the repository's GitHub Releases page.

## Arch Linux

The `aums-tui-bin` AUR recipe is maintained in [`packaging/aur/aums-tui-bin`](packaging/aur/aums-tui-bin). The AUR sync workflow publishes it after a GitHub Release once the repository has an `AUR_SSH_PRIVATE_KEY` secret. Until then, the workflow skips the push; after adding the secret, run it manually with the release tag to publish the initial package.

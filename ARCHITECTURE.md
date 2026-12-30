# Architecture

ZebiDrive is organized as a Cargo workspace separating cross-platform sync logic from Linux desktop integrations:

- `crates/zebidrive-api` — Google Drive API v3 HTTP client and OAuth 2.0 PKCE flow.
- `crates/zebidrive-core` — SQLite state database, transfer queue, hashing, and conflict resolution rules.
- `crates/zebidrive-daemon` — Background service (`zebidrived`) managing file watching (`inotify`), Delta Sync, and local IPC.
- `crates/zebidrive-cli` — Command-line client (`zebidrive`) for controlling and inspecting `zebidrived`.
- `crates/zebidrive-ui` — Native desktop UI and System Tray integration.
- `integrations/systemd` — User-level `systemd --user` service unit.
- `integrations/desktop` — Linux `.desktop` entry and SVG icons.
- `integrations/nautilus` — File manager emblems and context menu actions.

## Cross-Platform Boundary
`zebidrive-api` and `zebidrive-core` remain cross-platform so core logic and unit tests run on both Windows and Linux. OS-specific crates (keyring, D-Bus, FUSE3) must be isolated under `[target.'cfg(target_os = "linux")'.dependencies]` and `#[cfg(target_os = "linux")]`.

## Local Data Paths (Linux XDG)
- Config: `~/.config/zebidrive/`
- State/Database: `~/.local/share/zebidrive/`
- Default synced folder: `~/ZebiDrive`

# ZebiDrive

**A native, lightweight, local-first Google Drive client for Linux.**
Built under **Zebi Launcher** — starting on Ubuntu and designed to scale across Linux distributions.

> *Named after the zebibyte (2^70 bytes) — built for precision, speed, and zero bloat.*

## Why ZebiDrive?
Google Drive still has no official desktop app for Linux. ZebiDrive aims to fill that gap with a clean, auditable, native alternative:

- **Native & lightweight:** Written in Rust. No Electron, no embedded browser, minimal RAM and CPU at idle.
- **Zero-server privacy:** Your machine talks directly to the Google Drive API. No intermediary servers, no telemetry.
- **Secure credentials:** OAuth 2.0 with PKCE storing tokens in the desktop keyring (Freedesktop Secret Service / GNOME Keyring).
- **Modular architecture:** Decoupled background daemon (`zebidrived`), CLI (`zebidrive`), and desktop UI communicating over local IPC.

## Status
**Pre-Alpha (Milestone 0.1 setup)** — targeting Ubuntu LTS.

### Roadmap
- [ ] **Phase 1:** OAuth 2.0 PKCE authentication + GNOME Keyring + Drive API v3 metadata index
- [ ] **Phase 2:** Bidirectional mirror sync (`inotify` + Delta Sync) via `zebidrived` (`systemd --user`)
- [ ] **Phase 3:** Native desktop UI, System Tray indicator, Nautilus emblems & `.deb` package
- [ ] **Phase 4:** On-demand virtual drive via FUSE3 + Flatpak, AppImage, RPM & AUR builds

## Contributing
See `ARCHITECTURE.md` and `CONTRIBUTING.md`.

## License
Pending final license confirmation (currently declared as `MPL-2.0` in `Cargo.toml`).

## Legal Disclaimer
ZebiDrive is an independent open-source project and is not affiliated with, endorsed by, or sponsored by Google LLC. Google Drive is a trademark of Google LLC.

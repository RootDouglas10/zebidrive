# Contributing

Thank you for your interest in contributing to ZebiDrive!

## Getting Started
1. Clone the repository.
2. Run `cargo check` from the repository root to verify the workspace builds cleanly.
3. For Linux-specific features (`systemd`, GNOME Keyring, `inotify`, FUSE3), build and test on Ubuntu.

## Development Credentials
Do not commit OAuth client secrets, `.env` files, or local SQLite databases. Use your own Google Cloud Console development credentials (`Desktop App`) locally when testing API flows.

## Line Endings
This repository enforces LF line endings via `.gitattributes`.

# CraftBackup

A simple, native Rust desktop app for Windows and Apple Silicon macOS that lists every official **ArtCraft** app on GitHub (`github.com/storytold`) and backs up all of their source code into a single `.zip` archive with one click.

## Features

- **Live ArtCraft App Discovery**: Automatically fetches every official ArtCraft app from ArtCraft's catalog and `github.com/storytold` (with an offline fallback list).
- **One-Click Backup**: Saves every app into a single `.zip` file named with the backup date — for example `ArtCraftBackup Nov 28 2026.zip`.
- **Backup Source Options**:
  - **Latest Release**: Downloads each app's latest GitHub release. Inside the `.zip`, folders are named with the app name first followed by the release version (e.g. `PhotoCraft v0.23.1/`).
  - **Latest Code (Main Branch)**: Downloads the latest commit on each app's default branch. Inside the `.zip`, folders use only the app name (e.g. `PhotoCraft/`).
- **Optional Git Information**: Toggle **Include git information (`.git`)** to clone each repository using embedded `libgit2` (no external `git` installation required) and preserve full commit history, branches, and tags inside the archive.
- **Javacrafter Launcher Ready**: Automated GitHub Actions releases build `CraftBackup-windows-x64.zip` and `CraftBackup-macos.zip` (Apple Silicon `aarch64-apple-darwin`) with `launcher-manifest.json` SHA-256 verification and publish `update.json` / `update-macos.json` on the `updates` branch.

## Releases

Bump `version` in `Cargo.toml` and push to `main` (or push a matching `v*` tag). GitHub Actions automatically builds both Windows x64 and Apple Silicon macOS packages and creates the GitHub Release.

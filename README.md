<div align="center">

# Installyr

**Know what is installed. Be ready to rebuild.**

Local-first Windows app inventory and disaster-recovery snapshots, built with Rust and Tauri 2.

[![Rust](https://img.shields.io/badge/Rust-stable-orange?logo=rust)](https://www.rust-lang.org/)
[![Tauri 2](https://img.shields.io/badge/Tauri-2-blue?logo=tauri)](https://v2.tauri.app/)
[![Windows](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?logo=windows)](https://www.microsoft.com/windows)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)
[![Latest Release](https://img.shields.io/github/v/release/H4nn3sUL/Installyr)](https://github.com/H4nn3sUL/Installyr/releases/latest)

</div>

## Overview

Installyr builds a clean inventory of installed and portable Windows applications, checks update information where available, and exports a practical recovery snapshot. It runs locally, keeps preferences and review decisions on your PC, and does not install or remove software.

## Key features

- Discover apps from WinGet, Windows uninstall registry keys, Scoop, Chocolatey, Cargo, Microsoft Store packages (optional), and user-selected portable folders.
- Optionally search the system with Everything's `es.exe` CLI and review each discovery before keeping or ignoring it.
- Filter Windows/WinRT packages, hardware drivers, and developer runtimes; edit the blacklist and allowlist, and promote filtered entries.
- Extract and cache native app icons asynchronously. Fast Scan reuses the cache; Full Scan queues missing or changed icons.
- Match apps to GitHub using local origins, a built-in alias map, optional community index, and a rate-limit-aware search queue. Release and tag checks use ETags when available; an optional GitHub PAT raises API limits.
- Review candidate repositories and export JSON, Markdown, and CSV recovery snapshots.

## Screenshots

Add screenshots at these paths:

- `docs/screenshots/installyr-main.png` — inventory view
- `docs/screenshots/installyr-settings.png` — settings view

```md
![Installyr inventory](docs/screenshots/installyr-main.png)
![Installyr settings](docs/screenshots/installyr-settings.png)
```

## Installation & usage

Download the Windows installer from [GitHub Releases](https://github.com/H4nn3sUL/Installyr/releases). Choose the NSIS installer or MSI package and follow the Windows prompts.

1. Launch Installyr and run **Fast Scan**. Use **Full Scan** to extract icons for missing or changed files.
2. Configure portable scan folders, source toggles, filters, and export formats in Settings.
3. Use **Match remaining on GitHub** to process eligible repository candidates.
4. Choose **Export** to write the selected recovery snapshot formats to your configured folder.

### Optional Everything deep scan

Install Everything and its CLI, then make sure Everything is running before scanning. For WinGet, install the packages separately:

```powershell
winget install --id voidtools.Everything
winget install --id voidtools.Everything.CLI
```

Installyr detects `es.exe` from the saved custom path, `PATH`, common install folders, and WinGet Packages. The scan results appear under **Discovered** and stay out of the backup until you choose **Keep**.

### Optional GitHub token

Unauthenticated GitHub search has a smaller hourly limit. Add a personal access token in Settings if you need more matching capacity. Installyr stores that token in the local `%APPDATA%\Installyr\installyr-state.json` file; protect your Windows account and local state file accordingly.

## Build from source

Requirements: Windows 10 or 11, stable Rust, Tauri CLI 2, Microsoft C++ Build Tools (MSVC), and WebView2 Runtime.

```powershell
cargo install tauri-cli --version "^2"
cargo tauri dev
cargo tauri build
```

The app executable is written to `target/release/installyr.exe`; bundled installers are written under `target/release/bundle/`.

## Privacy & security

Installyr is local-first and has **zero telemetry**. Inventory, filters, overrides, and cached metadata remain on the PC. Network requests happen only for GitHub matching, release/tag checks, or an explicitly requested community-index refresh. The optional GitHub token is stored locally. Installyr does not send inventory data to a service.

State and icon cache live under `%APPDATA%\Installyr`; default exports go to `%USERPROFILE%\Documents\Installyr`. If the new state file is missing, Installyr can read the legacy `%APPDATA%\AppVault\appvault-state.json` file.

## License

Installyr is licensed under the [MIT License](LICENSE).

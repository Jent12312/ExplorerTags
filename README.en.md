<p align="center">
  <img src="assets/brand/readme-hero.png" alt="ExplorerTags — Native Windows 10 / 11 Explorer Extension in Rust" width="860" />
</p>

<p align="center">
  <a href="https://github.com/Jent12312/ExplorerTags/releases"><img src="https://img.shields.io/badge/Version-2.0.0-7C3AED?style=flat-square" alt="Version 2.0.0" /></a>
  <a href="https://github.com/Jent12312/ExplorerTags/actions/workflows/ci.yml"><img src="https://github.com/Jent12312/ExplorerTags/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/Jent12312/ExplorerTags/releases"><img src="https://img.shields.io/github/downloads/Jent12312/ExplorerTags/total?style=flat-square&color=7C3AED&label=Downloads" alt="Downloads" /></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Language-Rust%202021-DEA584?style=flat-square&logo=rust" alt="Rust 2021" /></a>
  <a href="https://slint.dev/"><img src="https://img.shields.io/badge/UI-Slint%20Fluent-8B5CF6?style=flat-square" alt="Slint UI" /></a>
  <a href="https://microsoft.com/windows"><img src="https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011%20(x64)-6D28D9?style=flat-square&logo=windows" alt="Windows 10/11 x64" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPLv3%20%2F%20Commercial-10B981?style=flat-square" alt="Dual License: GPLv3 / Commercial" /></a>
  <img src="https://img.shields.io/badge/Dependencies-Zero%20Runtime-5B21B6?style=flat-square" alt="Zero External Runtime" />
</p>

<p align="center">
  <a href="README.md">Русский</a> / <strong>English</strong>
  &nbsp;/&nbsp;
  <a href="https://github.com/Jent12312/ExplorerTags/releases/latest">Download Installer (Releases)</a>
  &nbsp;/&nbsp;
  <a href="CHANGELOG.md">Changelog</a>
  &nbsp;/&nbsp;
  <a href="https://github.com/Jent12312/ExplorerTags/discussions">Discussions</a>
  &nbsp;/&nbsp;
  <a href="https://boosty.to/jents">Support (Boosty)</a>
  &nbsp;/&nbsp;
  <a href="#build-from-source">Build from Source</a>
</p>

**ExplorerTags** is a native Windows File Explorer extension written in **Rust + Slint + MinHook** that brings color coding and multi-tags for **folders** *(single-file tagging is not yet working)*, native folder sizes directly inside the **Size** column, Explorer UI customization, and instant **Spacebar** file previews (QuickLook).

Full release history is available in [CHANGELOG.md](CHANGELOG.md).

<p align="center">
  <img src="docs/screenshots/explorer-folder-sizes.png" alt="Windows Explorer with colored folders, tag grouping, folder sizes, and window transparency" width="820" />
</p>

---

## Key Features

### 1. Folder Colors & Multi-Tags
> [!NOTE]
> **Single-file tags are not yet working:** tagging and displaying tags for individual files is currently non-functional (experimental WIP). Tags, custom icons, and color coding for **folders** are fully supported.

* **Folders:** Right-click any folder in File Explorer and choose **«Настроить папку...»** (Customize folder).
* **Safe Storage:** Uses standard `desktop.ini` (UTF-16 LE) + folder icon/color + `%APPDATA%\ExplorerTags\registry.json`.
* **Multi-Tags & Default Colors:** Assign multiple tags per folder; selecting a tag automatically applies its bound default color.
* **Folder Color Studio (RGB / HSL / ChooseColorW):** Generates 8-layer `.ico` files (16×16 – 256×256) in memory, with 24 presets and a built-in icon gallery.
* **Rename & Move Protection (NTFS File ID):** Tracks 128-bit `FILE_ID_128` so tag bindings survive folder renames and moves.

<p align="center">
  <img src="docs/screenshots/folder-customizer.png" alt="ExplorerTagsUI folder color and tag customizer" width="680" />
</p>

### 2. Native Folder Sizes in the «Size» Column (`System.Size`)
* **Native Display & Auto Units (`bytes / KB / MB / GB / TB`):** In-process hooks in `windows.storage.dll` and `propsys.dll` (`PSFormatForDisplay` / `PSFormatForDisplayAlloc`) render folder sizes directly in the native **Size** column with automatic unit scaling.
* **Accurate Sorting:** Folders sort properly by size both within the folder group and in mixed file+folder sorting mode.
* **Fast Engine, Bottom-Up Cache & Zero Background Storm:**
  * When **Voidtools Everything** is running, folder sizes are fetched via IPC in `< 1 ms`.
  * Without Everything, a native Win32 walker (`FindFirstFileExW` + `FIND_FIRST_EX_LARGE_FETCH`) performs **bottom-up subfolder caching** (up to depth 3) using a dual-lane **Fast Lane / Deep Lane (LIFO)** scheduler.
  * Computed sizes persist to `%APPDATA%\ExplorerTags\folder_sizes.json` and load instantly across Explorer restarts and reboots.
  * A non-elevated `ReadDirectoryChangesW` watcher marks changed paths dirty in memory with zero wasted disk I/O and only recalculates folders you actually view.
* **Disk Load Profiles & Filters:**
  * **Quiet (default, up to ~10% disk):** background thread (`THREAD_MODE_BACKGROUND_BEGIN`) with adaptive batch throttling.
  * **Medium (~35% disk)** and **Fast** profiles — switchable live mid-scan.
  * Toggles for mixed folder/file sorting, network drives, and **system folders (`Windows`, `Program Files`, `ProgramData`)** with a warning.

### 3. Explorer UI Customization (`ExplorerTags.dll` + Window Controller)
An embedded PDB symbol resolver (`pe_symbols.rs` with cached RVAs in `%APPDATA%\ExplorerTags\symbol_offsets.json`) and `minhook` customize Explorer natively without third-party tools:
* **Zebra Stripes:** Alternating subtle row highlights in Explorer details/list views via `dui70.dll` (`DirectUI::Element::PaintBackground`).
* **Explorer Windows:** Active/inactive window opacity (30%–100%), borderless modes (`BorderlessFrame`, `FullBorderless` with `Alt + Left-Click` window dragging), `Always on Top`, and hiding the dotted focus rectangle (`ItemsView`).

<p align="center">
  <img src="docs/screenshots/tray-explorer-fx.png" alt="Explorer FX settings tab in ExplorerTags" width="740" />
</p>

### 4. Spacebar QuickLook Preview
* Instant preview popup for files and folders with cloud placeholder protection (OneDrive/iCloud).
* Supports images (`100% / Fit` zoom), syntax-highlighted code with line search (`Ctrl+F`, UTF-16 LE/BE, UTF-8, CP_ACP), Office documents (`.docx` / `.xlsx` / `.pptx` / `.odt` / `.ods`), archives, PDFs, and folders (with size calculation), with multi-monitor DPI awareness.

<p align="center">
  <img src="docs/screenshots/quicklook-code.png" alt="QuickLook code preview with syntax highlighting" width="740" />
</p>

### 5. System Tray Assistant (`explorer-tags-tray`)
* Browse all tagged folders with tag filtering, search, and live folder sizes.
* Manage the tag dictionary (and default colors), **Explorer FX** settings, disk load profiles, theme (`Windows` / `Dark` / `Light`), and startup behavior.

<p align="center">
  <img src="docs/screenshots/tray-folders.png" alt="ExplorerTags system tray assistant — tagged folders list" width="740" />
</p>

---

## Project Architecture

```
ExplorerTags/
├── assets/
│   └── brand/                   # Brand logo, hero banner, and icons (SVG, PNG, ICO)
├── crates/
│   ├── explorer-tags-core/      # Core: desktop.ini, NTFS ADS (:ExplorerTags),
│   │                            # NTFS File ID, Win32 FindFirstFileExW + bottom-up cache,
│   │                            # Named Pipe IPC broker & PDB symbol resolver
│   ├── explorer-tags-shell/     # COM In-Process DLL & Explorer hooks:
│   │                            # IExplorerCommand, IPropertyStore,
│   │                            # MinHook for System.Size, sorting, menus & DUI70
│   ├── explorer-tags-ui/        # Native Slint GUI for folder tags, colors & icons
│   └── explorer-tags-tray/      # Tray agent: QuickLook, window FX, DLL injector,
│                                # and ReadDirectoryChangesW watcher
├── docs/screenshots/            # Application screenshots
├── Icons/                       # Built-in folder icon pack
├── res/                         # PropertySchema.propdesc & AppxManifest.xml
└── CHANGELOG.md                 # Version changelog
```

---

## Hotkeys & Controls

| Action | Where | Behavior |
|---|---|---|
| **Space** | File Explorer / Desktop | Open / close QuickLook preview |
| **Esc** | QuickLook window | Close preview |
| **Ctrl + F** | QuickLook (code view) | Search lines in file |
| **Ctrl + Alt + B** | Global | Cycle Explorer window border mode |
| **Ctrl + Alt + T** | Global | Toggle Explorer window transparency |
| **Alt + Left-Click** | Full Borderless Explorer | Drag Explorer window from anywhere |
| **Right-click folder** | File Explorer | Open **Customize folder** dialog *(single-file tagging is currently inactive)* |
| **Left-click tray icon** | Taskbar | Open ExplorerTags settings window |

---

## Build from Source

### Requirements
* **OS:** Windows 10 or Windows 11 (64-bit).
* **Rust:** 1.80+ (`x86_64-pc-windows-msvc`).
* **Visual Studio Build Tools / MSVC C++**.

### Commands

```powershell
git clone https://github.com/Jent12312/ExplorerTags.git
cd ExplorerTags

cargo test --workspace
cargo clippy --workspace --all-targets
cargo build --release --workspace
```

Compiled binaries are output to `target\release\`:
* `ExplorerTags.dll` (register via `regsvr32 /s ExplorerTags.dll`)
* `ExplorerTagsUI.exe`
* `explorer-tags-tray.exe`

Pre-built Windows installers are available on [GitHub Releases](https://github.com/Jent12312/ExplorerTags/releases).

---

## Support Development

If ExplorerTags saves you time, you can support the project:

* **Boosty (cards):** https://boosty.to/jents
* **USDT (TRC-20):** `TPGK1k7qynFsgck4t8J3LYANtAiEeJMYoE`
* **TON / USDT (TON):** `UQDaFAFwj2_4iEk9Vu7TL1cHSr4YaapMf3CKhm6Yn0OkM7It`

---

## License

**ExplorerTags** is dual-licensed:
* **Open-Source:** [GNU GPLv3](LICENSE) — free for personal use and GPLv3-compatible open-source projects.
* **Commercial:** [LICENSE-COMMERCIAL.md](LICENSE-COMMERCIAL.md) — required for proprietary / closed-source commercial integration. Contact: `atabek12312@gmail.com` / Telegram [@Atabek12312](https://t.me/Atabek12312).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/banner-dark.png">
    <img alt="lynko: the fast file explorer for Windows that remembers what you deleted" src="docs/banner-light.png">
  </picture>
</p>

<p align="center">
  <img alt="Status: early development" src="https://img.shields.io/badge/status-early%20development-2CC58C">
  <img alt="Windows, NTFS" src="https://img.shields.io/badge/Windows-NTFS-0E7A57">
  <img alt="Built in Rust" src="https://img.shields.io/badge/built%20in-Rust-0B2E26">
  <img alt="Everything stays on your PC" src="https://img.shields.io/badge/your%20data-stays%20on%20your%20PC-2CC58C">
</p>

<p align="center">
  <b>English</b> · <a href="README.es.md">Español</a>
</p>

A fast file explorer for Windows that remembers what you deleted.

Lynko reads the NTFS file table directly instead of walking folder by folder, so it knows every file on every drive and finds any of them in milliseconds. It follows the Windows change journal to stay up to date, and keeps a history of what was deleted, when, and from where.

> [!NOTE]
> Lynko is in early development. Today it includes a native Windows window (built with Rust and Slint) and a terminal tool, both built from source, and an installer.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/numbers-dark.png">
    <img alt="Measured on a real PC with 4.68 million files and folders on two NTFS drives. Time to open: 3.36 s on the first run, 0.33 s afterwards. Memory: 283 MB while searching, 12 MB idle. A typical search takes about 3 ms." src="docs/numbers-light.png">
  </picture>
</p>

## What it does

| | |
|---|---|
| **Native window** | Tabs, editable address bar, multiple selection, keyboard shortcuts (`F1`), pinned folders, and six built-in themes with light and dark modes |
| **File operations** | Copy, move, rename (including clicking the name, with the icon updating as you type the extension), new folder, delete to the Recycle Bin, undo, and protection for system folders |
| **Drag and drop** | Move or copy items inside Lynko (across folders, tabs, breadcrumbs, the sidebar and drive cards) and with other Windows programs |
| **Views, sorting and groups** | Icon and Details views, icons in the Sort and View menus, groups for every sort order (name, date, type and size), motion when sorting, and View options for folder sizes, hidden files and file extensions |
| **Shortcuts (`.lnk`)** | Shown with a shortcut arrow, displaying the target in the Details panel, opening folder targets inside Lynko, and offering "Open target location" in the context menu |
| **Whole PC search** | Filter the current folder or search every file on every NTFS drive, ignoring case and accents. Your files come before system and cache files |
| **Search inside documents** | Finds words inside PDF, Word, Excel, PowerPoint, OpenDocument, text and code files, in a folder or the whole PC, and shows the sentence |
| **Live updates** | Files you create, move, rename or delete show up automatically |
| **Deletion memory** | Name, path, date and, when known, size of what was deleted, even while Lynko was closed, with restore for items still in the Recycle Bin |
| **Disk space** | Block view of what takes the most space on each drive or folder, plus lists for the Recycle Bin, installers in Downloads, `node_modules` and `target` folders, repeated files and the largest files |
| **Light when idle** | Software-rendered window with no idle activity; after a minute without use, the index reader saves the index and releases memory |

## Quick start

You need Windows with NTFS drives and [Rust](https://rustup.rs).

Build from source and open the window (no administrator rights needed to start):

```
git clone https://github.com/elnachto/lynko.git
cd lynko
cargo build --release
target\release\lynko-app.exe
```

When you open whole PC search, Space, or live deletion watching in the window, Lynko asks for administrator permission to start its separate NTFS reader.

To install it, so it asks only once and appears in the Start menu:

```
copy target\release\lynko-app.exe target\Lynko-Setup.exe
target\Lynko-Setup.exe
```

The installer can also make Lynko open your folders and `Win+E`. That is off by default and can be turned off in Customize. To remove Lynko, use Installed apps in Windows.

If you prefer the terminal tool, open a terminal **as administrator** (which Windows requires to read the file table) and run:

```
target\release\lynko.exe
```

The first run of the reader reads the whole file table and saves an index. After that, it opens in a fraction of a second.

## Terminal commands

In `lynko.exe`, you can search directly or use these commands:

| Type | To get |
|---|---|
| `network report` | Names that contain both words |
| `report ext:pdf` | The same, only PDF files |
| `:deleted` | The latest deletions |
| `:deleted thesis` | Deletions whose name or folder matches |
| `:space C:\Users` | What takes the most space in a folder |
| `:largest` | The files that take the most space |
| `:quit` | Close Lynko |

| Option | Effect |
|---|---|
| `C: D:` | Index only these drives. By default, all fixed NTFS drives |
| `--reindex` | Read the whole file table again |
| `--no-adjust` | Leave the Windows change journal as it is |

Options can be passed directly to `target\release\lynko.exe` (for example `target\release\lynko.exe C: --reindex`), or after `--` with Cargo: `cargo run --release --bin lynko -- C: --reindex`.

## How it works

1. **Reads the MFT.** NTFS keeps one table with every file on the drive. Lynko reads it in large blocks and parses it on all cores.
2. **Searches in memory.** Names are stored folded, without case or accents, in one compact block that is searched in parallel.
3. **Follows the change journal.** NTFS writes down every change. Lynko applies them to the index and notes the deletions.
4. **Saves the index.** On the next start, or after being idle, it loads the saved copy and applies only what changed. If the copy is damaged, too old or too far behind, it reads the drive again.

## Deletion memory

Lynko remembers names, not contents: **it cannot recover permanently deleted files**. It tells apart what went to the Recycle Bin (which you can restore from the Deleted view) from what was deleted for good, and forgets an entry if the file comes back.

To keep the list useful, it skips what programs delete on their own: temporary files, Windows, Program Files, AppData, `node_modules`, `target`, and settings folders that start with a dot in your user folder.

How far back it can look after being closed depends on the size of the Windows change journal.

## What it changes on your PC

- **Your files:** the search engine never touches them. The window only copies, moves, renames or deletes what you ask it to, using Windows' own file operations. Deleted items go to the Recycle Bin unless you choose to delete them for good.
- **The change journal:** Lynko turns it on for each drive it indexes, or enlarges it to 256 MB if it is smaller. This is disk space, not memory, and it stays that way after closing Lynko. It is skipped if the drive has less than 2 GB free. Use `--no-adjust` in the terminal tool to prevent it, and `fsutil usn queryjournal C:` to check it.
- **Permission:** the window runs without administrator rights. Only when you ask it to search every drive, measure your drives or watch deletions does it start a separate reader with your permission, which can read the index but never changes your files, and it closes with the window. If you install Lynko, that reader becomes a Windows service that starts with the PC. It only answers the person who installed it, and only with names, sizes and dates, which include those of other accounts on the PC.
- **Its own data:** the index and the deletion history live in `%LOCALAPPDATA%\Lynko`, and settings, custom themes and logs live in `%APPDATA%\Lynko`. The installed service keeps its index and history in its own Windows folder. To make the next search inside documents fast, the text of PDF and Office files is kept in `%LOCALAPPDATA%\Lynko\text`. They stay on your PC and Lynko never sends them anywhere.

## Limitations

- Indexing (whole PC search, Space measurement and deletion history) is NTFS only. You can browse exFAT, FAT32 and USB drives in the window, but they are not indexed.
- Reading the NTFS file table needs administrator rights (asked only when using whole PC search, Space, live deletion watching, or the terminal tool).
- Scanned PDF files without text, password-protected documents and files that are only in the cloud are not searched inside.
- The installer is not signed, so Windows shows an unknown publisher.
- It has been tested on one Windows 11 PC so far.

## Roadmap

- [x] NTFS index, instant search, live updates and deletion memory
- [x] Saved index and low memory when idle
- [x] Native window with tabs, themes, file operations with undo, drag and drop, Deleted and Space views, whole PC search, groups, Sort and View menus with icons, sort motion, shortcuts (`.lnk`) and View options
- [x] Installer and background reader service (permission asked once)
- [x] Repeated files in Space and search inside documents
- [ ] More Windows context menu options, USB eject, recent files and snap layouts
- [ ] Local AI search by description (running on the PC or asking before sending anything out)
- [ ] Actions in plain language, always with a preview and undo (running on the PC or asking before sending anything out)

## Development

```
cargo test
```

- `crates/core`: NTFS reading, index, search, journal and history
- `crates/cli`: the terminal interface (`lynko`)
- `crates/app`: the Windows window built with Rust and Slint (`lynko-app`)
- `themes/`: built-in `.lynkotheme` themes (see [themes/README.md](themes/README.md))

The NTFS parser runs on any system, so most of the core logic can be tested without Windows or administrator rights.

If you like where Lynko is going, a star helps others find it.

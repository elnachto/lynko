<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/banner-dark.png">
    <img alt="lynko: the fast file explorer for Windows that remembers what you deleted" src="docs/banner-light.png">
  </picture>
</p>

<p align="center">
  <img alt="Status: early development" src="https://img.shields.io/badge/status-early%20development-56ACF0">
  <img alt="Windows, NTFS" src="https://img.shields.io/badge/Windows-NTFS-2F6895">
  <img alt="Built in Rust" src="https://img.shields.io/badge/built%20in-Rust-14283C">
  <img alt="Everything stays on your PC" src="https://img.shields.io/badge/your%20data-stays%20on%20your%20PC-56ACF0">
</p>

<p align="center">
  <b>English</b> · <a href="README.es.md">Español</a>
</p>

A fast file explorer for Windows that remembers what you deleted.

Lynko reads the NTFS file table directly instead of walking folder by folder, so it knows every file on every drive and finds any of them in milliseconds. It follows the Windows change journal to stay up to date, and keeps a history of what was deleted, when, and from where.

> [!NOTE]
> Lynko is in early development and there is no ready-made download yet. You build it from source, which also gives you the installer.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/contents-dark.png">
    <img alt="Search inside documents: five files that mention the salt flats, each with the sentence where it appears" src="docs/contents-light.png">
  </picture>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/numbers-dark.png">
    <img alt="Measured on a real PC with 4.68 million files and folders on two NTFS drives. Time to open: 3.36 s on the first run, 0.33 s afterwards. Memory: 283 MB while searching, 12 MB idle. A typical search takes about 3 ms." src="docs/numbers-light.png">
  </picture>
</p>

<p align="center"><sub>Measured with the terminal tool. The screenshots use sample files.</sub></p>

## What it does

### Find anything

- **Every file on the PC.** Search all NTFS drives, ignoring case and accents. Your files come before system and cache files.
- **Inside documents.** Find words inside PDF, Word, Excel, PowerPoint, OpenDocument, text and code, in one folder or the whole PC, and see the sentence.
- **What you deleted.** Name, path, date and, when known, size, even for what was deleted while Lynko was closed. What is still in the Recycle Bin can be restored.

### Free up space

- **See what takes space.** A block view of each drive and folder.
- **Repeated files.** Compared byte by byte, from 1 MB up. Lynko marks the copies, always keeps one, and sends the rest to the Recycle Bin.
- **Quick wins.** The Recycle Bin, installers in Downloads, `node_modules` and `target` folders, and the largest files.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/copies-dark.png">
    <img alt="Repeated files, grouped, with every copy except one marked" width="49%" src="docs/copies-light.png">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/space-dark.png">
    <img alt="Space: how full each drive is and what can be freed" width="49%" src="docs/space-light.png">
  </picture>
</p>

### Everyday work

- **Tabs and windows.** Reorder tabs, drag one out to open it in its own window, or drop it on another Lynko window to join them again.
- **Copy, move, rename and delete,** with undo, drag and drop with other programs, and protection for system folders.
- **Copies you control.** Pause, resume, cancel, queue, and check every byte at the end. One bad file does not stop the rest, and a full or unplugged drive makes the copy wait instead of failing.
- **Files in use.** When a program has a file open, Lynko says which one and offers to close it.
- **Recent files and USB drives.** What you opened lately in one place, and a button to eject each drive.
- **Rename many items at once,** seeing every new name before applying it.
- **Quick look** with the space bar: images, text and code, folders, compressed files, and the previews that Windows has for other types.
- **Compress and extract** ZIP, 7Z and TAR, with pause and passwords when extracting.
- **Groups in every order,** folder sizes, pinned folders, a full right-click menu, and keyboard shortcuts (`F1`).
- **Yours.** Six themes, light and dark, any color, in English and Spanish.

### Games

- **All in one place,** from Steam, Epic Games, GOG Galaxy, Riot Games, CurseForge, Modrinth, Prism Launcher and Minecraft.
- **Saved games.** Lynko looks for them, backs them up and restores them. Mods can be backed up too.

### Light

The window does nothing while you do nothing. After a minute without use, the reader saves its index and releases the memory.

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
- **`Win+E` and folders:** only if you turn it on. Lynko asks Windows to let go of `Win+E`, and a small process that starts with your session listens for that one combination and no other key. Turning it off puts everything back.
- **Its own data:** the index and the deletion history live in `%LOCALAPPDATA%\Lynko`, and settings, custom themes and logs live in `%APPDATA%\Lynko`. The installed service keeps its index and history in its own Windows folder. To make the next search inside documents fast, the text of PDF and Office files is kept in `%LOCALAPPDATA%\Lynko\text`. They stay on your PC and Lynko never sends them anywhere.

## Limitations

- Indexing (whole PC search, Space measurement and deletion history) is NTFS only. You can browse exFAT, FAT32 and USB drives in the window, but they are not indexed.
- Reading the NTFS file table needs administrator rights (asked only when using whole PC search, Space, live deletion watching, or the terminal tool).
- Scanned PDF files without text, password-protected documents and files that are only in the cloud are not searched inside.
- The installer is not signed, so Windows shows an unknown publisher.
- There is no view with two folders side by side yet.
- Moves between drives, and copies into folders that need administrator permission, still use the Windows copy window.
- RAR files cannot be extracted.
- It has been tested on one Windows 11 PC so far.

## Roadmap

- [x] NTFS index, instant search, live updates and deletion memory
- [x] Native window with tabs, separate windows, themes, undo and drag and drop
- [x] Space, repeated files and search inside documents
- [x] Games, saved games and mods
- [x] Installer and background reader service
- [x] Say which program is using a file, and offer to close it
- [x] Copies that can be paused, resumed, queued and verified
- [x] Recent files, USB eject and joining tabs back
- [ ] Two folders side by side, and snap layouts
- [ ] Order files in plain language, always with a preview and undo
- [ ] Find files by describing them, with AI that runs on the PC or asks before sending anything out
- [ ] A signed installer to download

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

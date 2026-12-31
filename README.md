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
> Lynko is in early development. Today it is a fast engine with a terminal interface. The window comes next.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/numbers-dark.png">
    <img alt="Measured on a real PC with 4.68 million files and folders on two NTFS drives. Time to open: 3.36 s on the first run, 0.33 s afterwards. Memory: 283 MB while searching, 12 MB idle. A typical search takes about 3 ms." src="docs/numbers-light.png">
  </picture>
</p>

## What it does

| | |
|---|---|
| ⚡ **Instant search** | Every file on every NTFS drive, ignoring case and accents. Your files come before system and cache files |
| 🔄 **Live** | Files you create, move, rename or delete show up in under a second |
| 🕘 **Deletion memory** | Name, path, date and, when known, size of what was deleted, even while Lynko was closed |
| 📊 **Disk space** | What takes the most space in any folder, and the largest files on the PC |
| 🪶 **Light when idle** | After a minute without use, it saves the index and releases the memory |

## Quick start

You need Windows with NTFS drives and [Rust](https://rustup.rs). There is no installer yet.

Open a terminal **as administrator**, which Windows requires to read the file table:

```
git clone https://github.com/elnachto/lynko.git
cd lynko
cargo run --release
```

The first run reads the whole file table and saves an index. After that, it opens in a fraction of a second.

## Commands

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

Options go after `--`, for example `cargo run --release -- C: --reindex`.

## How it works

1. **Reads the MFT.** NTFS keeps one table with every file on the drive. Lynko reads it in large blocks and parses it on all cores.
2. **Searches in memory.** Names are stored folded, without case or accents, in one compact block that is searched in parallel.
3. **Follows the change journal.** NTFS writes down every change. Lynko applies them to the index and notes the deletions.
4. **Saves the index.** On the next start, or after being idle, it loads the saved copy and applies only what changed. If the copy is damaged, too old or too far behind, it reads the drive again.

## Deletion memory

Lynko remembers names, not contents: **it cannot recover files**. It tells apart what went to the Recycle Bin from what was deleted for good, and forgets an entry if the file comes back.

To keep the list useful, it skips what programs delete on their own: temporary files, Windows, Program Files, AppData, `node_modules`, `target`, and settings folders that start with a dot in your user folder.

How far back it can look after being closed depends on the size of the Windows change journal.

## What it changes on your PC

- **Your files:** the search engine never touches them. The window only copies, moves, renames or deletes what you ask it to, using Windows' own file operations. Deleted items go to the Recycle Bin unless you choose to delete them for good.
- **The change journal:** Lynko turns it on for each drive it indexes, or enlarges it to 256 MB if it is smaller. This is disk space, not memory, and it stays that way after closing Lynko. It is skipped if the drive has less than 2 GB free. Use `--no-adjust` to prevent it, and `fsutil usn queryjournal C:` to check it.
- **Permission:** the window runs without administrator rights. Only when you ask it to measure your drives or watch deletions does it start a separate reader with your permission, which can read the index but never changes your files, and it closes with the window.
- **Its own data:** the index and the deletion history live in `%LOCALAPPDATA%\Lynko`. They contain the names of the files on your drives, and Lynko never sends them anywhere.

## Limitations

- NTFS only. exFAT and FAT32 drives, network drives and USB sticks are not indexed.
- It needs administrator rights.
- It searches names, not the contents of files.
- It has been tested on one Windows 11 PC so far.

## Roadmap

- [x] Index, instant search and disk space
- [x] Live updates and deletion memory
- [x] Saved index and low memory when idle
- [ ] The window: browse, preview, and do everything from the keyboard
- [ ] Search by meaning with a local model
- [ ] Actions in plain language, always with preview and undo

## Development

```
cargo test
```

- `crates/core`: NTFS reading, index, search, journal and history
- `crates/cli`: the terminal interface

The parser runs on any system, so most of the code can be tested without Windows or administrator rights.

If you like where Lynko is going, a ⭐ helps others find it.

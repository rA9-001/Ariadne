# Ariadne

> *Ariadne* (Ἀριάδνη) — the princess of Crete who gave Theseus a thread before he went into the
> labyrinth. He found his way back along it, and so could everybody after him.

A file explorer for Windows that opens instantly. One 1 MB executable, no installer, no
runtime, and nothing in it that you do not need every day.

<img src="docs/ariadne.png" alt="The Ariadne window: tabs on top, the path underlined by a red thread, places and drives on the left, and a list of files" width="780">

## Install

[Download `ariadne.exe`](https://github.com/rA9-001/Ariadne/releases/latest), put it wherever you
want it to live, and run it.

To use it instead of the Windows Explorer, open the menu `…` and choose **Set as default**. From
then on folders, drives and `Win+E` open in Ariadne, and so does "Show in folder" in browsers and
most other programs, with the file selected. The same entry puts everything back. This needs no administrator rights and changes nothing for other users of the PC. The
desktop, the taskbar and special places such as the control panel stay with Windows.

SmartScreen warns about the download because the binary is not code-signed — *More info → Run
anyway*, or build it yourself.

## Use

Ariadne begins with your drives and how full they are, and a new tab does as well. The red thread
shows the way you came: click any part of the path to go back there.

| | |
| --- | --- |
| `Enter` / `Backspace` | Open / one folder up |
| `Alt+←` `Alt+→`, side buttons of the mouse | Back and forward |
| `Ctrl+T` `Ctrl+W` `Ctrl+Tab`, middle click on a folder | Tabs |
| `Ctrl+Shift+T` | Bring back the tab that was closed last |
| Any letter | Jump to the next name that starts with it |
| `Ctrl+F` | Filter this folder while typing. `Enter` searches everything below it |
| `Ctrl+L` | Type a path. `Tab` completes it, and the name of a program starts it |
| `F2` `Del` `Shift+Del` `Ctrl+Shift+N` | Rename, recycle, delete for good, new folder |
| `Ctrl+X` `Ctrl+C` `Ctrl+V`, dragging | Move and copy, also from and to other programs |
| `Ctrl+Z` | Undo renaming, moving, copying, unpacking, creating and recycling |
| `Ctrl+Y`, `Ctrl+Shift+Z` | Do it again after all |
| `Ctrl+Shift+C` | Copy the path |
| `Ctrl+H` | Hidden files |
| `Alt+Enter` | Properties |

`F2` with several files selected gives all of them one name and a number: `Holiday (1).jpg`,
`Holiday (2).jpg`. One `Ctrl+Z` brings all the old names back.

A right click on a folder pins it to the sidebar. Pinned folders can be dragged into another order.

ZIP files open like folders, also those inside other ZIP files. Search in them, open a file, or copy
and drag files out of them. **Unpack everything** puts it all into a new folder next to the ZIP file.
To make one, select what belongs in it, and choose **Pack into a ZIP file** after a right click.

Every folder has its own sorting: click the head of a column, and only this folder changes.
**Downloads** begins with what came last, under headings such as *Today* and *Last week*, until you
sort it otherwise.

**Network** is next to your drives, with the computers around you and the folders they share. One
that is not listed opens when you type `\\name` as the path.

The menu `…` turns on what not everybody needs: thumbnails for pictures and videos, the size of
folders, a column for the date of creation, and remembering the sorting and the tabs until the next
time. All of that is off until you want it, and costs nothing until then.

**Check for updates** in the same menu asks GitHub for a newer version, downloads it, and starts it
with the same tabs. Ariadne never asks on its own.

## Search

A search takes several words in any order, and `*` and `?`: `invoice 2026 *.pdf`. The funnel next to
it adds conditions, or you type them:

| | |
| --- | --- |
| `>10mb` `<500kb` `size:>1gb` | How large a file is |
| `date:today` `date:week` `date:2025-06` `date:>24.12.2025` | When it was changed last |
| `content:invoice` `content:"two words"` | What is written in it: text, Word, Excel, PowerPoint, OpenDocument, e-books, also inside ZIP files |

Names, sizes and dates also filter the folder on display while you type. The first search in a place
reads every folder below it. From then on Windows can say which folders have changed, and only those are read again.

The recycle bin opens in Ariadne, too, with what was deleted last on top. `Del` in there deletes for
good, after a question. Whatever you restore goes back to where it was, even if that folder is gone.
Emptying it takes 0.14 s for 1,000 files, and you do not have to wait for that.

A right click opens the menu of Windows, with the entries of all your programs. Ariadne is in
English or German, dark or light, like your Windows.

## What it costs

Measured against the Windows Explorer on the same PC, taking turns, with the same method. Windows
11, i9-10850K, median of nine rounds:

| | Ariadne | Windows Explorer |
| --- | --- | --- |
| Open `C:\Windows\System32`, until the window is complete | 0.07 s | 0.77 s |
| Open a folder with 100,000 files | 0.14 s | 1.36 s |
| Processor time for opening `System32` | 0.17 s | 2.2 s |
| Memory (private) with `System32` | 6.4 MB | 124 MB |
| Memory with 100,000 files | 15 MB | 153 MB |

While nothing happens, Ariadne takes no processor time at all. Repeat the measurement on your own PC
with [`docs/measure.ps1`](docs/measure.ps1).

From pressing `Enter` until all results are on display:

| Search everything below | First time | After that |
| --- | --- | --- |
| `C:\Windows`, 230,000 files and folders | 1.1 s | 0.02 s |
| `C:\`, 3.4 million files and folders | 7 s | 0.05 s |

For that, Ariadne keeps a list of the names it has seen, about 60 MB for a million of them. It knows
sizes and dates as well, so `>100mb` or `date:week` takes no longer than a name.

Against what Windows has for the same work, two or more rounds each:

| | Ariadne | Windows |
| --- | --- | --- |
| Find a word in 700 text files, 114 MB | 0.03 s | 0.44 s (`findstr`) |
| How large each folder in `C:\Windows` is, for the first time | 1.2 s | 7.1 s (`FileSystemObject`) |
| The same after a search or a first look | 0.01 s | 7.1 s |
| Pack 1,000 small files, 4 MB | 0.03 s | 7.0 s |
| Pack 6 large files, 150 MB | 0.32 s | 3.6 s |
| Unpack 1,000 small files, 4 MB | 0.38 s | 12.9 s |
| Unpack 6 large files, 150 MB | 0.13 s | 1.3 s |

With thumbnails turned on, 25 new photos of 12 megapixels each are on display 1.1 s after the start,
and 0.3 s once Windows knows them. Scrolling through 400 of them takes 18 MB of memory.

There is not much left to gain when opening a folder: on this PC, a window with nothing in it is
there less than 10 ms earlier. [How it gets there](docs/internals.md)

## Limitations

- The control panel, phones and other places that are not on a disk open in the Windows Explorer.
  So does the recycle bin on the desktop, because that belongs to Windows.
- ZIP files can be made, read and unpacked, but not changed. Other archives, such as 7z and RAR,
  open in the program you have for them.
- Files in the recycle bin can be restored and deleted, but not dragged out of it.
- Windows' own open and save dialogs are not replaced.
- A program that starts `explorer.exe` by name still gets the Windows Explorer.
- A search looks into documents, but not into PDF files.
- The network shows what Windows finds, and it only looks for other computers if the network is set to
  private there.
- Screen readers cannot read the list.
- On network drives, and on USB sticks without NTFS, every search takes as long as the first one.

## Building

Needs [Rust](https://rustup.rs) with its default toolchain for Windows (MSVC).

```
cargo build --release      ->  target\release\ariadne.exe
cargo test
```

## Docs

[How it works](docs/internals.md) — speed, memory, threads, taking over from the Explorer.

## License

MIT. See [LICENSE](LICENSE).

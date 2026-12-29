# How Ariadne works

## Speed

Where the time goes from the start of the process until the window is drawn, median of 20 launches
with `C:\Windows\System32` (5,040 entries) on an i9-10850K:

| Step | Ariadne | An empty window |
| --- | --- | --- |
| Windows starts the process | 10.0 ms | 9.2 ms |
| Prepare the window | 3.9 ms | 0.1 ms |
| Windows creates the window | 16.3 ms | 16.4 ms |
| Fonts, settings, waiting for the folder | 1.2 ms | |
| Windows shows the window | 12.5 ms | 13.1 ms |
| Draw everything | 4.1 ms | 0.1 ms |
| **Together** | **48 ms** | **39 ms** |

Most of "Prepare the window" was unpacking the icon of the program, which now happens in parallel.

- **Everything starts at once.** Reading the folder, looking for drives, asking for the known
  folders, getting ready for icons and creating the window do not wait for each other. The folder
  is there first.
- **The window appears with its files in it**, and not empty. If a folder takes longer than 150 ms,
  the window does not wait for it.
- **Nothing is asked twice.** One call returns as many entries as fit into 64 KB, with sizes, times
  and attributes. No file is opened to show it in the list.
- **Icons come afterwards**, from two threads. All files of a type share one, except programs and
  shortcuts. Windows needs a while before it can hand out the first icon. That begins together with
  everything else, and not when the first icon is missing, which completes the window after 67 ms
  instead of 83 ms.

The first version that worked against this one, with 100,000 files. Both took turns while the PC had
nothing else to do:

| | First | Now |
| --- | --- | --- |
| Open the folder | 106 ms | 85 ms |
| Sort by type, from the click until it is drawn | 507 ms | 10 ms |
| Sort by date | 34 ms | 10 ms |
| Sort by size | 35 ms | 5 ms |
| Sort by name | 33 ms | 4 ms |
| Memory (private) | 25.9 MB | 15.6 MB |

The processor time for opening a folder has stayed the same, about 0.1 s for `System32`. Half of
that is what Windows takes for an empty window.

`cargo test --release speed -- --ignored --nocapture` times the steps one by one. Set
`ARIADNE_FOLDER` to choose a folder.

What made the difference:

- **Names are sorted once, in the background.** Windows turns every name into a sort key, and
  comparing keys gives the same order as the Windows Explorer. All cores make and sort a part each,
  and the parts are merged. Afterwards the place in the list *is* the order of the names. The keys,
  which take more memory than the names, are gone, and sorting by another column never looks at a
  name again.
- **Types are compared once.** There are far fewer of them than files, so each gets a number.

Searching everything below `C:\Windows`, 233,000 names in 60,800 folders that Windows has in its
cache already:

| | |
| --- | --- |
| Ariadne | 1.3 s |
| `dir /s /b` | 13.6 s |

Ten threads do that on a processor with ten cores and twenty threads. Twenty took 1.55 s, because
opening folders is work for the file system, where two threads on a core wait for each other.

Measured, and left out because it did not help: a larger buffer for reading folders, building for
speed instead of size, other ways to ask Windows for icons, and loading the icon of folders before
anything needs it.

## Memory

- All names of a folder are in one piece of memory, and an entry is a record of 32 bytes.
- The window is drawn in strips of 128 lines. A copy of the whole window would take several
  megabytes for as long as it is open.
- Only what changed is drawn again.
- There is no UI framework, no web view and no graphics device. Text comes from GDI, everything else
  is written into the strip directly.
- Icons that were not on display for a while are dropped.

## Processor time

There is no timer and no animation. While nothing happens, every thread sleeps in Windows, and
three seconds of that take not a single cycle.

The folder on display is watched. A change is shown after 60 ms, together with everything else
that changes until then. A folder that takes long to read is read less often, and when a change
makes no difference to the list, nothing is drawn. Tabs in the background are not watched and are
read again when they come to the front. Removable drives are not watched either, because Windows
could not eject them. They are read again when the window comes to the front.

## File operations

Copying, moving and deleting is done by `IFileOperation`, the same part of Windows that the
Explorer uses, on a thread of its own. The progress window, the questions about existing files and
the prompt for administrator rights are the familiar ones. Ariadne writes down each step as it
happens, and `Ctrl+Z` goes back through them.

If the window is closed while files are still being copied, it disappears, and the process ends
when they are done.

## Taking over from the Windows Explorer

All of this is under `HKEY_CURRENT_USER\Software\Classes`:

| Key | What for |
| --- | --- |
| `Directory\shell`, `Drive\shell` | The verb `ariadne`, which becomes the default |
| `CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}` | `Win+E` |

A default verb that was there before is written down and comes back when Ariadne is turned off. If
the executable was moved, start it once from its new place, and it corrects the keys.

For setting up a PC with a script, `ariadne.exe --set-default` and `ariadne.exe --remove` do the
same as the menu. `ariadne.exe <folder>` opens a folder, and `ariadne.exe /select,<file>` selects a
file in its folder.

Settings are in `%AppData%\Ariadne\settings.txt`. To remove Ariadne, turn the takeover off, then
delete the executable and this folder.

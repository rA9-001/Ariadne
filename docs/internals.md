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
| Sort by type, from the click until it is drawn | 460 ms | 6 ms |
| Sort by date | 24 ms | 5 ms |
| Sort by size | 32 ms | 4 ms |
| Sort by name | 31 ms | 3 ms |
| Filter, from the first letter until it is drawn | 33 ms | 3 ms |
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
- **Numbers are not compared at all.** Dates, sizes and types are dealt out by their digits, eleven
  bits at a time, and only as many as they differ in.
- **The filter does not look at names one by one.** All of them are one text, and it looks at 16
  letters at once for the word that is in the fewest names. For 100,000 names and three words that
  takes 0.5 ms instead of 11 ms.

What is left of these times is mostly drawing.

## Searching

Everything below `C:\Windows`, 233,000 names in 60,800 folders that Windows has in its cache
already, from pressing `Enter` until all results are on display:

| | |
| --- | --- |
| `dir /s /b` | 13.6 s |
| Ariadne, for the first time | 1.1 s |
| Again, 81 results | 0.016 s |
| Again, 50,000 results | 0.044 s |

The first search is as fast as it gets. Opening sixty thousand folders takes Windows about a
second, no matter which of its functions is asked, and with how many threads. Ten of them do it on a
processor with ten cores and twenty threads. Twenty took longer, because opening folders is work
for the file system, where two threads on a core wait for each other.

So the way to be faster is not to open them again:

- **A search leaves behind what it saw**, one file per drive in `%LocalAppData%\Ariadne`. The next
  one looks through that. Windows only loads the parts of the file that are needed, and they count
  as its cache and not as memory of Ariadne.
- **NTFS keeps a journal of all changes**, and everybody may read which folder each one was in. That
  takes a few milliseconds. Only the folders it names are read again. There is no service that has to
  run in between, and no administrator is needed.
- **The journal only goes back so far.** That depends on how much happens on the drive. On the PC
  used here, which is never at rest, it was seven hours. If the last search was before that, what
  the file says is on display at once, while all folders are read again. Then the results are
  replaced.
- **A search that is stopped keeps what it has read**, and the next one goes on from there. When the
  window is closed in the middle of it, nothing is left behind.

**Sizes and dates** are in the file next to the names, so a search for them is not slower. In the
same `C:\Windows`, `>100mb` takes 0.015 s. The sizes of folders come from there, too: adding up all
172,000 files below its 86 folders takes 0.006 s, and 1.2 s without the file. `FileSystemObject`, which
Windows has for scripts, needs 7.1 s, and gives up on `System32` and other folders it may not read
completely. Ariadne counts what it can read there.

**Contents** are not in the file. Ariadne looks for names, sizes and dates first, and only opens what is
left. Half of the processor's threads read at the same time, 114 MB of text in 0.03 s, where `findstr`
needs 0.44 s.

- Text can be UTF-8, UTF-16 or in the old characters of Windows.
- Word, Excel, PowerPoint, OpenDocument and e-books are ZIP files with text in them, and are unpacked in
  memory. So are files within a ZIP file that is open in Ariadne.
- Files that never have text in them, such as pictures and programs, are left out, and so is what is only
  in the cloud, because reading it would download it.
- PDF files are left out as well. Windows has nothing that reads them on every PC.

The file is only a cache. Without it, or if it is damaged, the folders are read. For 3.4 million
names it has 195 MB, and writing it takes up to 70 MB of memory for those seven seconds.

Some things follow from this:

- The size and date of a file that a program is still writing to can be those of the last search.
  They are right as soon as the program closes it.
- Network drives and other file systems have no such journal, so every search there reads all
  folders.
- The same goes for an Ariadne that was started by an app from the Store. Windows shows it private
  files of that app within `AppData`, which the journal knows nothing about.

`ARIADNE_PROFILE` names a folder for the file and the settings, to try something without touching
the real ones. With it, `cargo test --release speed_of_search -- --ignored --nocapture` times the
search, and `cargo test --release a_real_folder -- --ignored --nocapture` compares what it finds with
and without the file.

## What did not help

Measured, and left out: a larger buffer for reading folders, building for speed instead of size,
other ways to ask Windows for icons, and loading the icon of folders before anything needs it.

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

What was undone can be done again with `Ctrl+Y`, until Ariadne changes something else. Undoing a copy
puts it into the recycle bin and does not delete it, and `Ctrl+Y` takes it out again.

## ZIP files

At the end of a ZIP file is a list of everything in it. Ariadne reads only that to show it, so a file
with 100,000 entries in 200 folders is on display after 0.07 s and takes 10 MB of memory until it is
closed.

Everything in there is packed on its own. Up to eight threads unpack at the same time, each with its
own files, and compare the checksums. What is damaged is not kept. "Windows" is the part of it that the
Explorer uses, asked to unpack the same file:

| ZIP file | Ariadne | Windows | `tar.exe` |
| --- | --- | --- | --- |
| 1,000 small files, 4 MB | 0.38 s | 12.9 s | 0.90 s |
| 6 large files, 150 MB | 0.13 s | 1.3 s | 0.40 s |

- **No name leads out of the folder** that is unpacked into, and no file gets larger than the list
  says.
- **If the ZIP file is from the internet**, so is everything that comes out of it, and Windows warns
  about programs as usual.
- **Windows does what needs a question**: passwords, names that are taken, folders that need
  administrator rights, and methods of packing that are rare.
- **Other programs get real files.** Copying unpacks nothing yet. Only when another program asks for
  the files, or they are dropped there, they are unpacked into `%TEMP%\Ariadne`. A file that is opened
  from a ZIP file is there as well, and cannot be changed, because the change would be lost. What is
  older than a day is deleted.

**Packing** cuts every file into blocks of 1 MB, which up to sixteen threads pack at the same time and
which are written one after another. So one large file is as fast as many small ones. The result is as
large as that of Windows, within one percent:

| | Ariadne | Windows | `tar.exe` |
| --- | --- | --- | --- |
| 1,000 small files, 4 MB | 0.03 s | 7.0 s | 0.28 s |
| 6 large files, 150 MB | 0.32 s | 3.6 s | 2.9 s |

If a file cannot be read, or the work is stopped, no ZIP file is left behind.

## Thumbnails

Off until they are turned on, and then only for folders with a picture or a video in them. Windows makes
them and keeps them on the disk, the same ones the Windows Explorer shows. Ariadne asks for what is on
display and nothing else, the last one first, so that fast scrolling does not have to wait for what is
gone again. Up to eight threads do that, and most of them end when there is nothing left to do.

When all of them take more than 32 MB, those that were not on display lately are forgotten. Leaving the
folder forgets all of them. A file that is only in the cloud is not downloaded for its thumbnail.

## Network

"Network" lists the computers that Windows finds, and those with a network drive. Which folders are
shared, Ariadne asks the computer itself. If it wants a password, Windows
asks for it, and Ariadne never sees it. Names that end with `$` are hidden, as Windows intends.

## Drives

The start view asks every drive on a thread of its own. One that sleeps, or a network drive that is
not reachable, takes seconds to answer. After 100 ms the others are shown without it, and it gets
its numbers when it has them. They are asked for again when the window comes to the front.

Opening the start view takes as long as opening a folder: 67 ms until the window is complete, with
6.4 MB of memory.

## The recycle bin

Every drive has a folder `$Recycle.Bin` with one folder in it for each user. A deleted file is
called something like `$RA1B2C3.txt` there, and `$IA1B2C3.txt` next to it notes its old path, its
size and when it was deleted. Ariadne reads these directly. A note never changes, so each one is
read only once: with 10,000 files the first time takes 158 ms, and looking again after a change
23 ms.

Restoring is done by `IFileOperation` like everything else. The note goes with the file, also when
`Ctrl+Z` brings it back.

Emptying is not, because Windows takes about 2 ms for each file. Ariadne asks once and then deletes
the files directly, from eight threads:

| Files in the recycle bin | The list is empty | They are gone from the drive |
| --- | --- | --- |
| 10 | 2 ms | 3 ms |
| 100 | 3 ms | 20 ms |
| 1,000 | 3 ms | 0.14 s |
| 10,000 | 3 ms | 1.1 s |

The list does not wait for the drive. If the window is closed in the meantime, the process ends
when everything is deleted.

NTFS lets several threads open files at the same time, but takes their names out of a folder one
after the other. That is the limit: more threads, another order or calling the kernel directly make
no difference. Renaming the whole folder and deleting it later would take 2 ms in total, but it is
the folder Windows itself is watching, so it stays where it is.

Links are deleted, and not what they lead to. The note of a file goes after the file, so if the PC
is turned off halfway, the rest is still in the recycle bin. What cannot be deleted like this is
left for Windows, which says which program uses it or asks for administrator rights. Deleting only
some of the files in there works the same way.

## The order of a folder

Every folder has an order of its own. Only what differs from the usual order is kept, for the 300 folders that
were sorted last: as long as the window is open, or in `settings.txt` if the sorting is to be remembered.
The usual order is by name, with two exceptions. The recycle bin begins with what was deleted last, and the
folder for downloads with what came last.

- **When something came is when it was created here**, and not when it was changed. The Windows Explorer goes
  by the latter, so a file that keeps its old date on the way ends up far down.
- **Folders are not in front there**, so what was unpacked is next to the file it came in.
- **The headings are found by halving** the sorted list, not by looking at every date. Sorting and dividing
  100,000 files takes 4 ms, and 300 files 0.03 ms.
- **Windows needs 3 to 5 ms to say where downloads go**, but only the first time. The folder is read before
  that answer is needed, so opening one takes as long as it did without all this.

## Taking over from the Windows Explorer

All of this is under `HKEY_CURRENT_USER\Software\Classes`:

| Key | What for |
| --- | --- |
| `Directory\shell`, `Drive\shell` | The verb `ariadne`, which becomes the default |
| `CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}` | `Win+E` |

A default verb that was there before is written down and comes back when Ariadne is turned off. If
the executable was moved, start it once from its new place, and it corrects the keys.

**"Show in folder" in other programs** is a function of Windows. It opens the folder, which starts
Ariadne if it is the default. Then it waits for a window with that folder on a list that the shell
keeps, to have the file selected there. Without an entry on that list, the other program would wait for
twenty seconds. So a new window goes on it for up to ten seconds, answers that one question, and leaves.
From the call to the selected file, this takes 0.2 to 0.4 s. It only happens while Ariadne is the
default.

For setting up a PC with a script, `ariadne.exe --set-default` and `ariadne.exe --remove` do the
same as the menu. `ariadne.exe <folder>` opens a folder or a ZIP file, `ariadne.exe shell:RecycleBinFolder` the
recycle bin, and `ariadne.exe /select,<file>` selects a file in its folder.

Settings, pinned folders and, if they are to be remembered, the sorting and the tabs of the window that
was closed last are in `%AppData%\Ariadne\settings.txt`. To remove Ariadne, turn the takeover off, then
delete the executable, this folder and `%LocalAppData%\Ariadne`.

## Updating

There is no second program for updates, and nothing that runs in the background. Ariadne asks GitHub when
somebody chooses **Check for updates**, and never on its own. It says no more than its name.

- **Downloading and checking is done by Windows**, with `winhttp.dll` and `bcrypt.dll`. They are only
  loaded at that moment. In the program, all of it takes 22 KB.
- **The connection is encrypted**, and Windows checks the certificate. Size and SHA-256 have to be what
  GitHub says about the file, or it is not used. An older version is never installed.
- **A program that is running cannot be overwritten, but it can be renamed.** The new file is written
  next to the old one. Then the old one gets the ending `.before-update`, and the new one its name. If the
  second step fails, the first one is taken back. The next window deletes the old file as soon as nothing
  runs it any more.
- **The window starts again** with the same tabs, in the same place. Copying that is still going on is
  finished first, out of sight.

If somebody else could publish files under this account on GitHub, this would install them. There is no
signature that would prevent that.

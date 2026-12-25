# Storage

brenTV keeps two kinds of data. The **lists** of a provider have up to hundreds
of thousands of entries, come as a whole, and can be fetched again. What a
**person** did (favorites, history, positions, hidden entries, sources,
settings) is small, changes one entry at a time, and can't be fetched again.

Three ways to keep them were built and compared inside the same program:

- **One JSON file**: lists as mapped files of plain columns, and all of the
  person's data in one `state.json` that is replaced as a whole. The first
  drafts of 1.1 did this.
- **SQLite**: everything in SQLite.
- **Hybrid**: lists as mapped files, the person's data in SQLite.

**brenTV uses the hybrid.** SQLite is as quick as anybody can notice for the
person's data, and safer than what a program of this size would do itself. For
lists, the mapped files are not only quicker to import; they take half the disk
and notice every damaged byte, which SQLite does not.

## Results

2026-12-24, Intel i5-1240P (fast cores only), btrfs on an NVMe disk, Linux 7.3.9,
SQLite 3.55.0. Medians; the ways took turns. Libraries:

- *real*: 24,273 entries of a real Xtream account and playlist, with the marks
  of its person
- *playlist*: a public playlist of the IPTV-org project with 300 marks
- *large*: 160,000 made-up entries
- *years*: the same with 11,250 marks

### Starting

From opening the library to the first page of channels, and the same with the
start of a process that does nothing else. Cold: none of the files are in the
system's cache.

|  | One JSON file | Hybrid | SQLite |
| --- | ---: | ---: | ---: |
| real, warm, first page | 960 µs | 1.6 ms | 1.6 ms |
| real, warm, with the process | 2.6 ms | 3.3 ms | 3.3 ms |
| real, cold, first page | 1.9 ms | 2.7 ms | 2.2 ms |
| real, cold, with the process | 4.8 ms | 5.5 ms | 5.0 ms |
| large, warm, first page | 852 µs | 1.6 ms | 1.0 ms |
| large, warm, with the process | 2.5 ms | 3.2 ms | 2.5 ms |
| large, cold, first page | 4.5 ms | 5.4 ms | 4.4 ms |
| large, cold, with the process | 7.6 ms | 8.4 ms | 7.5 ms |
| years, warm, first page | 8.4 ms | 7.5 ms | 743 µs |
| years, warm, with the process | 9.6 ms | 8.7 ms | 1.9 ms |
| years, cold, first page | 12.7 ms | 12.3 ms | 5.2 ms |
| years, cold, with the process | 15.9 ms | 15.4 ms | 8.4 ms |

Memory that belongs to the process alone (mapped files are the system's cache,
and are given back when it needs them):

|  | One JSON file | Hybrid | SQLite |
| --- | ---: | ---: | ---: |
| real, first page | 676 KB | 909 KB | 741 KB |
| large, first page | 1.1 MB | 1.4 MB | 573 KB |
| years, first page | 6.4 MB | 6.5 MB | 573 KB |
| real, after a search | 1.4 MB | 1.6 MB | 2.4 MB |
| real, after everything | 2.2 MB | 2.5 MB | 2.7 MB |
| large, after a search | 7.1 MB | 7.3 MB | 11.8 MB |
| large, after everything | 9.6 MB | 9.8 MB | 13.1 MB |

### Size on the disk

|  | One JSON file | Hybrid | SQLite |
| --- | ---: | ---: | ---: |
| real | 1.3 MB | 1.3 MB | 2.5 MB |
| playlist | 1.8 MB | 1.9 MB | 2.6 MB |
| large | 9.3 MB | 9.3 MB | 17.1 MB |
| years | 10.2 MB | 10.1 MB | 18.0 MB |

brenTV 1.0 needs 9.9 MB for the real library.

### Import and refresh

Time of the background thread from lists in memory to lists on the disk, and
bytes written.

|  | One JSON file | Hybrid | SQLite |
| --- | ---: | ---: | ---: |
| real, first import | 13.9 ms, 1.6 MB | 16.5 ms, 1.6 MB | 55 ms, 2.7 MB |
| real, one new entry | 12.8 ms, 1.5 MB | 13.5 ms, 1.6 MB | 44 ms, 561 KB |
| real, two days later | 12.8 ms, 1.5 MB | 12.9 ms, 1.6 MB | 49 ms, 1.7 MB |
| playlist, first import | 12.1 ms, 2.1 MB | 14.6 ms, 2.0 MB | 41 ms, 2.7 MB |
| playlist, one new entry | 12.2 ms, 2.0 MB | 12.5 ms, 2.1 MB | 36 ms, 426 KB |
| playlist, 1% changed | 12.2 ms, 2.0 MB | 11.9 ms, 2.1 MB | 42 ms, 3.8 MB |
| large, first import | 24 ms, 9.7 MB | 25 ms, 9.7 MB | 234 ms, 17.4 MB |
| large, one new entry | 24 ms, 9.7 MB | 23 ms, 9.7 MB | 125 ms, 3.3 MB |
| large, 1% changed | 24 ms, 9.8 MB | 23 ms, 9.8 MB | 203 ms, 35.8 MB |

A refresh whose lists didn't change at all is recognized before any of this.

### Lists, search and scrolling

Time of the interface's thread, with a page of 36 tiles.

|  | One JSON file, real | Hybrid, real | SQLite, real | One JSON file, large | Hybrid, large | SQLite, large |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| List of a kind | 22 µs | 22 µs | 25 µs | 38 µs | 38 µs | 26 µs |
| List by name | 75 µs | 77 µs | 118 µs | 261 µs | 264 µs | 438 µs |
| Categories | 3.8 µs | 3.7 µs | 32 µs | 3.7 µs | 3.7 µs | 34 µs |
| A category | 12.8 µs | 11.4 µs | 85 µs | 176 µs | 177 µs | 210 µs |
| Favorites | 0.30 µs | 0.30 µs | 4.3 µs | – | – | – |
| History | 3.1 µs | 3.1 µs | 32 µs | – | – | – |
| First list | 722 µs | 709 µs | 74 µs | 1.2 ms | 1.2 ms | 82 µs |
| First search | 394 µs | 357 µs | 2.9 ms | 5.1 ms | 5.0 ms | 18.4 ms |
| First list by name | 2.0 ms | 2.5 ms | 4.0 ms | 18.7 ms | 19.3 ms | 41 ms |
| Search, one letter | 263 µs | 246 µs | 232 µs | 2.0 ms | 2.0 ms | 1.3 ms |
| Search, two letters | 56 µs | 57 µs | 122 µs | 802 µs | 813 µs | 847 µs |
| Search, three or more | 25 µs | 26 µs | 88 µs | 738 µs | 765 µs | 727 µs |
| Search, two words | 39 µs | 40 µs | 43 µs | 738 µs | 758 µs | 818 µs |
| Nothing found | 17.6 µs | 19.4 µs | 16.7 µs | 157 µs | 157 µs | 99 µs |
| Scroll by a page | 1.8 µs | 1.7 µs | 21 µs | 1.7 µs | 1.7 µs | 22 µs |
| Scroll by a jump | 1.8 µs | 1.8 µs | 68 µs | 1.9 µs | 2.0 µs | 68 µs |
| Open an entry | 0.40 µs | 0.40 µs | 1.9 µs | 0.50 µs | 0.50 µs | 1.9 µs |
| Other feeds | 6.8 µs | 6.8 µs | 2.4 µs | 61 µs | 58 µs | 5.8 µs |

The large library has no favorites or history. One frame at 120 Hz is 8.3 ms.

### Changes

Until a change is on the disk, and the bytes written for it. *SQLite, NORMAL*
doesn't wait for the disk and can lose the last changes when the power fails, so
*FULL* is the one to compare with: that is what the hybrid uses too. brenTV
writes on a thread of its own. SQLite alone was measured on the thread that
asks, and would need such a thread as well.

|  | One JSON file | Hybrid | SQLite, FULL | SQLite, NORMAL |
| --- | ---: | ---: | ---: | ---: |
| real, a position | 13.5 ms, 160 KB | 6.7 ms, 77 KB | 6.4 ms, 90 KB | 9.1 µs, 7 KB |
| real, a favorite | 13.6 ms, 191 KB | 6.7 ms, 75 KB | 6.3 ms, 78 KB | 17.3 µs, 8 KB |
| real, history | 13.6 ms, 199 KB | 6.7 ms, 77 KB | 6.6 ms, 84 KB | 39 µs, 14 KB |
| real, hiding | 13.7 ms, 194 KB | 6.4 ms, 77 KB | 7.2 ms, 103 KB | 340 µs, 34 KB |
| years, a position | 19.9 ms, 1.0 MB | 7.1 ms, 80 KB | 6.6 ms, 80 KB | 13.1 µs, 10 KB |
| years, a favorite | 20 ms, 1.0 MB | 7.2 ms, 79 KB | 8.0 ms, 82 KB | 419 µs, 13 KB |
| years, history | 20 ms, 1.0 MB | 7.2 ms, 82 KB | 7.0 ms, 92 KB | 43 µs, 22 KB |
| years, hiding | 20 ms, 1.1 MB | 7.0 ms, 79 KB | 8.7 ms, 107 KB | 2.3 ms, 38 KB |

### All at once

Searches, changes of a position, and imports of the whole library side by side.
The longest times of SQLite, FULL are those of a search that waits for a change
to be written, which a thread of its own would spare it. Alone isn't always
quicker, since the processor slows down when there is little to do.

|  | One JSON file | Hybrid | SQLite, FULL | SQLite, NORMAL |
| --- | ---: | ---: | ---: | ---: |
| real, a search alone, p95 | 1.5 ms | 1.4 ms | 1.2 ms | 808 µs |
| real, a search during imports, p95 | 1.1 ms | 1.1 ms | 4.2 ms | 370 µs |
| real, the longest | 1.4 ms | 1.3 ms | 6.4 ms | 3.8 ms |
| real, a position is on the disk, alone | 13.6 ms | 6.8 ms | 6.7 ms | 70 µs |
| real, during imports | 29 ms | 16.5 ms | 10.7 ms | 25 µs |
| real, new lists are shown | 4.3 ms | 3.8 ms | 246 µs | 125 µs |
| large, a search alone, p95 | 7.3 ms | 5.8 ms | 3.8 ms | 1.6 ms |
| large, a search during imports, p95 | 6.3 ms | 4.9 ms | 2.6 ms | 1.8 ms |
| large, the longest | 6.5 ms | 5.8 ms | 19.6 ms | 19.7 ms |
| large, a position is on the disk, alone | 13.3 ms | 6.7 ms | 6.5 ms | 27 µs |
| large, during imports | 25 ms | 11.0 ms | 6.4 ms | 32 µs |
| large, new lists are shown | 3.1 ms | 1.9 ms | 176 µs | 106 µs |

## Reliability

`bench/hurt.py` runs a program that imports lists and changes marks, notes each
change that was reported as written, and then hurts it.

| | One JSON file | Hybrid | SQLite |
| --- | --- | --- | --- |
| Killed at a random moment, 40 times | nothing lost | nothing lost | nothing lost |
| Power fails, 160 times: what was not synced is dropped, kept or torn | nothing lost | nothing lost | FULL: nothing lost. NORMAL: up to 50 reported changes lost in 118 cases, never damaged |
| Disk full, 24 times | old library stays | old library stays | old library stays |
| Start with a full disk | opens | opens | opens |
| Lists: bit flipped, cut off, garbage, zeros; 400 times over all files | all noticed, fetched again | all noticed, fetched again | a flipped bit is not noticed in 10 of 50, even by `integrity_check`; all else is |
| The person's data, same damage | **does not open**; all is lost without a copy | cut off, garbage, zeros: all noticed, comes back from the daily copy. A flipped bit: 3 of 25 wrong and not noticed | 3 of 50 flipped bits not noticed, all else is; the same daily copy would do |
| Takeover from 1.0, killed or without power in the middle, 200 times | – | same result as without, 1.0's database and its log unchanged to the byte | – |

After a kill or a power failure during an import, one kind (say, channels) can
be new and another (movies) still old. Each is whole. This is so in all three,
since each kind is a file or a transaction of its own.

The power failures are simulated: a preloaded library records every write, sync
and rename, and the state of the disk is put together from what a disk may keep.
Without the syncs the same test finds damage nearly every time, so it does look
in the right places.

SQLite can have checksums for its pages (`cksumvfs`). The systems' libraries
don't include them, and they switch memory mapping off.

## How SQLite was tuned

`bench/src/lite.rs` is meant to be as good as SQLite gets for this program:

- Two databases: a long import never holds up a short write, and damage to a
  list stays with the lists.
- WAL, 1 GB of memory mapping, prepared statements that are kept, ids in the
  order of the provider, partial indexes, and one transaction for each kind.
- A refresh reads what is there and writes only the rows that changed.
- Lists by page through the index, never with `OFFSET`.
- Search: the names are kept in memory after the first one. Tried and slower:
  `LIKE`, an own function, and FTS5 with trigrams (also much larger).
- Pages of 1, 8 and 16 KB, no memory mapping, and an index of names were tried.
  4 KB with mapping is the quickest; the index makes the file a third larger.

All three gave the same answers to some thousand questions (`answers`) before
anything was measured. They share the parser, the interface's types and the
threads, so only storage differs.

## Why the hybrid

1. **The person's data goes into SQLite.** One JSON file writes everything for
   each change, which grows with the years, and one bad byte in it makes all of
   it unreadable. To do better oneself means a log, checksums and recovery:
   that exists, and is called SQLite.
2. **Lists stay mapped files.** Using them, nobody would notice a difference
   between the two. But an import or refresh takes a fraction of the time and
   work, the files are half as large, and each has a checksum. If one is
   damaged, it is fetched again; there is nothing to repair. (That would do for
   a damaged `catalog.sqlite` too, where the damage is noticed.) A new format
   needs no migration either: the next refresh writes it.
3. **SQLite alone would miss what 1.1 is for.** An import of 160,000 entries
   would be 4 times as quick as in 1.0 instead of 20 times, and the real library
   a quarter of 1.0's size instead of an eighth.
4. **They don't get in each other's way.** An import locks nothing that the
   person's changes wait for.

What speaks for SQLite alone: one way of storing instead of two; a library of
160,000 entries that has been used for years starts some milliseconds earlier
and with a few MB less; a refresh with one new entry writes a third of the
bytes; every new question is a line of SQL. Its code would not be smaller: about
1,300 lines for the tuned one, against 700 for `catalog.rs` and the searches in
`store.rs`. If lists ever get changed entry by entry, or
queries come that no scan can answer in time, lists should move to SQLite too.
`bench/` has it ready.

## How the hybrid keeps data safe

- `state.sqlite` uses WAL and `synchronous=FULL`: what the program has saved
  survives a power failure.
- New lists are on the disk before the state says anything about them.
- Once a day the state is checked and copied to `state.backup`. A damaged one is
  put aside, never deleted, and the copy takes its place, with a message. If the
  damage shows only while the program runs, everything is still in memory and is
  written to a new file.
- The checksum of each list is compared in the background at every start, which
  takes 0.4 ms for the real library and 2 ms for 160,000 entries (SQLite's own
  check of the same takes 19 and 148 ms). A damaged one is shown until its
  replacement is there.
- A part of a mapped file that the disk can't read would end a program (SQLite
  has the same trouble with its own mapping). brenTV reads zeros there, and the
  checksum tells.
- The library of brenTV 1.0 is only copied, and stays for good. SQLite opens the
  copy, since it makes and changes files beside a database that it only reads.
- A state of a newer version is not touched.

## Measure it yourself

```sh
cd bench && cargo build --release
python3 measure.py make real json hybrid sqlite     # see the top of the file
python3 hurt.py power 160 hybrid
```


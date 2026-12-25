# Benchmarks

Version 1.1 against 1.0.0, both release builds, on 2026-12-24. The machine has
an Intel i5-1240P and runs Artix Linux. *1.0.0* is the last version made with
Flutter, main at c91e823: it imports faster than the released 1.0.0, and its
downloads are 0.3 and 0.5 MB larger. The records of earlier versions are in the
[documents of 1.0.0](https://github.com/Magneedo/brenTV/blob/v1.0.0/docs/BENCHMARKS.md).

Speed, memory and processor time are measured on Linux only. For the iPhone
only the sizes are.

## Size

| | 1.0.0 | 1.1.0 | |
| --- | ---: | ---: | ---: |
| Linux, installed | 46.5 MB | 4.3 MB | −91% |
| Linux, download | 17.7 MB | 1.6 MB | −91% |
| iOS, IPA | 24.4 MB | 3.9 MB | −84% |
| iOS, app | 59.0 MB | 7.8 MB | −87% |
| Library of 24,290 entries | 9.9 MB | 1.3 MB | −87% |

The library is without SQLite's log (7.6 MB in 1.0.0's), which comes and goes.
1.1 also keeps a copy of what the person did, here 0.03 MB.

1.0.0 brought Flutter's engine and FFmpegKit; it used GTK 3 and libmpv from the
system. 1.1 uses libcurl, SQLite and fontconfig from the system, and libmpv as
before.

## The window

A real library of 24,290 entries in a window of 2880×1920 at 120 Hz, scale 1.5,
on a headless output of dwl. Medians of twelve starts, three runs of everything
else, and seven searches in each for two words.

| | 1.0.0 | 1.1.0 | |
| --- | ---: | ---: | ---: |
| From starting to the first frame with the list | 412 ms | 14 ms | 29× |
| Processor time of a start | 0.60 s | 0.04 s | about 15× |
| Last letter of a search to its results | 66 ms | 3 ms | 22× |
| Memory at rest (PSS) | 142 MiB | 8 MiB | 18× |
| Threads at rest | 51 | 9 | |
| Processor at rest | 0 | 0 | |
| Memory after 120 steps of the wheel (PSS) | 180 MiB | 28 MiB | 6.5× |
| Processor time of those 120 steps | 4.7 s | 0.8 s (0.7 to 1.4) | 6× |

Times are those of `wl_surface.commit` in the trace that `WAYLAND_DEBUG=client`
makes. For 1.0.0 the earliest frame that can hold the list counts, so its
numbers are lower bounds. The programs' files were in the page cache.

In the 6.2 seconds of scrolling 1.0.0 painted about 165 frames and 1.1.0 120, so
a frame costs 29 against 7 ms, 4 times less. 1.0.0 painted with the graphics
chip, whose work and memory aren't counted here; 1.1 paints with the processor.
The picture of the window (22 MB) is with the compositor in both.

## Playing inside the window

H.264, 1080p at 60 frames a second, decoded by VAAPI, over ten seconds. One run
of each version, on 2026-12-22.

| | 1.0.0 | 1.1.0 | |
| --- | ---: | ---: | ---: |
| Processor, of one core | 64% | 18% | 3.5× |
| The same with the compositor's share | 66% | 22% | 3.1× |
| Memory (PSS) | 256 MiB | 138 MiB | 1.9× |

In its own window, mpv does the same in both versions.

## Library

160,000 made-up entries (100,000 channels, 50,000 movies and 10,000 series in
100 categories each), served by the same process. Medians of five runs, taken in
turns.

| | 1.0.0 | 1.1.0 | |
| --- | ---: | ---: | ---: |
| First import, playlist | 1,003 ms | 49 ms | 20× |
| First import, Xtream | 950 ms | 60 ms | 16× |
| Refresh without changes, playlist | 327 ms | 5.5 ms | 59× |
| Refresh without changes, Xtream | 273 ms | 13 ms | 22× |
| Refresh with one new entry, playlist | 433 ms | 50 ms | 9× |
| Files, playlist | 63.0 MB | 13.6 MB | −78% |
| Files, Xtream | 50.2 MB | 8.6 MB | −83% |
| Peak memory, playlist | 170 MB | 135 MB | |
| Peak memory, Xtream | 190 MB | 150 MB | |

Of the peak memory, 73 MB (1.0.0) and 58 MB (1.1.0) are the made-up lists that
the benchmark holds itself.

A changed list is read as a whole, which is why one new entry costs as much as
an import. About 15 ms of each is the wait until the new list is on the disk, so
that no power failure can leave half of one; 1.0.0 doesn't wait. Without that
wait it is 39 ms for the playlist and 35 ms for Xtream.

Where 1.0.0 is faster: it answers with the first 36 results and asks again while
you scroll, and 1.1 has all of them at once. Opening a list takes 0.07 ms there
and 0.8 ms here. A search for a word that 16,000 names have takes
0.08 ms there and 0.9 ms here; for a word that no name has it is 7.5 ms there and
0.2 ms here. None of these can be noticed.

A refresh from a real provider took 0.7 s (two runs on 2026-12-22). 1.0.0 had
stored 1.6 s for its own two days before. The lists are now fetched side by
side; the provider takes nearly all of the time.

`cargo run --release --example bench [m3u|xtream]` repeats this part.
[STORAGE.md](STORAGE.md) compares ways to store the library.

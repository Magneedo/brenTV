# Benchmarks

Version 1.1 against 1.0.0, both release builds, on 2026-12-22. The machine has
an Intel i5-1240P and runs Artix Linux. The records of earlier versions are in
the [documents of 1.0.0](https://github.com/Magneedo/brenTV/blob/v1.0.0/docs/BENCHMARKS.md).

## Size

| | 1.0.0 | 1.1.0 | |
| --- | ---: | ---: | ---: |
| Linux, installed | 46.4 MB | 4.3 MB | −91% |
| Linux, download | 17.7 MB | 1.6 MB | −91% |
| iOS, IPA | 24.4 MB | 3.8 MB | −84% |
| iOS, app | 59.0 MB | 7.6 MB | −87% |
| A library of 24,290 entries | 17.0 MB | 1.3 MB | −92% |

1.0.0 brought Flutter's engine and FFmpegKit; it used GTK 3 and libmpv from the
system. 1.1 uses libcurl and fontconfig from the system, and libmpv as before.

## The window

A real library of 24,290 entries in a window of 2880×1920 at 120 Hz, scale 1.5,
on a headless output of dwl. Medians of twelve starts, three runs of everything
else, and seven searches in each for two words.

| | 1.0.0 | 1.1.0 | |
| --- | ---: | ---: | ---: |
| From starting to the first frame with the list | 418 ms | 14 ms | 30× |
| Processor time of a start | 0.58 s | 0.03 s | 19× |
| Last letter of a search to its results | 54 ms | 3 ms | 17× |
| Memory at rest (PSS) | 131 MB | 7 MB | 19× |
| Threads at rest | 51 | 7 | |
| Processor at rest | 0 | 0 | |
| Memory after 120 steps of the wheel (PSS) | 160 MB | 19 MB | 8× |
| Processor time of those 120 steps | 4.8 s | 1.2 s | 4× |

Times are those of `wl_surface.commit` in the trace that `WAYLAND_DEBUG=client`
makes. For 1.0.0 the earliest frame that can hold the list counts, so its numbers are lower bounds.
The programs' files were in the page cache.

1.0.0 painted with the graphics chip, whose work isn't counted here. 1.1 paints
with the processor.

## Playing inside the window

H.264, 1080p at 60 frames a second, decoded by VAAPI, over ten seconds.

| | 1.0.0 | 1.1.0 | |
| --- | ---: | ---: | ---: |
| Processor, of one core | 64% | 18% | 3.5× |
| Memory (PSS) | 256 MB | 138 MB | 1.9× |

What is left is mpv's own work. In its own window, mpv does the same in both
versions.

## Library

160,000 made-up entries (100,000 channels, 50,000 movies and 10,000 series in
100 categories each), served by the same process. Medians of five runs, taken in
turns.

| | 1.0.0 | 1.1.0 | |
| --- | ---: | ---: | ---: |
| First import, playlist | 1,026 ms | 35 ms | 29× |
| First import, Xtream | 980 ms | 38 ms | 26× |
| Refresh without changes, playlist | 347 ms | 8 ms | 43× |
| Refresh without changes, Xtream | 308 ms | 11 ms | 27× |
| Refresh with one new entry, playlist | 453 ms | 37 ms | 12× |
| Search for a word (16,000 results) | 4.8 ms | 0.9 ms | 5× |
| Search for two words | 3.7 ms | 0.7 ms | 6× |
| Files, playlist | 79.9 MB | 13.5 MB | −83% |
| Files, Xtream | 67.1 MB | 8.5 MB | −87% |
| Peak memory, playlist | 168 MB | 137 MB | −18% |
| Peak memory, Xtream | 187 MB | 149 MB | −20% |

1.0.0 answers a search with the first 36 results and asks again while you
scroll; 1.1 has all of them at once. Peak memory includes about 35 MB of made-up
lists that the benchmark itself holds. A changed list is read as a whole, which
is why one new entry costs as much as an import.

Refreshing the real library over the network took 0.7 s instead of 1.6 s; the
provider takes nearly all of that.

`cargo run --release --example bench [m3u|xtream]` repeats this part.

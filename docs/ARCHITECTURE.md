# Architecture

One Rust crate. On Linux it is the whole program; on iOS it is a static library
that a Swift shell puts on the screen. There is no web view, async runtime or
widget framework.

```
main.rs ─ surface, video, speak      Linux: window, embedded mpv, screen readers
ios.rs ── ios/*.swift, convert.c     iOS: shell, Apple's player, converter
   │
app/      pages, dialogs, what plays, queues of recordings and downloads
ui/       the toolkit: widgets, text, painting
   │
store     the library and every question the pages ask it
catalog   the providers' lists        state    everything else that is kept
refresh   makes catalogs              save     keeps the state in SQLite
                                      old      takes over what 1.0 had
guide, hls, alike, media, relay, convert, sync
net       curl (Linux) or URLSession (iOS)
jobs      background threads, and their results for the interface
```

## Threads

The interface thread owns the library and everything on the screen, so nothing
there needs a lock. Work that waits for the network or a disk runs in `jobs`
and comes back as a closure that the interface runs between frames. State is
written by a thread of its own.

Nothing runs while nothing happens: there is no timer unless something has a
next moment, such as the end of a program on the screen, a recording that is
scheduled or a download that waits.

## Library

Data is in `~/.local/share/xyz.brendynmarroquin.brentv` on Linux and in
Application Support on iOS.

- **`<source>-live`, `-movies`, `-series`**: a provider's lists, one file per
  kind. A file holds plain columns (`catalog.rs`): numbers, where names end, all
  names in one run, and only the columns the provider fills. It is mapped into
  memory, so opening one costs next to nothing at any size. A checksum tells
  whether it is whole. Searching looks through the run of names. Addresses of an
  Xtream account are put together when they are needed and are not in the file.
- **`state.sqlite`**: sources, favorites, history, positions, settings,
  recordings, downloads and hidden entries. An entry a person did something with
  is a row (`save.rs`), so a new position writes that row and no more. A change
  is on the disk before anything else counts on it.
- **`state.backup`**: a copy of it, made once a day after a check of the whole.
- **`<source>-episodes/`**: one file for each series that was opened.

What a person did with an entry is kept by the provider's own identity for it
(`live number`, or address and name in a playlist), never by its name alone or
its place, so it survives every refresh.

Lists can be fetched again, and what a person did can't, which is why they are
kept in different ways. [STORAGE.md](STORAGE.md) compares both ways, and has the
measurements.

A damaged list is fetched again, and stays until the new one is there. What a
failing disk can't read of a mapped file would end the program; `catalog.rs`
catches that and puts zeros there, which the checksum then finds. A damaged
`state.sqlite` is put aside, and the copy takes its place. If the damage shows
while the program runs, all of it is still in memory and goes into a new file.
If it can't be opened for another reason, or is from a newer version, the
program says so and writes nothing.

### Refresh

`refresh.rs` fetches the lists of a source side by side, at most four at a time
besides the short ones of categories. A list whose bytes are the same as last
time is done there. Otherwise it is cut into pieces that all cores read at once,
straight into new columns, and the new file takes the place of the old one.

A kind that fails, or comes back empty, keeps its old list. When few categories
are chosen, only those are asked for.

### Alternate feeds

`alike.rs` takes quality and backup words out of a channel's name; numbers, `+1`
and country prefixes stay. Channels that are alike then are feeds of each other,
across sources. Links that brenTV 1.0 stored go first.

### Earlier versions

When there is a `db_rust.sqlite` and no `state.sqlite`, `old.rs` reads the
library of brenTV 1.0, from a copy. It neither changes nor ever removes that
database.

## Interface

`ui/` describes the whole window anew in every pass. A pass with an event lets
widgets answer it; one without is painted. Painting lists shapes first and
compares them with the frame before: only what changed is painted, by the
processor, into memory that is shared with the compositor. Large areas are
painted by several cores. On iOS the picture goes to the layer as it is.

Letters are shaped with swash and drawn once into small masks. On iOS CoreText
draws them.

The embedded player is a surface of its own below the window's. mpv paints
there, and the compositor puts the two together.

## Players

`play.rs` tells mpv what to do as lines of JSON over a pair of sockets, whether
it runs as its own program or as a library in ours. Both follow the same rules
for retries, feeds, positions and channel keys.

On iOS, Apple's player shows everything. `relay.rs` looks at a live stream
first. If Apple's player can't show it, it goes through the converter
(`ios/convert.c`, with FFmpeg's libraries): picture and sound that Apple knows
only get another container, other pictures are encoded again by the phone's
encoder and other sound by FFmpeg's.
The result is HLS from a server inside the app, behind an address nobody can
guess. Films work the same way, and can be watched while they convert.

## Connections

A provider allows a few connections. `dvr.rs` counts them for the player,
recordings and downloads together. Playback and recordings go first; downloads
wait and go on later. If the last one is taken by the channel that plays, a
recording saves what the player gets instead of opening another.

## Logins

Providers put logins into addresses. Errors that can be seen therefore never
hold an address, and nothing is logged. Redirects from `https` to `http` are
refused.

## Automatic sync

The server is any HTTPS folder that answers GET and PUT for `<folder>/<name>`,
with 404 when there is no copy yet. `name` is the first 16 bytes of
HMAC-SHA256(number, "brenTV mailbox v1") in hex. The copy is `brenTV-mailbox-1`,
a 12-byte nonce and ChaCha20-Poly1305 output under HMAC-SHA256(number, "brenTV
mailbox key v1"), with the header and name as associated data. Its content is
padded to a multiple of 4 KiB. Entries are named by HMACs, so neither titles
nor provider details reach the server.

A run downloads the copy, merges it, and uploads the union if that differs,
including items this device can't match. For each item the latest change wins,
also a removal or a rewind; ties favor removing a star and the larger position.
Each device keeps its own order of favorites. The copy holds the latest 36
entries of the history. Dates over a day ahead are ignored.

Two devices that upload in the same moment can overwrite one another. Sync the
one with the missing change again, then the others. A copy that can't be read
stays in place, and the app reports it.

The server sees the name of the copy, your IP address, the time and the padded
size. Someone who knows the name can replace or delete the copy, and could put
back an older one, but can't read or change it. To shut out a device, delete the
copy and pair the others with a new number.

Versions 1.0 and 1.1 understand each other's copies and files.

## Tests

`cargo test` covers the parts without a window. `tests/library.rs` runs whole
imports against a small server, and takes over `1.0.0.sqlite.gz`, a library
that version 1.0.0 made. [BENCHMARKS.md](BENCHMARKS.md) says how speed was
measured.

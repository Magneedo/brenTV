# Linux

brenTV needs glibc 2.36 or later, as in Debian 12; before 2.39 a line about a
"weak version" at the start means nothing. It also needs:

| For | Needs |
| --- | --- |
| The window and keyboard | a Wayland desktop, libwayland-client and libxkbcommon |
| All text | fontconfig and a font |
| The library | SQLite 3.27 or later |
| The network | libcurl |

It finds the rest when it is there:

| For | Needs |
| --- | --- |
| Playback in its own window | `mpv` |
| Playback inside brenTV | libmpv (in `mpv` on Arch, `libmpv2` on Debian, `mpv-libs` on Fedora), EGL and libwayland-egl |
| Recordings | `ffmpeg` |
| Guides that are packed (`.xml.gz`) | zlib |
| Links and folders | `xdg-open` |

On Artix or Arch: `pacman -S mpv ffmpeg curl sqlite fontconfig`. The installer
does not check for any of this. brenTV starts no system service, and its
schedules only run while it is open.

## Install

```sh
tar xf brentv-1.1.0-linux-x86_64.tar.xz
brentv-1.1.0-linux-x86_64/install.sh
```

The program goes to `~/.local/lib/brentv`, with a link in `~/.local/bin`, and a
menu entry and icon in `~/.local/share`. For everybody on the machine use
`PREFIX=/usr/local`. `install.sh --uninstall`, with the same prefix, removes all
of it and leaves your library.

An update can be installed while brenTV runs; start it again afterwards. The
first start takes over what brenTV 1.0 had. The old library stays beside the new
one, unchanged, so installing 1.0 again brings you back to it.

## Keys

`?` shows them all. The ones for lists can be turned off in Settings → Keyboard
and search.

| In lists | |
| --- | --- |
| `/` | Search |
| `1`–`7` | Pages, as in the bar |
| Arrows, Home, End, Enter | Move and open |
| `F`, or hold Enter | Star |
| Ctrl+↑ / Ctrl+↓ | Move a favorite earlier or later |
| `G`, `R`, `H`, `L` | Guide, record, hide, your own videos |
| Delete | Remove from the history |
| Ctrl+`+`, Ctrl+`-`, Ctrl+`0` | Size of everything |

| In both players | |
| --- | --- |
| PgUp / PgDn | Next and previous channel |
| `a` / `A` | Next and previous feed of the channel |
| Backspace | The channel before this one |
| F1–F9 | Your first nine favorite channels |
| `i` | What is shown, and what is on |
| `r` | Record, or stop recording |
| Digits, Enter | Channel by its place in the provider's list, if turned on |

mpv keeps its own keys besides these, and your `mpv.conf` applies. The player
inside brenTV has Space, `←`/`→` (5 seconds), `↑`/`↓` or the wheel (volume),
`M`, `F` (fullscreen), `Z` (fill the window), Tab or a right-click (menu), Esc
and `Q`.

## Playback

Settings → Playback chooses the player. **External mpv** keeps one window for
all channels, which makes switching fast; turn off *Reuse one mpv window* to get
a new one each time. **Embedded mpv** plays inside brenTV, with a menu at the
side for feeds, buffering, channels, tracks and facts about the stream. It
doesn't read `mpv.conf`.

- *Hardware decoding* is mpv's `hwdec`.
- *Cache seconds* and *Demuxer max MiB* say how much is loaded ahead.
- *Low latency for live channels* uses mpv's profile of that name.
- *Extra mpv arguments* are split as in a shell, but no shell runs.

A live stream that ends is tried again after 1, 2 and 4 seconds, and then with
the other feeds of its channel. Movies, episodes and your own files go on where
you stopped.

## Guide

Now and next come from the provider for what is on the screen, a request at a
time. The full guide shows six hours and up to seven days either way. Programs
the provider keeps can be played from it.

For a playlist, enter an XMLTV address in the source, or let its `url-tvg` tell
it, and turn on *XMLTV for M3U sources*. Channels are matched by `tvg-id`.

## Recordings and downloads

Recordings go to `~/Videos/DVR`, movies to `~/Videos/Movies` and episodes to
`~/Videos/Series`. Settings changes the folders, and how much earlier and later
than the program a recording starts and ends.

Quit brenTV normally to finish what it records. A recording that was cut off
keeps its `.ts` file, which plays from Media.

A recording has its own connection to the provider when one is free, and then
goes on when you change the channel. Otherwise it saves what the player gets,
until the channel changes. Some providers report more connections than they
allow: if one stream cuts off another, set *Provider streams at once* to 1.

A download that loses its connection goes on by itself. It gives up after ten
tries in about eight minutes without getting any further. *Downloads* shows when
the next try is, and *Retry now* doesn't wait for it.

## Window managers

The window's app id is `xyz.brendynmarroquin.brentv`. In dwl with swallowing,
mpv takes the place of brenTV while it plays with this rule, which
[brendwl](https://github.com/Magneedo/brendwl) has:

```c
/* app_id  title  tags  isfloat  isterm  noswallow  monitor  width%  height% */
{ "brentv", NULL, 0, 0, 1, 0, -1, 0, 0 },
```

## When something is wrong

- **No picture, or a slow one:** try *Hardware decoding* → `no`. If mpv picks a
  wrong output, add `--gpu-context=wayland` to the extra arguments.
- **mpv doesn't start:** check `mpv --version` and the extra arguments.
- **The library is damaged:** brenTV goes back to its copy of the day before and
  says so. The damaged file stays beside it as `state.damaged-<time>`. Damaged
  lists are fetched again. If the library can't be opened for another reason, brenTV says
  so and changes nothing.

The files are in `~/.local/share/xyz.brendynmarroquin.brentv`, which only you can
read. `state.sqlite` and its copy `state.backup` hold your logins as plain text.

## Build

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
scripts/package-linux.sh
```

Rust's version is in `rust-toolchain.toml`; it links with a C compiler.
Packaging also needs Python and xz.
The tests need libcurl, SQLite, zlib, fontconfig, a font and mpv, and no network.

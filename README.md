# brenTV

A small, fast IPTV player for Linux, iPhone and iPad: live TV, movies and
series from Xtream Codes accounts, M3U links and M3U files.

## What it is

One program of about 4 MB that starts at once and draws its own window. It is
written in Rust; on iOS a thin Swift shell puts it on the screen.

- **Lists** of channels, movies and series with instant search, categories,
  favorites in your own order, history and saved positions. They show names
  only and never load artwork. Hide what you don't want to see, and choose per
  source which kinds and categories to import.
- **Guide** with what is on now, a grid of six-hour windows, and catch-up where
  the provider keeps an archive. Playlists can use an XMLTV guide.
- **Playback** in [mpv](https://mpv.io), in a window of its own or inside
  brenTV, with keys for the next channel, the last one, your favorites and
  other feeds of the same channel. On iOS it is Apple's player, with Picture in
  Picture, background audio and lock-screen controls. What Apple can't play is
  converted on the phone while you watch.
- **Recordings** on Linux, now or scheduled from the guide.
- **Downloads** of movies, episodes and whole seasons, which go on where they
  stopped.
- **Private sync** of favorites, history and positions between your devices,
  through a folder on your own server or a file. Both are encrypted, and need no
  account.

brenTV began as a fork of [Fred TV Mobile](https://github.com/Fredolx/fred-tv-mobile)
by Frédéric Lachapelle (Fredolx), at its commit `6ed07a9` (2026-07-18), one
after v2.0.2. Version 1.1 is written anew, without Flutter. It takes over the
library, settings, recordings and downloads of earlier versions.

## Install

The [releases](https://github.com/Magneedo/brenTV/releases) have a package for
Linux (x86_64) and an unsigned app for iOS 15 or later.

**Linux.** Unpack the archive and run `./install.sh`. It installs to `~/.local`;
`PREFIX=/usr/local ./install.sh` installs elsewhere, and
`./install.sh --uninstall` removes it again. You need a Wayland desktop, mpv,
libcurl and fontconfig, and ffmpeg for recordings. More in
[docs/LINUX.md](docs/LINUX.md).

**iPhone and iPad.** Sign and install the IPA with a tool such as
[SideStore](https://sidestore.io). More in [docs/IOS.md](docs/IOS.md).

**From source.** With Rust and Python, `scripts/package-linux.sh` builds the
Linux package into `dist/`; `cargo run --release` just runs the program. On a
Mac with Xcode, `scripts/build-ios.sh` builds the IPA.

## Use

The first start asks for your provider: the address, user name and password of
an Xtream account, or a playlist. Add more under Settings → Sources, where you
can also refresh them.

Every channel has a menu (⋮, right-click or a long press) with favorites, other
feeds, the guide, recording and hiding. On Linux, `?` lists all keys: `/`
searches, `1`–`8` change pages, `F` stars, `G` opens the guide, `R` records.

Settings → Private sync connects your devices. Automatic sync needs a web folder
of yours that answers GET and PUT; [how it works](docs/ARCHITECTURE.md#automatic-sync)
says what the server can see.

## Layout

| Path | Contents |
| --- | --- |
| `src/` | Everything the app does; `main.rs` is the Linux window |
| `src/ui/`, `src/app/` | The interface toolkit, and the pages made with it |
| `ios/` | The Swift shell, Apple's player and the converter |
| `linux/` | Installer and desktop entry |
| `scripts/` | Packaging for both systems |
| `tests/`, `examples/` | Tests of the library, and a benchmark |
| `docs/` | [Linux](docs/LINUX.md), [iOS](docs/IOS.md), [architecture](docs/ARCHITECTURE.md), [benchmarks](docs/BENCHMARKS.md) |

## Related

[B-Reader](https://github.com/Magneedo/b-reader) reads feeds and books.
[brendwl](https://github.com/Magneedo/brendwl) is the window manager brenTV is
made for, and [brenOS](https://github.com/Magneedo/brenOS) the desktop around it.

## License

GNU Affero General Public License, version 3 or later; see [LICENSE](LICENSE).
Settings → About → Licenses lists everything built in.

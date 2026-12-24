# iPhone and iPad

brenTV needs iOS 15 or later. Its [releases](https://github.com/Magneedo/brenTV/releases)
have an unsigned IPA, which you sign with your own Apple account.

## Install

With a free Apple account, an app has to be signed again every seven days, and
three of them can be installed at once. [SideStore](https://sidestore.io) does
both on the phone itself; its [instructions](https://docs.sidestore.io) say how
to begin from Linux, macOS or Windows. Then open the IPA in SideStore.

Install an update the same way, over the app that is there. As long as the
bundle identifier stays the same, it keeps your library. The first start takes
over what brenTV 1.0 had.

With your own certificate and profile, sign the IPA with
[zsign](https://github.com/zhlynn/zsign) and install it with
[ideviceinstaller](https://github.com/libimobiledevice/ideviceinstaller):

```sh
zsign -k certificate.p12 -m profile.mobileprovision -o signed.ipa brentv-1.1.0-unsigned.ipa
ideviceinstaller install signed.ipa
```

Never put certificates, keys or pairing files into a repository.

## Playback

Everything plays in Apple's own player, with its controls, subtitles and Picture
in Picture. AirPlay can only take what plays without being converted, and hasn't
been tried. Sound goes on in the background if you want it to, and the lock
screen has the usual buttons. Settings → Playback has the switches.

Apple's player knows H.264 and HEVC pictures and AAC, AC-3 and E-AC-3 sound, and
only in some containers. brenTV looks at a stream first and converts what
doesn't fit while you watch, on the phone and with one connection to the
provider:

- **Live channels** with HEVC, MPEG-2 pictures or MP2 sound. If Apple's player
  gives up on a channel that looked fine, it is opened again converted, and from
  then on always is. *Convert every live channel* does so from the start.
- **Movies and episodes** in MKV, AVI and other containers. You can jump to any
  part that is converted already, which runs far ahead. The first text subtitle,
  an English one if there is any, can be turned on. This takes about the
  film's size of free space until the player closes.

Pictures and sound that Apple knows are copied as they are. Other pictures are
encoded again by the phone's encoder, other sound by FFmpeg's.

On iOS 15 a source with a user agent of its own for streams can't be played
directly: Apple's player takes one only from iOS 16.

## Files

Downloads and your own videos are in Files → On My iPhone → brenTV, and in Media
in the app. A download that isn't an MP4 is made into one when it is complete;
keep brenTV open for that. Subtitles that are pictures can't be taken along.
The other file is deleted once the MP4 has been checked. The same happens to a
video of your own that Apple's player can't show, when you open it.

## Build

On a Mac with Xcode, Rust and Python:

```sh
scripts/build-ios.sh             # dist/brentv-VERSION-unsigned.ipa
scripts/build-ios.sh simulator   # build/ios/Payload/brenTV.app
```

The first run also builds the parts of FFmpeg that the converter needs
(`scripts/build-ffmpeg.sh`), from its release and with a fixed checksum. On
GitHub, the *iOS* workflow does the same and keeps the IPA as `brentv-unsigned`.
It can be started by hand for any branch.

To sign it yourself in Xcode or elsewhere, keep the identifier
`xyz.brendynmarroquin.brentv`, or the app starts with an empty library.

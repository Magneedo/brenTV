#!/bin/sh
# Builds the parts of FFmpeg that ios/convert.c needs into build/ffmpeg-SDK,
# for "iphoneos" or "iphonesimulator". LGPL 2.1 or later; needs Xcode.
set -eu
# Its own tools have to run on this Mac.
unset IPHONEOS_DEPLOYMENT_TARGET
cd "$(dirname "$0")/.."
version=9.1
hash=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
sdk=$1 out=$PWD/build/ffmpeg-$1
[ ! -e "$out/lib/libavformat.a" ] || exit 0
mkdir -p build
cd build
[ -e ffmpeg-$version.tar.xz ] || curl -fsSLO https://ffmpeg.org/releases/ffmpeg-$version.tar.xz
echo "$hash  ffmpeg-$version.tar.xz" | shasum -a 256 -c
rm -rf "ffmpeg-$version" "$out"
tar xf ffmpeg-$version.tar.xz
cd ffmpeg-$version

min=-miphoneos-version-min=15.0
[ "$sdk" = iphoneos ] || min=-mios-simulator-version-min=15.0
# What providers and people's own files hold.
demuxers=matroska,mov,mpegts,mpegps,mpegvideo,avi,asf,flv,live_flv,ogg,rm
# How streams inside MPEG-TS, MPEG-PS and AVI are recognised.
probes=aac,ac3,eac3,dts,h264,hevc,loas,m4v,mp3,truehd
video=h264,hevc,mpeg1video,mpeg2video,mpeg4,msmpeg4v1,msmpeg4v2,msmpeg4v3,wmv1,wmv2,wmv3,vc1,vp6,vp6f,vp8,vp9,theora,flv,h263,mjpeg,rv10,rv20,rv30,rv40,svq1,svq3,cinepak,indeo3,indeo4,indeo5,msvideo1,dvvideo,ffv1,huffyuv,ffvhuff,utvideo,prores,mss2,zmbv
audio=aac,aac_latm,mp1,mp1float,mp2,mp3,ac3,eac3,dca,truehd,mlp,flac,alac,vorbis,opus,wmav1,wmav2,wmapro,wmavoice,wmalossless,cook,atrac3,sipr,ra_144,ra_288,qdm2,nellymoser,speex,amrnb,amrwb,adpcm_ima_qt,adpcm_ima_wav,adpcm_ms,adpcm_swf,pcm_alaw,pcm_mulaw,pcm_u8,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_f32le,pcm_bluray,pcm_dvd,dvaudio
text=subrip,srt,ass,ssa,webvtt,movtext
parsers=h264,hevc,mpegvideo,mpeg4video,vc1,vp8,vp9,h263,mjpeg,rv34,aac,aac_latm,mpegaudio,ac3,dca,mlp,flac,vorbis,opus,cook
./configure --prefix="$out" --enable-cross-compile --target-os=darwin --arch=arm64 \
  --cc="xcrun -sdk $sdk clang" --extra-ldflags="-arch arm64 $min" \
  --extra-cflags="-arch arm64 $min -fno-unwind-tables -fno-asynchronous-unwind-tables" \
  --enable-small --disable-everything --disable-programs --disable-doc --disable-debug --disable-avdevice \
  --disable-network --disable-autodetect --enable-videotoolbox --enable-zlib \
  --enable-demuxer=$demuxers,$probes --enable-decoder=$video,$audio,$text --enable-parser=$parsers \
  --enable-encoder=h264_videotoolbox,aac,webvtt,movtext --enable-muxer=mp4,hls,webvtt \
  --enable-bsf=aac_adtstoasc,extract_extradata,h264_mp4toannexb,hevc_mp4toannexb,vp9_superframe_split \
  --enable-filter=yadif,scale,format,aresample,aformat --enable-protocol=file
make -j"$(sysctl -n hw.ncpu)"
make install
cp COPYING.LGPLv2.1 LICENSE.md "$out/"

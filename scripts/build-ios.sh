#!/bin/sh
# Builds dist/brentv-VERSION-unsigned.ipa for iPhone and iPad, to be signed by
# SideStore or the like. Needs Xcode and Rust.
#
# With "simulator" it only makes build/ios/Payload/brenTV.app for that.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
export IPHONEOS_DEPLOYMENT_TARGET=15.0
sdk=iphoneos platform=iPhoneOS kind=
if [ "${1:-}" = simulator ]; then
  sdk=iphonesimulator platform=iPhoneSimulator kind=-sim
fi
target=arm64-apple-ios$IPHONEOS_DEPLOYMENT_TARGET${kind:+-simulator}
ffmpeg=build/ffmpeg-$sdk

scripts/build-ffmpeg.sh $sdk
cargo rustc --locked --release --lib --crate-type staticlib --target "aarch64-apple-ios$kind"

app=build/ios/Payload/brenTV.app
rm -rf build/ios
mkdir -p "$app" dist
xcrun --sdk $sdk clang -std=c17 -Os -Wall -Wextra -Werror -target "$target" \
  -I "$ffmpeg/include" -c ios/convert.c -o build/ios/convert.o
xcrun --sdk $sdk swiftc -swift-version 5 -Osize -wmo -module-name brenTV -target "$target" \
  -import-objc-header ios/brentv.h ios/*.swift build/ios/convert.o \
  -L "target/aarch64-apple-ios$kind/release" -lbrentv -lsqlite3 \
  -L "$ffmpeg/lib" -lavformat -lavfilter -lavcodec -lswresample -lswscale -lavutil -lz \
  -framework VideoToolbox -framework CoreMedia -framework CoreVideo \
  -Xlinker -dead_strip -Xlinker -no_exported_symbols -o "$app/brenTV"
xcrun strip -x "$app/brenTV"
xcrun ibtool --compile "$app/Launch.storyboardc" ios/Launch.storyboard
sed "s/VERSION/$version/; s/PLATFORM/$platform/" ios/Info.plist > "$app/Info.plist"
plutil -convert binary1 "$app/Info.plist"
cp ios/*.png "$app/"
scripts/licenses.py "aarch64-apple-ios$kind" "$ffmpeg" > "$app/licenses.txt"
[ -z "$kind" ] || exit 0

ipa=$PWD/dist/brentv-$version-unsigned.ipa
rm -f "$ipa"
(cd build/ios && zip -qr9X "$ipa" Payload)
ls -l "$ipa"

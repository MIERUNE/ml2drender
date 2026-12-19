#!/bin/sh
# Builds crates/apple/Ml2drenderFFI.xcframework (static library + C header + module map), the binary target of
# the Swift package in crates/apple, for iOS devices, iOS simulators and macOS, all arm64. Pure Rust, so it also
# builds on Linux: the Info.plist is written by hand instead of `xcodebuild -create-xcframework`.
# Also zips it (Ml2drenderFFI.xcframework.zip) and prints the zip's checksum. The zip is byte-identical on hosts of
# the same triple: cargo hashes the host into the metadata of build scripts and so of every crate above them. CI
# (build.yml's apple job and release.yml) builds on aarch64-apple-darwin, so an Apple silicon Mac gets its checksum.
#   --check  fail if Package.swift names this version's zip with another checksum (CI)
#   --write  point Package.swift at this version's zip and its checksum (release.yml, in the release's tag)
set -eu
mode=${1:-}
cd "$(dirname "$0")/.."
# Paths in panic locations made the same wherever it builds, so that the library is byte-identical.
RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$PWD=/ml2drender"
export RUSTFLAGS
out=crates/apple/Ml2drenderFFI.xcframework
rm -rf "$out"
libraries=""
for slice in aarch64-apple-ios:ios-arm64:ios: aarch64-apple-ios-sim:ios-arm64-simulator:ios:simulator \
  aarch64-apple-darwin:macos-arm64:macos:; do
  IFS=: read -r target id platform variant <<END
$slice
END
  rustup target add "$target"
  cargo build --locked -p ml2drender-apple --target "$target" --profile native
  # Headers in a folder of the module's name: Xcode copies every XCFramework's Headers into one folder.
  mkdir -p "$out/$id/Headers/Ml2drenderFFI"
  cp "target/$target/native/libml2drender_apple.a" "$out/$id/"
  cp crates/apple/include/* "$out/$id/Headers/Ml2drenderFFI/"
  libraries="$libraries
		<dict>
			<key>HeadersPath</key><string>Headers</string>
			<key>LibraryIdentifier</key><string>$id</string>
			<key>LibraryPath</key><string>libml2drender_apple.a</string>
			<key>SupportedArchitectures</key><array><string>arm64</string></array>
			<key>SupportedPlatform</key><string>$platform</string>${variant:+
			<key>SupportedPlatformVariant</key><string>$variant</string>}
		</dict>"
done
cat > "$out/Info.plist" <<END
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>AvailableLibraries</key>
	<array>$libraries
	</array>
	<key>CFBundlePackageType</key><string>XFWK</string>
	<key>XCFrameworkFormatVersion</key><string>1.0</string>
</dict>
</plist>
END
# Same mtimes, modes, order and no extra fields, so that the zip is byte-identical too.
zip=$PWD/$out.zip
rm -f "$zip"
(
  cd crates/apple
  find Ml2drenderFFI.xcframework -type d -exec chmod 755 {} + -o -type f -exec chmod 644 {} +
  TZ=UTC find Ml2drenderFFI.xcframework -exec touch -t 200001010000 {} +
  find Ml2drenderFFI.xcframework -type f | LC_ALL=C sort | TZ=UTC zip -qX -@ "$zip"
)
checksum=$(shasum -a 256 "$zip" | cut -d' ' -f1)
echo "$zip $checksum"
version=$(sed -n 's/^  "version": "\(.*\)",$/\1/p' packages/ml2drender/package.json)
url="https://github.com/Kanahiro/ml2drender/releases/download/v$version/Ml2drenderFFI.xcframework.zip"
case $mode in
--check)
  if grep -q "url: \"$url\"" Package.swift && ! grep -q "checksum: \"$checksum\"" Package.swift; then
    echo "Package.swift names $url with another checksum: write $checksum (\`pnpm build:apple --write\` on an Apple silicon Mac, or run release.yml)" >&2
    exit 1
  fi
  ;;
--write)
  sed -e "s|^\( *\)url: \".*\"|\1url: \"$url\"|" -e "s|^\( *\)checksum: \".*\"|\1checksum: \"$checksum\"|" \
    Package.swift > Package.swift.tmp
  mv Package.swift.tmp Package.swift
  ;;
esac

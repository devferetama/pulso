#!/bin/bash
# Builds Pulso.app (Apple Silicon and Intel), Pulso-mac.zip and a .dmg on a Mac. With "subir" it also publishes the zip.
#   scripts/mac.sh          build only
#   scripts/mac.sh subir    build and publish
# The upload key is read from the keychain. Save it once with:
#   security add-generic-password -a pulso -s pulso-subida -w
# Without it there, it is read from ~/.config/pulso/upload-key.
set -euo pipefail
cd "$(dirname "$0")/.."
[[ $(uname) == Darwin ]] || { echo "Este script se usa en un Mac"; exit 1; }
[[ ${1:-} == "" || ${1:-} == subir ]] || { echo "Uso: scripts/mac.sh [subir]"; exit 1; }

export MACOSX_DEPLOYMENT_TARGET=11.0
cargo build --release --target aarch64-apple-darwin --target x86_64-apple-darwin
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out=target/mac
app=$out/Pulso.app
rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$out/Pulso.iconset"
lipo -create -output "$app/Contents/MacOS/pulso" target/{aarch64,x86_64}-apple-darwin/release/pulso

cargo run --quiet --example icono -- "$out/icono.png"
for size in 16 32 128 256 512; do
  sips -z $size $size "$out/icono.png" --out "$out/Pulso.iconset/icon_${size}x${size}.png" >/dev/null
  sips -z $((size * 2)) $((size * 2)) "$out/icono.png" --out "$out/Pulso.iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$out/Pulso.iconset" -o "$app/Contents/Resources/Pulso.icns"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Pulso</string>
  <key>CFBundleIdentifier</key><string>cl.feretama.pulso</string>
  <key>CFBundleExecutable</key><string>pulso</string>
  <key>CFBundleIconFile</key><string>Pulso</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
codesign --force --sign - "$app"
ditto -c -k --keepParent "$app" "$out/Pulso-mac.zip"
mkdir "$out/dmg"
ditto "$app" "$out/dmg/Pulso.app"
ln -s /Applications "$out/dmg/Applications"
hdiutil create -quiet -volname Pulso -srcfolder "$out/dmg" -format UDZO -ov "$out/Pulso-$version.dmg"
rm -rf "$out/dmg" "$out/Pulso.iconset" "$out/icono.png"
echo "Listo: $app"

if [[ ${1:-} == subir ]]; then
  key=$(security find-generic-password -a pulso -s pulso-subida -w 2>/dev/null || cat ~/.config/pulso/upload-key)
  sum=$(shasum -a 256 "$out/Pulso-mac.zip" | cut -d' ' -f1)
  # The key goes through standard input, so it does not show up in the process list.
  printf 'header = "Authorization: Bearer %s"\n' "$key" | curl --config - --fail-with-body --silent --show-error \
    --upload-file "$out/Pulso-mac.zip" --header "X-SHA256: $sum" \
    https://media.ardenivo.com/pulso/subir/Pulso-mac.zip
  echo "Enlace: https://media.ardenivo.com/descargas/Pulso-mac.zip"
fi

#!/usr/bin/env bash
# Build a Debian package for the Sonarpad Linux terminal edition.
#
# Usage:
#   cargo build --release --bin sonarpad-linux
#   packaging/linux/build-deb.sh
#
# Overrides:
#   BINARY=/path/to/sonarpad-linux   binary to package
#   OUTPUT_DIR=/path/to/dist         where the .deb is written
#   DEB_VERSION=0.9.39-1             Debian version (forced: Cargo version + -1)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BINARY="${BINARY:-$ROOT/target/release/sonarpad-linux}"
OUTPUT_DIR="${OUTPUT_DIR:-$ROOT/dist}"

if [[ ! -x "$BINARY" ]]; then
  echo "error: binary not found or not executable: $BINARY" >&2
  echo "build it first: cargo build --release --bin sonarpad-linux" >&2
  exit 1
fi
command -v dpkg-deb >/dev/null || { echo "error: dpkg-deb is required" >&2; exit 1; }
command -v dpkg >/dev/null || { echo "error: dpkg is required" >&2; exit 1; }

CARGO_VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1)"
if [[ -z "$CARGO_VERSION" ]]; then
  echo "error: could not read version from Cargo.toml" >&2
  exit 1
fi
DEB_VERSION="${DEB_VERSION:-$CARGO_VERSION-1}"
if [[ ! "$DEB_VERSION" =~ ^[0-9][A-Za-z0-9.+~-]*$ ]]; then
  echo "error: invalid Debian version: $DEB_VERSION" >&2
  exit 1
fi

# The packaged binary must report the version we are about to stamp on it.
REPORTED="$("$BINARY" --version)"
if [[ "$REPORTED" != "sonarpad-linux $CARGO_VERSION" ]]; then
  echo "error: binary reports '$REPORTED', expected 'sonarpad-linux $CARGO_VERSION'" >&2
  exit 1
fi

# Debian version may carry a packaging revision (0.9.39-1) but its upstream
# base must match the binary/Cargo version, so a mistyped tag cannot publish
# a package that lies about its contents.
if [[ "$DEB_VERSION" != "$CARGO_VERSION-1" ]]; then
  echo "error: DEB_VERSION '$DEB_VERSION' != '$CARGO_VERSION-1'" >&2
  exit 1
fi

ARCH="$(dpkg --print-architecture)"
command -v readelf >/dev/null || { echo "error: readelf (binutils) is required" >&2; exit 1; }
command -v strip >/dev/null || { echo "error: strip (binutils) is required" >&2; exit 1; }
# Refuse to stamp a host architecture on a foreign-architecture binary.
MACHINE="$(readelf -h "$BINARY" | sed -n 's/.*Machine:[[:space:]]*//p')"
case "$ARCH:$MACHINE" in
  amd64:*X86-64*|arm64:*AArch64*|armhf:*ARM*) ;;
  *) echo "error: binary machine '$MACHINE' does not match architecture '$ARCH'" >&2; exit 1 ;;
esac
# Derive the glibc floor from the ELF itself, never hardcode it: a binary
# built on a newer distro must not claim to run on an older one.
GLIBC_MAX="$(readelf -V "$BINARY" 2>/dev/null | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -V | tail -n 1)"
if [[ -z "$GLIBC_MAX" ]]; then
  echo "error: could not determine required glibc version from binary" >&2
  exit 1
fi
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(date +%s)}"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

chmod 0755 "$STAGE"
install -d -m 0755 \
  "$STAGE/DEBIAN" \
  "$STAGE/usr/bin" \
  "$STAGE/usr/share/applications" \
  "$STAGE/usr/share/doc/sonarpad"
install -m 0755 "$BINARY" "$STAGE/usr/bin/sonarpad-linux"
strip --strip-unneeded "$STAGE/usr/bin/sonarpad-linux"
ln -s sonarpad-linux "$STAGE/usr/bin/sonarpad"
install -m 0644 "$ROOT/packaging/linux/sonarpad.desktop" \
  "$STAGE/usr/share/applications/sonarpad.desktop"
install -m 0644 "$ROOT/LINUX.md" "$STAGE/usr/share/doc/sonarpad/LINUX.md"
install -m 0644 "$ROOT/LICENSE" "$STAGE/usr/share/doc/sonarpad/copyright"
install -d -m 0755 "$STAGE/usr/share/man/man1"
gzip -9n -c "$ROOT/packaging/linux/sonarpad-linux.1" > "$STAGE/usr/share/man/man1/sonarpad-linux.1.gz"
chmod 0644 "$STAGE/usr/share/man/man1/sonarpad-linux.1.gz"
ln -s sonarpad-linux.1.gz "$STAGE/usr/share/man/man1/sonarpad.1.gz"

# Minimal Debian changelog for the packaged version.
{
  printf 'sonarpad (%s) unstable; urgency=medium\n\n' "$DEB_VERSION"
  printf '  * Linux terminal edition with OpenRouter audio description.\n\n'
  printf ' -- Sonarpad Linux fork <jhonata192@users.noreply.github.com>  %s\n' \
    "$(TZ=UTC date -R -d "@$SOURCE_DATE_EPOCH")"
} | gzip -9n > "$STAGE/usr/share/doc/sonarpad/changelog.Debian.gz"
chmod 0644 "$STAGE/usr/share/doc/sonarpad/changelog.Debian.gz"

# Derive library dependencies from the ELF NEEDED entries; fail on any
# library we cannot map, instead of shipping an incomplete Depends.
declare -A LIBPKG=(
  [libgcc_s.so.1]=libgcc-s1
  [libc.so.6]="libc6 (>= $GLIBC_MAX)"
  [libm.so.6]="libc6 (>= $GLIBC_MAX)"
  [ld-linux-x86-64.so.2]="libc6 (>= $GLIBC_MAX)"
  [ld-linux-aarch64.so.1]="libc6 (>= $GLIBC_MAX)"
  [libdbus-1.so.3]=libdbus-1-3
  [libssl.so.3]=libssl3t64
  [libcrypto.so.3]=libssl3t64
)
NEEDED_LIBS="$(readelf -d "$BINARY" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p')"
if [[ -z "$NEEDED_LIBS" ]]; then
  echo "error: no NEEDED libraries found in binary" >&2
  exit 1
fi
DEPENDS="ca-certificates, ffmpeg"
while read -r lib; do
  pkg="${LIBPKG[$lib]:-}"
  if [[ -z "$pkg" ]]; then
    echo "error: no Debian package mapping for needed library: $lib" >&2
    exit 1
  fi
  case ", $DEPENDS, " in *", $pkg, "*) ;; *) DEPENDS="$DEPENDS, $pkg" ;; esac
done <<< "$NEEDED_LIBS"
INSTALLED_SIZE="$(( ( $(find "$STAGE/usr" -type f -printf '%s\n' | awk '{t+=$1} END {print t+0}') + 1023 ) / 1024 ))"
cat > "$STAGE/DEBIAN/control" <<EOF
Package: sonarpad
Version: $DEB_VERSION
Section: editors
Priority: optional
Architecture: $ARCH
Maintainer: Sonarpad Linux fork <jhonata192@users.noreply.github.com>
Installed-Size: $INSTALLED_SIZE
Depends: $DEPENDS
Homepage: https://github.com/jhonata192/Sonarpad
Description: Accessible notepad and audio-description tool (Linux terminal edition)
 Sonarpad for Linux is an accessible terminal edition that reads and edits
 documents and can generate audio description for films with OpenRouter
 free video and text-to-speech models (bring your own API key).
EOF
chmod 0644 "$STAGE/DEBIAN/control"

# Clamp mtimes so identical inputs produce an identical .deb.
find "$STAGE" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
mkdir -p "$OUTPUT_DIR"
DEB="$OUTPUT_DIR/sonarpad_${DEB_VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$STAGE" "$DEB" >/dev/null
# Fail loudly if the package metadata does not parse back.
dpkg-deb --info "$DEB" >/dev/null
dpkg-deb --contents "$DEB" >/dev/null
if command -v sha256sum >/dev/null; then
  (cd "$OUTPUT_DIR" && sha256sum "$(basename "$DEB")" > "$(basename "$DEB").sha256")
fi
echo "$DEB"

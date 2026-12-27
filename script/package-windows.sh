#!/bin/sh
# Packages a Windows preview, on Windows with Git's Bash: package-windows.sh <version> <built app .exe>.
# The zip has the source, the app and Bun. The agent's dependencies hold links between folders, which a zip can't, so the
# app installs them the first time a project opens.
set -eu
version=$1
app=$2
root=$(cd "$(dirname "$0")/.." && pwd)
name="AnonCode-$version-windows-x86_64-preview"
out=$(pwd)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
dir="$stage/$name"

mkdir -p "$dir/bin"
git -C "$root" archive --format=tar "${ANONCODE_REF:-HEAD}" | tar -x -C "$dir"

# The baseline build, so it also runs on CPUs without AVX2.
bun_version=$(sed -n 's/.*"packageManager": *"bun@\([^"]*\)".*/\1/p' "$root/package.json")
[ -n "$bun_version" ] || { echo "package.json names no bun version" >&2; exit 1; }
zip=bun-windows-x64-baseline.zip
url="https://github.com/oven-sh/bun/releases/download/bun-v$bun_version"
curl -fsSL -o "$stage/$zip" "$url/$zip"
curl -fsSL -o "$stage/SHASUMS256.txt" "$url/SHASUMS256.txt"
(cd "$stage" && grep " $zip\$" SHASUMS256.txt | tr -d '\r' | sha256sum -c -)
(cd "$dir/bin" && 7z e -y -bso0 "$(cygpath -w "$stage/$zip")" bun.exe -r)
[ -f "$dir/bin/bun.exe" ]
cp "$app" "$dir/AnonCode.exe"

(cd "$stage" && 7z a -bso0 -tzip "$(cygpath -w "$out/$name.zip")" "$name")
(cd "$out" && sha256sum "$name.zip" > "$name.zip.sha256")
echo "$out/$name.zip"

#!/bin/sh
# Builds a signed release for the GitHub releases page: Elvora.app at the version given,
# zipped as Elvora-macOS.zip, with SHA256SUMS, SHA256SUMS.sig and BUILD-INFO beside it. The
# launcher's updater needs SHA256SUMS and its signature; BUILD-INFO ties the archive to its commit.
#
#     scripts/make-release.sh <version>       e.g. scripts/make-release.sh 0.1.1
#
# The private key is .release/release-signing.key (or ELVORA_RELEASE_KEY; CONCORDIA_RELEASE_KEY still works); its public half
# is release/release-signing.pub and Sources/ElvoraCore/ReleaseKeys.swift. To build and
# publish in one step, use scripts/publish-release.sh. ELVORA_ALLOW_DIRTY=1 bypasses the clean-tree
# guard for a documented throwaway test build.
set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
version="${1:-}"
if [ -z "$version" ]; then
    echo "usage: scripts/make-release.sh <version>" >&2
    exit 2
fi
. "$root/scripts/release-version.sh"
if ! is_release_version "$version"; then
    echo "a release version looks like 0.1.1, not $version" >&2
    exit 2
fi
# BUILD-INFO records HEAD, so refuse to package uncommitted tracked files or untracked source/tooling.
# The publisher exports ELVORA_ALLOW_DIRTY=1 only for its documented throwaway test releases.
if [ "${ELVORA_ALLOW_DIRTY:-0}" != 1 ]; then
    dirty="$(git -C "$root" status --porcelain --untracked-files=no)"
    untracked="$(git -C "$root" ls-files --others --exclude-standard)"
    if [ -n "$dirty" ] || printf '%s\n' "$untracked" | grep -Eq '(^|/)(Sources|Tests|scripts|release)/'; then
        echo "the working tree has uncommitted content; commit it before building a release" >&2
        exit 1
    fi
fi

key="${ELVORA_RELEASE_KEY:-${CONCORDIA_RELEASE_KEY:-$root/.release/release-signing.key}}"
pub="$root/release/release-signing.pub"
embedded="$root/Sources/ElvoraCore/ReleaseKeys.swift"
[ -f "$key" ] || { echo "no release key at $key; run scripts/release-signing.swift generate <name>" >&2; exit 1; }
[ -f "$pub" ] || { echo "no public key at $pub" >&2; exit 1; }

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT

# The keys the launcher trusts, read from the source rather than from release-signing.pub, so a
# signature is only accepted when the app that installs it trusts the signing key. Any number
# of keys works during a rotation.
sed -n 's/^[[:space:]]*\(ed25519 [A-Za-z0-9+\/=]* [A-Za-z0-9._-]*\)[[:space:]]*$/\1/p' "$embedded" > "$scratch/embedded.pub"
[ -s "$scratch/embedded.pub" ] || { echo "no Ed25519 key in $embedded" >&2; exit 1; }
sed -n 's/^[[:space:]]*\(ed25519 [A-Za-z0-9+\/=]* [A-Za-z0-9._-]*\)[[:space:]]*$/\1/p' "$pub" | sort > "$scratch/published.pub"
sort "$scratch/embedded.pub" > "$scratch/embedded.sorted"
if ! cmp -s "$scratch/published.pub" "$scratch/embedded.sorted"; then
    echo "release/release-signing.pub and ReleaseKeys.swift carry different keys" >&2
    exit 1
fi

out="$root/dist/releases/$version"
echo "building Elvora $version"
ELVORA_VERSION="$version" "$root/scripts/bundle.sh" "$root/dist/Elvora.app" >/dev/null

rm -rf "$out"
mkdir -p "$out"
# The updater unpacks the zip and looks for Elvora.app at its root, not inside a folder.
ditto -c -k --sequesterRsrc --keepParent "$root/dist/Elvora.app" "$out/Elvora-macOS.zip"
archive_sha256="$(shasum -a 256 "$out/Elvora-macOS.zip" | cut -d' ' -f1)"
commit="$(git -C "$root" rev-parse HEAD)"
cat > "$out/BUILD-INFO" <<EOF
version=$version
tag=v$version
commit=$commit
packaged_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
rustc=$(rustc --version 2>/dev/null || echo unknown)
swift=$(swift --version 2>/dev/null | head -n 1)
archive=Elvora-macOS.zip
archive_sha256=$archive_sha256
signing_key=release-2026-11
signature=SHA256SUMS.sig
EOF
(cd "$out" && shasum -a 256 Elvora-macOS.zip BUILD-INFO > SHA256SUMS)
swift "$root/scripts/release-signing.swift" sign "$out/SHA256SUMS" "$key" > "$out/SHA256SUMS.sig"
swift "$root/scripts/release-signing.swift" verify "$out/SHA256SUMS" "$out/SHA256SUMS.sig" "$scratch/embedded.pub"

unpacked="$scratch/unpacked"
mkdir -p "$unpacked"
ditto -x -k "$out/Elvora-macOS.zip" "$unpacked"
built="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$unpacked/Elvora.app/Contents/Info.plist")"
identifier="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$unpacked/Elvora.app/Contents/Info.plist")"
[ "$built" = "$version" ] || { echo "the zip holds Elvora $built, not $version" >&2; exit 1; }
[ "$identifier" = "org.elvora.launcher" ] || { echo "the zip holds $identifier, not org.elvora.launcher" >&2; exit 1; }

echo
echo "release $version in $out"
ls -lh "$out"
echo
echo "Publish it with scripts/publish-release.sh $version, or a GitHub release tagged v$version with"
echo "these four assets: Elvora-macOS.zip  SHA256SUMS  SHA256SUMS.sig  BUILD-INFO"

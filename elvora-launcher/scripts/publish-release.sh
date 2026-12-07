#!/bin/sh
# Builds and publishes one update: signs Elvora.app, creates GitHub release v<version> on the
# current commit and uploads Elvora-macOS.zip, SHA256SUMS, SHA256SUMS.sig and BUILD-INFO. The
# launcher's updater picks the release up as soon as it is live.
#
#     scripts/publish-release.sh <version> [--notes <file>] [--prerelease] [--allow-dirty]
#
# One-time setup:
#     brew install gh
#     gh auth login
#
# gh keeps its token in the login Keychain, so after that this script needs no browser and no
# copy of the release from hand. It refuses tracked uncommitted changes by default: the tag has
# to name the code the app was built from. Untracked files are reported but do not block, and
# --allow-dirty exists for a throwaway test release.
set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
usage() {
    echo "usage: scripts/publish-release.sh <version> [--notes <file>] [--prerelease] [--allow-dirty]" >&2
    exit 2
}

version="${1:-}"
[ -n "$version" ] || usage
. "$root/scripts/release-version.sh"
if ! is_release_version "$version"; then
    echo "a release version looks like 0.1.2, not $version" >&2
    exit 2
fi
shift

notes=""
prerelease=0
allow_dirty=0
while [ $# -gt 0 ]; do
    case "$1" in
        --notes)
            [ $# -ge 2 ] || usage
            notes="$2"
            shift 2
            ;;
        --prerelease)
            prerelease=1
            shift
            ;;
        --allow-dirty)
            allow_dirty=1
            shift
            ;;
        *) usage ;;
    esac
done

# Resolve the notes file before changing to the repository root.
if [ -n "$notes" ]; then
    case "$notes" in
        /*) ;;
        *) notes="$(cd "$(dirname "$notes")" && pwd)/$(basename "$notes")" ;;
    esac
    [ -f "$notes" ] || { echo "no notes file at $notes" >&2; exit 1; }
fi

command -v gh >/dev/null 2>&1 || { echo "GitHub CLI is not installed: brew install gh" >&2; exit 1; }
gh auth status >/dev/null 2>&1 || { echo "GitHub CLI is not signed in: gh auth login" >&2; exit 1; }
cd "$root"
[ -f "$root/release/notes-template.md" ] || { echo "missing release/notes-template.md" >&2; exit 1; }
gh repo view --json nameWithOwner -q .nameWithOwner >/dev/null 2>&1 || {
    echo "gh cannot read this repository; check gh auth login" >&2
    exit 1
}

untracked="$(git ls-files --others --exclude-standard)"
if [ -n "$untracked" ]; then
    echo "note: these untracked files will not be in tag v$version:" >&2
    printf '%s\n' "$untracked" | sed -n '1,10p' >&2
fi
if [ "$allow_dirty" -eq 0 ]; then
    if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
        echo "tracked files have uncommitted changes; commit them first, or pass --allow-dirty" >&2
        exit 1
    fi
    if printf '%s\n' "$untracked" | grep -Eq '(^|/)(Sources|Tests|scripts|release)/'; then
        echo "untracked source/tooling files must be committed first (or pass --allow-dirty)" >&2
        exit 1
    fi
    if ! git fetch origin main >/dev/null 2>&1; then
        echo "cannot reach origin/main; check the network and the remote" >&2
        exit 1
    fi
    if [ "$(git rev-parse HEAD)" != "$(git rev-parse origin/main)" ]; then
        echo "HEAD is not origin/main; push your commit before publishing" >&2
        exit 1
    fi
fi
if git rev-parse -q --verify "refs/tags/v$version" >/dev/null; then
    echo "tag v$version already exists" >&2
    exit 1
fi
if git ls-remote --exit-code --tags origin "refs/tags/v$version" >/dev/null 2>&1; then
    echo "tag v$version already exists on origin" >&2
    exit 1
fi

if [ "$allow_dirty" -eq 1 ]; then
    export ELVORA_ALLOW_DIRTY=1
fi
"$root/scripts/make-release.sh" "$version"

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
body="$scratch/notes.md"
if [ -n "$notes" ]; then
    # The note is the canonical document; the release title already carries its H1.
    sed '1{/^# /d;}' "$notes" | sed '/./,$!d' > "$body"
else
    printf 'Elvora %s for Apple silicon, macOS 14 or later.\n' "$version" > "$body"
fi
printf '\n' >> "$body"
cat "$root/release/notes-template.md" >> "$body"
out="$root/dist/releases/$version"

create_release() {
    gh release create "v$version" \
        "$out/Elvora-macOS.zip" "$out/SHA256SUMS" "$out/SHA256SUMS.sig" "$out/BUILD-INFO" \
        --title "Elvora $version" --notes-file "$body" --target "$(git rev-parse HEAD)" "$@"
}
if [ "$prerelease" -eq 1 ]; then
    create_release --prerelease
else
    create_release --latest
fi

# Make the tag local too, so the next bundle.sh/git describe names the version, not a commit.
if git fetch --tags origin >/dev/null 2>&1; then
    git rev-parse -q --verify "refs/tags/v$version" >/dev/null || echo "warning: v$version is not a local tag yet" >&2
else
    echo "warning: could not fetch tags; run git fetch --tags" >&2
fi

echo
echo "published:"
gh release view "v$version" --json tagName,url,assets --jq '"\(.tagName)  \(.url)", (.assets[] | "  \(.name)  \(.size) bytes")'

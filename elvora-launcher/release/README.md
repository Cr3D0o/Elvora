# Releases

Elvora updates come from this repository's GitHub releases. A release carries four files:
`Elvora-macOS.zip`, `SHA256SUMS`, `SHA256SUMS.sig` and `BUILD-INFO`. The launcher checks the
Ed25519 signature against the keys in `../Sources/ElvoraCore/ReleaseKeys.swift` before it installs
anything; `BUILD-INFO` records the commit and archive digest and is covered by `SHA256SUMS`.

## Publishing

One-time setup:

```sh
brew install gh
gh auth login
```

`gh` stores the token in the login Keychain; after that the browser is not involved.

Every update:

```sh
git commit ...
git push
scripts/publish-release.sh 0.1.2
```

`publish-release.sh` requires HEAD to be pushed to `origin/main` and refuses tracked
uncommitted changes or untracked files under `Sources/`, `Tests/`, `scripts/` or `release/`
(other untracked files only warn). It builds and signs the app, checks that the embedded keys
match `release-signing.pub`, creates tag `v0.1.2` on the current commit, uploads the four
assets and marks the release latest. Add `--notes notes.md` to replace the default release
notes.

Without `gh`, `scripts/make-release.sh 0.1.2` builds the same four files in
`dist/releases/0.1.2/` for uploading by hand. It refuses uncommitted tracked files and untracked
files under `Sources/`, `Tests/`, `scripts/` or `release/`; set `ELVORA_ALLOW_DIRTY=1` only for
the throwaway test build described below.

## The signing key

- Private key: `../.release/release-signing.key`, 32 raw bytes, mode 0600, gitignored.
  `scripts/backup-release-key.sh` stores a second copy in the login Keychain (service
  `Elvora release signing key`) and verifies it. Also keep an encrypted offline copy: if
  every copy is lost, installed launchers will refuse every future update signed with it.
- Public key: `release-signing.pub`. It must be identical to the `ed25519 ...` line in
  `../Sources/ElvoraCore/ReleaseKeys.swift`; `make-release.sh` refuses to build otherwise.
- Make a key: `scripts/release-signing.swift generate release-2026-11`.
- Sign arbitrary sums: `scripts/release-signing.swift sign SHA256SUMS`.

Restore the Keychain copy with:

```sh
security find-generic-password -s "Elvora release signing key" -a release-2026-11 -w \
    | base64 -D > ../.release/release-signing.key
chmod 600 ../.release/release-signing.key
```

## Testing the publisher

Use a throwaway prerelease, which the stable updater ignores, then delete it:

```sh
scripts/publish-release.sh 0.1.2 --prerelease --allow-dirty
gh release delete v0.1.2 --cleanup-tag --yes
```

`--allow-dirty` is passed through to `make-release.sh` as `ELVORA_ALLOW_DIRTY=1`; the release
still records the current commit in `BUILD-INFO`, so never use it for a real release.

## Rotating a key

1. Add the new public key line to both `release-signing.pub` and `ReleaseKeys.swift`.
2. Sign one release with both keys: run `release-signing.swift sign SHA256SUMS` once per key
   and concatenate the output into `SHA256SUMS.sig`.
3. Ship that release. Launchers that trust only the old key accept it and gain the new key.
4. After that, remove the old key line from both files and sign with the new key alone.

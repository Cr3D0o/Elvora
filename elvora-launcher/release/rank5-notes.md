# Elvora 0.9.0-rc.12 — Rank 5 runtime work and quieter notifications

This development prerelease continues the 0.9 series. It is not a stable release.

## Rank 5: opt-in runtime pipeline-ahead

- Adds an explicit, opt-in pipeline-ahead experiment for the owned VIctory runtime. The
  launcher opens the gate only for a warm, verified identity cache with a complete recorded
  manifest, a non-empty prebuilt key list and a host library that passes its seal check.
- Bounds the runtime's ahead queue and supports pressure pausing, while exposing the counters
  and evidence the launcher records for comparison.
- Keeps the experiment off by default. The first same-cache GTA VI pair admitted no ahead
  work and showed no frame-time gain; the feature is available only as an explicit test.
- Reuses a verified Elvora-owned VIctory runtime build when its source, host and executable
  state still match, falling back to a normal build after edits or replacement.
- Adds the runtime build wrapper's explicit protocol marker and the associated host/source
  binding checks, tests and documentation.

## Notifications and invitations

- Incoming game, party, SharePlay and Play Together invitations no longer draw an unsolicited
  toast, over-game banner or controller ring. They remain in the Friends and Party panels,
  where they can still be accepted or declined.
- Looking-for-group join requests stay in Find Players instead of announcing themselves.
- Challenge invitations no longer appear in, or toast from, the notification centre.
- Adds a themed notification bell with an unread badge and a themed notification list. The
  bell's badge, empty states, account switching and the notification cards follow the active
  theme; the old account's state is cleared on sign-out.
- Uses neutral confirmation copy after accepting a join request or redeeming a join code.

## Verification

- Full Swift suite: 1,630 core tests (21 skipped), 247 app tests (8 skipped), 19 CLI tests and
  11 Vision tests, all with zero failures.
- Ember and Whiteout notification, bell and call-banner previews were rendered and visually
  checked.
- The release is ad-hoc signed, not Developer ID signed or notarized. macOS may ask you to
  right-click Elvora.app and choose Open on first launch.

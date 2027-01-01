## Summary

<!-- What changed and why. Link the issue it closes, if any. -->

## Verification

<!-- Commands you ran and what they printed. Say plainly what was not tested. -->

- [ ] `cd elvora-launcher/rust && cargo test --workspace --locked`
- [ ] `cd elvora-launcher/rust && cargo check --workspace --locked`
- [ ] `cd elvora-launcher && swift test --filter ElvoraTests`
- [ ] Not applicable / explained below

## Checklist

- [ ] No game dumps, decrypted executables, keys, saves, profiles or `.Elvora` stores are included.
- [ ] New behaviour has a test that fails without the change.
- [ ] README or `docs/` updated when behaviour or the compatibility boundary changed.
- [ ] The change can be licensed under the current Elvora Source-Available Licence, and no incompatible code was copied in.

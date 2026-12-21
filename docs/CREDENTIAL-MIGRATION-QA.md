# Credential migration: phase one

Test with a disposable app profile and test accounts, not a real library. Use
the unchanged app backup to validate a restore, not your only live database.
Do not paste passwords, API keys, cookies, or authenticated URLs into reports.

This phase migrates remembered mirror, file-host and Booru logins; file-host,
Booru and Hydrus API credentials; and authenticated proxy passwords. GitHub
already uses the system vault. Post/archive passwords and existing session
caches are out of scope. New account passwords/API keys do not go into SQLite.
Existing live legacy rows and old backups are retained; a later, separately
reviewed migration will remove them only after native verification.

## Packaged-client acceptance

- On Windows, macOS, and Linux with Secret Service, start with an isolated
  profile populated by the prior build. Open the updated profile, check the
  credential is recognized after quitting and restarting, and verify the old
  fixture's SQLite row still exists. Verify Settings never returns the saved
  password or key to the form. Saved values show a checkmark; only Replace
  reveals a blank input. Test using the original credential and replacing and
  clearing it without re-entering it on restart.
- On Windows check the Generic Credential starts with `The Argonaut - <site>`.
  Upgrade from the artifact-only preview (v0.2.484) as well as a pre-vault
  build. An opaque preview entry is copied to the new name and read back
  before the old entry is removed. Check two disposable profiles remain
  separate, and removal does not restore the preview entry or the legacy
  SQLite value.
- Add and replace disposable credentials. For a failed replacement, confirm
  the established sign-in is preserved. For proxy/Hydrus endpoint or account
  changes, confirm no previous secret is attached to the new destination.
- Clear a migrated key or use Forget password, restart, and confirm the old
  SQLite value does not sign in again. An explicit Forget also signs out.
- Lock or disable the system vault in a disposable environment. Verify no
  plaintext fallback, useful error feedback, retained legacy data, and retry
  after unlocking. Anonymous functionality and signed update checks must still
  work without a GitHub token.
- Create a new update or manual backup/export and inspect only synthetic
  fixtures: copied legacy passwords/API keys should be absent; unrelated
  settings should remain. Existing backups and optimizer recovery copies are
  not modified automatically.
- A restored database on a different OS account or machine should not carry
  access to the prior vault. Do not promote to Testing or remove legacy copies
  based only on a build or a source review.

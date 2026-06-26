# notice.md — claude-quota (repo root)

Durable, cross-task handoff notes. Keep concise; update when something here changes.

## Release process (cargo-dist)

Releases are **tag-driven** via cargo-dist (`dist` 0.32.0).
Config: `dist-workspace.toml`. CI: `.github/workflows/release.yml`.

- **Targets: macOS only** — `aarch64-apple-darwin` + `x86_64-apple-darwin`. The tool reads the login
  Keychain via `security` and uses Secure Transport (native-tls), so other platforms are intentionally
  excluded. Do not re-add Linux/Windows targets.
- **Installer:** shell (`curl | sh`). Asset name: `claude-quota-installer.sh`. README links the
  `releases/latest/download/claude-quota-installer.sh` URL (stable across versions).

### Cut a release
1. Bump `version` in `Cargo.toml`.
2. `git tag vX.Y.Z && git push origin vX.Y.Z` (tag must match the Cargo version).
3. CI builds both arches + installer + checksums and creates the GitHub Release. No secrets needed
   (unsigned binaries; uses the built-in `GITHUB_TOKEN`).

### Known transient failure
The `host` job (ubuntu) runs `cargo metadata`, which can hit a transient crates.io network error
(seen once: `download of core-foundation-sys failed / curl failed`). Build jobs are unaffected.
Fix: re-run only the failed jobs — `gh run rerun <run-id> --failed` — no rebuild needed.

### Regenerating CI
After editing `dist-workspace.toml` or upgrading dist, run `dist generate`, then `dist plan` to
validate, and commit the updated `.github/workflows/release.yml`.

## Branching
Per-feature work lands on a `feat/*` branch merged `--no-ff` into `main`; merged `feat/*` branches are
kept (local + remote) as archives, never deleted.

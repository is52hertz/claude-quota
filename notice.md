# notice.md — claude-quota (repo root)

Durable, cross-task handoff notes. Keep concise; update when something here changes.

## Workspace layout

Cargo **workspace** (root `Cargo.toml` is a virtual manifest; shared
`[workspace.package] version` for lockstep releases):

- `crates/core` — lib `claude-quota-core`: Keychain, usage API, live OAuth
  `profile` API (authoritative plan/tier so upgrades like Pro → Ultra aren't
  masked by stale Keychain sign-in snapshots), config, cache, and `history`
  (sampling format + gradient math). Presentation-agnostic, **no terminal-UI
  deps**. Both binaries depend on it; share logic here, don't duplicate.
- `crates/cli` — bin `claude-quota`: the original slim CLI. Deps: core + clap
  (+ chrono, serde_json). Must **never** pull ratatui/crossterm — verify with
  `cargo tree -p claude-quota -e normal | grep -i ratatui` (expect empty).
- `crates/tui` — bin `claude-quota-tui`: optional full-screen btop-style
  history / gradient panel (extension). Heavy deps (ratatui, bundles crossterm)
  live **only here**. The slim CLI is unaffected.

History file: `~/.cache/claude-quota/history.jsonl` (JSON Lines, non-secret,
written by the TUI's sampler, ~7-day cap). Separate from `cache.json`.

## Release process (cargo-dist)

Releases are **tag-driven** via cargo-dist (`dist` 0.32.0).
Config: `dist-workspace.toml`. CI: `.github/workflows/release.yml`.

- **Targets: macOS only** — `aarch64-apple-darwin` + `x86_64-apple-darwin`. The tool reads the login
  Keychain via `security` and uses Secure Transport (native-tls), so other platforms are intentionally
  excluded. Do not re-add Linux/Windows targets.
- **GitHub runner override:** `dist-workspace.toml` pins `aarch64-apple-darwin = "macos-15"` under
  `[dist.github-custom-runners]` because GitHub retired `macos-14` on 2026-11-02 while `dist` 0.32.0
  still defaults ARM64 macOS builds to `macos-14`.
- **Installers:** shell (`curl | sh`). dist auto-discovers **both** binary packages, so each
  release produces two: `claude-quota-installer.sh` (slim; README links the stable
  `releases/latest/download/claude-quota-installer.sh` URL) and `claude-quota-tui-installer.sh`
  (the TUI extension). The `core` lib has no binary and is not released.

### Cut a release
1. Bump `version` under `[workspace.package]` in the **root** `Cargo.toml` (both binaries share it →
   lockstep).
2. `git tag vX.Y.Z && git push origin vX.Y.Z` (tag must match the workspace version). A package-less
   tag releases **all** dist-able packages at that version, i.e. both binaries together.
3. CI builds both binaries × both arches + installers + checksums and creates the GitHub Release. No
   secrets needed (unsigned binaries; uses the built-in `GITHUB_TOKEN`).
   - Run `dist plan` before tagging to confirm both apps + the stable `claude-quota-installer.sh`
     name appear. `release.yml` is generic (matrix computed at release time by `dist plan`), so
     adding a package needs no workflow edit.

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

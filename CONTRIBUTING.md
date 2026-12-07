# Contributing to modde

## Getting Started

### Prerequisites

- [Nix](https://nixos.org/) with flakes enabled (recommended)
- Alternatively: Rust 2024 edition toolchain, SQLite, and system dependencies for Iced

### Development Setup

```sh
# Clone the repository
git clone https://github.com/caniko/modde-rs.git
cd modde-rs

# Enter the dev shell (provides all dependencies)
nix develop

# Project-local cargo alias: `cargo xtask ...` runs `crates/modde-xtask`.
# It depends on the flake-pinned `harbor-xtask` git crate, so a fresh
# checkout may fetch harbor-rs.

# Build
cargo build --workspace

# Run tests
cargo xtask test

# Run clippy
cargo xtask lint

# Format check
cargo xtask check

# Regenerate the committed Nix tool schema
just export-tool-schema

# Validate mdBook output, local docs links, and command examples
cargo xtask docs-validate

# Run the GUI directly with development logging
cargo xtask gui

# Override GUI logging when needed
RUST_LOG=modde_ui=trace,modde_core=debug cargo xtask gui
```

### Nix shells

The default shell (`nix develop` or direnv) only covers application development:
build, run, test, lint, and debug. Activate website and release shells explicitly:

| Shell | Activate | Contains |
| ----- | -------- | -------- |
| default | `nix develop` (direnv) | Rust toolchain, rust-analyzer, cargo test/lint tools, formatters, archive tools for test fixtures |
| docs | `nix develop .#docs` | Default docs tooling plus `plinth-project` (Dioxus site generator), `visual-rubric`, mdBook — for `just website-serve` / `just website-audit` |
| release | `nix develop .#release` | Default dev packages plus packaging/signing/VM tools (cargo-deb, RPM/COPR, Flatpak, cosign/minisign, QEMU, Wine) — for `scripts/release-local-check.sh` |

Plinth is a project dependency for website outputs and Pages deployment. Keep it
out of the default shell: modde itself uses only Iced.

### Project Structure

```
crates/
  modde-core/     Core types, database, VFS, profiles, collision detection
  modde-sources/  Download backends (Nexus, Wabbajack, GitHub, MEGA, etc.)
  modde-games/    Game plugins, launcher detection, mod scanners
  modde-cli/      CLI interface (24 commands, 60+ subcommands)
  modde-ui/       GUI built with Iced
```

## Making Changes

1. Fork the repository on GitHub
2. Create a feature branch from `trunk`
3. Make your changes
4. Ensure `cargo xtask check` passes
5. Submit a pull request

### Code Style

- Follow existing patterns in the codebase
- Workspace-wide clippy pedantic warnings are enforced
- Use `thiserror` for error types, `anyhow` for CLI/application errors
- Prefer small, focused commits with clear messages
- `nix/tool-schema.nix` is generated via `just export-tool-schema`; do not hand-edit it

### Adding Game Support

Game plugins implement traits in `crates/modde-games/src/traits.rs`:

- `GamePlugin` for game detection, paths, and configuration
- `ModScanner` for filesystem-based mod discovery
- `SaveTracker` for save file management

See `crates/modde-games/src/cyberpunk/` for a complete example.

### Where things are

Use these workspace patterns when adding tests, benches, or coverage:

| Area | Entry point |
| ---- | ----------- |
| CLI test fixtures (isolates `MODDE_DATA_DIR` / `HOME` / XDG) | `crates/modde-cli/tests/common/mod.rs` |
| Wiremock HTTP-mocking pattern | `crates/modde-cli/tests/cli_nexus_status.rs`, `crates/modde-cli/tests/cli_install_mod.rs` |
| Criterion bench scaffolding | `crates/modde-core/benches/vfs_deploy.rs` |
| Proptest scaffolding | `crates/modde-core/tests/resolver_proptest.rs` |
| Concurrency / stress tests | `crates/modde-core/tests/concurrency_tests.rs` |
| Nexus base-URL override (point a client at a mock server) | `crates/modde-sources/src/nexus/mod.rs` — `base_url()` / `graphql_url()` |

The Nexus client honors `MODDE_NEXUS_BASE_URL` for REST v1 and
`MODDE_NEXUS_GRAPHQL_URL` for GraphQL v2; integration tests can point both at
wiremock instead of the live API.

#### Coverage

Use xtask for coverage (`cargo-llvm-cov` is in the devShell):

```sh
# Terminal summary
cargo xtask coverage

# HTML report at target/llvm-cov/html/
cargo xtask coverage --html

# lcov.info at target/llvm-cov/lcov.info (for badge/upload tooling)
cargo xtask coverage --lcov

# CI mode: gather once, write lcov + summary, fail under a threshold
cargo xtask coverage --ci --fail-under <N>
```

Run `cargo xtask coverage --ci` locally for threshold enforcement (GitHub
Actions runs the workspace test suite rather than a coverage gate). `--lcov`
writes `target/llvm-cov/lcov.info` for coverage badges and uploads.

#### Fuzzing

`cargo-fuzz` requires nightly Rust, whereas the workspace targets stable Rust
(`rust-version = "1.94"` in `Cargo.toml`, with stable Linux Cargo release builds
in `.github/workflows/release.yml`; `flake.nix` uses a nightly devShell
toolchain for development tooling). For stable-compatible property-style
fuzzing, follow the proptest example above and use `arbitrary`-based targets
instead of `cargo-fuzz`.

## Reporting Issues

GitHub Issues is not currently enabled on `caniko/modde-rs`. Submit fixes as a
pull request, or contact the maintainer at the address recorded in
`keys/maintainers.gpg`.

Include:

- modde version (`modde --version`)
- Operating system and distribution
- Steps to reproduce
- Expected vs actual behavior

## Releases

Release tags are bare semver names such as `0.2.0` or `1.0.0-rc.1`.
See the release workflow and table below for Fedora COPR wiring; this repo has
no separate COPR release document.

### Release tooling

- Run releases through `cargo xtask release {patch|minor|major|prerelease} -m "<message>"`.
- The xtask wrapper delegates to `simit release` from the devShell. For a new minor release candidate, use `cargo xtask release minor --pre rc.1 -m "Release 1.0.0-rc.1"`; for the next RC on an already-prerelease version, use `cargo xtask release prerelease --pre rc.2 -m "Release 1.0.0-rc.2"`.
- Tags are bare semver with no `v` prefix; [`.github/workflows/release.yml`](.github/workflows/release.yml) triggers on `[0-9]*`.
- Stable tags must match `X.Y.Z`. Prerelease tags must match `X.Y.Z-rc.N`, `X.Y.Z-beta.N`, or `X.Y.Z-alpha.N`.
- Every tag must have a matching `## [X.Y.Z] - YYYY-MM-DD` or `## [X.Y.Z-rc.N] - YYYY-MM-DD` heading in `CHANGELOG.md` before CI will build.
- Prerelease tags run the full build, signing, smoke, GitHub release, and Attic push, marked as prereleases (COPR also builds when COPR credentials are configured, or warns and skips when the project is inactive and credentials are missing). Stable-only channels are skipped: Homebrew, AUR `modde-bin`, winget, Scoop, Chocolatey, Flathub, and APT (the workflow has no crates.io publish step).
- COPR prereleases publish to `caniko/modde-rs-testing`; create that COPR project before the first RC tag.
- Keep the `## [Unreleased]` heading in `CHANGELOG.md` exactly as-is so simit can update it.
- `.github/workflows/ci.yaml`, `nix-builds.yaml`, `pages.yaml`, `prebuild.yaml`, and `release.yml` are generated by `simit` (manual edits are reported as `ci=drift` by `simit` drift checks); `flake.nix` is driven by `harbor-rs`.
- To republish specific downstream channels for an existing release tag, manually dispatch `.github/workflows/release.yml` with the `tag` and `channels` inputs (for example `channels: winget,chocolatey`).
- The rationale, revisit conditions, and other non-obvious choices live in the [Architecture reference](https://modde.tartanoglu.com/docs/reference/architecture.html) (see its "Release, packaging, and tooling decisions" section).

### Distribution channels

Pushing a release tag triggers [`.github/workflows/release.yml`](.github/workflows/release.yml),
which publishes a stable tag's artifacts to several channels; prereleases
publish only to the prerelease-safe subset. Credential preflight unconditionally
requires APT (`MODDE_APT_REPO_SSH_KEY`, `MODDE_APT_REPO_GPG_KEY`,
`MODDE_APT_REPO_GPG_KEY_ID`, `MODDE_APT_REPO_GPG_FINGERPRINT`,
`MODDE_APT_REPO_GPG_PUBLIC_KEY`) and Scoop (`SCOOP_BUCKET_TOKEN`)
credentials on every stable tag before any publisher probe; other external
publishers become required when active and may warn and skip only while
inactive. Treat any skipped publisher as a blocker for that channel in
production releases.

| Channel | Artifact / target | Publish gate | State |
| ------- | ----------------- | ------------ | ----- |
| GitHub release | tarballs, ZIP, AppImages, SRPM, SBOMs, signatures | always (stable + prerelease) | Wired; first release pending |
| Nix flake / home-manager | flake outputs | n/a (consumed directly from the repo) | Live |
| Attic cache | `https://attic.candee.baby/canix` | always | Live |
| Fedora COPR | SRPM upload | stable + prerelease when active/configured (warns and skips if inactive without credentials); prereleases land in `caniko/modde-rs-testing` | Wired, not publicly discoverable |
| Debian/Ubuntu APT | `.deb` via Simit's APT publisher to `caniko/apt-modde` | stable only; required in preflight (`MODDE_APT_REPO_SSH_KEY`, `MODDE_APT_REPO_GPG_KEY`, `MODDE_APT_REPO_GPG_KEY_ID`, `MODDE_APT_REPO_GPG_FINGERPRINT`, `MODDE_APT_REPO_GPG_PUBLIC_KEY`) | Bootstrapped; deploy key pending |
| Arch AUR | `modde`, `modde-bin`, `modde-git` PKGBUILDs | stable only; `AUR_SSH_KEY` | Staged, not pushed |
| Flathub | `com.tartanoglu.modde` manifest PR | stable only; `FLATHUB_TOKEN` | Staged, submission not accepted |
| Homebrew tap | `caniko/homebrew-modde` formula | stable only; `homebrew_tap_token` | Staged |
| winget | `Caniko.Modde` PR to `microsoft/winget-pkgs` | stable only; `WINGET_PAT` | Staged |
| Scoop | `caniko/scoop-modde` bucket | stable only; required in preflight (`SCOOP_BUCKET_TOKEN`) | Wired; first release pending |
| Chocolatey | `modde` package | stable only; `CHOCOLATEY_API_KEY` | Staged |

Only the Nix flake, home-manager module, and the Attic cache are live for end
users. APT and Scoop are bootstrapped; each awaits its first successful
publication to that channel; `release.yml` does not publish to crates.io. When
a channel goes live, update both this table and the user-facing
[docs/src/getting-started/installation.md](docs/src/getting-started/installation.md).

- **Prerelease gating.** Tags matching `X.Y.Z-rc.N` / `-beta.N` / `-alpha.N`
  run the full build, sign, smoke, GitHub release, and Attic push, are marked
  `prerelease: true` on GitHub, and skip every stable-only channel
  (Homebrew, AUR, winget, Scoop, Chocolatey, Flathub, APT). For COPR, it submits
  the SRPM to `caniko/modde-rs-testing` when COPR credentials are available,
  warns and skips if the channel is inactive without credentials, and fails if
  the channel is active without credentials.
- **Windows binaries are repackaged as `.zip`** alongside the `.tar.gz` for
  winget and Scoop, which do not accept `.tar.gz`. The Scoop `hash` matches the
  downloaded `.zip`, not the binaries inside it.
- **APT publishes over SSH**, not an HTTPS token: Simit's `dist apt publish`
  command builds the history-preserving `reprepro` tree and pushes the `pages`
  branch of `caniko/apt-modde` using the `modde_apt_repo_ssh_key` deploy key
  (write access), with temporary host-key and GPG handling. The public Pages
  endpoint is `https://apt.modde.tartanoglu.com/`; the repository signing-key
  fingerprint and key-rotation procedure are documented in [SECURITY.md](SECURITY.md).
- **Scoop uses `SCOOP_BUCKET_TOKEN`**: Simit's release template maps
  the `SCOOP_BUCKET_TOKEN` Actions secret to its bucket-publish step, and
  updates `caniko/scoop-modde/bucket/modde.json` from the tagged GitHub
  release ZIP.
- **macOS/Windows artifacts are experimental.** The release workflow uploads
  the macOS tarball and Windows ZIP/tarball to the GitHub release when a
  release succeeds, but treat those platforms as experimental until verified
  end to end.

### Website and GitHub Pages

The generated `site` flake output is published at
`https://modde.tartanoglu.com/`. It serves the presentation site from
`website/` at the root and the mdBook from `docs/` under `/docs/`.

- [`.github/workflows/pages.yaml`](.github/workflows/pages.yaml) builds and
  deploys the live site to GitHub Pages on pushes to `trunk` or manual
  `workflow_dispatch`.
- `nix build .#site` must produce `.domains` with exactly `modde.tartanoglu.com`.
- Declare DNS in canix (`lib/topology/Domains.pkl`, unproxied CNAME
  `modde -> caniko.github.io`), not by hand in the Cloudflare UI, and run the
  canix DNS checks and plan/apply workflow after DNS changes.

Validate a Pages deployment with:

```sh
nix build .#site
grep -qx 'modde.tartanoglu.com' result/.domains
curl -fsSI https://modde.tartanoglu.com/
curl -fsSI https://modde.tartanoglu.com/docs/
```

### Hotfix release

Hotfixes ship from the last good release tag, not from `trunk`, when `trunk`
contains unrelated or unfinished work.

```sh
git fetch --tags origin
git switch -c hotfix/0.2.0 0.2.0
git cherry-pick <fix-commit>
cargo xtask check
cargo xtask release patch -m "Release 0.2.1"
git push origin hotfix/0.2.0 0.2.1
```

For a hotfix on a prerelease line, use `cargo xtask release prerelease --pre
rc.2 -m "Release 0.3.0-rc.2"`. No back-merge from `trunk` is required to
publish a hotfix. After the release is out, either cherry-pick the fix back to
`trunk` or open a follow-up PR that explains why the fix is hotfix-only.

### Release announcements

Stable tags announce after the GitHub release is created. Prerelease tags do
not announce. Configure these GitHub Actions secrets for announcements:

- `MASTODON_TOKEN` and `MASTODON_BASE_URL`, for example `https://fosstodon.org`
- `MATRIX_TOKEN`, `MATRIX_HOMESERVER`, and `MATRIX_ROOM`

Missing Mastodon or Matrix settings fail the announcement step. The
announcement body contains the release version and GitHub release URL.

### Yank / withdraw a release

To withdraw a published stable release, announce the withdrawal first if users
may have downloaded artifacts.

```sh
VERSION=0.2.1
```

- GitHub release: remove the release with GitHub's **Delete release** action, then delete the tag only if the tag itself is invalid: `git push origin ":refs/tags/${VERSION}"`.
- Homebrew tap: in `caniko/homebrew-modde`, revert the formula bump commit with `git revert <commit> && git push`.
- Debian / Ubuntu apt (once the channel is live): publish a corrected stable release to `https://apt.modde.tartanoglu.com/`, or temporarily remove the affected `.deb` entries from the served APT tree and force-push the rebuilt `pages` branch.
- AUR: revert the affected package repo commit and push. Use `git push --force-with-lease` only if the bad commit must disappear from the AUR history.
- winget: comment `Withdrawn: modde ${VERSION}` on the generated PR and close it. If merged, open a removal/revert PR in `microsoft/winget-pkgs`.
- Scoop: revert the bucket manifest bump in `caniko/scoop-modde` and push.
- Flathub: close the release PR if unmerged. If merged, open a `revert/${VERSION}` PR against `flathub/com.tartanoglu.modde`.
- COPR: find the build id with `copr-cli list-builds caniko/modde-rs --output-format json`, then run `copr-cli delete-build <build-id>`. Use `caniko/modde-rs-testing` for prerelease builds.

After rollback, add a `CHANGELOG.md` note under `Unreleased` that names the
withdrawn version and points to the fixed follow-up release.

### Supply-chain checks

Releases have two supply-chain gates:

- **`cargo deny` runs on release and locally.** Run `cargo deny check` locally
  (advisories, bans, sources, licenses); the release workflow runs
  `cargo deny check -W unmaintained advisories bans sources licenses` before
  building (it is not a separate per-PR CI job). A known-vulnerable dependency
  fails the release; the only escape is an explicit, commented
  `[advisories].ignore` entry in `deny.toml` documenting the temporary
  exception. Keep vulnerability advisories denied and `unmaintained = "warn"`
  so routine unmaintained-transitive warnings do not block releases.
- **SBOMs ship with every release.** The release generates both a CycloneDX JSON
  SBOM (`modde-<version>.cdx.json`) and an SPDX 2.3 JSON SBOM
  (`modde-<version>.spdx.json`) from the workspace `Cargo.lock`, uploads both to
  the GitHub release, and covers them in the signed `SHA256SUMS.txt` manifest
  (neither SBOM receives an individual Sigstore signature or attestation).
  `THIRD_PARTY_LICENSES.html` is generated during the build but not uploaded to
  the GitHub release. Consuming and scanning the SBOMs (grype / osv-scanner) is
  documented in [SECURITY.md](SECURITY.md).

## License

By contributing, you agree that your contributions will be licensed under GPL-3.0-only.

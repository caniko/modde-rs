# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Preview compatible graphics tools with `modde tool graphics --all`. Apply a
  plan to enable launch-time updates and repair missing files. The Graphics
  tab shows versions, display capabilities, warnings and rollback actions.
- `modde tool setup reshade` detects game bitness and uses OptiScaler's
  ReShade loader when OptiScaler already manages `dxgi.dll`. Reverting
  ReShade restores the original loader setting. `--upgrade` now applies
  the release automatically. On Linux, active HDR output can select a
  matching RenoDX add-on for single-player games.
- Install or update ReShade without running the Windows installer. Select a
  game-specific RenoDX HDR add-on for single-player games. ReShade and
  OptiScaler now reject overlapping file claims and restore replaced files
  on revert. `modde tool preset` previews, applies and undoes a group of
  graphics settings and files.

## [0.8.0] - 2026-11-22

### Added

- **Release packaging**: Build the x86-64 and arm64 Linux tarballs on native
  Ubuntu 24.04 runners. Both tarballs contain `modde` and `modde-ui` at the
  archive root and work without Nix. `cargo binstall modde` and
  `cargo binstall modde-ui` use the same archives.
- **Site builds**: Consume qualified Plinth `6f17df0…` through the existing
  Visual Rubric input path, including its private build-scoped compiler-cache
  fallback for hosted Pages builds. Retain the selected Visual Rubric source.
- **Dependency safety**: Backport Cryoglyph's upstream `lru 0.18.2` dependency
  change into the checksum-verified published release to remove the vulnerable
  `lru 0.16.4` path while retaining Iced 0.14's WGPU 27 graphics API. Preserve
  upstream source and licenses with a repeatable verification command.
  Compile real sources in Nix native, cross and test builds so Crane never
  substitutes a dummy API for the local registry patch.
- **CI/release**: Consume qualified Simit `1f5a180…` and generate GitHub Actions
  verification and a separate multi-channel release workflow. Preserve isolated
  default/minimal member checks and package inventories alongside aggregate
  all-feature CI. Retain upstream optional Windows Authenticode signing and
  bound Nix builds to one job and two cores.
- **Library (Partial)**: Add a Library-first GUI with owned Steam/Heroic games,
  favorites, installation filters and saved per-installation launch settings.
  Share CLI, GUI, store-hook and manager launches through supervised sessions,
  journalled profile/save transitions and retryable completion/recovery.
- **Sandbox (Partial)**: Add disabled-by-default per-installation bubblewrap
  settings and alternating paired MangoHud captures. Require measured frame
  times and usable post-warmup samples, convert MangoHud elapsed nanoseconds,
  and preserve observed exit status during re-ingestion. Feature builds, lifecycle
  regressions and real containment qualification pass; live-game qualification
  and packaged paired performance measurements remain pending and report-only.
- **GPU routing**: Persist stable Mesa render-node choices per installation,
  apply shared host defaults at direct/store-hook/manager boundaries, and expose
  `programs.modde.gpu.renderNode` for Home Manager integration. Record requested
  routing and driver/inventory provenance without asserting actual game rendering.
- **Build**: Add optional game, GUI, archive, PostgreSQL and manager Cargo
  features. Separate Nix application development, documentation and release
  shells; refresh pinned inputs and the Simit workflow patch.

- **Manager**: Add Classic/OctoWoW reconciliation, verified offline addon import,
  private account snapshots, seed-only account-tree merging, and recovery journals.
- **Manager**: Add `wiring.client_dlls` (schema v6): a declared replacement DLL
  (e.g. DXVK from the Nix store) is backed up once, installed as a copy through
  the journaled transaction, re-asserted by `onboard gate`/native launch when a
  launcher reverts it, checked offline by `onboard validate`, and restored when
  undeclared.
- **Tools**: Detect the vkBasalt Vulkan layer under `/run/opengl-driver` and
  `$XDG_DATA_DIRS` (NixOS).
- **Manager**: Add declarative runtime wiring (presence-tracking `wiring`
  overlay plus a shared `preset = "octowow-hd"` expansion, schema v3) with
  `onboard status|plan|apply`: numeric Wine-runner selection persisted
  across review and execution (fail-closed record, `--reselect`,
  `--expect-runner`), WoW.exe size/digest/LAA verification, HD patch
  native-letter and rename-dodge checks over name-only directory scans,
  endpoint assertions, launcher file proxies, anchored prefix validation
  with symlink rejection, and owned Lutris registration (structural game
  yml with declared prefix, exact runtime, DLL overrides and explicitly
  disabled anti-cheat runtimes, plus the `pga.db` row).
  A shared preparation step validates ownership, database presence and
  runner before any write; apply is content-aware (repeat apply is a
  no-op), restores the yml if the database step fails, keeps unique
  WAL-safe backups, and owns only Wine prefix creation, the Lutris yml,
  and the Lutris row.
- **Manager**: Add `onboard register-launcher`: the launcher itself (usually
  the installer first) as its own Lutris entry with its own sibling prefix,
  through a shared entry plan/execute adapter (`EntrySpec` render, check,
  plan, and execute agree by construction). Ownership is validated before
  prefix creation; the installer must be a regular file with an optional
  streaming digest. Never launches anything.
- **Manager**: Harden onboarding execution: XDG-compliant Lutris locations
  (explicit `XDG_*` wins; hermetic test dirs), bounded PE parsing via
  `e_lfanew`, session-preserving Wine environment with `WINE*` removal
  plus a `wineserver -w` flush wait, paired native/Flatpak
  config-database selection, fail-closed `pgrep` exit handling, and
  streaming capped reads throughout.
- **Manager**: Remove `onboard upgrade`. Evidence review (2026-09-24)
  showed `VanillaFixes.exe` is an 88 KiB MinGW launcher (`CreateProcessW`,
  plus dynamic `LoadLibrary`/`GetProcAddress`, no update/help strings in
  a static ASCII scan, identical hash on both hosts) — running it is
  only known to _launch_ the client, never to update it. No supported
  update procedure has been established: the static scan cannot rule
  out updater behavior elsewhere (companion `VfPatcher.dll` role
  unestablished, dynamic resolution present), so the readiness-bypass
  command was deleted rather than kept as a repair path. It had shipped
  in the deployed `449be6b` build (bypass warning present in the
  shipped binary) and is removed here, not "never shipped". Readiness
  and status hints now point at the operator workflow instead: restore
  the operator-confirmed file or re-pin the declaration after
  confirming provenance, then re-check. Client payloads are never
  fetched by the manager and never by the launcher's Install/Verify.
  The declarative game entry executing `octo/VanillaFixes.exe`
  establishes the launch executable only; the client upgrade procedure
  itself remains operator-gated and unestablished.
- **Manager**: Add `onboard validate`: offline declaration validation
  (deserializer + resolver shapes only — launch-executable and
  require_files bare names, digest shapes, single-alphanumeric HD letters
  with no case-insensitive duplicates, absolute traversal-free sibling
  prefixes, launcher-under-prefix, token-safe slugs with game/launcher
  slug separation, empty-HD-approval rejection, and rejection of
  structural `WINEPREFIX`/`WINEARCH`/`WINEDLLOVERRIDES` in `tunings.env`).
  No filesystem, Wine, graphical session, or user-state access; every
  onboard command runs it before any filesystem observation, and Nix
  checks feed both generated site configs through it. Live presence stays
  in `status`.
- **Manager**: Add `launcher.tunings` partial overrides (omitted fields
  inherit the game tunings, explicit `false` wins, env merges with
  launcher keys winning and `null` removing). The resolved tunings feed
  Lutris rendering and checks per target; native execution uses only the
  `env` map plus DLL overrides — the Lutris wine toggles
  (dxvk/vkd3d/esync/fsync) are Lutris-entry scope and are intentionally
  not translated into native Wine variables.
- **Manager**: Fix HD patch lookup to a single case-insensitive inventory:
  `Patch-E.mpq`, `patch-E.MPQ`, and `PATCH-e.MpQ` all satisfy letter `E`
  with the on-disk spelling reported and preserved. Case-variant
  collisions, symlinks, and listing failures surface as
  Mismatched/Unverifiable readiness findings (registration proceeds,
  execution refuses), never as hard errors. Checking and applying never
  rename patches.
- **Manager**: Fix game launch readiness to enforce the full declared set
  in every mode: required client files (`client-file:*`), the pinned
  executable identity, and — when declared — the approved HD set. All
  three are registration-exempt readiness findings: an otherwise-valid
  entry registers while missing/drifted/ambiguous payloads refuse launch,
  native and Lutris gate alike. Present HD MPQs load in every mode, so
  the misleading "re-run without HD mode" downgrade hint is gone;
  HD-mode launch additionally requires a declared set instead of
  inferring approval from installed files.
- **Manager**: Remove the implicit HD patch set from the `octowow-hd`
  preset: consumers declare their operator-confirmed `native_letters`
  explicitly, and an HD launch with no declared set fails with an
  actionable error.
- **Manager**: Fix HD inventory to a single shared Data/ listing for
  presence, patch-A identity, and stray detection: the stray check reuses
  the same `hd_inventory` result instead of a second `data_entry_names`
  read, so a listing failure between two reads can never leave Verified
  presence beside a silently skipped stray check. Failures stay
  Unverifiable readiness findings (registration proceeds, launch/gate
  refuse); new `unreadable_data_inventory_registers_but_blocks_launch`
  regression covers the ENOTDIR path.
- **Manager**: Harden launch/gate test sentinels: `apply_test_env`
  installs the logging fake wine (wineboot without log, every other
  invocation appends to `home/wine.log`), so `!wine.log.exists()`
  proves no native wine exec. Gate refusal is proven by the readiness
  error surfacing before the final `exec` (nonexistent sentinel command
  as fail-safe). `pga.db` preservation asserts identical selected row
  values, including ids and the fixture's unmanaged column (row
  serialization compared, not physical database bytes): snapshotted
  before any registration, verified exactly across game INSERT,
  launcher INSERT, managed UPDATEs, and repeat no-ops. The idempotency
  test now compares the pre-registration unrelated row by exact
  equality rather than substring containment (a mutated id such as `1`
  inside `11` can no longer pass), and the new
  `unrelated_rows_survive_game_and_launcher_registration` covers two
  Ascension-like rows plus an unmanaged `lastplayed` column the upsert
  never touches (explicit column lists).
- **Manager**: Bump `managerSchemaVersion` to 5 (launcher tuning
  overrides, offline validate, registration/readiness split).
- **Manager**: Add `onboard gate`: the Lutris game entry's synthesized
  `system.prefix_command` (`modde-manager onboard gate --instance <name>
--`, composed behind any declared wrapper). It enforces the same game
  launch readiness a native launch enforces, then execs the appended
  command unchanged. A missing `--config` re-execs at most once through
  the PATH `modde-manager` (marker-bounded, self-skipping) so the bare
  gate token finds its config; the deployed wrapper always passes
  `--config` explicitly, so the fallback only fires for a bare raw
  binary.

### Changed

- **Site and docs**: The landing page recommends the live Nix/Home Manager
  route and marks Flatpak, AUR, Homebrew and winget as staged; platform copy
  says Linux-first with experimental macOS/Windows builds, matching the README,
  and the repo-truth test now covers the site. Screenshots are regenerated with
  a new Library capture (also the default AppStream screenshot) and the docs
  gain a "Using the GUI" page with images.
- **Dependencies**: Update direct crates to their latest stable releases and
  refresh Git-pinned dependencies. Raise the minimum Rust version to 1.94 for
  SQLx 0.9 and adapt database, resolver, telemetry and xtask integrations.
- **Library**: Add explicit installation-alias rebinding that preserves the old
  copy's profiles, launch settings and save vaults.
- **Sandbox**: Keep detached game/Wine descendants alive through namespace-init
  observation; retain failed-child outcomes. Fix mounts over already-visible
  executable/save symlinks and preserve public XDG desktop discovery hints.
- **Performance**: Recheck retained measured CSVs against stored samples before
  automatic bisect grading. Preserve available observed exit evidence when
  skipping analysis, and store absolute paths for manually ingested captures.
- **Documentation**: Close the exact six-stage literal environment-provenance
  gap while retaining changed-launcher qualification. Define final-source
  evidence transfer, recovery-contract scope and bounded production admission,
  with writer release after post-activation verification and the unresolved
  Atlas storage-readiness prerequisite.
- **Documentation**: Record the selected Canix binding, independently accepted
  Modde/remote-policy evidence transfer and independently accepted online/Nomad VMs.
  Retain separate production/game acceptance gates, final-service PostgreSQL
  identity, coordinator Nomad ownership and unresolved CI/release PR closeouts.
- **Manager**: Explicitly release mutation leases even when forked children retain
  descriptors, and identify missing source-parent prerequisites in diagnostics.
- **Manager**: Plan and apply compare prepared content and preserve unchanged files.
  Safe migration commits require Linux; pruning is refused. Existing addon locks
  without content verification require an explicit import or update. Online update
  retains its 365-day freshness requirement.
- **Build**: Renamed the shared Harbor flake and xtask sources to `harbor-rs`
  while retaining compatibility aliases for downstream inputs.
- **CI**: Updated Crow jobs to run the project Nix and xtask checks used by the
  development environment.
- **Release**: Centralized Debian/Ubuntu APT and Scoop publication in Simit's
  release-stack templates, with `caniko/apt-modde` Pages and
  `caniko/scoop-modde` as the configured downstream repositories.
- **Release**: Local release helpers now delegate to the same Simit APT
  publisher and resolve canix-managed credentials from the current workspace.

### Fixed

- **GUI theme**: Text colours follow the selected theme instead of about 100
  hardcoded literals, so Light and the other palettes are readable. Muted,
  success, warning and danger styles keep their hue while meeting 4.5:1
  contrast on every built-in theme.
- **GUI status line**: Errors render in the danger colour; progress and success
  stay neutral. The periodic Library reload no longer overwrites the status.
- **GUI confirmations**: Deleting a profile, removing a mod, executable or custom
  game, restoring a save snapshot, rolling back an experiment, clearing
  overrides and removing the saved Nexus key now ask first, as does closing the
  window during a Wabbajack install or a running game session.
- **GUI shortcuts**: Esc closes the topmost dialog or cancels the FOMOD wizard;
  Delete and Space act on the selected mod; F5 refreshes; Ctrl+F focuses the
  filter; Ctrl+I opens the mod page. Ctrl+S and Ctrl+E mapped to nothing and
  are gone. The shortcut list is shown at the bottom of Settings.
- **GUI responsiveness**: The Steam/Heroic library scan ran on every redraw; it
  is now cached and refreshed off-thread. The 2 s session tick runs only while
  the Library is visible or a session is live. A database that fails to open
  shows an error screen instead of panicking before the window appears.
- **GUI details**: Settings path fields apply on Enter or Browse with the
  current game id (previously saved on every keystroke under `"default"`);
  Fork no longer collides on `<name>-fork`; Browse Nexus loads its feed on
  open; the no-op Data Files "Conflicts only" toggle is gone; checkbox labels
  are clickable; stock-snapshot status is right at startup; diagnostics and
  Wabbajack import text no longer show Rust debug formatting.
- **Wabbajack deploy**: Deploy MO2 staging in the selected profile's
  `modlist.txt` priority and skip disabled mods, so the higher-priority mod wins
  each overlapping file. `modde deploy` and `modde play` now share the install
  path's deploy, including compressed staging files.
- **PostgreSQL**: Restore the OS-user default for connection URLs without a
  user. SQLx 0.9 built whoami's stub backend and connected as `anonymous`,
  failing Unix-socket peer authentication. `modde config test` also no longer
  fails decoding its probe on PostgreSQL.
- **Nix tooling**: Match exported tool-schema enum lists to the repository's
  formatter so regeneration and the schema-freshness check agree.
- **Test isolation**: Bind UI fixtures to disposable SQLite databases and reject
  PostgreSQL in the test-cleanup helper before SQL execution. Assert disposable
  data/configuration paths so inherited desktop database settings cannot redirect
  fixture cleanup. Record the 2026-10-05 live-database exposure and pending
  production recovery in the qualification reference.
- **Feature checks**: Declare archive, manager and built-in-game test prerequisites
  and cover them through explicit feature-enabled commands alongside minimal
  builds. Keep default help snapshots and verify optional GUI/LOOT command
  availability in lean builds. Test unsupported-game and unavailable-backend
  refusal as well as enabled-feature behavior.
- **Nexus browse**: Keep summaries, versions, images and counts on GraphQL mod
  tiles instead of falling back to name-only cards.
- **Nexus installs**: Reject game domains that are not plain `[A-Za-z0-9_-]`
  tokens before building store, staging and dossier paths, so imported profile
  data or crafted `nxm://` links cannot redirect installs or deletions outside
  modde's directories. Keep `nxm://` download names returned by the Nexus API
  inside the downloads directory. `modde install mod` without a file id now
  falls back to the first file when a mod has no MAIN file instead of failing.
- **Updates**: Mods installed with `modde install mod` now record their install
  time, so `modde update check` and `modde update apply` track them as the CLI
  hint promises instead of silently skipping them.
- **Bisect**: A `bisect run` refused by the save-safety check no longer leaves an
  orphaned `__bisect_*` candidate profile that `bisect abort` cannot remove.
- **Backups**: Two backups taken in the same second no longer overwrite each
  other, restores skip archive entries that would escape the target directory,
  and restoring profile `main`'s plugin order no longer picks up `main_extra`'s.
- **Patcher**: `modde patcher reorder` now requires every stage exactly once and
  applies the order atomically instead of ignoring typos or leaving ties.
- **Saves**: Find Skyrim, Fallout and Starfield saves in Steam's Proton prefix
  on Linux. The game-wide lookup used `drive_c/Users`, which Proton never
  creates on a case-sensitive filesystem, so `modde mod remove` never checked
  the live saves.
- **Nexus auth**: `modde nexus auth` and `modde nexus status` no longer report a
  server error as a rejected key or a rate limit because the request URL
  happened to contain `401`, `403` or `429`.
- **Profiles**: Reject `.` and `..` profile names, skip invalid names during TOML
  import, write plugin order atomically, and encode profile sources as valid
  TOML so control characters no longer make a profile unloadable. Roll back
  failed profile creates and updates so they no longer leave orphan rows or
  emptied mod and rule lists.
- **Scanning**: Strip Nexus suffixes from hyphenated archive names such as
  `SkyUI-Patch-12604-5-2.7z`.
- **Tools**: Offer tri-state and numeric inputs for section-qualified OptiScaler
  INI keys, keep empty OptiScaler profile exports importable, and let Proton
  fall back to `prefix_path` when the prefix override is empty.

## [0.7.0] - 2026-07-10

### Added

- **CLI**: New discovery commands: `tool doctor`, `tool settings`, `tool
profiles`, `tool sources` — all read-only, all with `--json`.
- **CLI**: `tool doctor --fix` automatically applies the first recommended
  fix command when issues are detected.
- **CLI**: `tool setup` for guided OptiScaler configuration without the GUI.
- **CLI**: `tool show` and `tool diagnose` for inspecting saved/effective
  config and GPU-specific diagnostics.
- **CLI**: `--dry-run` flag for `tool setup` and `tool apply` — preview what
  would change without writing or saving.
- **CLI**: `configure --reset-key <key>` to restore a single setting to its
  tool-defined default.
- **CLI**: `modde dev completions <shell>` — generates shell completion scripts
  for bash, zsh, fish, powershell, and elvish.
- **OptiScaler**: Global `hardware_tuning` layer auto-selects FSR4 variant
  (`int8_402` for RDNA3, `latest_fp8` for RDNA4).
- **OptiScaler**: `community-dxgi` profile for Cyberpunk 2077.
- **OptiScaler**: Stale proxy cleanup and root-only FSR4 payload validation.
- **Tools guide**: Documented CLI-first workflow for setup, diagnose, and
  hardware tuning.

### Changed

- **OptiScaler**: Removed built-in `community-dxgi-rdna3` profile; stale stored
  references fall back to `community-dxgi`.
- **OptiScaler**: FSR4 variant switching prefers sources with explicit
  `FSR4_INT8/` and `FSR4_LATEST/` directories.
- **CLI**: `tool setup --source auto` is conservative — no upgrade or download
  unless `--upgrade` is passed; reuses cached suitable sources otherwise.
- **Cargo**: Workspace version bumped to 0.7.0; inter-crate dependency pins
  updated to match.

### Fixed

- **Wabbajack**: Report impossible apply-memory reservations and bound admission
  waits instead of hanging indefinitely in small or busy memory scopes. Preserve
  the safety reserve, diagnostics aborts and resumable staging; isolate tiny
  installer fixtures from the CI runner's live memory pressure.
- **OptiScaler**: Scanner no longer classifies backup files
  (`amd_fidelityfx_vk.dll.b`) as unmanaged companions — requires `.dll`
  extension for the `amd_fidelityfx` and `libxess` prefix checks.

## [0.6.0] - 2026-07-06

### Changed

- **modde**: Renamed `modde-cli` crate to `modde` — the CLI binary is now built
  from `crates/modde` and published to crates.io as `modde`. All internal and
  documentation references updated.
- **modde-ui**: Embedded app window icon from `dist/com.tartanoglu.modde.png`.

### Added

- **Packaging**: Desktop file, AppStream metainfo, and app icon installed for
  Nix, RPM, and Debian packages; Chocolatey metadata extended with license,
  icon, docs, bug tracker, and project source URLs.
- **Release**: Release notes now extract only the current version's section
  from CHANGELOG.md instead of posting the entire file.
- **Release**: Windows packaging (Chocolatey, Scoop, Winget) delegated to
  `simit dist windows publish`.

### CI

- **CI**: Consolidated per-crate CI workflows into single jobs on
  `atlas-nix-trusted` (removed multi-tier `codeberg-tiny`/`codeberg-medium`/
  `codeberg-small` orchestration).
- **CI**: Replaced `publish-crate-modde-cli.yaml` with
  `publish-crate-modde.yaml` targeting the renamed `modde` crate.
- **Release**: SRPM artifacts stored at `srpms/` instead of
  `target/modde-release/root-artifacts/srpms/`.

### Fixed

- **modde-games**: Use `Result::is_ok_and` over `ok().is_some_and` in Heroic
  launcher detection.

## [0.5.0] - 2026-06-15

### Changed

- **modde-games**: Split large monolithic files (`detection.rs`, `launcher.rs`,
  `registry.rs`, `tools/mod.rs`, `tools/mangohud.rs`, `traits.rs`) into focused
  submodules.
- **modde-oracle**: Split monolithic `lib.rs` into dedicated modules for
  aggregate, app, error, postgres, rate_limit, store, and tests.
- **modde-ui**: Split large files (`app.rs`, `update.rs`, `action_button.rs`,
  `screenshot.rs`, `sidebar.rs`, `tools.rs`, `wabbajack.rs`, `tests.rs`) into
  focused submodules.

### CI

- **Release**: Relocated COPR Makefile from `.copr/Makefile` to
  `dist/copr/Makefile`, simplified the Makefile build, removed `debug_package`
  and cargo profile overrides from RPM spec, added APT signing key.

### Fixed

- **Lint**: Added `#![allow(clippy::wildcard_imports)]` and normalized import
  formatting across `modde-cli`, `modde-core`, and `modde-sources`.
- **modde-ui**: Fixed private function visibility in `screenshot_parts/fixtures.rs`
  and removed unused imports in `screenshot.rs`.
- **modde-cli**: Added missing `std::path::PathBuf` import in `cli/runtime.rs`.
- **modde-games**: Fixed broken intra-doc links in `tools/settings.rs`,
  `traits/deploy.rs`, and `traits/game_plugin.rs` after module splits.

## [0.4.0] - 2026-06-13

### Added

- **CLI/Core**: Added portable `modde.lock` export, signing, verification, and
  import workflows for reproducible profile snapshots.
- **CLI/Core**: Added `modde bisect` and `modde perf` workflows for isolating
  bad mods and comparing profile performance against recorded baselines.
- **CLI/Core**: Added patcher pipeline validation, single-stage execution,
  reorder support, timeouts, cache hits, and failed-run output rollback.
- **CLI/Core**: Added experimental Cyberpunk 2077 hot-deploy support for
  patching cosmetic mods into a live VFS without a full redeploy.
- **Diagnostics**: Added crash-log correlation and `modde doctor explain`
  support that connects local Crash Logger SSE or Trainwreck evidence to the
  managed profile state.
- **Games**: Added native Bethesda record-reference validation for Skyrim,
  Fallout, and Starfield plugin orders before persisting unsafe changes.
- **Telemetry**: Added an opt-in compatibility oracle reporting path with
  hashed crash signatures, hashed mod identities, retry storage, and
  cohort-threshold query suppression.

### Changed

- **Release ops**: Hardened stable distribution automation for Codeberg release
  assets, Debian/APT, AUR, COPR, Scoop, Chocolatey, Homebrew, winget, Flatpak,
  AppImage, and tarball outputs.

### Fixed

- **Database**: Added the missing diagnostics migration tables needed by the
  crash and doctor workflows.
- **CLI**: Hardened command parsing, crash-action handling, download queue
  sidecar status parsing, and doctor help snapshots.

### Documentation

- **Docs**: Cleaned public install-channel wording so live Nix/Home-Manager
  paths are not confused with staged package-manager channels, fixed stale CLI
  examples, and moved internal planning notes out of the public mdBook source.
- **Docs tooling**: Added `cargo xtask docs-validate` to build mdBook docs,
  check local Markdown links, and reject known-stale command examples.
- **Starfield**: Clarified `.sfs` save capture and the save-contamination
  removal gate in the README, supported-games table, and parity reference.

## [0.3.8] - 2026-06-08

### Fixed

- **Release ops**: Regenerated the release workflow so unsigned Windows archive
  packaging does not rely on `OLDPWD` under strict shell mode, and regenerated
  CI workflows so release tags do not queue per-crate checks ahead of the
  artifact publisher.

## [0.3.7] - 2026-06-08

### Fixed

- **Release ops**: Regenerated the release workflow so unsupported Debian
  package chroot setup warns and continues, allowing Codeberg release assets to
  publish before optional `.deb`/APT artifacts.

## [0.3.6] - 2026-06-08

### Fixed

- **Release ops**: Regenerated the release workflow with a Debian packaging
  step that works on rootful trusted runners without requiring `sudo`, so
  `.deb` asset creation can reach Codeberg release publication.

## [0.3.5] - 2026-06-08

### Fixed

- **Release ops**: Made Codeberg release asset publication run before optional Attic cache pushes so missing runner cache tokens cannot block downloadable release files.

## [0.3.4] - 2026-06-07

### Fixed

- **Release ops**: Retried the release after the trusted runner service was
  restarted during the `0.3.3` artifact build, cancelling the job before
  Codeberg release publication.

## [0.3.3] - 2026-06-07

### Fixed

- **Release ops**: Align the RPM source archive name with the generated
  release workflow so SRPM creation can find the local source archive.

## [0.3.2] - 2026-06-07

### Fixed

- **Release ops**: Allow the workspace's `GPL-3.0-only` license expression in
  the release supply-chain policy.

## [0.3.1] - 2026-06-07

### Fixed

- **Release ops**: Updated the committed minisign public key to match the
  Codeberg release signing secret so checksum signing passes preflight.

## [0.3.0] - 2026-06-03

### Added

- **Core/CLI**: Added an async SQLx-backed database layer with SQLite by
  default, optional PostgreSQL support, migrations, parity tests, and
  `modde config` commands for inspecting and setting the database backend.
- **Release ops**: Added reusable `nix run .#sign-release` and
  `nix run .#verify-release` minisign helpers for local/CI release-signature
  parity.

### Changed

- **GUI**: Moved profile, tool, and settings writes off the iced render thread
  so UI update handlers dispatch database work asynchronously.
- **Release ops**: Regenerated simit-managed crate CI/publish workflows and
  added the generated pre-commit hook module.
- **Release ops**: Renamed the Debian/Ubuntu APT publication repository from
  `caniko/rs-modde-apt` to `caniko/apt-modde`.

### Fixed

- **Release ops**: Hardened Codeberg release dispatch and publish workflows so
  artifact builds run from the validated signed tag and keep the dispatch target
  on `trunk`.
- **Builds**: Fixed Windows release builds and macOS cross-builds, including
  sandboxed SDK wiring, OpenSSL-free local git usage, and osxcross
  `codesign_allocate` handling.

## [0.2.1] - 2026-05-31

### Added

- **Homebrew**: Tap available at `brew tap caniko/modde https://codeberg.org/caniko/homebrew-modde.git`.
- **Release ops**: Release CI supports `rc`, `beta`, and `alpha` prerelease tags, marks Codeberg prereleases correctly, skips stable-only publish channels for prereleases, and routes prerelease COPR builds to `caniko/modde-rs-testing`.
- **Release ops**: Stable releases can announce to Mastodon and Matrix with the release URL and a short changelog excerpt.
- **CLI/UI**: `modde update check` can check for a newer modde release, and the GUI shows a non-modal update banner when one is available.

### Changed

- **Internal**: Homebrew tap publish step in release CI now generated by
  `simit init-ci --with-homebrew`; behaviour unchanged.
- **Release ops**: Release CI now fails early when the tag does not have a matching dated `CHANGELOG.md` section.

### Documentation

- **Release ops**: Documented hotfix, RC, announcement-token, and yank/withdraw release procedures.

## [0.2.0] - 2026-05-19

### Added

- **Skyrim/Wabbajack**: Support Wabbajack `GameFileSourceDownloader` entries used by Legends of the Frost, with local game-file verification through `--game-dir`.
- **Nix**: Home Manager Wabbajack profiles now fetch, install, and deploy declarative modlists, including explicit `gameDir` support.
- **Nix**: Home Manager profiles can now wait non-fatally for a game install through `installMode = "await-game"` or missing `gameDir` prerequisites.
- **Tests**: Hardened Wabbajack game-file-source regressions and the Nix sandbox-sensitive deploy pipeline test.

## [0.1.0] - 2026-04-13

### Added

- **Core**: SQLite-backed profile and mod database with VFS (symlink farm) deployment
- **Core**: Content-addressed mod store with per-file hiding and conflict detection
- **Core**: Profile management with forking, experiment mode (try/rollback/commit), and load order locking
- **Core**: Save management with Git-backed vaults, fingerprinting, and auto-capture
- **Core**: FOMOD installer integration via fomod-oxide (declarative config support)
- **Games**: Bethesda support (Skyrim SE/AE, Fallout 4, Fallout 76, Starfield) with plugins.txt, LOOT sorting, INI management, BSA/BA2 indexing
- **Games**: Cyberpunk 2077 support (REDmod, CET, TweakXL, REDscript, conflict detection, save tracking)
- **Games**: Stellar Blade support (UE4 framework, experimental)
- **Games**: Auto-detection via Steam (Proton) and Heroic (GOG/Epic) launchers
- **Games**: Mod scanning with game-specific filesystem discovery and Wabbajack manifest matching
- **Sources**: Nexus Mods API v1 client (search, trending, mod details, CDN downloads, collections)
- **Sources**: Wabbajack modlist parsing and native installation (no Windows VM required)
- **Sources**: Direct URL, GitHub releases, MEGA, and Google Drive download backends
- **Sources**: BAIN installer support
- **Sources**: nxm:// protocol handler with XDG desktop integration
- **CLI**: 24 top-level commands with 60+ subcommands covering the full modding workflow
- **GUI**: Iced-based GUI with 13 views (mod list, downloads, saves, settings, FOMOD wizard, Nexus browser, diagnostics, tools)
- **Tools**: Integration with MangoHud, vkBasalt, GameMode, ReShade, and OptiScaler
- **Diagnostics**: Form 43 detection, missing master detection, shadowed mod detection, load order validation
- **Nix**: Flake with binary, docs, and website outputs; home-manager module for declarative configuration

[Unreleased]: https://github.com/caniko/modde-rs/compare/0.8.0...HEAD
[0.8.0]: https://github.com/caniko/modde-rs/compare/0.7.0...0.8.0
[0.7.0]: https://github.com/caniko/modde-rs/compare/0.6.0...0.7.0
[0.6.0]: https://github.com/caniko/modde-rs/compare/0.5.0...0.6.0
[0.5.0]: https://github.com/caniko/modde-rs/compare/0.4.0...0.5.0
[0.4.0]: https://github.com/caniko/modde-rs/compare/0.3.8...0.4.0
[0.3.4]: https://github.com/caniko/modde-rs/compare/0.3.3...0.3.4
[0.3.3]: https://github.com/caniko/modde-rs/compare/0.3.2...0.3.3
[0.3.2]: https://github.com/caniko/modde-rs/compare/0.3.1...0.3.2
[0.3.1]: https://github.com/caniko/modde-rs/compare/0.3.0...0.3.1
[0.3.0]: https://github.com/caniko/modde-rs/compare/0.2.1...0.3.0
[0.2.1]: https://github.com/caniko/modde-rs/compare/0.2.0...0.2.1

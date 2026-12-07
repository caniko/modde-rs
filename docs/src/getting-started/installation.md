# Installation

modde supports Linux first. The live paths are the Nix flake, the Home-Manager
module, source builds in the Nix development shell, and the Attic binary cache
used by release/CI infrastructure. macOS and Windows builds are experimental CI
outputs. Other package-manager channels are wired or staged; use the live paths
until this page marks those channels live.

This table shows channel status; a listing does not guarantee that the package
has been published:

| Platform | Native packages | Also available |
| -------- | --------------- | -------------- |
| **Linux** | [Nix](#nix) / Home Manager | AUR, COPR, apt, Flatpak, AppImage, tarball, Cargo are staged or build-from-source paths |
| **macOS** | [Nix](#nix) / source build | Homebrew and tarball are experimental staged outputs |
| **Windows** | Experimental staged outputs | winget, Scoop, Chocolatey, and zip are not generally published yet |

When a binary package is published it includes both `modde` and `modde-ui`;
`modde` is not yet published on crates.io, so Cargo users should use
[Build from source](#build-from-source) until it is published. After installing,
jump to the [Quick start](quick-start.md).

## Linux

Linux release gates apply to package families, not individual distributions.
A channel publishes only after its artifact exists and its release smoke check
passes. Nix/Home Manager is live; the other package families below are staged release wiring.

| Family | Primary channel | Covered distributions |
| ------ | --------------- | --------------------- |
| Debian | [apt](#debian--ubuntu-apt) / `.deb` | Debian, Ubuntu, Linux Mint, Pop!_OS |
| RPM | [COPR](#fedora--rhel-copr) / SRPM | Fedora, RHEL, Rocky Linux, AlmaLinux, Bazzite, Nobara |
| Arch | [AUR](#arch-linux-aur) | Arch, Manjaro, EndeavourOS, CachyOS |
| Nix | [flake](#nix) / Home Manager | Nix and NixOS |
| Universal | [Flatpak](#flatpak), [AppImage](#appimage), [tarball](#linux-direct-download) | Desktop, immutable, and gaming-focused Linux systems |

Linux `x86_64` is the baseline for distro packages. Linux `aarch64` is currently
released through the generic tarball and Nix paths unless a distro-specific
channel adds its own `arm64` or equivalent build.

### Arch Linux (AUR)

Planned channel. Once the three prepared AUR packages are published, install one
with your preferred helper (`yay`, `paru`, …):

```bash
yay -S modde-bin   # prebuilt from the signed release tarball (fastest)
yay -S modde       # build the tagged release from source
yay -S modde-git   # track the development branch
```

`modde-bin` depends on `glibc >= 2.39` (satisfied by current Arch systems). All three
provide the `modde` and `modde-ui` binaries and conflict with one another. Release
tags are signed by the maintainer GPG key
`818D507F1E62139F8A17EAA64623DEA06FDACFE1`, also exported in
[`keys/maintainers.gpg`](https://github.com/caniko/modde-rs/blob/trunk/keys/maintainers.gpg).

### Fedora / RHEL (COPR)

```bash
sudo dnf copr enable caniko/modde-rs
sudo dnf install modde
```

Planned channel. COPR builds RPMs from the signed release source. Prerelease
builds are intended for the separate `caniko/modde-rs-testing` project.

### Debian / Ubuntu (apt)

```bash
(
  tmp_dir="$(mktemp -d)" || exit 1
  trap 'rm -rf "$tmp_dir"' EXIT
  curl -fsSL -o "$tmp_dir/key.gpg.asc" https://apt.modde.tartanoglu.com/key.gpg.asc \
    && gpg --dearmor -o "$tmp_dir/modde.gpg" "$tmp_dir/key.gpg.asc" \
    && key_info="$(gpg --show-keys --with-colons "$tmp_dir/modde.gpg")" \
    && fprs="$(printf '%s\n' "$key_info" | awk -F: '/^pub:/{p=1;next} /^sub:/{p=0} p && /^fpr:/{print $10}')" \
    && test "$fprs" = "CCFE4A8461DF8778F5227684B6DB8F177A951E1B" \
    && sudo install -d -m 0755 /etc/apt/keyrings \
    && sudo install -m 0644 "$tmp_dir/modde.gpg" /etc/apt/keyrings/modde.gpg \
    && printf '%s\n' "deb [signed-by=/etc/apt/keyrings/modde.gpg] https://apt.modde.tartanoglu.com/ stable main" \
      | sudo tee /etc/apt/sources.list.d/modde.list >/dev/null
) && sudo apt update && sudo apt install modde
```

Planned channel (`https://apt.modde.tartanoglu.com/` serves the signing key,
but the stable package index is not published yet). The repository is signed
with a dedicated key (fingerprint `CCFE4A8461DF8778F5227684B6DB8F177A951E1B`),
separate from the maintainer tag-signing key and the minisign release key. See
[`SECURITY.md`](https://github.com/caniko/modde-rs/blob/trunk/SECURITY.md) for
the signing-key policy and rotation procedure.

Stable release preflight checks the GitHub Actions secrets and variables
`MODDE_APT_REPO_SSH_KEY`, `MODDE_APT_REPO_GPG_KEY`,
`MODDE_APT_REPO_GPG_KEY_ID`, `MODDE_APT_REPO_GPG_FINGERPRINT`, and
`MODDE_APT_REPO_GPG_PUBLIC_KEY` before publishing the APT channel.

### Flatpak

Planned channel. The desktop app is intended to be published to Flathub:

```bash
flatpak install flathub com.tartanoglu.modde
flatpak run com.tartanoglu.modde
```

The staged Flatpak manifest builds and installs both `modde` and `modde-ui`,
with `flatpak run` defaulting to `modde-ui`. For host scripting with the
`modde` CLI, a native install (Nix or source build) is recommended.

### AppImage

Planned channel. Self-contained, no installation required once release assets are published:

```bash
chmod +x modde-ui-<version>-x86_64.AppImage
./modde-ui-<version>-x86_64.AppImage
```

A CLI AppImage (`modde-<version>-x86_64.AppImage`) is published alongside the GUI
one. Download both from the
[releases page](https://github.com/caniko/modde-rs/releases).

### Linux direct download

Planned channel. Once release assets are published, grab the tarball for your
architecture from the [releases page](https://github.com/caniko/modde-rs/releases)
and extract it:

```bash
tar xzf modde-<version>-x86_64-linux.tar.gz   # or aarch64-linux
./modde --help
```

The tarballs contain both `modde` and `modde-ui`. They target Ubuntu 24.04
(glibc 2.39) and compatible distributions without needing Nix. For the GUI,
install your distribution's Wayland or X11 runtime libraries, `libxkbcommon`,
and Vulkan loader and driver.

Verify the download first — see [Verifying releases](#verifying-releases).

## macOS

### Homebrew

```bash
brew tap caniko/modde https://codeberg.org/caniko/homebrew-modde
brew install modde
```

Planned channel. The formula is intended to install both `modde` and `modde-ui`
on Apple Silicon Macs (and Linux/Linuxbrew) once published.

### macOS direct download

Experimental channel. modde's macOS binaries are ad-hoc signed (no Apple Developer ID, no notarization).
macOS quarantines downloaded binaries, so clear the quarantine attribute once after
extracting:

```bash
tar xzf modde-<version>-aarch64-darwin.tar.gz
xattr -dr com.apple.quarantine modde modde-ui
./modde --help
```

Later runs need no further steps. Notarized binaries require an Apple Developer
ID ($99/yr) and are not currently funded.

## Windows

### winget

```powershell
winget install Caniko.Modde
```
Planned channel. Use only after the winget package is published.

### Scoop

```powershell
scoop bucket add modde https://github.com/caniko/scoop-modde
scoop install modde
```
Planned channel. Use only after the Scoop bucket is published.

### Chocolatey

```powershell
choco install modde
```
Planned channel. Use only after the Chocolatey package is published.

Each Windows package installs `modde.exe` and `modde-ui.exe` on your `PATH`.

### Windows direct download

Experimental channel. Once a Windows zip is published, download
`modde-<version>-x86_64-windows.zip` from the
[releases page](https://github.com/caniko/modde-rs/releases), verify the
archive against the signed checksum manifest (see
[Verifying releases](#verifying-releases)), and extract it. When the release
workflow is configured with Authenticode signing credentials, the `.exe`
artifacts are Authenticode-signed (otherwise the workflow emits a warning and
publishes unsigned EXEs); on signed releases you can also check the Authenticode
signatures:

```powershell
Get-AuthenticodeSignature .\modde.exe
Get-AuthenticodeSignature .\modde-ui.exe
```

On signed releases, both report `Status : Valid`. On Linux you can verify the
same files with `osslsigncode verify -in modde.exe`.

## Cargo

`modde` is not yet published to crates.io. To install with Cargo, follow
[Build from source](#build-from-source) below.

To compile locally, you need:

- A **Rust 2024 edition** toolchain (recent stable `rustc` / `cargo`).
- **SQLite** and **OpenSSL** development headers (`openssl-sys` will not build
  without OpenSSL — see [Troubleshooting](#troubleshooting)).

On Debian/Ubuntu, for example:

```bash
sudo apt install ca-certificates gcc pkg-config \
  libssl-dev libsqlite3-dev libdbus-1-dev \
  libwayland-dev libxkbcommon-dev libvulkan-dev
```

On Fedora: `sudo dnf install gcc pkg-config openssl-devel sqlite-devel dbus-devel
wayland-devel libxkbcommon-devel vulkan-loader-devel`.

## Build from source

```bash
git clone https://github.com/caniko/modde-rs.git
cd modde-rs
nix develop . -c cargo build --release
# Binaries at target/release/modde and target/release/modde-ui
```

Use the Nix dev shell for authoritative build and test results. It provides
every system library:

```bash
nix develop . -c cargo test --workspace
```

A plain `cargo build`/`cargo test` **outside** the dev shell often fails in
`openssl-sys` (and the GUI fails to link without the Wayland/`libxkbcommon`/Vulkan
libraries). Either use the dev shell or install the headers listed under
[Cargo](#cargo). See [Troubleshooting](#troubleshooting).

## Nix

The Nix flake is an optional, reproducible install path. Its home-manager module
lets you **declare your mod profiles as code**.

### Run or install

```bash
# Run without installing
nix run github:caniko/modde-rs

# Install into your profile (both modde and modde-ui)
nix profile install github:caniko/modde-rs
```

The Nix build wraps each binary with a CA-certificate bundle, so HTTPS downloads
from Nexus and other sources need no extra configuration.

### Flake input + home-manager module

Add modde to your flake inputs:

```nix
{
  inputs.modde = {
    url = "github:caniko/modde-rs";
    inputs.nixpkgs.follows = "nixpkgs";
  };
}
```

Then import the home-manager module and declare profiles — Wabbajack lists, Nexus
Collections, and tool overlays — that deploy on activation:

```nix
{ inputs, ... }:
{
  imports = [ inputs.modde.homeManagerModules.modde ];

  programs.modde = {
    enable = true;
    profiles.lotf = {
      game = "skyrim-se";
      installMode = "await-game";   # wait until the game is installed
      wabbajackList = {
        url = "https://example.com/lotf.wabbajack";
        hash = "sha256-...";
      };
    };
  };
}
```

Install the base game through its launcher. modde waits for that install; it
does not install the base game itself. Once the game is installed, set
`gameDir`, switch `installMode` back to `"auto"` (or remove it), and rebuild.
See the [Home-Manager module reference](../configuration/hm-module.md) for all
options.
You can also add the package directly to a system or user closure:

```nix
environment.systemPackages = [ inputs.modde.packages.x86_64-linux.modde ];
```

### Development shell

```bash
nix develop github:caniko/modde-rs
# ...or, in a checkout:
nix develop
```

The shell carries the pinned Rust 2024 toolchain, coverage tooling, archive
extractors, the docs tooling, the `simit` release CLI, and every system library the
workspace links against.

## Verifying releases

Every release is built from a GPG-signed Git tag, and `SHA256SUMS.txt` (signed
with minisign) covers release archives, packages, and SBOMs. Published release
archives and packages (`.tar.gz`, `.zip`, `.AppImage`, `.deb`, and `.src.rpm`)
additionally ship Sigstore bundles and SLSA provenance (standalone `.exe`
binaries are packaged inside the Windows archives rather than uploaded
individually or listed in `SHA256SUMS.txt`).

### Step 1 — verify the signed checksum manifest

Download the artifact plus `SHA256SUMS.txt` and `SHA256SUMS.txt.minisig` from the
same release, obtain the pinned public key `keys/minisign.pub` from a trusted
checkout of this repository (or verify its contents against an independent,
maintainer-controlled channel), verify the manifest signature first, and then
check the single matching entry for your artifact. Set `ARTIFACT` to the exact
filename you downloaded (for example `modde-<version>-x86_64-linux.tar.gz` on
Linux or `modde-<version>-x86_64-windows.zip` on Windows):

```bash
# Run in a POSIX shell (on Windows, use WSL or Git Bash with minisign installed)
ARTIFACT="modde-<version>-x86_64-linux.tar.gz"
# On Windows, set ARTIFACT="modde-<version>-x86_64-windows.zip"
minisign -Vm SHA256SUMS.txt -p keys/minisign.pub \
  && entry="$(awk -v f="$ARTIFACT" '$2 == f' SHA256SUMS.txt)" \
  && test "$(printf '%s\n' "$entry" | wc -l)" -eq 1 \
  && test -n "$entry" \
  && printf '%s\n' "$entry" | sha256sum -c -
```

In native PowerShell on Windows (with `minisign` installed), verify the manifest
with `minisign -Vm SHA256SUMS.txt -p keys/minisign.pub` first, then compare
`(Get-FileHash -Algorithm SHA256 .\modde-<version>-x86_64-windows.zip).Hash.ToLower()`
against the matching `modde-<version>-x86_64-windows.zip` line in
`SHA256SUMS.txt`.

The minisign public key is pinned at `keys/minisign.pub` in this repository.
Treat any change as a **key-rotation event** and verify the new key through an
independent, maintainer-controlled channel before trusting it.

### Step 2 — verify Sigstore signature and SLSA provenance

For keyless GitHub Actions OIDC releases, pin both the OIDC issuer and the
tagged release workflow identity (for key-backed fallback releases, pass
`--key <verified-cosign.pub>` using an independently authenticated maintainer
public key instead of the certificate flags — see `SECURITY.md`):

```bash
cosign verify-blob \
  --bundle modde-<version>-x86_64-linux.tar.gz.cosign.bundle \
  --certificate-identity "https://github.com/caniko/modde-rs/.github/workflows/release.yml@refs/tags/<version>" \
  --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
  modde-<version>-x86_64-linux.tar.gz

cosign verify-blob-attestation \
  --bundle modde-<version>-x86_64-linux.tar.gz.intoto.bundle \
  --type slsaprovenance1 \
  --certificate-identity "https://github.com/caniko/modde-rs/.github/workflows/release.yml@refs/tags/<version>" \
  --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
  modde-<version>-x86_64-linux.tar.gz
```

The SLSA predicate inside `.intoto.bundle` records the source Git commit, the
`flake.lock` digest, and the release-workflow digest. Each release also ships
CycloneDX (`*.cdx.json`) and SPDX (`*.spdx.json`) SBOMs. See
[`SECURITY.md`](https://github.com/caniko/modde-rs/blob/trunk/SECURITY.md)
for SBOM scanning and the full signing-key policy.

## Troubleshooting

### `error: cannot find flake 'github:caniko/modde-rs'`

`github:` is a flake-registry shorthand. On older Nix or a trimmed registry, use
the explicit Git URL and make sure flakes are enabled:

```bash
nix --extra-experimental-features 'nix-command flakes' \
  run "git+https://github.com/caniko/modde-rs"
```

```nix
# /etc/nix/nix.conf (or nix.settings on NixOS)
experimental-features = nix-command flakes
```

### Home-Manager module not recognized

`error: The option 'programs.modde' does not exist` means the module wasn't
imported. Check both lines below and pass `inputs` to the module via
`extraSpecialArgs`/`specialArgs`:

```nix
inputs.modde.url = "github:caniko/modde-rs";
# ...and in your home-manager configuration:
imports = [ inputs.modde.homeManagerModules.modde ];
```

The attribute is `homeManagerModules.modde` (note the trailing `.modde`). See the
[Home-Manager module reference](../configuration/hm-module.md).

### `openssl-sys` build failure outside the Nix shell

A `cargo build`/`cargo install`/`cargo test` on a bare host typically fails in
`openssl-sys` with `Could not find directory of OpenSSL installation`. modde does
not vendor OpenSSL. Either build inside `nix develop . -c …`, or install the headers
and point `pkg-config` at them (`libssl-dev pkg-config libsqlite3-dev` on
Debian/Ubuntu; `openssl-devel pkg-config sqlite-devel` on Fedora). If a build also
fails to **link** with `wayland`/`xkbcommon`/`vulkan` errors, install the GUI system
libraries listed under [Cargo](#cargo) — or just use the Nix shell.

## See also

- [Quick start](quick-start.md) — define and deploy your first profile
- [Your first profile](first-profile.md) — an end-to-end walkthrough
- [Home-Manager module reference](../configuration/hm-module.md) — every option
- [Settings file & environment](../configuration/settings-file.md) — the non-Nix config
- [`SECURITY.md`](https://github.com/caniko/modde-rs/blob/trunk/SECURITY.md) — signing keys, SBOMs, and rotation policy

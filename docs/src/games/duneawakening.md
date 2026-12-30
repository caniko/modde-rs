# Dune: Awakening

Dune: Awakening (`game_id` **`duneawakening`**, Steam App ID `1172710`) is one
of modde's data-driven UE4/UE5 titles, sharing the `Ue4Game` plugin with Stellar
Blade and Subnautica 2. Its overall status is **`Partial`**: install detection,
UE pak deployment, `Saved/Config/WindowsClient` user-config deployment
(for example `Engine.ini` tweak packs), scanning, and conflict classification
ship. Save tracking is not shipped for this title.

## Engine and project layout

| Property | Value |
| -------- | ----- |
| Engine family | `Unreal4` (covers UE4 and UE5 pak/IoStore titles) |
| Steam App ID | `1172710` |
| Steam library folder | `DuneAwakening` |
| UE project short name | `DuneSandbox` |
| Nexus domain | `duneawakening` |
| Nexus game ID | `7828` |
| Save profiles | Disabled |

The install root contains the UE project folder `DuneSandbox/` with
`DuneSandbox/Content/Paks/` for paks and `DuneSandbox/Binaries/Win64/` for the
shipping executable.

## How modde detects the install

modde reads Steam `libraryfolders.vdf` and looks for `steamapps/common/DuneAwakening`
in every Steam library. For non-Steam copies, add a `[[game_paths]]` entry for
`duneawakening` to `settings.toml`. Run `modde detect` to confirm the install.

### Proton prefix

User config and saves live inside the Proton prefix Steam creates for App ID
`1172710`:

```
<steam_root>/steamapps/compatdata/1172710/pfx/
```

The user-config deploy target resolves to `None` until that prefix exists. If
you have never launched the game, launch it once through Steam (Proton) so the
prefix is created, then deploy.

## Mod directory and deploy strategy

UE pak mods deploy to the standard tilde-prefixed folder:

```
<install>/DuneSandbox/Content/Paks/~mods
```

The plugin also advertises one user-config deploy target:

| Target ID | Label | Kind | Resolves to |
| --------- | ----- | ---- | ----------- |
| `ue4-saved-config` | UE4 Saved/Config | `UserConfig` | `<prefix>/drive_c/users/steamuser/AppData/Local/DuneSandbox/Saved/Config/WindowsClient` |

Config-only archives are normalized and routed to this target automatically.
For example, the Nexus "Dune Yerts config" archive extracts `dune3/Engine.ini`
into the store and deploys `Engine.ini` at
`AppData/Local/DuneSandbox/Saved/Config/WindowsClient/Engine.ini`.

## Scanning and conflicts

`modde scan --game duneawakening` uses the shared UE4 scanner on
`DuneSandbox/Content/Paks/~mods` and `DuneSandbox/Content/Paks/LogicMods`,
grouping `.pak` / `.ucas` / `.utoc` triples by file stem. Conflicts use the
shared UE collision policy (`pak`, `ucas`, `utoc`, `dll`, `lua` are
`Dangerous`; config files are `Config`; textures are `Cosmetic`).

Save tracking and save-profile operations are not shipped for Dune: Awakening
yet.

## Worked example

```bash
# 1. Confirm detection (Steam App ID 1172710 / "DuneAwakening").
modde detect

# 2. Create a profile, then install a Nexus mod into it.
modde profile create dune-optimized --game duneawakening
modde install mod https://www.nexusmods.com/duneawakening/mods/1 --profile dune-optimized

# 3. Deploy the profile. A config-only mod lands in the Proton prefix's
#    DuneSandbox/Saved/Config/WindowsClient directory.
modde deploy --game duneawakening --profile dune-optimized
```

## See also

- [Supported games](supported-games.md)
- [Nexus Mods](../guides/nexus.md)
- [Deployment & VFS](../guides/deployment.md)
- [Mod installation](../guides/mod-installation.md)

//! `OptiScaler` Wiki compatibility metadata. A release recommendation is not a
//! claim that the Wiki tested that release or tested the game under Proton.

use serde::Serialize;

use crate::optiscaler::{OptiScalerIniOverride, OptiScalerProfile};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OptiScalerWikiEntry {
    pub id: &'static str,
    pub title: &'static str,
    pub steam_app_ids: &'static [&'static str],
    pub heroic_app_names: &'static [&'static str],
    pub exe_subdir_hint: &'static str,
    pub wiki_url: &'static str,
    pub tested_version: Option<&'static str>,
    pub recommended_release: &'static str,
    pub proxy_dll: &'static str,
    pub alternate_proxies: &'static [&'static str],
    pub recommended_inputs: &'static [&'static str],
    pub uses_optipatcher: bool,
    pub ini_overrides: &'static [OptiScalerIniOverride],
    pub requires_prerequisite_mod: Option<&'static str>,
    pub online_anticheat_warning: Option<&'static str>,
    pub auto_apply_safe: bool,
    pub notes: &'static str,
}

const DEFAULTS: OptiScalerWikiEntry = OptiScalerWikiEntry {
    id: "",
    title: "",
    steam_app_ids: &[],
    heroic_app_names: &[],
    exe_subdir_hint: "",
    wiki_url: "",
    tested_version: None,
    recommended_release: "official:v0.9.5",
    proxy_dll: "dxgi.dll",
    alternate_proxies: &[],
    recommended_inputs: &[],
    uses_optipatcher: false,
    ini_overrides: &[],
    requires_prerequisite_mod: None,
    online_anticheat_warning: None,
    auto_apply_safe: true,
    notes: "",
};

const LUMA_INI: &[OptiScalerIniOverride] = &[
    OptiScalerIniOverride {
        key: "Plugins.LoadReshade",
        value: "true",
    },
    #[cfg(target_os = "linux")]
    OptiScalerIniOverride {
        key: "Plugins.DontCreateD3D12DeviceForLuma",
        value: "true",
    },
];

pub(crate) const DEATH_STRANDING_DC: OptiScalerWikiEntry = OptiScalerWikiEntry {
    id: "death-stranding-dc",
    title: "Death Stranding Director's Cut",
    steam_app_ids: &["1850570"],
    heroic_app_names: &["c38f51843fdf4db0b24fc907b8d78221"],
    wiki_url: "https://github.com/optiscaler/OptiScaler/wiki/Death-Stranding-Director%27s-Cut",
    tested_version: Some("0.9.4"),
    recommended_inputs: &["XeSS", "DLSS"],
    notes: "DLSS and XeSS hook. Prefer XeSS if DLSS shimmers or crashes. Non-Linear PQ Input may improve FSR4 quality at the cost of slight ghosting. For SDR OptiFG, enable HUDFix and Extended; neither is needed in HDR. XeFG 3+ may handle the HUD without either.",
    ..DEFAULTS
};
pub(crate) const CYBERPUNK: OptiScalerWikiEntry = OptiScalerWikiEntry {
    id: "cyberpunk2077",
    title: "Cyberpunk 2077",
    steam_app_ids: &["1091500"],
    heroic_app_names: &["1423049311", "Ginger"],
    exe_subdir_hint: "bin/x64",
    wiki_url: "https://github.com/optiscaler/OptiScaler/wiki/Cyberpunk-2077",
    tested_version: Some("0.9.3"),
    alternate_proxies: &["wininet.dll"],
    recommended_inputs: &["XeSS", "FSR3.1/4", "FSR3", "DLSS"],
    notes: "Prefer XeSS or FSR on AMD/Intel with ray/path tracing: forcing DLSS Ray Reconstruction with path tracing can produce a noisy image. Avoid FSR-FG input; use DLSSG via Streamline.",
    ..DEFAULTS
};
pub(crate) const STELLAR_BLADE: OptiScalerWikiEntry = OptiScalerWikiEntry {
    id: "stellar-blade",
    title: "Stellar Blade",
    steam_app_ids: &["3489700"],
    exe_subdir_hint: "SB/Binaries/Win64",
    wiki_url: "https://github.com/optiscaler/OptiScaler/wiki/Stellar-Blade",
    tested_version: Some("0.9"),
    recommended_inputs: &["DLSS", "FSR3.1"],
    uses_optipatcher: true,
    notes: "OptiPatcher unlocks DLSS and DLSS-FG without spoofing. Set in-game sharpness to 0 and restart to fix DLSSG HUD interpolation. The first boot may crash; the next launch may work.",
    ..DEFAULTS
};
pub(crate) const WITCHER3: OptiScalerWikiEntry = OptiScalerWikiEntry {
    id: "witcher3",
    title: "The Witcher 3: Wild Hunt",
    steam_app_ids: &["292030"],
    heroic_app_names: &["1495134320", "1207664643"],
    exe_subdir_hint: "bin/x64_dx12",
    wiki_url: "https://github.com/optiscaler/OptiScaler/wiki/The-Witcher-3-Wild-Hunt-%E2%80%90-Remastered",
    tested_version: Some("0.9.5"),
    recommended_inputs: &["DLSS", "XeSS"],
    notes: "Launch in DX12 mode. Switch to XeSS if DLSS flickers. If DLSS/DLSS-FG is missing, disable Anti-Lag 2 (FSR Latency Reduction 2.0). The remastered game supports DLSSG via Streamline or Nvngx.",
    ..DEFAULTS
};
pub(crate) const SKYRIM_SE: OptiScalerWikiEntry = OptiScalerWikiEntry {
    id: "skyrim-se",
    title: "The Elder Scrolls V: Skyrim Special Edition",
    steam_app_ids: &["489830"],
    wiki_url: "https://github.com/optiscaler/OptiScaler/wiki/Skyrim-SE",
    tested_version: Some("0.9"),
    recommended_inputs: &["DLSS"],
    requires_prerequisite_mod: Some("PureDark or Community Shaders + nvngx.dll"),
    auto_apply_safe: false,
    notes: "Copy the upscaler mod's nvngx_dlss.dll beside SkyrimSE.exe as nvngx.dll. With PureDark, set Menu.OverlayMenu=false and use a DX11-on-DX12 upscaler. With Community Shaders, edit OptiScaler.ini directly; the overlay hotkey does not open the menu.",
    ..DEFAULTS
};
pub(crate) const SUBNAUTICA2: OptiScalerWikiEntry = OptiScalerWikiEntry {
    id: "subnautica2",
    title: "Subnautica 2",
    steam_app_ids: &["1962700"],
    exe_subdir_hint: "Subnautica2/Binaries/Win64",
    wiki_url: "https://github.com/optiscaler/OptiScaler/wiki/Subnautica-2",
    tested_version: Some("0.9.1"),
    recommended_inputs: &["DLSS"],
    uses_optipatcher: true,
    notes: "OptiPatcher unlocks DLSS and DLSS-FG without spoofing. Enable Non-Linear Color Space if FSR4 flickers on DLSS Balanced; this can increase ghosting. Change the in-game DLSS preset if the hook does not engage.",
    ..DEFAULTS
};

const COMPATIBILITY_LIST: &str = "https://github.com/optiscaler/OptiScaler/wiki/Compatibility-List";
static ENTRIES: &[OptiScalerWikiEntry] = &[
    DEATH_STRANDING_DC,
    CYBERPUNK,
    STELLAR_BLADE,
    WITCHER3,
    SKYRIM_SE,
    SUBNAUTICA2,
    OptiScalerWikiEntry {
        id: "ready-or-not",
        title: "Ready or Not",
        steam_app_ids: &["1144200"],
        exe_subdir_hint: "ReadyOrNot/Binaries/Win64",
        wiki_url: "https://github.com/optiscaler/OptiScaler/wiki/Ready-or-Not",
        tested_version: Some("0.9"),
        alternate_proxies: &["d3d12.dll"],
        recommended_inputs: &["DLSS", "FSR3"],
        uses_optipatcher: true,
        notes: "Use OptiPatcher with the Steam executable. Use Graphics > Basic Graphics Options > Resolution Scale instead of the preset slider. If DLSSG interpolates only part of the screen, enable Disable hudless in Advanced FG Settings. For broken Reflex, add t.Streamline.Reflex.Enable=1 and t.Streamline.Reflex.Mode=2 under [SystemSettings] in %LOCALAPPDATA%/ReadyOrNot/Saved/Config/Windows/Engine.ini.",
        ..DEFAULTS
    },
    OptiScalerWikiEntry {
        id: "control-ultimate-edition",
        title: "Control Ultimate Edition",
        steam_app_ids: &["870780"],
        heroic_app_names: &["Control", "Calluna"],
        wiki_url: "https://github.com/optiscaler/OptiScaler/wiki/Control-Ultimate-Edition",
        tested_version: Some("0.9.4"),
        alternate_proxies: &["winmm.dll"],
        recommended_inputs: &["DLSS"],
        ini_overrides: &[OptiScalerIniOverride {
            key: "Spoofing.Dxgi",
            value: "false",
        }],
        notes: "Use DX12. Spoofing is not needed. Prefer OptiFG input with XeFG output without HUDFix. For OptiFG HUD capture, disable Film Grain, Motion Blur and Vignette, and use default brightness.",
        ..DEFAULTS
    },
    OptiScalerWikiEntry {
        id: "deep-rock-galactic",
        title: "Deep Rock Galactic",
        steam_app_ids: &["548430"],
        exe_subdir_hint: "FSD/Binaries/Win64",
        wiki_url: COMPATIBILITY_LIST,
        recommended_inputs: &["DLSS", "FSR2"],
        online_anticheat_warning: Some(
            "The Wiki confirms OptiFG, not safety in online sessions. Check the game's online mod policy before using it in co-op.",
        ),
        auto_apply_safe: false,
        notes: "The compatibility list reports DLSS, FSR2 and OptiFG, including Linux reports; it does not specify a tested release.",
        ..DEFAULTS
    },
    OptiScalerWikiEntry {
        id: "sifu",
        title: "Sifu",
        steam_app_ids: &["2138710"],
        heroic_app_names: &["Sifu"],
        exe_subdir_hint: "Sifu/Binaries/Win64",
        wiki_url: COMPATIBILITY_LIST,
        recommended_inputs: &["DLSS"],
        notes: "The compatibility list reports DLSS and OptiFG; it does not specify a tested release.",
        ..DEFAULTS
    },
    OptiScalerWikiEntry {
        id: "prey-2017",
        title: "Prey (2017)",
        steam_app_ids: &["480490"],
        exe_subdir_hint: "Binaries/Danielle/x64/Release",
        wiki_url: "https://github.com/optiscaler/OptiScaler/wiki/Prey-Luma-Remastered-mod",
        tested_version: Some("0.9"),
        recommended_inputs: &["DLSS (Luma)"],
        ini_overrides: LUMA_INI,
        requires_prerequisite_mod: Some("Prey Remastered - Luma + ReShade64.dll"),
        auto_apply_safe: false,
        notes: "Install Prey Remastered - Luma with ReShade add-on support and rename the ReShade proxy to ReShade64.dll. Load ReShade through OptiScaler. For Linux crashes, the Wiki suggests DontCreateD3D12DeviceForLuma=true; this switch is not documented in the pinned release's INI.",
        ..DEFAULTS
    },
    OptiScalerWikiEntry {
        id: "borderlands-3",
        title: "Borderlands 3",
        steam_app_ids: &["397540"],
        heroic_app_names: &["Borderlands3", "Borderlands 3", "Catnip"],
        exe_subdir_hint: "OakGame/Binaries/Win64",
        wiki_url: "https://github.com/optiscaler/OptiScaler/wiki/Luma-Unreal-Engine-Luma-UE",
        tested_version: Some("0.9.4"),
        alternate_proxies: &["winmm.dll", "version.dll"],
        recommended_inputs: &["DLSS (Luma)"],
        ini_overrides: LUMA_INI,
        requires_prerequisite_mod: Some("Luma UE + ReShade64.dll"),
        auto_apply_safe: false,
        notes: "Install Luma UE and rename its DXGI proxy to ReShade64.dll. Select DLSS in the Luma overlay. For Linux crashes or non-DX11 device errors, the Wiki suggests DontCreateD3D12DeviceForLuma=true; this switch is not documented in the pinned release's INI.",
        ..DEFAULTS
    },
];

impl OptiScalerWikiEntry {
    pub(crate) const fn profile(self) -> OptiScalerProfile {
        OptiScalerProfile {
            id: "community-dxgi",
            name: "Community tested dxgi.dll",
            source_url: self.wiki_url,
            tested_optiscaler_version: match self.tested_version {
                Some(version) => version,
                None => "",
            },
            source_mode: Some(super::OPTISCALER_SOURCE_OFFICIAL),
            goverlay_channel: None,
            proxy_dll: self.proxy_dll,
            release_tag: Some(self.recommended_release),
            release_asset: None,
            wine_dll_overrides: &[],
            copy_companion_files: true,
            enable_optipatcher: self.uses_optipatcher,
            fsr4_variant: Some(super::FSR4_VARIANT_LATEST_FP8),
            emulate_fp8: false,
            spoof_dlss: false,
            ini_overrides: self.ini_overrides,
            notes: self.notes,
        }
    }
}

#[must_use]
pub fn all_wiki_entries() -> &'static [OptiScalerWikiEntry] {
    ENTRIES
}

#[must_use]
pub fn lookup_by_game_id(id: &str) -> Option<&'static OptiScalerWikiEntry> {
    let id = crate::registry::resolve_game(id).map_or(id, |game| game.game_id);
    ENTRIES
        .iter()
        .find(|entry| entry.id.eq_ignore_ascii_case(id))
}

#[must_use]
pub fn lookup_by_steam_app_id(app_id: &str) -> Option<&'static OptiScalerWikiEntry> {
    ENTRIES
        .iter()
        .find(|entry| entry.steam_app_ids.contains(&app_id))
}

#[must_use]
pub fn lookup_by_heroic_app(app: &str) -> Option<&'static OptiScalerWikiEntry> {
    ENTRIES.iter().find(|entry| {
        entry
            .heroic_app_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(app))
    })
}

#[must_use]
pub fn lookup_by_title(title: &str) -> Option<&'static OptiScalerWikiEntry> {
    fn normalize(value: &str) -> impl Iterator<Item = u8> + '_ {
        value
            .bytes()
            .filter(u8::is_ascii_alphanumeric)
            .map(|byte| byte.to_ascii_lowercase())
    }
    let title = if title.eq_ignore_ascii_case("Prey") {
        "Prey (2017)"
    } else {
        title
    };
    ENTRIES
        .iter()
        .find(|entry| normalize(entry.title).eq(normalize(title)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_steam_heroic_and_title_without_guessing_other_editions() {
        assert_eq!(
            lookup_by_steam_app_id("1144200").unwrap().exe_subdir_hint,
            "ReadyOrNot/Binaries/Win64"
        );
        assert_eq!(
            lookup_by_heroic_app("control").unwrap().alternate_proxies,
            &["winmm.dll"]
        );
        assert_eq!(lookup_by_heroic_app("Catnip").unwrap().id, "borderlands-3");
        assert_eq!(
            lookup_by_title("DEATH STRANDING DIRECTOR’S CUT")
                .unwrap()
                .tested_version,
            Some("0.9.4")
        );
        assert!(lookup_by_title("Death Stranding").is_none());
        assert!(lookup_by_steam_app_id("1190460").is_none());
    }

    #[test]
    fn prerequisite_and_online_entries_require_review() {
        assert!(
            lookup_by_game_id("prey-2017")
                .unwrap()
                .requires_prerequisite_mod
                .is_some()
        );
        assert!(
            lookup_by_game_id("deep-rock-galactic")
                .unwrap()
                .online_anticheat_warning
                .is_some()
        );
        assert!(
            all_wiki_entries()
                .iter()
                .filter(|entry| entry.auto_apply_safe)
                .all(|entry| {
                    entry.requires_prerequisite_mod.is_none()
                        && entry.online_anticheat_warning.is_none()
                })
        );
    }
}

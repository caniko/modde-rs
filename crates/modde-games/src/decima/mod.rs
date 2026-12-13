//! Death Stranding Director's Cut: Decima data and executable overlays.

mod scanner;

use std::path::{Path, PathBuf};

use anyhow::Result;
use modde_core::installer::InstallMethod;

use crate::policies::{BareLayoutPolicy, DllOverridePolicy, StagingDllSearch};
use crate::save_patterns::{CaptureSummary, PatternSaveTracker};
use crate::traits::{ContentCategory, GamePlugin};

pub(crate) use scanner::SCANNER;

pub(crate) const ID: &str = "death-stranding-dc";
pub const EXECUTABLE: &str = "ds.exe";
pub(crate) const TITLE: &str = "Death Stranding Director's Cut";
pub(crate) const STEAM_ID: &str = "1850570";
pub(crate) const ALIASES: &[&str] = &["death-stranding-directors-cut", "death-stranding", "dsdc"];
const SAVE_PATH: &str = "AppData/Local/KojimaProductions/DeathStrandingDC";
const DATA_LAYOUT: BareLayoutPolicy = BareLayoutPolicy {
    root_dirs: &["data"],
    root_file_exts: &["bin", "core", "stream"],
    case_insensitive_dirs: true,
};
const DLL_POLICY: DllOverridePolicy = DllOverridePolicy {
    proxy_dlls: &["dxgi", "dinput8", "version", "winmm", "winhttp"],
    staging_search: StagingDllSearch::DirectChildDirs,
};

pub static DEATH_STRANDING_DC: DeathStrandingDc = DeathStrandingDc;
pub struct DeathStrandingDc;

pub(crate) static SAVES: PatternSaveTracker = PatternSaveTracker {
    prefix_rules: &[],
    file_extensions: &["dat"],
    default_category: "save",
    recursive: true,
    exclude_patterns: &[],
    label_extractor: |_, rel| Some(rel.to_owned()),
    summary: CaptureSummary::Default,
};

impl GamePlugin for DeathStrandingDc {
    fn game_id(&self) -> &str {
        ID
    }
    fn display_name(&self) -> &str {
        TITLE
    }
    fn steam_app_id_u32(&self) -> Option<u32> {
        Some(1_850_570)
    }
    fn nexus_game_domain(&self) -> Option<&str> {
        Some("deathstranding")
    }
    fn nexus_game_id_u32(&self) -> Option<u32> {
        Some(3392)
    }
    fn archive_extensions(&self) -> &[&str] {
        &["bin"]
    }
    fn supports_save_profiles(&self) -> bool {
        true
    }

    fn mod_directory(&self, install: &Path) -> PathBuf {
        modde_core::fs::case_match_path(install, Path::new("data"))
            .unwrap_or_else(|_| install.join("data"))
    }

    fn save_directory(&self) -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return Some(PathBuf::from(local).join("KojimaProductions/DeathStrandingDC"));
        }
        None
    }

    fn save_directory_at(&self, install: &Path, prefix: Option<&Path>) -> Option<PathBuf> {
        if prefix.is_some() {
            crate::library::context::steam_user_path(
                install,
                prefix,
                STEAM_ID,
                Path::new(SAVE_PATH),
            )
        } else {
            self.save_directory()
        }
    }

    fn recognizes_bare_layout(&self, extracted_dir: &Path) -> bool {
        DATA_LAYOUT.recognizes(extracted_dir)
    }

    fn analyze_mod_archive(&self, extracted_dir: &Path) -> Option<InstallMethod> {
        let has_root_plugin = std::fs::read_dir(extracted_dir)
            .ok()?
            .flatten()
            .any(|entry| {
                entry.file_type().is_ok_and(|kind| kind.is_file())
                    && scanner::is_plugin(&entry.path())
            });
        if has_root_plugin {
            return Some(InstallMethod::DllOverlay {
                target_dir_hint: ".".into(),
            });
        }
        let data = modde_core::fs::case_match_path(extracted_dir, Path::new("data")).ok()?;
        data.is_dir().then(|| InstallMethod::StripContentRoot {
            root: data
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        })
    }

    fn deploy_to_install(&self, staging: &Path, install: &Path) -> Result<()> {
        let overlay = staging.join("__dll_overlay__");
        if overlay.try_exists()? {
            crate::tools::graphics::check_root_overlay(&overlay, install)?;
        }
        let data = self.mod_root(install)?;
        std::fs::create_dir_all(&data)?;
        for entry in std::fs::read_dir(staging)? {
            let entry = entry?;
            let source = entry.path();
            if entry.file_name().to_string_lossy() == "__dll_overlay__" {
                // Proxy DLLs load from the executable directory, not `data/`.
                modde_core::fs::deploy_symlinks(&source, install)?;
                continue;
            }
            let dest = modde_core::fs::case_match_path(&data, Path::new(&entry.file_name()))?;
            if source.is_dir() {
                modde_core::fs::deploy_symlinks(&source, &dest)?;
            } else {
                if dest.exists() || dest.symlink_metadata().is_ok() {
                    std::fs::remove_file(&dest)?;
                }
                modde_core::fs::symlink(&source, &dest)?;
            }
        }
        Ok(())
    }

    fn wine_dll_overrides(&self, install: &Path) -> smallvec::SmallVec<[String; 4]> {
        DLL_POLICY.from_executable_dir(install)
    }

    fn wine_dll_overrides_from_staging(&self, staging: &Path) -> smallvec::SmallVec<[String; 4]> {
        DLL_POLICY.from_staging(staging)
    }

    fn classify_extension(&self, ext: &str) -> ContentCategory {
        match ext {
            "dll" | "asi" => ContentCategory::Binary,
            "bin" | "core" | "stream" => ContentCategory::Archive,
            _ => ContentCategory::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::{ModScanner, ScanContext};

    #[test]
    fn resolves_steam_nexus_and_aliases() {
        for id in std::iter::once(ID).chain(ALIASES.iter().copied()) {
            let game = crate::resolve_game(id).unwrap();
            assert_eq!(game.game_id, ID);
            assert_eq!(game.launcher.steam_app_id, Some(STEAM_ID));
            assert_eq!(game.plugin.nexus_game_id_u32(), Some(3392));
            assert_eq!(game.nexus_domain, Some("deathstranding"));
            let profile = crate::default_optiscaler_profile(id).unwrap();
            assert_eq!(profile.release_tag, Some("official:v0.9.5"));
            assert_eq!(profile.tested_optiscaler_version, "0.9.4");
            assert!(profile.copy_companion_files && !profile.spoof_dlss);
        }
    }

    #[test]
    fn scans_data_and_root_plugins_without_following_external_links() {
        let game = tempfile::tempdir().unwrap();
        let root = game.path();
        std::fs::create_dir_all(root.join("Data/loose")).unwrap();
        for name in [
            "Data/loose/patch.bin",
            "Data/loose/mesh.core",
            "Data/59b95a781c9170b0d13773766e27ad90.bin",
            "nvngx_dlss.dll",
            "loader.ASI",
            "ds.exe",
        ] {
            std::fs::write(root.join(name), b"fixture").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("..", root.join("Data/loop")).unwrap();
        let mods = SCANNER
            .scan_filesystem(&ScanContext { install_dir: root })
            .unwrap();
        let ids: Vec<_> = mods.iter().map(|m| m.mod_id.as_str()).collect();
        assert_eq!(
            ids,
            ["Data/loose/mesh.core", "Data/loose/patch.bin", "loader.ASI"]
        );
        assert!(matches!(
            DEATH_STRANDING_DC.analyze_mod_archive(root),
            Some(InstallMethod::DllOverlay { .. })
        ));
    }

    #[test]
    fn deploys_proxy_dlls_to_root_and_data_mods_to_data() {
        let install = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(staging.path().join("__dll_overlay__")).unwrap();
        std::fs::write(staging.path().join("__dll_overlay__/winhttp.dll"), b"dll").unwrap();
        std::fs::create_dir_all(staging.path().join("content/scripts")).unwrap();
        std::fs::write(staging.path().join("content/scripts/game.ws"), b"data").unwrap();

        DEATH_STRANDING_DC
            .deploy_to_install(staging.path(), install.path())
            .unwrap();

        assert!(install.path().join("winhttp.dll").exists());
        assert!(install.path().join("data/content/scripts/game.ws").exists());
        assert!(!install.path().join("data/__dll_overlay__").exists());
    }

    #[test]
    fn finds_proton_saves_in_nested_slots() {
        let prefix = tempfile::tempdir().unwrap();
        let saves = prefix
            .path()
            .join("drive_c/users/steamuser")
            .join(SAVE_PATH);
        std::fs::create_dir_all(saves.join("12345/manualsave0")).unwrap();
        std::fs::write(saves.join("12345/manualsave0/checkpoint.dat"), b"save").unwrap();
        std::fs::write(saves.join("12345/manualsave0/preview.png"), b"image").unwrap();
        let root = DEATH_STRANDING_DC
            .save_directory_at(Path::new("game"), Some(prefix.path()))
            .unwrap();
        assert_eq!(root, saves);
        let saves = SAVES.detect_saves(&root).unwrap();
        assert_eq!(saves.len(), 1);
        assert_eq!(
            saves[0].rel_path,
            Path::new("12345/manualsave0/checkpoint.dat")
        );
    }
}

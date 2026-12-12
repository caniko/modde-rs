//! `ReShade` — shader injection for Wine/Proton games.
//!
//! `ReShade` works by placing a proxy DLL (typically `dxgi.dll` or `d3d11.dll`)
//! in the game directory. Wine needs `WINEDLLOVERRIDES` set to load the native
//! version instead of its built-in stub.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use smallvec::{SmallVec, smallvec};

mod releases;
pub(super) use releases::proxy_digest;

pub(super) const SIDELOAD: &str = "ReShade64.dll";

use super::{
    AppliedFiles, GameTool, ToolApplyPreview, ToolAvailability, ToolCategory, ToolConfig,
    ToolGameContext,
};

pub static RESHADE: ReShade = ReShade;

pub struct ReShade;

impl GameTool for ReShade {
    fn tool_id(&self) -> &'static str {
        "reshade"
    }

    fn display_name(&self) -> &'static str {
        "ReShade"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::PostProcess
    }

    fn description(&self) -> &'static str {
        "Wine/Proton ReShade deployment through proxy DLLs and shader directories."
    }

    fn settings_schema(&self) -> Vec<super::ToolSettingSpec> {
        vec![
            super::ToolSettingSpec::path(
                "source_dir",
                "Source directory",
                "Directory containing ReShade DLLs, ReShade.ini, and shader folders.",
            )
            .section("Source"),
            super::ToolSettingSpec::path(
                "settings_source_dir",
                "Settings and shaders directory",
                "Optional separate source for ReShade.ini, reshade-presets and reshade-shaders.",
            )
            .section("Source"),
            super::ToolSettingSpec::select(
                "architecture",
                "Game bitness",
                "Select the game executable's architecture, not the operating system's.",
                &["64", "32"],
            )
            .section("Deployment"),
            super::ToolSettingSpec::path(
                "renodx_addon",
                "RenoDX add-on",
                "Single-player only. Requires a matching ReShade build with full add-on support.",
            )
            .section("HDR"),
            super::ToolSettingSpec::bool(
                "addon_support",
                "Local build has full add-on support",
                "Confirm full add-on support for a user-supplied DLL. Managed builds use release metadata.",
            )
            .section("HDR"),
            super::ToolSettingSpec::select(
                "dll_name",
                "Proxy DLL",
                "Use ReShade64.dll only with OptiScaler's dxgi.dll loader.",
                &["dxgi.dll", "d3d11.dll", "dinput8.dll", SIDELOAD],
            )
            .section("Deployment"),
            super::ToolSettingSpec::read_only(
                "derived_executable_dir",
                "Executable directory",
                "Derived from the selected game's metadata.",
            )
            .section("Detected Game"),
        ]
    }

    fn detect_available(&self) -> ToolAvailability {
        ToolAvailability::Available { version: None }
    }

    fn supports_releases(&self) -> bool {
        true
    }

    fn list_releases(&self) -> super::ToolReleaseListFuture<'_> {
        Box::pin(async { Ok(releases::list()) })
    }

    fn installable_release_assets(&self, release: &super::ToolReleaseSummary) -> Vec<String> {
        release
            .assets
            .iter()
            .map(|asset| asset.name.clone())
            .collect()
    }

    fn install_release<'a>(
        &'a self,
        _game_id: &'a str,
        config: ToolConfig,
        tag: &'a str,
        asset: &'a str,
    ) -> super::ToolReleaseInstallFuture<'a> {
        Box::pin(releases::install(config, tag, asset, None))
    }

    fn install_release_from_path<'a>(
        &'a self,
        _game_id: &'a str,
        config: ToolConfig,
        tag: &'a str,
        asset: &'a str,
        path: PathBuf,
    ) -> super::ToolReleaseInstallFuture<'a> {
        Box::pin(releases::install(config, tag, asset, Some(path)))
    }

    fn env_vars(&self, config: &ToolConfig) -> SmallVec<[(String, String); 4]> {
        if let Some(path) = config.get_str("_auto_renodx")
            && config.get_str("renodx_addon") == Some(path)
            && super::graphics::HdrOutput::detect() == super::graphics::HdrOutput::Active
        {
            return smallvec![("PROTON_ENABLE_HDR".into(), "1".into())];
        }
        SmallVec::new()
    }

    fn wine_dll_overrides(&self, config: &ToolConfig) -> SmallVec<[String; 4]> {
        let dll_name = config.get_str("dll_name").unwrap_or("dxgi");
        if dll_name == SIDELOAD {
            return SmallVec::new();
        }
        smallvec![dll_name.trim_end_matches(".dll").to_owned()]
    }

    fn apply(&self, game_dir: &Path, config: &ToolConfig) -> Result<AppliedFiles> {
        self.apply_for(game_dir, None, config)
    }

    fn apply_for(
        &self,
        game_dir: &Path,
        context: Option<&ToolGameContext>,
        config: &ToolConfig,
    ) -> Result<AppliedFiles> {
        super::graphics::apply(self.tool_id(), game_dir, context, config)
    }

    fn preview_apply_for(
        &self,
        game_dir: &Path,
        context: Option<&ToolGameContext>,
        config: &ToolConfig,
    ) -> Result<ToolApplyPreview> {
        let mut preview = ToolApplyPreview::default();
        let inputs = match inputs(game_dir, context, config) {
            Ok(inputs) => inputs,
            Err(error) => {
                preview.missing_inputs.push(error.to_string());
                return Ok(preview);
            }
        };
        for (src, rel) in inputs {
            let dest = super::graphics::destination(game_dir, &rel)?;
            if let Some(expected) = proxy_digest(config, &rel)? {
                if super::graphics::hash(&src)? != expected {
                    preview
                        .missing_inputs
                        .push("ReShade proxy SHA-256 mismatch".into());
                    return Ok(preview);
                }
                let changed = !dest.try_exists()? || super::graphics::hash(&dest)? != expected;
                preview.record_file(rel, changed);
            } else {
                preview.record_file(rel, !super::graphics::same_file_contents(&src, &dest)?);
            }
        }
        super::graphics::check_preview(self.tool_id(), game_dir, &mut preview)?;
        if config.get_str("dll_name") == Some(SIDELOAD) {
            let target = reshade_target_dir(game_dir, context, config)?;
            let ini = target.strip_prefix(game_dir)?.join("OptiScaler.ini");
            match super::graphics::loader_ini(game_dir, &ini) {
                Ok(changed) => preview.record_file(ini, changed),
                Err(error) => preview.missing_inputs.push(error.to_string()),
            }
        }
        Ok(preview)
    }

    fn default_config(&self) -> ToolConfig {
        let mut config = ToolConfig::new("reshade");
        config.set("dll_name", serde_json::json!("dxgi.dll"));
        config.set("architecture", serde_json::json!("64"));
        config
    }
}

pub(super) fn supports_renodx(config: &ToolConfig) -> bool {
    if releases::managed(config) {
        releases::supports_renodx(config)
    } else {
        config.get_bool("addon_support")
    }
}

fn reshade_target_dir(
    game_dir: &Path,
    context: Option<&ToolGameContext>,
    config: &ToolConfig,
) -> Result<PathBuf> {
    if let Some(context) = context
        && (config.get_str("dll_name") == Some(SIDELOAD) || config.get_str("_auto_proxy").is_some())
    {
        return super::optiscaler::game_executable_dir(&context.game_id, game_dir);
    }
    Ok(context
        .and_then(|context| context.executable_dir.clone())
        .unwrap_or_else(|| {
            let exe_subdir = config.get_str("exe_subdir").unwrap_or("");
            if exe_subdir.is_empty() {
                game_dir.to_path_buf()
            } else {
                game_dir.join(exe_subdir)
            }
        }))
}

fn inputs(
    game_dir: &Path,
    context: Option<&ToolGameContext>,
    config: &ToolConfig,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let source = Path::new(
        config
            .get_str("source_dir")
            .filter(|s| !s.is_empty())
            .context(
                "reshade: source directory is not configured; 'source_dir' setting is required",
            )?,
    );
    ensure!(
        source.is_dir(),
        "reshade: source directory does not exist: {}",
        source.display()
    );
    let target = reshade_target_dir(game_dir, context, config)?;
    let relative = target
        .strip_prefix(game_dir)
        .context("ReShade executable outside installation")?;
    let dll = config.get_str("dll_name").unwrap_or("dxgi.dll");
    ensure!(
        matches!(dll, "dxgi.dll" | "d3d11.dll" | "dinput8.dll" | SIDELOAD),
        "unsupported ReShade proxy {dll}"
    );
    let arch = config.get_str("architecture").unwrap_or("64");
    ensure!(matches!(arch, "32" | "64"), "invalid ReShade architecture");
    ensure!(
        dll != SIDELOAD || arch == "64",
        "OptiScaler requires 64-bit ReShade"
    );
    let named = source.join(dll);
    let proxy = if named.is_file() && !releases::managed(config) {
        named
    } else if dll == SIDELOAD && !releases::managed(config) {
        source.join("dxgi.dll")
    } else {
        source.join(format!("ReShade{arch}.dll"))
    };
    ensure!(
        proxy.is_file(),
        "reshade: source DLL not found: {}",
        proxy.display()
    );
    let automatic = dll == SIDELOAD || config.get_str("_auto_proxy") == Some(dll);
    if automatic {
        ensure!(
            source.canonicalize()? != target.canonicalize()?,
            "use a separate ReShade source directory"
        );
    }
    let mut files = Vec::new();
    if let Some(addon) = config.get_str("renodx_addon").filter(|s| !s.is_empty()) {
        super::renodx::check_support(config)?;
        super::renodx::check_machine(&proxy, arch)?;
        let path = Path::new(addon);
        super::renodx::validate(path, arch)?;
        files.push((
            path.to_owned(),
            relative.join(path.file_name().context("missing RenoDX filename")?),
        ));
    } else if automatic {
        super::renodx::check_machine(&proxy, arch)?;
    }
    files.push((proxy, relative.join(dll)));
    let source = config
        .get_str("settings_source_dir")
        .filter(|s| !s.is_empty())
        .map_or(source, Path::new);
    ensure!(
        source.is_dir(),
        "ReShade settings directory not found: {}",
        source.display()
    );
    let ini = source.join("ReShade.ini");
    if ini.is_file() {
        files.push((ini, relative.join("ReShade.ini")));
    }
    for subdir in ["reshade-shaders", "reshade-presets"] {
        let dir = source.join(subdir);
        if dir.is_dir() {
            collect(&dir, &relative.join(subdir), &mut files)?;
        }
    }
    Ok(files)
}

fn collect(dir: &Path, target: &Path, files: &mut Vec<(PathBuf, PathBuf)>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let dest = target.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect(&entry.path(), &dest, files)?;
        } else {
            ensure!(
                kind.is_file(),
                "unsupported shader entry {}",
                entry.path().display()
            );
            files.push((entry.path(), dest));
        }
    }
    Ok(())
}

pub(super) fn stage(
    game_dir: &Path,
    context: Option<&ToolGameContext>,
    config: &ToolConfig,
    stage: &Path,
) -> Result<AppliedFiles> {
    let mut applied = AppliedFiles::default();
    for (source, rel) in inputs(game_dir, context, config)? {
        let dest = super::graphics::destination(stage, &rel)?;
        std::fs::create_dir_all(dest.parent().context("missing ReShade target directory")?)?;
        std::fs::copy(source, dest)?;
        applied.files.push(rel);
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_reports_changed_when_destination_is_missing() {
        let source = tempfile::tempdir().expect("source");
        let game = tempfile::tempdir().expect("game");
        std::fs::write(source.path().join("dxgi.dll"), b"reshade").expect("source dll");
        let mut config = ReShade.default_config();
        config.set(
            "source_dir",
            serde_json::json!(source.path().display().to_string()),
        );

        let preview = ReShade
            .preview_apply_for(game.path(), None, &config)
            .expect("preview");

        assert_eq!(preview.changed_files, vec![PathBuf::from("dxgi.dll")]);
        assert_eq!(preview.unchanged_files, [] as [std::path::PathBuf; 0]);
        assert_eq!(preview.missing_inputs, [] as [std::string::String; 0]);
    }

    #[test]
    fn preview_reports_unchanged_when_destination_matches() {
        let source = tempfile::tempdir().expect("source");
        let game = tempfile::tempdir().expect("game");
        std::fs::write(source.path().join("dxgi.dll"), b"reshade").expect("source dll");
        std::fs::write(game.path().join("dxgi.dll"), b"reshade").expect("dest dll");
        let mut config = ReShade.default_config();
        config.set(
            "source_dir",
            serde_json::json!(source.path().display().to_string()),
        );

        let preview = ReShade
            .preview_apply_for(game.path(), None, &config)
            .expect("preview");

        assert_eq!(preview.changed_files, [] as [std::path::PathBuf; 0]);
        assert_eq!(preview.unchanged_files, vec![PathBuf::from("dxgi.dll")]);
        assert_eq!(preview.missing_inputs, [] as [std::string::String; 0]);
    }
}

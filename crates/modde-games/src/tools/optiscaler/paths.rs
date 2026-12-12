#![allow(clippy::wildcard_imports)]
use super::runtime::dirs;
use super::*;

/// Directory for the verified graphics profile, which can differ from the default game executable.
pub fn game_executable_dir(game_id: &str, game_dir: &Path) -> Result<PathBuf> {
    if let Some(entry) = super::wiki::lookup_by_game_id(game_id)
        && !entry.exe_subdir_hint.is_empty()
    {
        return Ok(modde_core::fs::case_match_path(
            game_dir,
            Path::new(entry.exe_subdir_hint),
        )?);
    }
    Ok(crate::resolve_game_plugin(game_id).map_or_else(
        || game_dir.to_path_buf(),
        |plugin| plugin.executable_dir(game_dir),
    ))
}

pub(super) fn target_dir(
    game_dir: &Path,
    context: Option<&ToolGameContext>,
    config: &ToolConfig,
) -> Result<PathBuf> {
    if let Some(relative) = config
        .get_str("exe_subdir")
        .filter(|subdir| !subdir.is_empty())
    {
        let relative = Path::new(relative);
        anyhow::ensure!(
            relative
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))),
            "OptiScaler executable subdirectory must be relative to the install"
        );
        return Ok(modde_core::fs::case_match_path(game_dir, relative)?);
    }
    if let Some(context) = context {
        // The Witcher profile specifically requires its separate DX12 executable.
        if context.game_id != "witcher3"
            && let Some(directory) = &context.executable_dir
        {
            relative_to_game(game_dir, directory)?;
            return Ok(directory.clone());
        }
        return game_executable_dir(&context.game_id, game_dir);
    }
    Ok(game_dir.to_path_buf())
}

pub(super) fn proxy_name(config: &ToolConfig) -> Result<&str> {
    let name = config
        .get_str("proxy_dll")
        .or_else(|| config.get_str("dll_name"))
        .unwrap_or("dxgi.dll");
    OPTISCALER_PROXY_DLLS
        .iter()
        .copied()
        .find(|candidate| candidate.eq_ignore_ascii_case(name))
        .with_context(|| format!("unsupported OptiScaler proxy: {name}"))
}

pub(super) fn relative_to_game(game_dir: &Path, dest: &Path) -> Result<PathBuf> {
    dest.strip_prefix(game_dir)
        .map(Path::to_path_buf)
        .with_context(|| {
            format!(
                "optiscaler: destination {} is not under game dir {}",
                dest.display(),
                game_dir.display()
            )
        })
}

#[must_use]
pub fn cached_release_dir(tag: &str) -> PathBuf {
    modde_core::paths::modde_data_dir()
        .join("tools")
        .join("optiscaler")
        .join(sanitize_tag(tag))
}

#[must_use]
pub fn cached_optipatcher_dir() -> PathBuf {
    modde_core::paths::modde_data_dir()
        .join("tools")
        .join("optipatcher")
        .join("rolling")
}

#[must_use]
pub fn cached_optipatcher_asi() -> PathBuf {
    cached_optipatcher_dir().join(OPTIPATCHER_ASSET)
}

pub(super) fn sanitize_tag(tag: &str) -> String {
    tag.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

pub(super) fn resolve_source_dir(config: &ToolConfig) -> Option<PathBuf> {
    match config.get_str("source_mode").unwrap_or("goverlay_fgmod") {
        OPTISCALER_SOURCE_OFFICIAL | OPTISCALER_SOURCE_GOVERLAY_BUILDS => {
            let tag = config.get_str("release_tag")?;
            cached_release_source_dir(tag)
        }
        "local_dir" => config
            .get_str("local_source_dir")
            .or_else(|| config.get_str("source_dir"))
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from),
        _ => {
            let fgmod = dirs::home_dir()?.join(".local/share/goverlay/fgmod");
            fgmod.is_dir().then_some(fgmod)
        }
    }
}

pub(super) fn cached_release_source_dir(tag: &str) -> Option<PathBuf> {
    let candidates = if let Some(official_tag) = tag.strip_prefix("official:") {
        vec![cached_release_dir(tag), cached_release_dir(official_tag)]
    } else {
        let normalized = normalize_optiscaler_release_tag(tag);
        if normalized == tag {
            vec![cached_release_dir(tag)]
        } else {
            vec![cached_release_dir(tag), cached_release_dir(&normalized)]
        }
    };
    candidates
        .into_iter()
        .find(|dir| dir.join("OptiScaler.dll").exists())
}

pub(super) fn optiscaler_missing_preview(message: impl Into<String>) -> ToolApplyPreview {
    ToolApplyPreview {
        missing_inputs: vec![message.into()],
        ..ToolApplyPreview::default()
    }
}

pub(super) fn fsr4_variant(config: &ToolConfig) -> &str {
    match config.get_str("fsr4_variant") {
        Some(FSR4_VARIANT_INT8_402) => FSR4_VARIANT_INT8_402,
        _ => FSR4_VARIANT_LATEST_FP8,
    }
}

pub(super) fn selected_fsr4_variant_source(
    source_dir: &Path,
    config: &ToolConfig,
) -> Option<PathBuf> {
    let dir = match fsr4_variant(config) {
        FSR4_VARIANT_INT8_402 => FSR4_INT8_DIR,
        FSR4_VARIANT_LATEST_FP8 => FSR4_LATEST_DIR,
        _ => return None,
    };
    let selected = source_dir.join(dir).join(FSR4_DLL_NAME);
    let root_payload = source_dir.join(FSR4_DLL_NAME);
    let has_variant_payloads =
        source_dir.join(FSR4_LATEST_DIR).is_dir() || source_dir.join(FSR4_INT8_DIR).is_dir();
    let expects_goverlay_payloads = matches!(
        config.get_str("source_mode"),
        Some(OPTISCALER_SOURCE_GOVERLAY_BUILDS | OPTISCALER_SOURCE_GOVERLAY_FGMOD)
    );
    // The unified SDK ships DX12 and Vulkan upscalers at the root and
    // selects the hardware model at runtime, unlike the split GOverlay builds.
    if !has_variant_payloads
        && !expects_goverlay_payloads
        && root_payload.is_file()
        && source_dir.join("amd_fidelityfx_upscaler_vk.dll").is_file()
    {
        return Some(root_payload);
    }
    (has_variant_payloads || expects_goverlay_payloads || root_payload.is_file())
        .then_some(selected)
}

pub(super) fn optipatcher_asi_source(source_dir: &Path) -> PathBuf {
    [
        source_dir.join("plugins").join(OPTIPATCHER_ASSET),
        source_dir.join(OPTIPATCHER_ASSET),
        cached_optipatcher_asi(),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .unwrap_or_else(cached_optipatcher_asi)
}

pub(super) fn preview_source_file(
    game_dir: &Path,
    src: &Path,
    dest: &Path,
    preview: &mut ToolApplyPreview,
) -> Result<()> {
    let expected =
        std::fs::read(src).with_context(|| format!("failed to read {}", src.display()))?;
    preview_bytes(game_dir, dest, &expected, preview);
    Ok(())
}

pub(super) fn preview_bytes(
    game_dir: &Path,
    dest: &Path,
    expected: &[u8],
    preview: &mut ToolApplyPreview,
) {
    let changed = std::fs::read(dest).map_or(true, |current| current != expected);
    let rel = dest.strip_prefix(game_dir).unwrap_or(dest).to_path_buf();
    preview.record_file(rel, changed);
}

pub(super) fn preview_dir_recursive(
    game_dir: &Path,
    src: &Path,
    dest: &Path,
    preview: &mut ToolApplyPreview,
) -> Result<()> {
    for entry in std::fs::read_dir(src)
        .with_context(|| format!("failed to read directory: {}", src.display()))?
        .flatten()
    {
        let ty = entry.file_type()?;
        let src_path = entry.path();
        let dest_path = dest.join(entry.file_name());
        if ty.is_dir() {
            preview_dir_recursive(game_dir, &src_path, &dest_path, preview)?;
        } else {
            preview_source_file(game_dir, &src_path, &dest_path, preview)?;
        }
    }
    Ok(())
}

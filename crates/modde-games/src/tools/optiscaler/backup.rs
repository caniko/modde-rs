#![allow(clippy::wildcard_imports)]
use super::*;

pub fn backup_optiscaler_install(
    game_id: Option<&str>,
    state: &OptiScalerInstallState,
) -> Result<Option<PathBuf>> {
    backup_optiscaler_install_in(&optiscaler_backup_root(game_id), state)
}

pub(super) fn backup_optiscaler_install_in(
    root: &Path,
    state: &OptiScalerInstallState,
) -> Result<Option<PathBuf>> {
    if state.recognized_files.is_empty() {
        return Ok(None);
    }
    let backup_dir = root.join(timestamp_slug());
    for file in &state.recognized_files {
        let src = state.executable_dir.join(&file.rel_path);
        let dst = backup_dir.join(&file.rel_path);
        if src.is_file() {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("failed to create {}", parent.display()))?;
            }
            std::fs::copy(&src, &dst)
                .with_context(|| format!("failed to copy {}", dst.display()))?;
        }
    }
    let manifest = serde_json::json!({
        "status": state.status.to_string(),
        "version": state.version.to_string(),
        "executable_dir": state.executable_dir.display().to_string(),
        "files": state.recognized_files.iter().map(|file| {
            serde_json::json!({
                "path": file.rel_path.to_string_lossy().replace('\\', "/"),
                "hash": file.hash,
                "managed": file.managed,
            })
        }).collect::<Vec<_>>(),
    });
    std::fs::create_dir_all(&backup_dir)
        .with_context(|| format!("failed to create {}", backup_dir.display()))?;
    let manifest_path = backup_dir.join("modde-optiscaler-backup.json");
    std::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest)?)
        .with_context(|| format!("failed to write {}", manifest_path.display()))?;
    Ok(Some(backup_dir))
}

pub fn latest_optiscaler_backup(game_id: Option<&str>) -> Option<PathBuf> {
    let root = optiscaler_backup_root(game_id);
    let mut entries = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            entry.file_type().ok()?.is_dir().then_some(path)
        })
        .collect::<Vec<_>>();
    entries.sort();
    entries.pop()
}

pub fn restore_latest_optiscaler_backup(game_id: &str, game_dir: &Path) -> Result<PathBuf> {
    let executable_dir = super::paths::game_executable_dir(game_id, game_dir)?;
    let backup = backup_for_executable(game_id, &executable_dir)
        .ok_or_else(|| anyhow::anyhow!("no OptiScaler backup for {}", executable_dir.display()))?;
    let prefix = executable_dir.strip_prefix(game_dir)?;
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(backup.join("modde-optiscaler-backup.json"))?)?;
    let mut sources = Vec::new();
    for file in manifest["files"]
        .as_array()
        .context("missing OptiScaler backup file list")?
    {
        let rel = Path::new(file["path"].as_str().context("missing backup path")?);
        let src = crate::tools::graphics::destination(&backup, rel)?;
        anyhow::ensure!(
            file["hash"].as_str() == Some(file_hash_hex(&src)?.as_str()),
            "invalid OptiScaler backup file: {}",
            src.display()
        );
        sources.push((src, prefix.join(rel)));
    }
    crate::tools::graphics::restore_backup(game_dir, &sources)?;
    Ok(backup)
}

pub(super) fn backup_for_executable(game_id: &str, executable_dir: &Path) -> Option<PathBuf> {
    backup_for_executable_in(&optiscaler_backup_root(Some(game_id)), executable_dir)
}

pub(super) fn backup_for_executable_in(root: &Path, executable_dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let manifest: serde_json::Value = serde_json::from_slice(
                &std::fs::read(path.join("modde-optiscaler-backup.json")).ok()?,
            )
            .ok()?;
            (manifest.get("executable_dir")?.as_str()? == executable_dir.to_str()?).then_some(path)
        })
        .max()
}

pub(super) fn optiscaler_backup_root(game_id: Option<&str>) -> PathBuf {
    optiscaler_backup_root_in(&modde_core::paths::modde_data_dir(), game_id)
}

pub(super) fn optiscaler_backup_root_in(data_dir: &Path, game_id: Option<&str>) -> PathBuf {
    data_dir
        .join("tool-backups")
        .join("optiscaler")
        .join(game_id.unwrap_or("_unknown"))
}

fn timestamp_slug() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    format!("{nanos}-{}", std::process::id())
}

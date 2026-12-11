//! Patcher filesystem, manifest, and environment helpers.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};

use modde_core::fs::{case_match_path, is_cross_device_error, symlink, walk_files_relative};
use modde_core::hash::sha256_hex;
use modde_core::profile::Profile;
use modde_core::{ModdeDb, PatcherStageRow, paths};

use super::FileFingerprint;

pub(super) async fn write_load_order(
    db: &ModdeDb,
    profile: &Profile,
    path: &Path,
    plugin: &dyn crate::GamePlugin,
    prefix: Option<&Path>,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut plugins = db.get_plugin_order(require_profile_id(profile)?).await?;
    if plugins.is_empty() {
        if let Some(prefix) = prefix {
            #[cfg(feature = "bethesda")]
            if let Some(folder) = plugin.plugins_txt_folder() {
                let relative = Path::new("drive_c/users/steamuser/AppData/Local")
                    .join(folder)
                    .join("plugins.txt");
                let path = case_match_path(prefix, &relative)?;
                match fs::read_to_string(&path) {
                    Ok(text) => {
                        plugins = crate::bethesda::plugins_txt::parse_plugins_txt(&text)
                            .into_iter()
                            .enumerate()
                            .map(|(index, entry)| modde_core::PluginEntry {
                                plugin_name: entry.name,
                                sort_index: index as i64,
                                enabled: entry.enabled,
                            })
                            .collect();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("failed to read {}", path.display()));
                    }
                }
            }
            #[cfg(not(feature = "bethesda"))]
            let _ = (prefix, plugin);
        } else {
            plugins = crate::read_native_plugin_order(profile.game_id.as_str()).unwrap_or_default();
        }
    }
    let mut content = String::new();
    for plugin in plugins.iter().filter(|plugin| plugin.enabled) {
        content.push('*');
        content.push_str(&plugin.plugin_name);
        content.push('\n');
    }
    fs::write(path, content)?;
    Ok(())
}

pub(super) async fn snapshot_dir(root: &Path) -> Result<HashMap<String, FileFingerprint>> {
    let mut snapshot = HashMap::new();
    for (rel_path, abs_path) in walk_files_relative(root)? {
        let sha256 = modde_core::hash::hash_file_sha256(&abs_path)
            .await
            .with_context(|| format!("failed to hash {}", abs_path.display()))?;
        snapshot.insert(rel_path, FileFingerprint { sha256 });
    }
    Ok(snapshot)
}

pub(super) fn compute_next_manifest(
    before: &HashMap<String, FileFingerprint>,
    after: &HashMap<String, FileFingerprint>,
    own_before: &HashSet<String>,
    other_owned: &HashSet<String>,
    stage: &PatcherStageRow,
) -> Result<Vec<String>> {
    let mut next_manifest = own_before
        .iter()
        .filter(|rel_path| after.contains_key(*rel_path))
        .cloned()
        .collect::<Vec<_>>();

    for rel_path in changed_non_owned_paths(before, after, own_before) {
        if before.contains_key(&rel_path) {
            let owner = if other_owned.contains(&rel_path) {
                "another managed stage"
            } else {
                "the base deployment"
            };
            anyhow::bail!(
                "patcher stage '{}' modified '{}' owned by {}; patcher stages may only create new files or rewrite their own prior outputs",
                stage.name,
                rel_path,
                owner
            );
        }
        if after.contains_key(&rel_path) {
            next_manifest.push(rel_path);
        }
    }

    next_manifest.sort();
    next_manifest.dedup();
    Ok(next_manifest)
}

pub(super) fn changed_non_owned_paths(
    before: &HashMap<String, FileFingerprint>,
    after: &HashMap<String, FileFingerprint>,
    own_before: &HashSet<String>,
) -> Vec<String> {
    let mut changed = HashSet::new();
    for rel_path in before.keys().chain(after.keys()) {
        if own_before.contains(rel_path) {
            continue;
        }
        if before.get(rel_path) != after.get(rel_path) {
            changed.insert(rel_path.clone());
        }
    }
    let mut changed = changed.into_iter().collect::<Vec<_>>();
    changed.sort();
    changed
}

pub(super) async fn install_managed_output(
    db: &ModdeDb,
    profile: &Profile,
    game_mod_dir: &Path,
    stage: &PatcherStageRow,
    own_before: &[String],
    next_manifest: &[String],
) -> Result<()> {
    let generated = stage_generated_dir(profile, &stage.name);
    for rel_path in next_manifest {
        let src = output_path(game_mod_dir, rel_path)?;
        let dst = generated.join(rel_path);
        if fs::read_link(&src).is_ok_and(|link| link == dst) {
            continue;
        }
        ensure!(
            src.symlink_metadata()?.is_file(),
            "patcher output is not a regular file: {}",
            src.display()
        );
        fs::create_dir_all(dst.parent().context("missing generated output parent")?)?;
        move_file(&src, &dst)?;
    }
    for rel_path in own_before {
        if next_manifest.binary_search(rel_path).is_err() {
            let source = generated.join(rel_path);
            if source.is_file() {
                fs::remove_file(source)?;
            }
        }
    }
    // Keep an empty directory for a successful stage with no outputs.
    fs::create_dir_all(&generated)?;
    db.replace_patcher_stage_outputs(require_profile_id(profile)?, &stage.name, next_manifest)
        .await?;
    project_outputs(game_mod_dir, &generated, next_manifest)
}

// Patchers emit paths relative to their mod root, not base deploy routing paths.
pub(super) fn output_path(root: &Path, rel_path: &str) -> Result<PathBuf> {
    let dest = output_location(root, rel_path)?;
    if let Some(dir) = blocked_output_parent(root, &dest)? {
        anyhow::bail!(
            "patcher output parent is not a directory: {}",
            dir.display()
        );
    }
    Ok(dest)
}

pub(super) fn output_location(root: &Path, rel_path: &str) -> Result<PathBuf> {
    let relative = Path::new(rel_path);
    ensure!(
        !relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
        "invalid patcher output path: {rel_path}"
    );
    Ok(case_match_path(root, relative)?)
}

pub(super) fn blocked_output_parent<'a>(root: &Path, dest: &'a Path) -> Result<Option<&'a Path>> {
    let mut parent = dest.parent();
    while let Some(dir) = parent.filter(|dir| *dir != root) {
        match dir.symlink_metadata() {
            Ok(metadata) if !metadata.is_dir() => return Ok(Some(dir)),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(error.into()),
        }
        parent = dir.parent();
    }
    Ok(None)
}

pub(super) fn check_output_destination(dest: &Path, source: &Path) -> Result<()> {
    match dest.symlink_metadata() {
        Ok(_) => ensure!(
            fs::read_link(dest).is_ok_and(|link| link == source),
            "patcher output would replace an unowned file: {}",
            dest.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub(super) fn project_outputs(root: &Path, generated: &Path, manifest: &[String]) -> Result<()> {
    for rel_path in manifest {
        let dest = output_path(root, rel_path)?;
        let source = generated.join(rel_path);
        if !source.is_file() {
            continue;
        }
        check_output_destination(&dest, &source)?;
        if !dest.is_symlink() {
            fs::create_dir_all(dest.parent().context("missing live output parent")?)?;
            symlink(&source, &dest)?;
        }
    }
    Ok(())
}

pub(super) fn patcher_cache_key(
    stage: &PatcherStageRow,
    load_order: &str,
    inputs: &HashMap<String, FileFingerprint>,
    own_before: &HashSet<String>,
) -> Result<String> {
    let inputs: std::collections::BTreeMap<_, _> = inputs
        .iter()
        .filter(|(path, _)| !own_before.contains(*path))
        .map(|(path, fingerprint)| (path, &fingerprint.sha256))
        .collect();
    let settings_json = serde_json::to_string(&stage.settings)
        .context("failed to serialize patcher settings for cache key")?;
    let payload = serde_json::json!({
        "stage_name": &stage.name,
        "stage_kind": stage.stage_kind.as_str(),
        "settings": settings_json,
        "output_mod": &stage.output_mod,
        "load_order": load_order,
        "inputs": inputs,
    });
    Ok(sha256_hex(payload.to_string().as_bytes()))
}

pub(super) fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    if !src.exists() {
        return Ok(());
    }
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src).with_context(|| format!("failed to read {}", src.display()))? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            if let Some(parent) = dst_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&src_path, &dst_path).with_context(|| {
                format!(
                    "failed to copy {} to {}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
        }
    }
    Ok(())
}

pub(super) fn remove_dir_if_exists(path: &Path) -> Result<()> {
    if path.exists() {
        fs::remove_dir_all(path).with_context(|| format!("failed to remove {}", path.display()))?;
    }
    Ok(())
}

pub(super) fn patcher_time_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}{:09}", now.as_secs(), now.subsec_nanos())
}

pub(super) fn move_file(src: &Path, dst: &Path) -> Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(err) if is_cross_device_error(&err) => {
            fs::copy(src, dst).with_context(|| {
                format!("failed to copy {} to {}", src.display(), dst.display())
            })?;
            fs::remove_file(src).with_context(|| format!("failed to remove {}", src.display()))?;
            Ok(())
        }
        Err(err) => Err(err)
            .with_context(|| format!("failed to move {} to {}", src.display(), dst.display())),
    }
}

pub(super) fn profile_generated_dir(game_id: &str, profile_name: &str) -> PathBuf {
    paths::generated_dir().join(game_id).join(profile_name)
}

pub fn stage_generated_dir(profile: &Profile, stage_name: &str) -> PathBuf {
    profile_generated_dir(profile.game_id.as_str(), &profile.name).join(stage_name)
}

pub fn require_profile_id(profile: &Profile) -> Result<i64> {
    profile
        .id
        .ok_or_else(|| anyhow::anyhow!("profile '{}' is not persisted", profile.name))
}

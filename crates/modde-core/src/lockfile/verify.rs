use std::path::Path;

use super::files::{local_artifact, missing_artifact, verify_locked_file};
use super::generated::stage_generated_dir;
use super::signatures::verify_signatures;
use super::validation::{validate_lock, validate_path_component, validate_relative_path};
use super::{LockedFile, LockedMod, ModdeLock, VerifyReport};
use crate::error::Result;
use crate::paths;

/// Verify all files that are present for a mod and return the missing paths.
/// A mismatch is an error even when some other files are absent.
pub async fn missing_store_files<'a>(
    locked_mod: &'a LockedMod,
    data_dir: &Path,
) -> Result<Vec<&'a str>> {
    validate_path_component(&locked_mod.mod_id, "mod id")?;
    let root = Path::new("store").join(&locked_mod.mod_id);
    let mut missing = Vec::new();
    for file in &locked_mod.files {
        validate_relative_path(&file.rel_path)?;
        if !verify_local_file(data_dir, &root.join(&file.rel_path), file).await? {
            missing.push(file.rel_path.as_str());
        }
    }
    Ok(missing)
}

async fn verify_local_file(data_dir: &Path, relative: &Path, file: &LockedFile) -> Result<bool> {
    let Some(path) = local_artifact(data_dir, relative).await? else {
        return Ok(false);
    };
    verify_locked_file(&path, file).await?;
    Ok(true)
}

pub async fn verify_lock_against_disk(lock: &ModdeLock) -> Result<VerifyReport> {
    verify_lock_against_disk_at(lock, &paths::modde_data_dir()).await
}

/// Verify using the artifact paths under an explicit modde data directory.
pub async fn verify_lock_against_disk_at(
    lock: &ModdeLock,
    data_dir: &Path,
) -> Result<VerifyReport> {
    validate_lock(lock)?;
    verify_signatures(lock)?;

    let mut checked_files = 0;
    for locked_mod in &lock.payload.mods {
        if let Some(missing) = missing_store_files(locked_mod, data_dir).await?.first() {
            return Err(missing_artifact(
                &data_dir
                    .join("store")
                    .join(&locked_mod.mod_id)
                    .join(missing),
            ));
        }
        checked_files += locked_mod.files.len();
    }
    for patcher in &lock.payload.patchers {
        let profile = &lock.payload.profile;
        let root = stage_generated_dir(&profile.game_id, &profile.name, &patcher.name);
        for output in &patcher.outputs {
            let relative = root.join(&output.rel_path);
            if !verify_local_file(data_dir, &relative, output).await? {
                return Err(missing_artifact(&data_dir.join(relative)));
            }
            checked_files += 1;
        }
    }
    for output in &lock.payload.tool_outputs {
        let relative = Path::new("store")
            .join("__overwrite__")
            .join(&output.rel_path);
        if !verify_local_file(data_dir, &relative, &output.file).await? {
            return Err(missing_artifact(&data_dir.join(relative)));
        }
        checked_files += 1;
    }

    let mut warnings = Vec::new();
    if !lock.payload.reproducible {
        warnings.push("lock is marked non-reproducible".to_string());
    }
    Ok(VerifyReport {
        signature_count: lock.signatures.len(),
        checked_files,
        warnings,
    })
}

use std::path::{Path, PathBuf};

use super::files::{local_artifact, lock_file_at, missing_artifact};
use super::validation::{validate_path_component, validate_relative_path};
use super::{PatcherStageLock, ToolOutputLock, WabbajackManifestLock};
use crate::db::ModdeDb;
use crate::error::{CoreError, Result};
use crate::hash;
use crate::profile::{Profile, ProfileSource};
use crate::resolver::GameId;

pub(in crate::lockfile) async fn lock_patchers(
    db: &ModdeDb,
    profile: &Profile,
    data_dir: &Path,
) -> Result<Vec<PatcherStageLock>> {
    let profile_id = profile.id.ok_or_else(|| {
        CoreError::Validation(format!("profile '{}' is not persisted", profile.name).into())
    })?;
    let stages = db.list_patcher_stages(profile_id).await?;
    let mut locked = Vec::with_capacity(stages.len());
    for stage in stages {
        let output_rows = db
            .list_patcher_stage_outputs(profile_id, &stage.name)
            .await?;
        validate_path_component(profile.game_id.as_str(), "game id")?;
        validate_path_component(&profile.name, "profile name")?;
        validate_path_component(&stage.name, "patcher stage name")?;
        let root = stage_generated_dir(profile.game_id.as_str(), &profile.name, &stage.name);
        let mut outputs = Vec::with_capacity(output_rows.len());
        for row in output_rows {
            validate_relative_path(&row.rel_path)?;
            let relative = root.join(&row.rel_path);
            let path = local_artifact(data_dir, &relative)
                .await?
                .ok_or_else(|| missing_artifact(&data_dir.join(relative)))?;
            outputs.push(lock_file_at(&path, &row.rel_path, &row.rel_path, None).await?);
        }
        locked.push(PatcherStageLock {
            name: stage.name,
            stage_kind: stage.stage_kind,
            enabled: stage.enabled,
            sort_index: stage.sort_index,
            settings: stage.settings,
            output_mod: stage.output_mod,
            outputs,
        });
    }
    Ok(locked)
}

pub(in crate::lockfile) async fn lock_tool_outputs(
    db: &ModdeDb,
    game_id: &GameId,
    data_dir: &Path,
) -> Result<Vec<ToolOutputLock>> {
    let rows = db.load_all_applied_file_rows(game_id).await?;
    let mut outputs = Vec::with_capacity(rows.len());
    for row in rows {
        validate_relative_path(&row.rel_path)?;
        let relative = Path::new("store").join("__overwrite__").join(&row.rel_path);
        let path = local_artifact(data_dir, &relative)
            .await?
            .ok_or_else(|| missing_artifact(&data_dir.join(relative)))?;
        let file = lock_file_at(&path, &row.rel_path, &row.rel_path, None).await?;
        outputs.push(ToolOutputLock {
            tool_id: row.tool_id,
            rel_path: row.rel_path,
            file,
        });
    }
    Ok(outputs)
}

pub(in crate::lockfile) async fn lock_wabbajack_manifest(
    source: &ProfileSource,
    data_dir: &Path,
) -> Result<Option<WabbajackManifestLock>> {
    let ProfileSource::Wabbajack { manifest_hash } = source else {
        return Ok(None);
    };
    validate_path_component(manifest_hash, "Wabbajack manifest hash")?;
    let relative = Path::new("wabbajack_cache").join(format!("{manifest_hash}.wabbajack"));
    if let Some(cached) = local_artifact(data_dir, &relative).await? {
        Ok(Some(WabbajackManifestLock {
            manifest_hash: manifest_hash.clone(),
            cached_path: Some(cached.display().to_string()),
            sha256: Some(hash::hash_file_sha256(&cached).await?),
        }))
    } else {
        Ok(Some(WabbajackManifestLock {
            manifest_hash: manifest_hash.clone(),
            cached_path: None,
            sha256: None,
        }))
    }
}

pub(in crate::lockfile) fn stage_generated_dir(
    game_id: &str,
    profile: &str,
    stage_name: &str,
) -> PathBuf {
    Path::new("generated")
        .join(game_id)
        .join(profile)
        .join(stage_name)
}

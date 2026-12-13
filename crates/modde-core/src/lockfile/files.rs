use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use super::LockedFile;
use super::validation::{validate_path_component, validate_relative_path};
use crate::error::{CoreError, Result};
use crate::hash;
use crate::installer::StagedFile;

pub(in crate::lockfile) fn group_installed_files(
    files: Vec<(String, StagedFile)>,
) -> BTreeMap<String, Vec<StagedFile>> {
    let mut grouped: BTreeMap<String, Vec<StagedFile>> = BTreeMap::new();
    for (mod_id, file) in files {
        grouped.entry(mod_id).or_default().push(file);
    }
    grouped
}

/// Resolve an artifact under a configured data directory without following
/// symlinks in artifact paths. Only absence is recoverable on import.
pub(in crate::lockfile) async fn local_artifact(
    data_dir: &Path,
    relative: &Path,
) -> Result<Option<PathBuf>> {
    let mut path = data_dir.to_path_buf();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(CoreError::Validation(
                format!("invalid lockfile artifact path: {}", relative.display()).into(),
            ));
        };
        path.push(name);
        let metadata = match tokio::fs::symlink_metadata(&path).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let expected_type = if components.peek().is_some() {
            metadata.is_dir()
        } else {
            metadata.is_file()
        };
        if !expected_type {
            return Err(CoreError::Validation(
                format!(
                    "expected a lockfile artifact without symlinks: {}",
                    path.display()
                )
                .into(),
            ));
        }
    }
    Ok(Some(path))
}

pub(in crate::lockfile) fn missing_artifact(path: &Path) -> CoreError {
    CoreError::Validation(format!("locked file missing: {}", path.display()).into())
}

pub(in crate::lockfile) async fn lock_store_file(
    data_dir: &Path,
    mod_id: &str,
    file: &StagedFile,
) -> Result<LockedFile> {
    validate_path_component(mod_id, "mod id")?;
    validate_relative_path(&file.rel_path)?;
    validate_relative_path(&file.origin_rel_path)?;
    let relative = Path::new("store").join(mod_id).join(&file.rel_path);
    let path = local_artifact(data_dir, &relative)
        .await?
        .ok_or_else(|| missing_artifact(&data_dir.join(relative)))?;
    lock_file_at(
        &path,
        &file.rel_path,
        &file.origin_rel_path,
        file.merge_group.clone(),
    )
    .await
}

pub(in crate::lockfile) async fn lock_file_at(
    path: &Path,
    rel_path: &str,
    origin_rel_path: &str,
    merge_group: Option<String>,
) -> Result<LockedFile> {
    let metadata = tokio::fs::metadata(path).await.map_err(|error| {
        CoreError::Other(
            format!(
                "required lockfile input missing {}: {error}",
                path.display()
            )
            .into(),
        )
    })?;
    let xxh64 = hash::hash_file_xxh64(path).await?;
    let xxh3 = hash::hash_file_xxhash(path).await?;
    Ok(LockedFile {
        rel_path: rel_path.to_string(),
        origin_rel_path: origin_rel_path.to_string(),
        size: metadata.len(),
        sha256: hash::hash_file_sha256(path).await?,
        xxh64: format!("{xxh64:016x}"),
        xxh3: format!("{xxh3:016x}"),
        merge_group,
    })
}

pub(in crate::lockfile) async fn verify_locked_file(path: &Path, file: &LockedFile) -> Result<()> {
    let metadata = tokio::fs::metadata(path).await.map_err(|error| {
        CoreError::Other(format!("locked file missing {}: {error}", path.display()).into())
    })?;
    if metadata.len() != file.size {
        return Err(CoreError::Validation(
            format!(
                "locked file size mismatch for {}: expected {}, got {}",
                path.display(),
                file.size,
                metadata.len()
            )
            .into(),
        ));
    }
    let expected_xxh64 = u64::from_str_radix(&file.xxh64, 16).map_err(|error| {
        CoreError::Validation(
            format!(
                "locked file {} has invalid xxh64 digest '{}': {error}",
                file.rel_path, file.xxh64
            )
            .into(),
        )
    })?;
    hash::verify_xxh64(path, expected_xxh64).await?;
    let expected_xxh3 = u64::from_str_radix(&file.xxh3, 16).map_err(|error| {
        CoreError::Validation(
            format!(
                "locked file {} has invalid xxh3 digest '{}': {error}",
                file.rel_path, file.xxh3
            )
            .into(),
        )
    })?;
    hash::verify_xxhash(path, expected_xxh3).await?;
    hash::verify_sha256(path, &file.sha256).await?;
    Ok(())
}

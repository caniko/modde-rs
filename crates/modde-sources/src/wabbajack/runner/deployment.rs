use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use modde_core::hash::{hash_file_sha256, sha256_hex};
use modde_core::library::{atomic_json, lock_file};
use modde_core::manifest::wabbajack::{WabbajackDeploymentInventory, WabbajackPackageDigests};
use modde_core::resolver::GameId;
use serde::{Deserialize, Serialize};

use super::mo2_enabled_mods;
use crate::wabbajack::staging::{StagingStore, is_compressed_path, logical_path_from_compressed};
use crate::wabbajack::update::candidate_staging_path;

#[derive(Serialize, Deserialize)]
struct ActiveCandidate {
    game_id: GameId,
    game_dir: Option<PathBuf>,
    package: WabbajackPackageDigests,
}

fn aliases_path(staging: &Path) -> PathBuf {
    let profile = staging.file_name().unwrap_or_default();
    staging
        .with_file_name(".wabbajack")
        .join("active")
        .join(format!("{}.json", sha256_hex(profile.as_encoded_bytes())))
}

pub(super) fn set_active_candidate(
    legacy: &Path,
    game_id: GameId,
    game_dir: Option<&Path>,
    package: WabbajackPackageDigests,
) -> Result<()> {
    let path = aliases_path(legacy);
    let _lock = lock_file(&path.with_extension("lock"))?;
    let mut entries: Vec<ActiveCandidate> = read_json(&path)?.unwrap_or_default();
    let game_dir = game_dir.map(std::fs::canonicalize).transpose()?;
    entries.retain(|entry| entry.game_id != game_id);
    entries.push(ActiveCandidate {
        game_id,
        game_dir,
        package,
    });
    atomic_json(&path, &entries)
}

pub(super) async fn deploy_mo2_to_game_compatible(
    staging: &Path,
    game_dir: &Path,
    force: bool,
) -> Result<()> {
    let aliases: Option<Vec<ActiveCandidate>> = read_json(&aliases_path(staging))?;
    if let Some(aliases) = aliases {
        tokio::fs::create_dir_all(game_dir).await?;
        let game_dir = tokio::fs::canonicalize(game_dir).await?;
        let mut matches = aliases
            .iter()
            .filter(|entry| entry.game_dir.as_deref() == Some(&game_dir));
        let entry = if let Some(entry) = matches.next() {
            ensure!(
                matches.next().is_none(),
                "multiple Wabbajack candidates match {}",
                game_dir.display()
            );
            entry
        } else if let [entry] = aliases.as_slice() {
            ensure!(
                entry.game_dir.is_none(),
                "Wabbajack candidate belongs to a different game directory"
            );
            entry
        } else {
            bail!(
                "no unambiguous Wabbajack candidate for {}",
                game_dir.display()
            );
        };
        let staging_root = staging.parent().context("missing Wabbajack staging root")?;
        let profile = staging
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid Wabbajack staging name")?;
        let candidate =
            candidate_staging_path(staging_root, &entry.game_id, profile, &entry.package)?;
        let inventory = deployment_inventory_path(staging_root, &game_dir);
        deploy_mo2_to_game_tracked(&candidate, &game_dir, &entry.package, &inventory).await?;
    } else if staging.join("mods").is_dir() {
        deploy_legacy(staging, game_dir, force).await?;
    }
    Ok(())
}

pub(in crate::wabbajack) fn deployment_inventory_path(
    root: &Path,
    canonical_game_dir: &Path,
) -> PathBuf {
    root.join(".wabbajack/deployments").join(format!(
        "{}.json",
        sha256_hex(canonical_game_dir.as_os_str().as_encoded_bytes())
    ))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read(path) {
        Ok(data) => serde_json::from_slice(&data)
            .with_context(|| format!("invalid Wabbajack state {}", path.display()))
            .map(Some),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("read Wabbajack state {}", path.display())),
    }
}

fn prior_inventory(path: &Path, game_dir: &Path) -> Result<Option<WabbajackDeploymentInventory>> {
    let previous: Option<WabbajackDeploymentInventory> = read_json(path)?;
    if let Some(inventory) = &previous {
        ensure!(
            inventory.game_dir == game_dir,
            "Wabbajack inventory belongs to a different game directory"
        );
        for path in inventory.files.keys() {
            ensure!(
                is_safe_relative(path),
                "invalid Wabbajack inventory path: {}",
                path.display()
            );
        }
    }
    Ok(previous)
}

fn is_safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|part| matches!(part, Component::Normal(name) if !name.as_encoded_bytes().contains(&b'\\')))
}

#[derive(PartialEq, Eq)]
enum LiveFile {
    Absent,
    Regular,
    Conflict,
}

async fn live_file(game_dir: &Path, relative: &Path) -> Result<LiveFile> {
    let mut path = game_dir.to_owned();
    let mut components = relative.components().peekable();
    while let Some(part) = components.next() {
        path.push(part.as_os_str());
        let metadata = match tokio::fs::symlink_metadata(&path).await {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(LiveFile::Absent),
            Err(err) => return Err(err.into()),
        };
        if components.peek().is_none() {
            return Ok(if metadata.is_file() {
                LiveFile::Regular
            } else {
                LiveFile::Conflict
            });
        }
        if !metadata.is_dir() {
            return Ok(LiveFile::Conflict);
        }
    }
    Ok(LiveFile::Conflict)
}

#[derive(Debug, Serialize)]
pub struct DeploymentDrift {
    pub tracked: bool,
    pub modified: usize,
    pub missing: usize,
    pub unowned: usize,
}

pub(in crate::wabbajack) async fn inspect_live_deployment(
    game_dir: &Path,
    inventory_path: &Path,
) -> Result<DeploymentDrift> {
    let previous = prior_inventory(inventory_path, game_dir)?;
    let mut drift = DeploymentDrift {
        tracked: previous.is_some(),
        modified: 0,
        missing: 0,
        unowned: 0,
    };
    if let Some(previous) = &previous {
        for (path, hash) in &previous.files {
            match live_file(game_dir, path).await? {
                LiveFile::Absent => drift.missing += 1,
                LiveFile::Conflict => drift.modified += 1,
                LiveFile::Regular if hash_file_sha256(&game_dir.join(path)).await? != *hash => {
                    drift.modified += 1;
                }
                LiveFile::Regular => {}
            }
        }
    }
    let mut dirs = vec![game_dir.to_owned()];
    while let Some(dir) = dirs.pop() {
        let mut entries = tokio::fs::read_dir(dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if entry.file_type().await?.is_dir() {
                dirs.push(path);
            } else if !previous.as_ref().is_some_and(|p| {
                p.files.contains_key(
                    path.strip_prefix(game_dir)
                        .expect("walk is rooted in game dir"),
                )
            }) {
                drift.unowned += 1;
            }
        }
    }
    Ok(drift)
}

/// Verify tracked deployment files against the hashes recorded when they were deployed.
pub async fn verify_wabbajack_deployment(
    staging_root: &Path,
    game_dir: &Path,
) -> Result<DeploymentDrift> {
    let game_dir = tokio::fs::canonicalize(game_dir).await?;
    let inventory = deployment_inventory_path(staging_root, &game_dir);
    inspect_live_deployment(&game_dir, &inventory).await
}

/// Deploy MO2's winning files and replace the ownership inventory on success.
/// Obsolete files are removed only if they still match the old deployed bytes.
/// An update refuses to overwrite an unowned or locally modified file.
pub async fn deploy_mo2_to_game_tracked(
    staging: &Path,
    game_dir: &Path,
    package: &WabbajackPackageDigests,
    inventory_path: &Path,
) -> Result<WabbajackDeploymentInventory> {
    let mut files = deployable_files(staging).await?;
    tokio::fs::create_dir_all(game_dir).await?;
    let game_dir = tokio::fs::canonicalize(game_dir).await?;
    let _lock = lock_file(&inventory_path.with_extension("lock"))?;
    let previous = prior_inventory(inventory_path, &game_dir)?;
    let mut previous_by_key = HashMap::new();
    if let Some(previous) = &previous {
        for (path, hash) in &previous.files {
            ensure!(
                previous_by_key
                    .insert(windows_key(path), (path, hash))
                    .is_none(),
                "duplicate Wabbajack inventory path: {}",
                path.display()
            );
        }
    }

    for file in &mut files {
        let key = windows_key(&file.relative);
        let owned = previous_by_key.remove(&key);
        if let Some((relative, _)) = owned {
            // Avoid leaving two files on disk after a case-only rename.
            file.relative.clone_from(relative);
        }
        match live_file(&game_dir, &file.relative).await? {
            LiveFile::Absent => {}
            LiveFile::Conflict => bail!(
                "cannot deploy through a symlink or non-file: {}",
                file.relative.display()
            ),
            LiveFile::Regular if previous.is_some() => {
                let (_, hash) = owned.with_context(|| {
                    format!(
                        "would overwrite unowned game file {}",
                        file.relative.display()
                    )
                })?;
                ensure!(
                    hash_file_sha256(&game_dir.join(&file.relative)).await? == *hash,
                    "would overwrite modified game file {}",
                    file.relative.display()
                );
            }
            LiveFile::Regular => {}
        }
    }

    let store = StagingStore::new(staging);
    let mut written = BTreeMap::new();
    for file in files {
        let dest = game_dir.join(&file.relative);
        let parent = dest.parent().context("deployed path has no parent")?;
        tokio::fs::create_dir_all(parent).await?;
        let temp = tempfile::NamedTempFile::new_in(parent)?.into_temp_path();
        if let Some(logical) = &file.logical {
            store.materialize_logical_file(logical, &temp).await?;
        } else {
            // No hardlinks into immutable candidate staging: editing the live
            // file must not change the bytes a future deploy would read.
            tokio::fs::copy(&file.source, &temp).await?;
        }
        let hash = hash_file_sha256(&temp).await?;
        temp.persist(&dest)?;
        written.insert(file.relative, hash);
    }

    for (relative, hash) in previous_by_key.into_values() {
        let path = game_dir.join(relative);
        if live_file(&game_dir, relative).await? == LiveFile::Regular
            && hash_file_sha256(&path).await? == *hash
        {
            tokio::fs::remove_file(&path).await?;
        } else {
            tracing::debug!(path = %path.display(), "obsolete Wabbajack file absent or modified; leaving game directory untouched");
        }
    }
    let inventory = WabbajackDeploymentInventory {
        game_dir,
        package: package.clone(),
        files: written,
    };
    atomic_json(inventory_path, &inventory)?;
    Ok(inventory)
}

struct DeployableFile {
    relative: PathBuf,
    source: PathBuf,
    logical: Option<String>,
}

fn windows_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

async fn deployable_files(staging: &Path) -> Result<Vec<DeployableFile>> {
    let mods = staging.join("mods");
    ensure!(
        tokio::fs::symlink_metadata(&mods).await?.is_dir(),
        "invalid staging mods directory"
    );
    let mod_paths: Vec<PathBuf> = if let Some(order) = mo2_enabled_mods(staging) {
        let mut result = Vec::new();
        for name in order {
            let path = mods.join(name);
            if tokio::fs::symlink_metadata(&path)
                .await
                .is_ok_and(|meta| meta.is_dir())
            {
                result.push(path);
            }
        }
        result
    } else {
        let mut paths = Vec::new();
        let mut entries = tokio::fs::read_dir(&mods).await?;
        while let Some(entry) = entries.next_entry().await? {
            if entry.file_type().await?.is_dir() {
                paths.push(entry.path());
            }
        }
        paths.sort_unstable();
        paths
    };
    let mut claimed = HashSet::new();
    let mut files = Vec::new();
    for mod_path in mod_paths {
        let mut stack = vec![mod_path.clone()];
        while let Some(dir) = stack.pop() {
            let mut entries = tokio::fs::read_dir(&dir).await?;
            while let Some(entry) = entries.next_entry().await? {
                let kind = entry.file_type().await?;
                let source = entry.path();
                if kind.is_dir() {
                    stack.push(source);
                    continue;
                }
                ensure!(
                    kind.is_file(),
                    "non-regular file in MO2 staging: {}",
                    source.display()
                );
                let uncompressed;
                let (logical_path, logical) = if is_compressed_path(&source) {
                    uncompressed = logical_path_from_compressed(&source);
                    if uncompressed.try_exists()? {
                        continue;
                    }
                    let relative = uncompressed
                        .strip_prefix(staging)?
                        .to_str()
                        .context("non-UTF-8 compressed staging path")?;
                    (&uncompressed, Some(relative.to_owned()))
                } else {
                    (&source, None)
                };
                let relative = logical_path.strip_prefix(&mod_path)?;
                ensure!(
                    is_safe_relative(relative) && relative.to_str().is_some(),
                    "invalid MO2 deployment path: {}",
                    relative.display()
                );
                if relative
                    .file_name()
                    .is_some_and(|name| name == "meta.ini" || name == "meta.json")
                    || !claimed.insert(windows_key(relative))
                {
                    continue;
                }
                files.push(DeployableFile {
                    relative: relative.to_owned(),
                    source,
                    logical,
                });
            }
        }
    }
    Ok(files)
}

async fn deploy_legacy(staging: &Path, game_dir: &Path, force: bool) -> Result<()> {
    #[cfg(not(unix))]
    let _ = force;
    let store = StagingStore::new(staging);
    for file in deployable_files(staging).await? {
        let dest = game_dir.join(&file.relative);
        ensure!(
            live_file(game_dir, &file.relative).await? != LiveFile::Conflict,
            "cannot deploy through a symlink or non-file: {}",
            dest.display()
        );
        if let Some(logical) = file.logical {
            store.materialize_logical_file(&logical, &dest).await?;
            continue;
        }
        #[cfg(unix)]
        if !force
            && let (Ok(src), Ok(dst)) = (
                tokio::fs::metadata(&file.source).await,
                tokio::fs::metadata(&dest).await,
            )
        {
            use std::os::unix::fs::MetadataExt;
            if src.ino() == dst.ino() && src.dev() == dst.dev() {
                continue;
            }
        }
        modde_core::link::link_or_copy(&file.source, &dest).await?;
    }
    Ok(())
}

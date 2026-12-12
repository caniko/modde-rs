use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use modde_core::hash::{hash_file_sha256, sha256_hex};
use modde_core::library::{atomic_json, lock_file};
use modde_core::manifest::wabbajack::{WabbajackDeploymentInventory, WabbajackPackageDigests};
use modde_core::resolver::GameId;
use serde::{Deserialize, Serialize};

use super::mo2_enabled_mods;
use crate::wabbajack::staging::{
    StagingStore, decode_file_to, is_compressed_path, logical_path_from_compressed,
};
use crate::wabbajack::update::candidate_staging_path;

mod journal;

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

/// Resolve the digest-scoped candidate staging directory for `game_dir`.
///
/// `None` means no candidate was registered and the legacy `mods/` layout applies.
pub(super) fn resolve_active_candidate(
    staging: &Path,
    game_dir: &Path,
) -> Result<Option<(PathBuf, WabbajackPackageDigests)>> {
    let Some(aliases) = read_json::<Vec<ActiveCandidate>>(&aliases_path(staging))? else {
        return Ok(None);
    };
    let game_dir = modde_core::library::normalized_path(&std::path::absolute(game_dir)?);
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
    let candidate = candidate_staging_path(staging_root, &entry.game_id, profile, &entry.package)?;
    Ok(Some((candidate, entry.package.clone())))
}

pub(super) async fn deploy_mo2_to_game_compatible(
    staging: &Path,
    game_dir: &Path,
    force: bool,
) -> Result<PathBuf> {
    if let Some((candidate, package)) = resolve_active_candidate(staging, game_dir)? {
        let game_dir = modde_core::library::normalized_path(&std::path::absolute(game_dir)?);
        let staging_root = staging.parent().context("missing Wabbajack staging root")?;
        let inventory = deployment_inventory_path(staging_root, &game_dir);
        deploy_mo2_to_game_tracked(&candidate, &game_dir, &package, &inventory).await?;
        Ok(candidate)
    } else if staging.join("mods").is_dir() {
        deploy_legacy(staging, game_dir, force).await?;
        Ok(staging.to_path_buf())
    } else {
        bail!(
            "no Wabbajack candidate or legacy mods directory for {}",
            staging.display()
        )
    }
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

pub(in crate::wabbajack) fn deployment_has_pending(inventory_path: &Path) -> Result<bool> {
    Ok(journal::path(inventory_path).try_exists()?)
}

pub(in crate::wabbajack) async fn inspect_live_deployment(
    game_dir: &Path,
    inventory_path: &Path,
) -> Result<DeploymentDrift> {
    ensure!(
        !deployment_has_pending(inventory_path)?,
        "Wabbajack deployment is incomplete; retry it before verification"
    );
    let previous = prior_inventory(inventory_path, game_dir)?;
    inspect_inventory(game_dir, previous.as_ref()).await
}

async fn inspect_inventory(
    game_dir: &Path,
    previous: Option<&WabbajackDeploymentInventory>,
) -> Result<DeploymentDrift> {
    let mut drift = DeploymentDrift {
        tracked: previous.is_some(),
        modified: 0,
        missing: 0,
        unowned: 0,
    };
    if let Some(previous) = previous {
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
            } else if !previous.is_some_and(|p| {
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
    game_id: &GameId,
    profile_name: &str,
    manifest_hash: &str,
) -> Result<DeploymentDrift> {
    let game_dir = tokio::fs::canonicalize(game_dir).await?;
    let inventory = deployment_inventory_path(staging_root, &game_dir);
    ensure!(
        !deployment_has_pending(&inventory)?,
        "Wabbajack deployment is incomplete; retry it before verification"
    );
    let active = prior_inventory(&inventory, &game_dir)?;
    if let Some(active) = &active {
        let receipt =
            crate::wabbajack::update::profile_package_receipt(staging_root, game_id, profile_name);
        let expected: WabbajackPackageDigests = read_json(&receipt)?
            .context("selected Wabbajack profile has no installed-package receipt")?;
        ensure!(
            expected.manifest_id == manifest_hash
                && expected.package_sha256 == active.package.package_sha256,
            "live Wabbajack deployment does not match the selected profile's package"
        );
    }
    inspect_inventory(&game_dir, active.as_ref()).await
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
    // Choose stable casing when several staged paths introduce the same directory.
    files.sort_unstable_by(|a, b| a.relative.cmp(&b.relative));
    tokio::fs::create_dir_all(game_dir).await?;
    let game_dir = tokio::fs::canonicalize(game_dir).await?;
    let _lock = lock_file(&inventory_path.with_extension("lock"))?;
    if let Some(pending) = read_json::<journal::Pending>(&journal::path(inventory_path))? {
        pending.finish(&game_dir, inventory_path).await?;
    }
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

    let mut builder = tempfile::Builder::new();
    builder.prefix(".modde-deploy-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let scratch = builder.tempdir_in(&game_dir)?;
    let mut changes = Vec::new();
    let mut destinations = DestinationNames::default();
    for file in files {
        let owned = previous_by_key.remove(&windows_key(&file.relative));
        let relative = destinations
            .resolve(
                &game_dir,
                owned.map_or(file.relative.as_path(), |(path, _)| path.as_path()),
            )
            .await?;
        let dest = game_dir.join(&relative);
        let live_hash = match live_file(&game_dir, &relative).await? {
            LiveFile::Absent => None,
            LiveFile::Regular => Some(hash_file_sha256(&dest).await?),
            LiveFile::Conflict => bail!(
                "cannot deploy through a symlink or non-file: {}",
                dest.display()
            ),
        };
        let expected_old = owned.map(|(_, hash)| hash.as_str());
        if let (Some(actual), Some(expected)) = (&live_hash, expected_old) {
            ensure!(
                actual == expected,
                "would overwrite modified game file {}",
                relative.display()
            );
        }

        let staged = journal::prepared(scratch.path(), changes.len());
        if file.logical.is_some() {
            let source = file.source;
            let output = staged.clone();
            tokio::task::spawn_blocking(move || decode_file_to(&source, &output)).await??;
        } else {
            tokio::fs::copy(&file.source, &staged).await?;
        }
        let hash = hash_file_sha256(&staged).await?;
        if expected_old.is_none()
            && let Some(actual) = &live_hash
        {
            ensure!(
                *actual == hash,
                "would overwrite unowned game file {}",
                relative.display()
            );
            // Matching bytes do not convey ownership.
            tokio::fs::remove_file(staged).await?;
            continue;
        }
        tokio::fs::File::open(&staged).await?.sync_all().await?;
        changes.push(journal::Change {
            relative,
            old: live_hash,
            new: Some(hash),
        });
    }
    for (relative, hash) in previous_by_key.into_values() {
        changes.push(journal::Change {
            relative: relative.clone(),
            old: Some(hash.clone()),
            new: None,
        });
    }
    let pending = journal::Pending {
        game_dir: game_dir.clone(),
        scratch: scratch
            .path()
            .file_name()
            .context("missing deployment scratch name")?
            .into(),
        package: package.clone(),
        changes,
    };
    journal::sync_dir(scratch.path())?;
    journal::sync_dir(&game_dir)?;
    // Keep recovery data on any error after attempting to publish the WAL:
    // atomic_json can fail on the directory sync after the rename succeeded.
    let _scratch_path = scratch.keep();
    atomic_json(&journal::path(inventory_path), &pending)?;
    pending.finish(&game_dir, inventory_path).await
}

struct DeployableFile {
    relative: PathBuf,
    source: PathBuf,
    logical: Option<String>,
}

fn windows_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// Index existing and planned names once per directory. `None` marks names
/// that are ambiguous under Windows case folding.
#[derive(Default)]
struct DestinationNames {
    directories: HashMap<PathBuf, HashMap<String, Option<OsString>>>,
}

impl DestinationNames {
    async fn resolve(&mut self, game_dir: &Path, relative: &Path) -> Result<PathBuf> {
        let mut resolved = PathBuf::new();
        let mut components = relative.iter().peekable();
        while let Some(component) = components.next() {
            let names = match self.directories.entry(resolved.clone()) {
                Entry::Occupied(slot) => slot.into_mut(),
                Entry::Vacant(slot) => {
                    let dir = game_dir.join(&resolved);
                    ensure!(
                        tokio::fs::symlink_metadata(&dir).await?.is_dir(),
                        "cannot deploy through a symlink or non-file: {}",
                        dir.display()
                    );
                    let mut entries = tokio::fs::read_dir(&dir).await?;
                    let mut names = HashMap::new();
                    while let Some(entry) = entries.next_entry().await? {
                        let name = entry.file_name();
                        names
                            .entry(windows_key(Path::new(&name)))
                            .and_modify(|previous| *previous = None)
                            .or_insert(Some(name));
                    }
                    slot.insert(names)
                }
            };
            let key = windows_key(Path::new(component));
            match names.get(&key) {
                Some(Some(name)) => resolved.push(name),
                Some(None) => bail!(
                    "ambiguous casing at Wabbajack destination {}",
                    resolved.join(component).display()
                ),
                None => {
                    names.insert(key, Some(component.to_owned()));
                    resolved.push(component);
                    if components.peek().is_some() {
                        self.directories.insert(resolved.clone(), HashMap::new());
                    }
                }
            }
        }
        Ok(resolved)
    }
}

async fn deployable_files(staging: &Path) -> Result<Vec<DeployableFile>> {
    let mods = staging.join("mods");
    ensure!(
        tokio::fs::symlink_metadata(&mods).await?.is_dir(),
        "invalid staging mods directory"
    );
    let mod_paths: Vec<PathBuf> = if let Some(order) = mo2_enabled_mods(staging)? {
        let mut result = Vec::new();
        for name in order {
            let path = mods.join(name);
            ensure!(
                tokio::fs::symlink_metadata(&path)
                    .await
                    .with_context(|| format!("open enabled MO2 mod directory {}", path.display()))?
                    .is_dir(),
                "enabled MO2 mod is not a directory: {}",
                path.display()
            );
            result.push(path);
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
            let mut entries = tokio::fs::read_dir(&dir)
                .await
                .with_context(|| format!("read enabled MO2 mod directory {}", dir.display()))?;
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
    for file in &files {
        ensure!(
            !file
                .relative
                .ancestors()
                .skip(1)
                .any(|ancestor| claimed.contains(&windows_key(ancestor))),
            "conflicting file and directory in MO2 staging: {}",
            file.relative.display()
        );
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

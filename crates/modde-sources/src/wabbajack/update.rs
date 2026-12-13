//! Wabbajack lineage discovery and non-deploying update plans.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use modde_core::hash::{sha256_hex, verify_xxhash_compat};
use modde_core::manifest::wabbajack::{
    ArchiveState, WabbajackManifest, WabbajackPackageDigests, cache_wabbajack_file_by_digest,
    parse_b64_hash, read_wabbajack_package, wabbajack_package_cache_path,
};
use modde_core::{paths, resolver::GameId};
use serde::{Deserialize, Serialize};

use super::catalog::{
    GalleryEntry, download_wabbajack_file_verified, fetch_gallery, normalized_game_key,
};
use super::impact::MissingArchiveImpact;
use super::installer::archive_path;
use super::readiness::{
    WabbajackReadinessOptions, WabbajackReadinessReport, assess_manifest_readiness,
};
use super::runner::{deployment_has_pending, deployment_inventory_path, inspect_live_deployment};

#[derive(Debug, Clone)]
pub struct WabbajackInstalledProfile {
    pub profile_name: String,
    pub game_id: GameId,
    pub manifest_hash: String,
    pub cached_package: Option<PathBuf>,
    pub staging_path: Option<PathBuf>,
    pub installed_game_version: Option<String>,
    /// A known gallery identifier, if recorded by the caller.
    pub machine_id: Option<String>,
    pub download_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct WabbajackInstalledPackage {
    pub name: String,
    pub version: String,
    pub author: String,
    pub website: Option<String>,
    pub readme: Option<String>,
    pub nexus_collection_url: Option<String>,
    pub digests: WabbajackPackageDigests,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WabbajackUpdateStatus {
    UpdateAvailable,
    UpToDate,
    NotInGallery,
    Unknown,
}

#[derive(Debug, Serialize)]
pub struct WabbajackGalleryList {
    pub machine_id: Option<String>,
    pub title: String,
    pub version: Option<String>,
    pub author: Option<String>,
    pub download_url: String,
    pub download_size: Option<u64>,
    pub install_size: Option<u64>,
    pub is_down: bool,
    pub nsfw: bool,
    pub unofficial: bool,
    pub readme_url: Option<String>,
    pub nexus_collection_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct WabbajackUpdateCheck {
    pub status: WabbajackUpdateStatus,
    pub installed: Option<WabbajackInstalledPackage>,
    pub same_lineage: Option<WabbajackGalleryList>,
    pub alternatives: Vec<WabbajackGalleryList>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum WabbajackUpdateTarget {
    Gallery { machine_id: String },
    Local(PathBuf),
}

#[derive(Debug, Clone)]
pub struct WabbajackUpdatePlanOptions {
    pub target: WabbajackUpdateTarget,
    pub game_dir: Option<PathBuf>,
    pub store_dir: PathBuf,
    pub staging_root: PathBuf,
    pub nexus_credentials_available: Option<bool>,
}

impl WabbajackUpdatePlanOptions {
    #[must_use]
    pub fn new(target: WabbajackUpdateTarget) -> Self {
        Self {
            target,
            game_dir: None,
            store_dir: paths::store_dir(),
            staging_root: paths::staging_dir(),
            nexus_credentials_available: None,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct WabbajackUpdateArchive {
    pub name: String,
    pub hash: u64,
    pub size: u64,
}

#[derive(Debug, Serialize)]
pub struct WabbajackArchiveChanges {
    pub added: Vec<WabbajackUpdateArchive>,
    pub removed: Vec<WabbajackUpdateArchive>,
    pub unchanged: Vec<WabbajackUpdateArchive>,
}

#[derive(Debug, Serialize)]
pub struct WabbajackUpdatePlan {
    pub package_path: PathBuf,
    pub package: WabbajackPackageDigests,
    pub candidate_staging: PathBuf,
    pub archive_changes: Option<WabbajackArchiveChanges>,
    pub reused_archives: usize,
    pub readiness: WabbajackReadinessReport,
    pub omission_impact: MissingArchiveImpact,
    pub warnings: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PackageMetadata {
    website: Option<String>,
    readme: Option<String>,
    #[serde(alias = "MachineURL", alias = "MachineId", alias = "MachineID")]
    machine_url: Option<String>,
    #[serde(alias = "DownloadURL")]
    download_url: Option<String>,
    #[serde(alias = "RequiredGameVersion")]
    game_version: Option<String>,
    #[serde(alias = "NexusCollectionURL", alias = "NexusCollection")]
    nexus_collection_url: Option<serde_json::Value>,
}

struct Package {
    manifest: WabbajackManifest,
    metadata: PackageMetadata,
    digests: WabbajackPackageDigests,
    has_installed_receipt: bool,
}

async fn inspect_package(path: PathBuf) -> Result<Package> {
    tokio::task::spawn_blocking(move || {
        let (manifest, json, digests) = read_wabbajack_package(&path)
            .with_context(|| format!("inspect Wabbajack package {}", path.display()))?;
        let metadata = serde_json::from_slice(&json)?;
        Ok(Package {
            manifest,
            metadata,
            digests,
            has_installed_receipt: false,
        })
    })
    .await?
}

async fn installed_package(profile: &WabbajackInstalledProfile) -> Result<Option<Package>> {
    let receipt = profile
        .staging_path
        .as_ref()
        .map(|path| path.join("_state/wabbajack-package.json"));
    let default_receipt = profile_package_receipt(
        &paths::staging_dir(),
        &profile.game_id,
        &profile.profile_name,
    );
    let receipt = match receipt {
        Some(path) if path.is_file() => path,
        _ => default_receipt,
    };
    let known = match tokio::fs::read(&receipt).await {
        Ok(bytes) => {
            let digests: WabbajackPackageDigests =
                serde_json::from_slice(&bytes).with_context(|| {
                    format!("invalid Wabbajack package receipt {}", receipt.display())
                })?;
            (digests.manifest_id == profile.manifest_hash).then_some(digests)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };
    let content_path = known
        .as_ref()
        .map(|digests| wabbajack_package_cache_path(&digests.package_sha256))
        .transpose()?;
    let path = if let Some(path) = content_path.filter(|path| path.is_file()).or_else(|| {
        profile
            .cached_package
            .as_ref()
            .filter(|path| path.is_file())
            .cloned()
    }) {
        path
    } else if known.is_some() {
        // The name/version cache cannot prove which republish was installed.
        return Ok(None);
    } else if !profile.manifest_hash.is_empty()
        && profile.manifest_hash.len() <= 16
        && profile
            .manifest_hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        paths::wabbajack_cache_path(&profile.manifest_hash)
    } else {
        return Ok(None);
    };
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut package = inspect_package(path).await?;
    ensure!(
        package.digests.manifest_id == profile.manifest_hash,
        "cached Wabbajack package does not match the installed manifest lock"
    );
    if let Some(known) = known {
        ensure!(
            known.package_sha256 == package.digests.package_sha256,
            "cached Wabbajack package does not match the installed package SHA-256"
        );
        package.has_installed_receipt = true;
    }
    Ok(Some(package))
}

pub async fn check_wabbajack_updates(
    client: &reqwest::Client,
    profile: &WabbajackInstalledProfile,
) -> Result<WabbajackUpdateCheck> {
    let (installed, gallery) = tokio::try_join!(installed_package(profile), fetch_gallery(client))?;
    let mut report = compare_gallery(profile, installed, &gallery.entries);
    if gallery.unavailable_repositories != 0 {
        report.warnings.push(format!(
            "{} indexed Wabbajack repositories were unavailable; gallery results are incomplete.",
            gallery.unavailable_repositories
        ));
    }
    Ok(report)
}

fn compare_gallery(
    profile: &WabbajackInstalledProfile,
    installed: Option<Package>,
    gallery: &[GalleryEntry],
) -> WabbajackUpdateCheck {
    let game = normalized_game_key(profile.game_id.as_str());
    let rows = || {
        gallery.iter().filter(|row| {
            row.listed
                && row
                    .entry
                    .game
                    .as_deref()
                    .is_some_and(|id| normalized_game_key(id) == game)
        })
    };
    let machine_id = profile
        .machine_id
        .as_deref()
        .or_else(|| installed.as_ref()?.metadata.machine_url.as_deref());
    let download_url = profile
        .download_url
        .as_deref()
        .or_else(|| installed.as_ref()?.metadata.download_url.as_deref());
    let mut ranked = rows()
        .filter_map(|row| {
            let rank = if machine_id.is_some_and(|id| machine_matches(row, id)) {
                3
            } else if download_url.is_some_and(|url| same_url(&row.entry.download_url, url)) {
                2
            } else if installed.as_ref().is_some_and(|pkg| {
                row.entry.author.as_deref().is_some_and(|author| {
                    same_title_author(&pkg.manifest, &row.entry.title, author)
                })
            }) {
                1
            } else {
                return None;
            };
            Some((rank, row))
        })
        .collect::<Vec<_>>();
    ranked.sort_by_key(|(rank, row)| (std::cmp::Reverse(*rank), row.entry.force_down));
    let mut warnings = Vec::new();
    if installed.is_none() {
        warnings.push("Installed package unavailable; cannot compare installed content or use title/author to confirm lineage.".into());
    }
    if installed
        .as_ref()
        .is_none_or(|pkg| !pkg.has_installed_receipt)
    {
        warnings.push("No verified installed-byte receipt; legacy manifest IDs cannot distinguish same-version republishes.".into());
    }
    let best = ranked.first().map(|&(_, row)| row);
    let ambiguous = ranked.first().is_some_and(|(rank, top)| {
        ranked
            .iter()
            .skip(1)
            .take_while(|(other, _)| other == rank)
            .any(|(_, row)| {
                row.entry.force_down == top.entry.force_down
                    && !same_url(&row.entry.download_url, &top.entry.download_url)
            })
    });
    if ambiguous {
        warnings.push("Multiple gallery entries match the installed lineage; select a repository-qualified machine ID.".into());
    }
    let exact = best.filter(|_| !ambiguous);
    let status = if ambiguous {
        WabbajackUpdateStatus::Unknown
    } else if let Some(row) = exact {
        let newer = installed.as_ref().is_some_and(|pkg| {
            row.entry
                .version
                .as_deref()
                .and_then(version_key)
                .zip(version_key(&pkg.manifest.version))
                .is_some_and(|(target, old)| target > old)
        });
        let hash_matches = installed
            .as_ref()
            .filter(|pkg| pkg.has_installed_receipt)
            .and_then(|pkg| parse_b64_hash(&pkg.digests.package_xxhash64_b64))
            .zip(row.package_hash)
            .map(|(old, target)| old == target);
        let url_matches = download_url.map(|url| same_url(url, &row.entry.download_url));
        if newer || hash_matches == Some(false) || url_matches == Some(false) {
            WabbajackUpdateStatus::UpdateAvailable
        } else if hash_matches == Some(true) {
            WabbajackUpdateStatus::UpToDate
        } else {
            warnings.push("The gallery does not provide enough content metadata to rule out a same-version republish.".into());
            WabbajackUpdateStatus::Unknown
        }
    } else {
        WabbajackUpdateStatus::NotInGallery
    };
    let mut seen = HashSet::new();
    let alternatives = if exact.is_none() {
        rows()
            .filter(|row| !row.entry.force_down && seen.insert(&row.entry.download_url))
            .map(gallery_list)
            .collect()
    } else {
        Vec::new()
    };
    let installed = installed.map(|pkg| {
        let nexus_collection_url =
            collection_url(&pkg).or_else(|| exact?.nexus_collection_url.clone());
        WabbajackInstalledPackage {
            name: pkg.manifest.name,
            version: pkg.manifest.version,
            author: pkg.manifest.author,
            website: nonempty(pkg.metadata.website),
            readme: nonempty(pkg.metadata.readme),
            nexus_collection_url,
            digests: pkg.digests,
        }
    });
    WabbajackUpdateCheck {
        status,
        installed,
        same_lineage: exact.map(gallery_list),
        alternatives,
        warnings,
    }
}

fn gallery_list(row: &GalleryEntry) -> WabbajackGalleryList {
    let entry = &row.entry;
    WabbajackGalleryList {
        machine_id: entry.machine_url.clone(),
        title: entry.title.clone(),
        version: entry.version.clone(),
        author: entry.author.clone(),
        download_url: entry.download_url.clone(),
        download_size: entry.size.archive_size.or(entry.size.modlist_size),
        install_size: entry.size.installed_size,
        is_down: entry.force_down,
        nsfw: entry.nsfw,
        unofficial: !entry.official,
        readme_url: nonempty(entry.readme_url.clone()),
        nexus_collection_url: row.nexus_collection_url.clone(),
    }
}

fn collection_url(pkg: &Package) -> Option<String> {
    let metadata = &pkg.metadata;
    if let Some(link) = metadata.nexus_collection_url.as_ref() {
        if let Some(link) = link.as_str() {
            return Some(link.to_owned());
        }
        if let (Some(domain), Some(slug)) = (
            link.get("domainName").and_then(serde_json::Value::as_str),
            link.get("slug").and_then(serde_json::Value::as_str),
        ) {
            return Some(format!(
                "https://www.nexusmods.com/{domain}/collections/{slug}"
            ));
        }
    }
    metadata
        .website
        .iter()
        .chain(metadata.readme.iter())
        .map(String::as_str)
        .chain(
            pkg.manifest
                .description
                .split(|ch: char| ch.is_whitespace() || matches!(ch, '(' | ')' | '<' | '>')),
        )
        .find(|candidate| {
            reqwest::Url::parse(candidate).is_ok_and(|url| {
                matches!(url.host_str(), Some("www.nexusmods.com" | "nexusmods.com"))
                    && url.path().contains("/collections/")
            })
        })
        .map(str::to_owned)
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

fn machine_matches(row: &GalleryEntry, id: &str) -> bool {
    let Some(machine) = row.entry.machine_url.as_deref() else {
        return false;
    };
    machine.eq_ignore_ascii_case(id)
        || id.split_once('/').is_some_and(|(repo, machine_id)| {
            machine.eq_ignore_ascii_case(machine_id)
                && row
                    .entry
                    .repository_name
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case(repo))
        })
}

fn same_url(a: &str, b: &str) -> bool {
    a == b
        || reqwest::Url::parse(a)
            .ok()
            .zip(reqwest::Url::parse(b).ok())
            .is_some_and(|(a, b)| a == b)
}

fn same_title_author(old: &WabbajackManifest, title: &str, author: &str) -> bool {
    fn norm(text: &str) -> impl Iterator<Item = char> + '_ {
        text.chars()
            .filter(|ch| ch.is_alphanumeric())
            .flat_map(char::to_lowercase)
    }
    norm(author).next().is_some()
        && norm(title).next().is_some()
        && norm(&old.author).eq(norm(author))
        && norm(&old.name).eq(norm(title))
}

fn version_key(version: &str) -> Option<[u64; 4]> {
    // Wabbajack emits System.Version: two to four numeric components.
    let mut key = [0; 4];
    for (index, part) in version
        .trim()
        .trim_start_matches(['v', 'V'])
        .split('.')
        .enumerate()
    {
        *key.get_mut(index)? = part.parse().ok()?;
    }
    Some(key)
}

fn profile_state_dir(root: &Path, game: &GameId, profile: &str) -> PathBuf {
    root.join(".wabbajack/profiles")
        .join(sha256_hex(game.as_str().as_bytes()))
        .join(sha256_hex(profile.as_bytes()))
}

pub(super) fn profile_package_receipt(root: &Path, game: &GameId, profile: &str) -> PathBuf {
    profile_state_dir(root, game, profile).join("package.json")
}

/// Derive a resumable staging path independent of every other package's state.
pub fn candidate_staging_path(
    root: &Path,
    game: &GameId,
    profile: &str,
    package: &WabbajackPackageDigests,
) -> Result<PathBuf> {
    wabbajack_package_cache_path(&package.package_sha256)?;
    // Retain the full key after the short prefix so even a prefix collision
    // cannot share installer sentinels.
    let (prefix, rest) = package.package_sha256.split_at(16);
    Ok(profile_state_dir(root, game, profile)
        .join("candidates")
        .join(prefix)
        .join(rest))
}

pub async fn plan_wabbajack_update(
    client: &reqwest::Client,
    profile: &WabbajackInstalledProfile,
    options: WabbajackUpdatePlanOptions,
) -> Result<WabbajackUpdatePlan> {
    let game = normalized_game_key(profile.game_id.as_str());
    let (path, target, gallery) = match options.target {
        WabbajackUpdateTarget::Local(path) => {
            let package = inspect_package(path.clone()).await?;
            (path, package, None)
        }
        WabbajackUpdateTarget::Gallery { machine_id } => {
            let gallery = fetch_gallery(client).await?;
            let mut matching = gallery.entries.into_iter().filter(|row| {
                row.listed
                    && machine_matches(row, &machine_id)
                    && row
                        .entry
                        .game
                        .as_deref()
                        .is_some_and(|id| normalized_game_key(id) == game)
            });
            let row = matching.next().with_context(|| format!("Wabbajack machine ID '{machine_id}' is not in the loaded gallery for {game} ({} unavailable repositories)", gallery.unavailable_repositories))?;
            ensure!(
                !matching
                    .any(|other| !same_url(&other.entry.download_url, &row.entry.download_url)),
                "ambiguous Wabbajack machine ID '{machine_id}'; use repository/machine_id"
            );
            ensure!(
                !row.entry.force_down,
                "Wabbajack machine ID '{machine_id}' is marked down"
            );
            let scratch = tempfile::tempdir()?;
            let downloaded = download_wabbajack_file_verified(
                client,
                &row.entry.download_url,
                scratch.path(),
                row.package_hash,
            )
            .await?;
            let package = inspect_package(downloaded.clone()).await?;
            let cache = cache_wabbajack_file_by_digest(&downloaded, &package.digests)?;
            (cache, package, Some(row))
        }
    };
    ensure!(
        normalized_game_key(&target.manifest.game) == game,
        "target Wabbajack package is for {}, not {game}",
        target.manifest.game
    );
    let installed = installed_package(profile).await?;
    let candidate_staging = candidate_staging_path(
        &options.staging_root,
        &GameId::from(game),
        &profile.profile_name,
        &target.digests,
    )?;
    let mut warnings = Vec::new();
    if let Some(old) = &installed {
        let old_machine = profile
            .machine_id
            .as_deref()
            .or(old.metadata.machine_url.as_deref());
        let same_machine = old_machine.is_some_and(|id| {
            gallery.as_ref().is_some_and(|row| machine_matches(row, id))
                || target
                    .metadata
                    .machine_url
                    .as_deref()
                    .is_some_and(|new| id.eq_ignore_ascii_case(new))
        });
        if !same_machine
            && !same_title_author(
                &old.manifest,
                &target.manifest.name,
                &target.manifest.author,
            )
        {
            warnings.push(format!(
                "List lineage changed: {} by {} → {} by {}.",
                old.manifest.name,
                old.manifest.author,
                target.manifest.name,
                target.manifest.author
            ));
        } else if !old
            .manifest
            .author
            .eq_ignore_ascii_case(&target.manifest.author)
        {
            warnings.push(format!(
                "List author changed: {} → {}.",
                old.manifest.author, target.manifest.author
            ));
        }
    } else {
        warnings.push(
            "Installed package unavailable; archive and lineage changes cannot be determined."
                .into(),
        );
    }
    if let (Some(required), Some(current)) = (
        target
            .metadata
            .game_version
            .as_deref()
            .filter(|v| !v.is_empty()),
        profile.installed_game_version.as_deref(),
    ) && required != current
        && version_key(required)
            .zip(version_key(current))
            .is_none_or(|(a, b)| a != b)
    {
        warnings.push(format!(
            "Target requires game version {required}; installed game version is {current}."
        ));
    }
    if let Some(game_dir) = &options.game_dir {
        if game_dir.try_exists()? {
            let game_dir = tokio::fs::canonicalize(game_dir).await?;
            let inventory = deployment_inventory_path(&options.staging_root, &game_dir);
            if deployment_has_pending(&inventory)? {
                warnings.push("An interrupted Wabbajack deployment will be recovered when deployment resumes.".into());
            } else {
                let drift = inspect_live_deployment(&game_dir, &inventory).await?;
                if !drift.tracked {
                    warnings.push("No deployment inventory for the live game; cannot attribute existing files to Wabbajack.".into());
                }
                if drift.modified != 0 || drift.missing != 0 || drift.unowned != 0 {
                    warnings.push(format!("Live game contains {} modified, {} missing and {} unowned file(s) relative to Wabbajack's last deployment; unowned files can include base-game files.", drift.modified, drift.missing, drift.unowned));
                }
            }
        } else {
            warnings.push(format!(
                "Live game directory does not exist: {}.",
                game_dir.display()
            ));
        }
    }
    let mut checked = HashSet::new();
    let mut valid = HashSet::new();
    for archive in &target.manifest.archives {
        if matches!(
            archive.state,
            Some(ArchiveState::GameFileSourceDownloader { .. })
        ) || !checked.insert(archive.hash)
        {
            continue;
        }
        let path = archive_path(&options.store_dir, &archive.hash);
        match tokio::fs::metadata(&path).await {
            Ok(meta) if meta.is_file() && meta.len() == archive.size => {
                match verify_xxhash_compat(&path, archive.hash).await {
                    Ok(_) => {
                        valid.insert(archive.hash);
                    }
                    Err(modde_core::CoreError::HashMismatch { .. }) => {
                        warnings.push(format!("Download cache hash mismatch: {}.", path.display()));
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            Ok(_) => warnings.push(format!(
                "Download cache entry has wrong size or type: {}.",
                path.display()
            )),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    let archive_changes = installed
        .as_ref()
        .map(|old| diff_archives(&old.manifest, &target.manifest));
    let omission_impact = MissingArchiveImpact::analyze_with_availability(
        &target.manifest,
        &options.store_dir,
        |hash| valid.contains(hash),
    );
    let readiness = assess_manifest_readiness(
        WabbajackReadinessOptions {
            manifest_path: path.clone(),
            profile_name: Some(profile.profile_name.clone()),
            game_dir: options.game_dir,
            store_dir: options.store_dir,
            staging_root: options.staging_root,
            nexus_credentials_available: options.nexus_credentials_available,
        },
        target.manifest,
        candidate_staging.clone(),
        Some(&valid),
    )
    .await?;
    Ok(WabbajackUpdatePlan {
        package_path: path,
        package: target.digests,
        candidate_staging,
        archive_changes,
        reused_archives: valid.len(),
        readiness,
        omission_impact,
        warnings,
    })
}

fn diff_archives(old: &WabbajackManifest, new: &WabbajackManifest) -> WabbajackArchiveChanges {
    fn archives(manifest: &WabbajackManifest) -> BTreeMap<u64, WabbajackUpdateArchive> {
        manifest
            .archives
            .iter()
            .map(|archive| {
                (
                    archive.hash,
                    WabbajackUpdateArchive {
                        name: archive.name.clone(),
                        hash: archive.hash,
                        size: archive.size,
                    },
                )
            })
            .collect()
    }
    let mut old = archives(old);
    let mut added = Vec::new();
    let mut unchanged = Vec::new();
    for (hash, archive) in archives(new) {
        if old.remove(&hash).is_some() {
            unchanged.push(archive);
        } else {
            added.push(archive);
        }
    }
    WabbajackArchiveChanges {
        added,
        removed: old.into_values().collect(),
        unchanged,
    }
}

#[cfg(test)]
mod tests;

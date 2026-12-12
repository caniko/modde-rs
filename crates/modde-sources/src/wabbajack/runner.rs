//! High-level entry points that drive a complete Wabbajack install: build the
//! HTTP client, wire up sources, run the installer, register a profile, and
//! configure Wine DLL overrides.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tracing::{info, warn};

use modde_core::manifest::wabbajack::{
    WabbajackManifest, cache_wabbajack_file, cache_wabbajack_file_by_digest, read_modlist_json,
    read_wabbajack_package,
};
use modde_core::paths;
use modde_core::profile::{
    EnabledMod, LoadOrderLock, LockReason, Profile, ProfileManager, ProfileSource,
};
use modde_core::resolver::GameId;

use crate::direct::DirectSource;
use crate::nexus::NexusSource;
use crate::wabbajack::catalog::normalized_game_key;
use crate::wabbajack::cdn::WabbajackCdnSource;
use crate::wabbajack::diagnostics::{WabbajackDiagnostics, WabbajackDiagnosticsOptions};
use crate::wabbajack::impact::{MissingArchiveImpact, MissingArchivePolicy};
use crate::wabbajack::installer::{ArchiveRetentionPolicy, InstallProgress, WabbajackInstaller};
use crate::wabbajack::staging::StagingStore;
use crate::wabbajack::update::{candidate_staging_path, profile_package_receipt};

mod deployment;
pub use deployment::{DeploymentDrift, deploy_mo2_to_game_tracked, verify_wabbajack_deployment};
pub(super) use deployment::{
    deployment_has_pending, deployment_inventory_path, inspect_live_deployment,
};

/// User-supplied options controlling a single Wabbajack install run.
#[derive(Debug, Clone)]
pub struct WabbajackInstallOptions {
    pub db: Option<modde_core::db::ModdeDb>,
    pub path: PathBuf,
    /// SHA-256 approved by a caller that previously planned this install.
    pub expected_package_sha256: Option<String>,
    pub profile_name: Option<String>,
    pub game_dir: Option<PathBuf>,
    pub force: bool,
    /// When true, stage the modlist but skip the final copy/deploy into
    /// `game_dir`. The directory is still used to read `GameFileSource` archives
    /// and to register a profile.
    pub no_deploy: bool,
    pub safety: WabbajackInstallSafety,
    pub diagnostics: Option<WabbajackDiagnosticsOptions>,
    pub archive_retention: ArchiveRetentionPolicy,
    pub missing_archive_policy: MissingArchivePolicy,
}

/// Safety toggles that relax or skip parts of the install pipeline.
#[derive(Debug, Clone, Copy, Default)]
pub struct WabbajackInstallSafety {
    /// When true, log per-archive download / per-directive apply failures
    /// instead of aborting. Useful for very large modlists with a handful of
    /// archives that need manual intervention.
    pub continue_on_error: bool,
    /// Explicitly discard existing staging instead of adopting it.
    pub reset_staging: bool,
    /// Skip post-apply validation before deploy.
    pub skip_validate: bool,
}

/// Result summary returned after a successful install.
#[derive(Debug, Clone)]
pub struct WabbajackInstallSummary {
    pub profile_name: String,
    pub modlist_name: String,
    pub game_id: GameId,
    pub mod_count: usize,
    pub manifest_hash: String,
}

/// Build the shared HTTP client used for Wabbajack downloads, with sensible
/// connect and request timeouts.
///
/// # Errors
///
/// Returns an error if the underlying `reqwest` client cannot be built.
pub fn build_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_mins(5))
        .connect_timeout(std::time::Duration::from_secs(30))
        .build()
        .context("failed to build HTTP client")
}

/// Parse the JSON manifest out of the `.wabbajack` archive at `path`.
///
/// # Errors
///
/// Returns an error if the file cannot be opened, read as a zip, or parsed.
pub fn parse_wabbajack_manifest(path: &Path) -> Result<WabbajackManifest> {
    let json = read_modlist_json(path)
        .with_context(|| format!("failed to read Wabbajack modlist from {}", path.display()))?;
    serde_json::from_slice(&json).context("failed to parse modlist JSON")
}

pub async fn install_wabbajack(
    options: WabbajackInstallOptions,
    progress_tx: Option<mpsc::UnboundedSender<InstallProgress>>,
) -> Result<WabbajackInstallSummary> {
    info!(path = %options.path.display(), ?options.profile_name, "installing Wabbajack modlist");

    let source = options.path.clone();
    let expected = options.expected_package_sha256;
    let (manifest, package, cached) = tokio::task::spawn_blocking(move || -> Result<_> {
        let (manifest, _, package) = read_wabbajack_package(&source)
            .with_context(|| format!("failed to inspect {}", source.display()))?;
        anyhow::ensure!(
            expected
                .as_ref()
                .is_none_or(|digest| *digest == package.package_sha256),
            "Wabbajack package SHA-256 does not match the approved plan: {}",
            source.display()
        );
        let cached = cache_wabbajack_file_by_digest(&source, &package)?;
        Ok((manifest, package, cached))
    })
    .await??;
    let modlist_name = manifest.name.clone();
    let manifest_hash = package.manifest_id.clone();
    let transaction = crate::resolution::preflight_wabbajack_transaction(&manifest, &manifest_hash)
        .context("Wabbajack dependency transaction is not solvable")?;
    info!(
        artifacts = transaction.artifacts.len(),
        "Wabbajack dependency transaction solved"
    );
    let game_id = GameId::from(normalized_game_key(&manifest.game));
    let profile_name = options
        .profile_name
        .clone()
        .unwrap_or_else(|| modlist_name.clone());

    let store = paths::store_dir();
    anyhow::ensure!(
        Path::new(&profile_name).file_name() == Some(std::ffi::OsStr::new(&profile_name)),
        "invalid Wabbajack profile name: {profile_name}"
    );
    let staging_root = paths::staging_dir();
    let staging = candidate_staging_path(&staging_root, &game_id, &profile_name, &package)?;
    let receipt = profile_package_receipt(&staging_root, &game_id, &profile_name);
    let _profile_lock = modde_core::library::lock_file(&receipt.with_extension("lock"))?;
    std::fs::create_dir_all(&store)?;
    let staging_store = StagingStore::new(&staging);
    let prepare_status = if options.safety.reset_staging {
        staging_store.reset_and_prepare().await
    } else {
        staging_store.prepare_resumable().await
    }
    .context("failed to prepare Wabbajack staging layout")?;
    info!(?prepare_status, staging = %staging.display(), "prepared Wabbajack staging");

    let client = build_http_client()?;
    let mut installer = WabbajackInstaller::new(
        manifest.clone(),
        cached.clone(),
        store.clone(),
        staging.clone(),
    );
    if let Some(game_dir) = options.game_dir.clone() {
        installer.set_game_dir(game_dir);
    }
    installer.set_continue_on_error(options.safety.continue_on_error);
    installer.set_archive_retention(options.archive_retention);
    installer.set_missing_archive_policy(options.missing_archive_policy);
    if let Some(diagnostics_options) = options.diagnostics.clone() {
        let diagnostics = WabbajackDiagnostics::new(diagnostics_options).await?;
        installer.set_diagnostics(diagnostics);
    }

    match NexusSource::new(client.clone()) {
        Ok(nexus) => installer.add_source(crate::AnySource::Nexus(nexus)),
        Err(e) => warn!("failed to create Nexus source (no API key?): {e:#}"),
    }
    installer.add_source(crate::AnySource::WabbajackCdn(WabbajackCdnSource::new(
        client.clone(),
    )));
    installer.add_source(crate::AnySource::GitHub(crate::github::GitHubSource::new(
        client.clone(),
    )));
    installer.add_source(crate::AnySource::GoogleDrive(
        crate::gdrive::GoogleDriveSource::new(client.clone()),
    ));
    installer.add_source(crate::AnySource::Mega(crate::mega::MegaSource::new(
        client.clone(),
    )));
    installer.add_source(crate::AnySource::MediaFire(
        crate::mediafire::MediaFireSource::new(client.clone()),
    ));
    installer.add_source(crate::AnySource::Manual(crate::manual::ManualSource::new()));
    installer.add_source(crate::AnySource::Direct(DirectSource::new(client)));

    let skip_install =
        !options.force && crate::wabbajack::validator::preflight_staging(&manifest, &staging).await;

    let launcher_progress_tx = progress_tx.clone();

    if skip_install {
        if let Some(tx) = &progress_tx {
            tx.send(InstallProgress::Complete).ok();
        }
    } else {
        let (fallback_tx, mut fallback_rx) = mpsc::unbounded_channel();
        let tx = progress_tx.unwrap_or(fallback_tx);
        let drain = tokio::spawn(async move { while fallback_rx.recv().await.is_some() {} });
        installer
            .install(tx)
            .await
            .context("wabbajack install pipeline failed")?;
        drain.abort();
    }

    if !options.safety.skip_validate {
        let report = crate::wabbajack::validator::validate_install(&manifest, &staging)
            .await
            .context("Wabbajack staging validation failed")?;
        let skip_plan = MissingArchiveImpact::analyze(&manifest, &store)
            .skip_plan(&manifest, options.missing_archive_policy);
        let missing = report
            .missing
            .iter()
            .filter(|path| !skip_plan.should_omit_path(path))
            .collect::<Vec<_>>();
        let mismatches = report
            .mismatches
            .iter()
            .filter(|mismatch| !skip_plan.should_omit_path(&mismatch.path))
            .collect::<Vec<_>>();
        if !missing.is_empty() || !mismatches.is_empty() {
            anyhow::bail!(
                "Wabbajack staging validation found {} missing and {} mismatched file(s)",
                missing.len(),
                mismatches.len()
            );
        }
        info!(
            total_files = report.total_files,
            verified = report.verified,
            "Wabbajack staging validation passed"
        );
    }

    // A validated package with no MO2 mods is a valid empty deployment.
    tokio::fs::create_dir_all(staging.join("mods")).await?;

    if let Some(ref game_dir) = options.game_dir
        && !options.no_deploy
    {
        let canonical_game = modde_core::library::normalized_path(&std::path::absolute(game_dir)?);
        let inventory = deployment_inventory_path(&staging_root, &canonical_game);
        deploy_mo2_to_game_tracked(&staging, &canonical_game, &package, &inventory)
            .await
            .context("failed to deploy mods to game directory")?;
        let launcher_report =
            configure_wine_overrides(&game_id, game_dir, &staging, options.db.as_ref()).await?;
        if !launcher_report.is_empty()
            && let Some(tx) = &launcher_progress_tx
        {
            tx.send(InstallProgress::LauncherConfigured {
                report: launcher_report,
            })
            .ok();
        }
    } else if options.no_deploy {
        info!("--no-deploy set: skipping copy of staging into game directory");
    }

    let mut enabled_mods = Vec::new();
    for archive in &manifest.archives {
        enabled_mods.push(EnabledMod {
            mod_id: modde_core::scanner::archive_mod_id(archive),
            enabled: true,
            version: None,
            fomod_config: None,
            ..Default::default()
        });
    }

    let pm = match options.db {
        Some(db) => ProfileManager::with_db(db),
        None => ProfileManager::open()
            .await
            .context("failed to open profile database")?,
    };
    let profile = Profile {
        id: None,
        name: profile_name.clone(),
        game_id: game_id.clone(),
        source: ProfileSource::Wabbajack {
            manifest_hash: manifest_hash.clone(),
        },
        mods: enabled_mods,
        overrides: ProfileManager::default_overrides(&profile_name),
        load_order_rules: smallvec::SmallVec::new(),
        load_order_lock: Some(LoadOrderLock::now(LockReason::Wabbajack {
            manifest_hash: manifest_hash.clone(),
        })),
    };

    save_profile_and_settings(&pm, &profile, options.game_dir.as_deref()).await?;

    modde_core::library::atomic_json(&staging.join("_state/wabbajack-package.json"), &package)?;
    modde_core::library::atomic_json(&receipt, &package)?;
    deployment::set_active_candidate(
        &staging_root.join(&profile_name),
        game_id.clone(),
        options.game_dir.as_deref().filter(|path| path.is_dir()),
        package,
    )?;

    if let Err(e) = cache_wabbajack_file(&cached, &manifest_hash) {
        warn!("failed to cache wabbajack source file: {e:#}");
    }

    Ok(WabbajackInstallSummary {
        profile_name,
        modlist_name,
        game_id,
        mod_count: profile.mods.len(),
        manifest_hash,
    })
}

async fn save_profile_and_settings(
    pm: &ProfileManager,
    profile: &Profile,
    game_dir: Option<&Path>,
) -> Result<()> {
    pm.create_or_update(profile).await?;
    let mut settings = modde_core::settings::AppSettings::load();
    if let Some(gd) = game_dir {
        settings.set_game_path(&profile.game_id, gd.to_path_buf());
    }
    settings.selected_game = Some(profile.game_id.to_string());
    settings.save();
    Ok(())
}

/// Detect DLLs that need Wine `dll-override` entries for the installed modlist
/// and apply them, returning a report of what was configured.
///
/// # Errors
///
/// Returns an error if launcher configuration fails.
pub async fn configure_wine_overrides(
    game_id: &GameId,
    game_dir: &Path,
    staging: &Path,
    db: Option<&modde_core::db::ModdeDb>,
) -> Result<modde_games::launcher::LauncherConfigurationReport> {
    let mut report = modde_games::launcher::LauncherConfigurationReport::default();
    let Some(plugin) = modde_games::resolve_game_plugin(game_id.as_str()) else {
        info!(%game_id, "no game plugin found, skipping Wine DLL override detection");
        return Ok(report);
    };

    let mut overrides = plugin.wine_dll_overrides(game_dir);
    for dll in plugin.wine_dll_overrides_from_staging(staging) {
        if !overrides.contains(&dll) {
            overrides.push(dll);
        }
    }
    if overrides.is_empty() {
        return Ok(report);
    }

    let launcher = modde_games::launcher::detect_launcher(game_dir);
    #[cfg(all(target_os = "linux", feature = "linux-integrations"))]
    {
        report.wine_overrides = modde_games::launcher::apply_wine_overrides(&launcher, &overrides)?;
    }

    let tool_env_vars = if let Some(db) = db {
        modde_games::launcher::collect_tool_env_vars(game_id, db)
            .await
            .unwrap_or_default()
    } else {
        match modde_core::db::ModdeDb::open().await {
            Ok(db) => modde_games::launcher::collect_tool_env_vars(game_id, &db)
                .await
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    };

    if let Some(wrapper) =
        modde_games::launcher::generate_launch_wrapper(game_dir, staging, game_id, &tool_env_vars)?
    {
        report.wrapper_registration =
            modde_games::launcher::register_heroic_wrapper(&launcher, &wrapper.path)?;
        report.launch_wrapper = Some(wrapper);
    }

    Ok(report)
}

/// Enabled mods of the staging's MO2 profile, highest priority first.
///
/// MO2 writes `modlist.txt` with the highest-priority mod on top and marks
/// enabled mods with `+`. The profile is `selected_profile` from
/// `ModOrganizer.ini`, or the only profile when the ini is absent. `None`
/// (no ini and zero or several profiles) keeps the legacy deploy-everything
/// behavior.
fn mo2_enabled_mods(staging: &Path) -> Result<Option<Vec<String>>> {
    use std::io::ErrorKind;
    let ini_path = staging.join("ModOrganizer.ini");
    let ini = match std::fs::read_to_string(&ini_path) {
        Ok(ini) => ini,
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).with_context(|| format!("read {}", ini_path.display())),
    };
    let selected = ini.lines().find_map(|line| {
        let value = line.trim().strip_prefix("selected_profile=")?;
        Some(
            value
                .strip_prefix("@ByteArray(")
                .and_then(|v| v.strip_suffix(')'))
                .unwrap_or(value),
        )
    });
    let profiles_dir = staging.join("profiles");
    let modlist_path = if let Some(name) = selected {
        anyhow::ensure!(is_mo2_name(name), "invalid MO2 profile name: {name}");
        profiles_dir.join(name).join("modlist.txt")
    } else {
        let profiles = match std::fs::read_dir(&profiles_dir) {
            Ok(profiles) => profiles,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("read {}", profiles_dir.display()));
            }
        };
        let mut only = None;
        for profile in profiles {
            let profile = profile?;
            if profile.file_type()?.is_dir() {
                let path = profile.path().join("modlist.txt");
                if path.try_exists()? && only.replace(path).is_some() {
                    return Ok(None);
                }
            }
        }
        let Some(path) = only else { return Ok(None) };
        path
    };
    let modlist = std::fs::read_to_string(&modlist_path)
        .with_context(|| format!("read {}", modlist_path.display()))?;
    let mut enabled = Vec::new();
    for name in modlist.lines().filter_map(|line| line.strip_prefix('+')) {
        anyhow::ensure!(is_mo2_name(name), "invalid enabled MO2 mod name: {name}");
        enabled.push(name.to_owned());
    }
    Ok(Some(enabled))
}

fn is_mo2_name(name: &str) -> bool {
    Path::new(name).file_name() == Some(std::ffi::OsStr::new(name)) && !name.contains('\\')
}

/// Deploy the active package or legacy layout and return the staging directory used.
pub async fn deploy_mo2_to_game(staging: &Path, game_dir: &Path, force: bool) -> Result<PathBuf> {
    deployment::deploy_mo2_to_game_compatible(staging, game_dir, force).await
}

/// Whether `staging` has deployable content for `game_dir`: a resolved candidate
/// directory or the legacy `mods/` layout.
pub fn has_deployable_wabbajack_staging(staging: &Path, game_dir: &Path) -> Result<bool> {
    Ok(deployment::resolve_active_candidate(staging, game_dir)?
        .is_some_and(|(path, _)| path.is_dir())
        || staging.join("mods").is_dir())
}

#[cfg(test)]
mod tests;

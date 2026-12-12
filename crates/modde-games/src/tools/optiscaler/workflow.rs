//! Shared `OptiScaler` discovery, audit and configuration for front ends.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use modde_core::db::ModdeDb;
use modde_core::library::LibraryPreferences;
use modde_core::resolver::GameId;
use modde_core::settings::AppSettings;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::apply::{apply_payload, preview_apply_for};
use super::backup::{
    backup_for_executable_in, backup_optiscaler_install_in, optiscaler_backup_root,
    optiscaler_backup_root_in,
};
use super::config::flatten_ini_overrides;
use super::hardware::apply_hardware_defaults_for_arch;
use super::ini::effective_optiscaler_ini_overrides;
use super::paths::{optipatcher_asi_source, proxy_name, resolve_source_dir, target_dir};
use super::profiles::apply_optiscaler_profile_metadata;
use super::scan::{file_hash_hex, normalize_rel_path, scan_in_installation};
use super::wiki::{self, OptiScalerWikiEntry};
use super::{
    OptiScalerDetectedFile, OptiScalerInstallState, OptiScalerVersionIdentity,
    managed_manifest_json,
};
use crate::library::{LibraryGame, Store};
use crate::tools::{AppliedFiles, ToolConfig, ToolGameContext, graphics};

pub use crate::gpu::{GpuArch as OptiScalerHardware, detect_gpu_arch as detect_hardware};

const TOOL: &str = "optiscaler";
const INSTALL_ROOT: &str = "managed_install_root";
const MANIFEST: &str = "managed_manifest";
const BACKUP_CONFIG: &str = "modde-optiscaler-settings.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OptiScalerAuditStatus {
    UpToDate,
    Drifted,
    UnmanagedOnDisk,
    Missing,
    PrerequisiteRequired,
    NoWikiEntry,
}

#[derive(Debug, Serialize)]
pub struct OptiScalerAuditReport {
    pub game_id: String,
    pub install_dir: PathBuf,
    pub hardware: OptiScalerHardware,
    pub status: OptiScalerAuditStatus,
    pub detected: OptiScalerInstallState,
    pub wiki: Option<&'static OptiScalerWikiEntry>,
    pub recommended_config: Option<ToolConfig>,
    pub wine_dll_overrides: Option<String>,
    pub recommendations: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct OptiScalerGameIssue {
    pub game_id: String,
    pub install_dir: PathBuf,
    pub reason: String,
}

#[derive(Debug, Default, Serialize)]
pub struct OptiScalerMultiGameAuditReport {
    pub games: Vec<OptiScalerAuditReport>,
    pub errors: Vec<OptiScalerGameIssue>,
    pub discovery_notices: Vec<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OptiScalerConfigureAction {
    #[default]
    Apply,
    Remove,
    Restore,
}

#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct OptiScalerConfigureOptions {
    pub action: OptiScalerConfigureAction,
    pub dry_run: bool,
    pub allow_download: bool,
    pub allow_prerequisite_mod: bool,
    pub allow_online: bool,
    pub adopt_unmanaged: bool,
    pub profile_id: Option<String>,
    /// Alternate data directory for backups.
    pub backup_data_dir: Option<PathBuf>,
    /// Restrict batch configuration to paths explicitly provided in settings.
    pub registered_only: bool,
    /// Tool settings in the same JSON shape as `ToolConfig::settings`.
    /// INI overrides are merged by section/key; other settings replace defaults.
    pub overrides: Map<String, Value>,
}

impl Default for OptiScalerConfigureOptions {
    fn default() -> Self {
        Self {
            action: OptiScalerConfigureAction::Apply,
            dry_run: true,
            allow_download: false,
            allow_prerequisite_mod: false,
            allow_online: false,
            adopt_unmanaged: false,
            profile_id: None,
            backup_data_dir: None,
            registered_only: false,
            overrides: Map::new(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct OptiScalerConfigureReport {
    pub game_id: String,
    pub install_dir: PathBuf,
    pub executable_dir: PathBuf,
    pub action: OptiScalerConfigureAction,
    pub dry_run: bool,
    pub config: ToolConfig,
    pub wine_dll_overrides: Option<String>,
    pub write_files: Vec<PathBuf>,
    pub remove_files: Vec<PathBuf>,
    pub blockers: Vec<String>,
    pub restored_from: Option<PathBuf>,
    pub backup_dir: Option<PathBuf>,
}

#[derive(Debug, Default, Serialize)]
pub struct OptiScalerBatchConfigureReport {
    pub games: Vec<OptiScalerConfigureReport>,
    pub skipped: Vec<OptiScalerGameIssue>,
    pub errors: Vec<OptiScalerGameIssue>,
    pub discovery_notices: Vec<String>,
}

struct Stored {
    config: ToolConfig,
    files: BTreeSet<PathBuf>,
    hashes: BTreeMap<PathBuf, Option<String>>,
}

impl Stored {
    async fn load(db: &ModdeDb, id: &GameId) -> Result<Self> {
        let mut config = ToolConfig::new(TOOL);
        if let Some(row) = db.load_tool_config(id, TOOL).await? {
            config.enabled = row.enabled;
            config.settings = serde_json::from_str(&row.settings_json)
                .context("invalid saved OptiScaler settings")?;
        }
        let files = db
            .load_applied_files(id, TOOL)
            .await?
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let hashes = manifest_files(config.settings.get(MANIFEST))?
            .into_iter()
            .map(|(path, hash, _)| (path, hash))
            .collect();
        Ok(Self {
            config,
            files,
            hashes,
        })
    }

    fn other_install(&self, root: &Path) -> bool {
        self.config
            .get_str(INSTALL_ROOT)
            .is_some_and(|other| Path::new(other) != root)
    }

    fn managed_paths(&self) -> BTreeSet<String> {
        self.files
            .iter()
            .chain(self.hashes.keys())
            .map(|path| normalize_rel_path(path.to_string_lossy()))
            .collect()
    }
}

fn manifest_files(value: Option<&Value>) -> Result<Vec<(PathBuf, Option<String>, bool)>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let entries = value.as_array().context("invalid OptiScaler manifest")?;
    entries
        .iter()
        .map(|entry| {
            let path = PathBuf::from(
                entry
                    .get("path")
                    .and_then(Value::as_str)
                    .context("missing OptiScaler manifest path")?,
            );
            ensure!(
                safe_relative(&path),
                "unsafe OptiScaler manifest path: {}",
                path.display()
            );
            let hash = entry.get("hash").and_then(Value::as_str).map(str::to_owned);
            let managed = entry
                .get("managed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok((path, hash, managed))
        })
        .collect()
}

fn safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

/// Resolve a path under the supplied canonical install root without following
/// symlinks. Never overwrite a distinct filename that Wine treats as equivalent.
fn checked_path(root: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        safe_relative(relative),
        "unsafe OptiScaler path: {}",
        relative.display()
    );
    let mut path = root.to_path_buf();
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        path.push(part.as_os_str());
        match path.symlink_metadata() {
            Ok(metadata) => ensure!(
                if parts.peek().is_some() {
                    metadata.is_dir()
                } else {
                    metadata.is_file()
                },
                "refusing symlink or unexpected file type at {}",
                path.display(),
            ),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let other = modde_core::fs::case_match_path(root, relative)?;
                ensure!(
                    !other.exists() && other == root.join(relative),
                    "filename casing conflicts with {}",
                    other.display()
                );
                return Ok(root.join(relative));
            }
            Err(err) => return Err(err).with_context(|| format!("inspect {}", path.display())),
        }
    }
    Ok(path)
}

fn game_id(id: &str) -> &str {
    if let Some(game) = crate::resolve_game(id) {
        return game.game_id;
    }
    wiki::lookup_by_game_id(id).map_or(id, |entry| entry.id)
}

fn context(id: &str) -> ToolGameContext {
    ToolGameContext::from_parts(id, id, None, None)
}

fn recommended_config(
    id: &str,
    entry: Option<&OptiScalerWikiEntry>,
    hardware: OptiScalerHardware,
    options: &OptiScalerConfigureOptions,
) -> Result<ToolConfig> {
    let mut config = super::runtime::default_config();
    if let Some(profile) = &options.profile_id {
        if !super::apply_profile_by_id(&mut config, id, profile) {
            let entry = entry
                .filter(|entry| entry.profile().id == profile)
                .with_context(|| format!("unknown OptiScaler profile {profile} for {id}"))?;
            apply_optiscaler_profile_metadata(&mut config, &entry.profile());
        }
    } else if let Some(profile) = crate::optiscaler::default_optiscaler_profile(id) {
        apply_optiscaler_profile_metadata(&mut config, profile);
    } else if let Some(entry) = entry {
        apply_optiscaler_profile_metadata(&mut config, &entry.profile());
    }
    for (key, value) in &options.overrides {
        ensure!(
            !matches!(
                key.as_str(),
                MANIFEST | INSTALL_ROOT | "_last_applied_settings" | "optiscaler_profile"
            ),
            "{key} cannot be set as an override"
        );
        if key == "ini_overrides" {
            merge_json(&mut config.settings[key], value);
        } else {
            config.set(key, value.clone());
        }
    }
    if options.overrides.contains_key("fsr4_variant")
        || options.overrides.contains_key("emulate_fp8")
    {
        config.set("hardware_tuning", json!("manual"));
    }
    apply_hardware_defaults_for_arch(&mut config, hardware);
    let _ = super::normalize_optiscaler_release_config(&mut config);
    let proxy = proxy_name(&config)?;
    config.set("proxy_dll", json!(proxy));
    config.enabled = true;
    Ok(config)
}

fn merge_json(target: &mut Value, overrides: &Value) {
    if let (Value::Object(target), Value::Object(overrides)) = (&mut *target, overrides) {
        for (key, value) in overrides {
            merge_json(target.entry(key.clone()).or_insert(Value::Null), value);
        }
    } else {
        *target = overrides.clone();
    }
}

fn wine_override(config: &ToolConfig) -> Option<String> {
    config
        .enabled
        .then(|| {
            super::runtime::wine_dll_overrides(config)
                .iter()
                .filter(|dll| !dll.ends_with(".asi"))
                .map(|dll| format!("{dll}=n,b"))
                .collect::<Vec<_>>()
                .join(";")
        })
        .filter(|value| !value.is_empty())
}

fn missing_prerequisite(entry: &OptiScalerWikiEntry, dir: &Path) -> Option<&'static str> {
    let required = entry.requires_prerequisite_mod?;
    let marker = if entry.id == "skyrim-se" {
        "nvngx.dll"
    } else {
        "ReShade64.dll"
    };
    let present =
        modde_core::fs::case_match_path(dir, Path::new(marker)).is_ok_and(|path| path.is_file());
    (!present).then_some(required)
}

/// Inspect a single install. Does not write game files or database settings.
pub async fn audit_game_optiscaler(
    db: &ModdeDb,
    id: &str,
    game_dir: &Path,
) -> Result<OptiScalerAuditReport> {
    audit(db, game_id(id), game_dir, detect_hardware()).await
}

async fn audit(
    db: &ModdeDb,
    id: &str,
    game_dir: &Path,
    hardware: OptiScalerHardware,
) -> Result<OptiScalerAuditReport> {
    let root = std::fs::canonicalize(game_dir)
        .with_context(|| format!("open install {}", game_dir.display()))?;
    let stored = Stored::load(db, &GameId::from(id)).await?;
    let other_install = stored.other_install(&root);
    let stored = if other_install {
        Stored {
            config: ToolConfig::new(TOOL),
            files: BTreeSet::new(),
            hashes: BTreeMap::new(),
        }
    } else {
        stored
    };
    let dir = target_dir(&root, Some(&context(id)), &stored.config)?;
    let detected = inspect(&optiscaler_backup_root(Some(id)), &root, &dir, &stored)?;
    // Scan reports the evidence; only the persisted manifest tells us whether an
    // old file was removed or whether its contents changed.
    let wiki = wiki::lookup_by_game_id(id);
    let recommended = (wiki.is_some()
        || crate::optiscaler::default_optiscaler_profile(id).is_some())
    .then(|| recommended_config(id, wiki, hardware, &OptiScalerConfigureOptions::default()))
    .transpose()?;
    let mut recommendations = Vec::new();
    if other_install {
        recommendations
            .push("Saved OptiScaler settings belong to a different install of this game.".into());
    }
    if let Some(entry) = wiki {
        recommendations.push(entry.notes.to_owned());
        recommendations.extend(entry.online_anticheat_warning.map(str::to_owned));
    }
    let status = if let Some(required) = wiki.and_then(|entry| missing_prerequisite(entry, &dir)) {
        recommendations.push(format!("Install {required} before applying OptiScaler."));
        OptiScalerAuditStatus::PrerequisiteRequired
    } else if let Some(recommended) = &recommended {
        if detected.recognized_files.is_empty() {
            recommendations.push(
                "Apply the recommended profile after checking the executable directory.".into(),
            );
            OptiScalerAuditStatus::Missing
        } else if stored.files.is_empty() && stored.hashes.is_empty() {
            recommendations.push("Review the on-disk files before adopting this install.".into());
            OptiScalerAuditStatus::UnmanagedOnDisk
        } else {
            let drift = detect_drift(&root, &stored, &detected, recommended, &mut recommendations)?;
            if drift {
                OptiScalerAuditStatus::Drifted
            } else {
                OptiScalerAuditStatus::UpToDate
            }
        }
    } else {
        recommendations.push(
            "No compatibility profile is known; supply a reviewed custom configuration.".into(),
        );
        OptiScalerAuditStatus::NoWikiEntry
    };
    let wine_dll_overrides = recommended.as_ref().and_then(wine_override);
    Ok(OptiScalerAuditReport {
        game_id: id.into(),
        install_dir: root,
        hardware,
        status,
        detected,
        wiki,
        recommended_config: recommended,
        wine_dll_overrides,
        recommendations,
    })
}

fn inspect(
    backup_root: &Path,
    root: &Path,
    dir: &Path,
    stored: &Stored,
) -> Result<OptiScalerInstallState> {
    let mut detected = scan_in_installation(root, dir, &stored.managed_paths())?;
    detected.latest_backup = backup_for_executable_in(backup_root, dir);
    Ok(detected)
}

fn detect_drift(
    root: &Path,
    stored: &Stored,
    detected: &OptiScalerInstallState,
    recommended: &ToolConfig,
    notes: &mut Vec<String>,
) -> Result<bool> {
    let before = notes.len();
    if !stored.config.enabled {
        notes.push("The database marks OptiScaler disabled.".into());
    }
    if stored.files.len() != stored.hashes.len()
        || stored
            .files
            .iter()
            .any(|file| !stored.hashes.contains_key(file))
    {
        notes.push(
            "The manifest and applied-file records disagree; reapply to rebuild ownership records."
                .into(),
        );
    }
    for (file, expected) in &stored.hashes {
        let actual = checked_path(root, file).ok().and_then(|path| {
            let base = if file
                .file_name()
                .is_some_and(|s| s.eq_ignore_ascii_case("OptiScaler.ini"))
            {
                graphics::loader_base(root, file).ok()?
            } else {
                None
            };
            file_hash_hex(base.as_deref().unwrap_or(&path)).ok()
        });
        if actual.is_none() || actual != *expected {
            notes.push(format!(
                "Managed file missing or changed: {}",
                file.display()
            ));
        }
    }
    let proxy = proxy_name(recommended)?;
    if detected.proxy_dlls.len() != 1 || !detected.proxy_dlls.iter().any(|name| name == proxy) {
        notes.push(format!(
            "Expected only {proxy} as an OptiScaler proxy; review the other proxies."
        ));
    }
    let expected_release = recommended.get_str("release_tag");
    let detected_release = match &detected.version {
        OptiScalerVersionIdentity::CachedRelease(tag) => Some(tag.as_str()),
        // version.txt can also belong to the game; it does not prove a release.
        _ => None,
    };
    if expected_release != stored.config.get_str("release_tag")
        || detected_release.is_some_and(|tag| {
            expected_release.is_some_and(|expected| super::paths::sanitize_tag(expected) != tag)
        })
    {
        notes.push(format!(
            "Use the recommended OptiScaler release {}.",
            expected_release.unwrap_or("for this profile")
        ));
    }
    if recommended.get_bool("enable_optipatcher")
        && !detected.recognized_files.iter().any(|file| {
            normalize_rel_path(file.rel_path.to_string_lossy()) == "plugins/optipatcher.asi"
        })
    {
        notes.push("OptiPatcher is missing from the executable directory's plugins folder.".into());
    }
    if stored.config.get_str("fsr4_variant") != recommended.get_str("fsr4_variant") {
        notes.push("FSR4 variant differs from the host GPU recommendation.".into());
    }
    let mut ini = BTreeMap::<String, String>::new();
    if let Some(overrides) = recommended
        .settings
        .get("ini_overrides")
        .and_then(Value::as_object)
    {
        ini.extend(
            flatten_ini_overrides(overrides)
                .into_iter()
                .map(|(key, value)| {
                    (
                        key,
                        value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_owned),
                    )
                }),
        );
    }
    ini.extend(
        effective_optiscaler_ini_overrides(recommended)
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned())),
    );
    for (key, value) in ini {
        if !detected
            .ini_settings
            .iter()
            .any(|(actual_key, actual_value)| {
                actual_key.eq_ignore_ascii_case(&key) && actual_value.eq_ignore_ascii_case(&value)
            })
        {
            notes.push(format!("Set {key}={value} in OptiScaler.ini."));
        }
    }
    Ok(notes.len() != before)
}

fn discover(settings: &AppSettings) -> Result<(BTreeMap<PathBuf, String>, Vec<String>)> {
    let prefs = LibraryPreferences::load()?;
    let catalogue = crate::library::discover(settings, prefs.steam_id.as_deref());
    let mut installs = BTreeMap::new();
    // A configured or registered game wins over a title fallback at the same path.
    for game in &catalogue.games {
        let Some(path) = &game.install_path else {
            continue;
        };
        let root = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        if let Some(id) = game.game_id.as_deref() {
            installs.insert(root, game_id(id).to_owned());
        } else if let Some(entry) = wiki_for_library_game(game) {
            let id = installs.entry(root).or_insert_with(|| entry.id.to_owned());
            if id.contains(':') {
                *id = entry.id.to_owned();
            }
        } else {
            installs
                .entry(root)
                .or_insert_with(|| game.entitlement.clone());
        }
    }
    Ok((installs, catalogue.notices))
}

fn wiki_for_library_game(game: &LibraryGame) -> Option<&'static OptiScalerWikiEntry> {
    let entry = match game.store {
        Store::Steam => wiki::lookup_by_steam_app_id(&game.app_id),
        Store::Gog | Store::Epic | Store::Sideload => wiki::lookup_by_heroic_app(&game.app_id),
        Store::Local => wiki::lookup_by_game_id(&game.app_id),
    };
    entry.or_else(|| wiki::lookup_by_title(&game.name))
}

/// Inspect Steam, Heroic and explicitly configured installations, including
/// titles not registered as mod-management plugins. One failing scan does not
/// hide the other installations.
pub async fn audit_installed_games_optiscaler(
    db: &ModdeDb,
    settings: &AppSettings,
) -> Result<OptiScalerMultiGameAuditReport> {
    let (installs, discovery_notices) = discover(settings)?;
    let hardware = detect_hardware();
    let mut report = OptiScalerMultiGameAuditReport {
        discovery_notices,
        ..Default::default()
    };
    for (install_dir, game_id) in installs {
        match audit(db, &game_id, &install_dir, hardware).await {
            Ok(game) => report.games.push(game),
            Err(error) => report.errors.push(OptiScalerGameIssue {
                game_id,
                install_dir,
                reason: format!("{error:#}"),
            }),
        }
    }
    Ok(report)
}

fn policy_block(
    entry: Option<&OptiScalerWikiEntry>,
    options: &OptiScalerConfigureOptions,
) -> Option<String> {
    let entry = entry?;
    if let Some(required) = entry.requires_prerequisite_mod
        && !options.allow_prerequisite_mod
    {
        return Some(format!("Opt in after installing {required}."));
    }
    if let Some(warning) = entry.online_anticheat_warning
        && !options.allow_online
    {
        return Some(warning.into());
    }
    if !entry.auto_apply_safe
        && entry.requires_prerequisite_mod.is_none()
        && entry.online_anticheat_warning.is_none()
    {
        return Some("This Wiki entry is not safe for automatic application.".into());
    }
    None
}

/// Plan or execute a single operation. Dry runs never download, back up, or
/// persist anything. A dry run may list missing inputs and unsafe destinations.
pub async fn configure_game_optiscaler(
    db: &ModdeDb,
    id: &str,
    game_dir: &Path,
    options: &OptiScalerConfigureOptions,
) -> Result<OptiScalerConfigureReport> {
    configure(db, game_id(id), game_dir, options, detect_hardware()).await
}

async fn configure(
    db: &ModdeDb,
    id: &str,
    game_dir: &Path,
    options: &OptiScalerConfigureOptions,
    hardware: OptiScalerHardware,
) -> Result<OptiScalerConfigureReport> {
    let root = std::fs::canonicalize(game_dir)
        .with_context(|| format!("open install {}", game_dir.display()))?;
    ensure!(
        root.is_dir(),
        "not an install directory: {}",
        root.display()
    );
    // The game ID is also a backup namespace, not a path.
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "invalid OptiScaler game ID: {id}"
    );
    let typed_id = GameId::from(id);
    let stored = Stored::load(db, &typed_id).await?;
    ensure!(
        !stored.other_install(&root),
        "OptiScaler settings for {id} are bound to another install"
    );
    let wiki = wiki::lookup_by_game_id(id);
    let context = context(id);
    let mut config = if options.action == OptiScalerConfigureAction::Apply {
        recommended_config(id, wiki, hardware, options)?
    } else {
        stored.config.clone()
    };
    let executable = target_dir(&root, Some(&context), &config)?;
    let mut report = OptiScalerConfigureReport {
        game_id: id.into(),
        install_dir: root,
        executable_dir: executable,
        action: options.action,
        dry_run: options.dry_run,
        wine_dll_overrides: None,
        config: ToolConfig::new(TOOL),
        write_files: Vec::new(),
        remove_files: Vec::new(),
        blockers: Vec::new(),
        restored_from: None,
        backup_dir: None,
    };
    if options.action == OptiScalerConfigureAction::Remove
        && graphics::plan_optiscaler_removal(&mut report, &stored.files)?
    {
        if !options.dry_run {
            graphics::revert_tool(db, &typed_id, &report.install_dir, TOOL, true).await?;
        }
        config.enabled = false;
        graphics::clear_managed_settings(&mut config.settings);
        report.config = config;
        return Ok(report);
    }
    let backup_root = options.backup_data_dir.as_deref().map_or_else(
        || optiscaler_backup_root(Some(id)),
        |data_dir| optiscaler_backup_root_in(data_dir, Some(id)),
    );
    let existing = inspect(
        &backup_root,
        &report.install_dir,
        &report.executable_dir,
        &stored,
    )?;
    let owned = owned_files(&stored, &report, &existing)?;
    let mut restored_managed = Vec::new();
    match options.action {
        OptiScalerConfigureAction::Apply => {
            report.blockers.extend(policy_block(wiki, options));
            if let Some(required) =
                wiki.and_then(|entry| missing_prerequisite(entry, &report.executable_dir))
            {
                report
                    .blockers
                    .push(format!("Missing prerequisite: {required}."));
            }
            if !report.executable_dir.is_dir() {
                report.blockers.push(format!(
                    "Expected executable directory does not exist: {}",
                    report.executable_dir.display()
                ));
            }
            #[cfg(feature = "decima")]
            if id == crate::decima::ID
                && !modde_core::fs::case_match_path(
                    &report.executable_dir,
                    Path::new(crate::decima::EXECUTABLE),
                )?
                .is_file()
            {
                report.blockers.push(format!(
                    "Cannot find {} in the selected install.",
                    crate::decima::EXECUTABLE
                ));
            }
            if wiki.is_none()
                && crate::optiscaler::default_optiscaler_profile(id).is_none()
                && options.profile_id.as_deref() != Some("custom")
            {
                report
                    .blockers
                    .push("No Wiki profile; explicitly choose a custom profile and source.".into());
            }
            // Supply ownership to the shared lower-level INI-preserving apply/preview.
            if let Some(manifest) = stored.config.settings.get(MANIFEST) {
                config.set(MANIFEST, manifest.clone());
            }
            if !options.dry_run && options.allow_download && report.blockers.is_empty() {
                prepare_source(&mut config).await?;
            }
            let preview = preview_apply_for(&report.install_dir, Some(&context), &config)?;
            report.blockers.extend(preview.missing_inputs);
            let mut planned: BTreeSet<_> = preview.planned_files.into_iter().collect();
            if resolve_source_dir(&config).is_none() {
                for file in [proxy_name(&config)?, "OptiScaler.ini"] {
                    planned.insert(install_relative(&report, Path::new(file))?);
                }
                if config.get_bool("enable_optipatcher") {
                    planned.insert(install_relative(
                        &report,
                        Path::new("plugins/OptiPatcher.asi"),
                    )?);
                }
            }
            for path in &planned {
                check_write(
                    path,
                    &owned,
                    &existing,
                    options.adopt_unmanaged,
                    &mut report,
                )?;
            }
            let target = proxy_name(&config)?;
            for file in &existing.recognized_files {
                if file.rel_path.to_str().is_some_and(|path| {
                    !path.eq_ignore_ascii_case(target)
                        && existing
                            .proxy_dlls
                            .iter()
                            .any(|proxy| proxy.eq_ignore_ascii_case(path))
                }) {
                    let rel = install_relative(&report, &file.rel_path)?;
                    if !options.adopt_unmanaged && !owned.contains(&rel) {
                        report.blockers.push(format!(
                            "Review and adopt the existing proxy {} first.",
                            rel.display()
                        ));
                    }
                    report.remove_files.push(rel);
                }
            }
            report.remove_files.extend(
                owned
                    .iter()
                    .filter(|path| !planned.contains(*path))
                    .cloned(),
            );
            report.write_files = planned.into_iter().collect();
        }
        OptiScalerConfigureAction::Remove => {
            config.enabled = false;
            report.remove_files.extend(owned.iter().cloned());
        }
        OptiScalerConfigureAction::Restore => {
            let backup = existing
                .latest_backup
                .as_deref()
                .context("no OptiScaler backup for this executable directory")?;
            let manifest: Value = serde_json::from_slice(&std::fs::read(
                backup.join("modde-optiscaler-backup.json"),
            )?)?;
            for (file, hash, managed) in manifest_files(manifest.get("files"))? {
                let source = checked_path(backup, &file)?;
                ensure!(
                    hash.is_some() && file_hash_hex(&source).ok() == hash,
                    "backup file missing or changed: {}",
                    source.display()
                );
                let rel = install_relative(&report, &file)?;
                check_write(
                    &rel,
                    &owned,
                    &existing,
                    options.adopt_unmanaged,
                    &mut report,
                )?;
                if managed {
                    restored_managed.push(rel.clone());
                }
                report.write_files.push(rel);
            }
            report.remove_files.extend(
                owned
                    .iter()
                    .filter(|path| !report.write_files.contains(path))
                    .cloned(),
            );
            report.restored_from = Some(backup.to_path_buf());
            if let Ok(settings) = std::fs::read(backup.join(BACKUP_CONFIG)) {
                config = serde_json::from_slice(&settings)?;
                config.enabled &= !restored_managed.is_empty();
            } else {
                config.enabled = false;
                restored_managed.clear();
            }
        }
    }
    report.remove_files.sort_unstable();
    report.remove_files.dedup();
    for rel in &report.remove_files {
        checked_path(&report.install_dir, rel)?;
    }
    report.wine_dll_overrides = wine_override(&config);
    report.config = config;
    let _guard = match graphics::guard_workflow(
        &report.install_dir,
        !options.dry_run,
        &report.write_files,
    ) {
        Ok(guard) => guard,
        Err(error) => {
            report.blockers.push(error.to_string());
            None
        }
    };
    if options.dry_run {
        return Ok(report);
    }
    ensure!(report.blockers.is_empty(), "{}", report.blockers.join("\n"));

    let snapshot = backup_snapshot(&report, existing, &owned)?;
    report.backup_dir = backup_optiscaler_install_in(&backup_root, &snapshot)?;
    if let Some(backup) = &report.backup_dir {
        std::fs::write(
            backup.join(BACKUP_CONFIG),
            serde_json::to_vec(&stored.config)?,
        )?;
    }
    let applied = match options.action {
        OptiScalerConfigureAction::Apply => {
            apply_payload(&report.install_dir, Some(&context), &report.config, None)?.files
        }
        OptiScalerConfigureAction::Remove => Vec::new(),
        OptiScalerConfigureAction::Restore => {
            let backup = report
                .restored_from
                .as_ref()
                .context("restore plan has no backup")?;
            for rel in &report.write_files {
                let dest = report.install_dir.join(rel);
                let source = backup.join(dest.strip_prefix(&report.executable_dir)?);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(&source, &dest)
                    .with_context(|| format!("restore {}", dest.display()))?;
            }
            restored_managed
        }
    };
    for rel in &report.remove_files {
        let path = report.install_dir.join(rel);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("remove {}", path.display())),
        }
    }
    persist(db, &typed_id, &mut report, applied).await?;
    Ok(report)
}

fn install_relative(report: &OptiScalerConfigureReport, file: &Path) -> Result<PathBuf> {
    Ok(report
        .executable_dir
        .strip_prefix(&report.install_dir)?
        .join(file))
}

fn owned_files(
    stored: &Stored,
    report: &OptiScalerConfigureReport,
    existing: &OptiScalerInstallState,
) -> Result<BTreeSet<PathBuf>> {
    let target = report.executable_dir.strip_prefix(&report.install_dir)?;
    let mut owned = BTreeSet::new();
    for file in &stored.files {
        ensure!(
            file.starts_with(target),
            "managed files are under a different executable directory; remove or restore there first"
        );
        let path = checked_path(&report.install_dir, file)?;
        if !path.is_file() {
            continue;
        }
        // A modified INI or recognizable proxy in an explicitly bound install
        // can be repaired. Unidentified replacement binaries stay untouched.
        let editable = path
            .file_name()
            .is_some_and(|name| name == "OptiScaler.ini")
            || file.strip_prefix(target)?.to_str().is_some_and(|name| {
                existing
                    .proxy_dlls
                    .iter()
                    .any(|proxy| proxy.eq_ignore_ascii_case(name))
            });
        let verified = (editable
            && stored.config.get_str(INSTALL_ROOT).is_some()
            && stored.hashes.contains_key(file))
            || stored
                .hashes
                .get(file)
                .and_then(Option::as_ref)
                .is_some_and(|hash| file_hash_hex(&path).is_ok_and(|actual| actual == *hash));
        let foreign_proxy = file
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                super::OPTISCALER_PROXY_DLLS
                    .iter()
                    .any(|proxy| proxy.eq_ignore_ascii_case(name))
                    && !existing
                        .proxy_dlls
                        .iter()
                        .any(|proxy| proxy.eq_ignore_ascii_case(name))
            });
        ensure!(
            verified && !foreign_proxy,
            "cannot establish OptiScaler ownership of {}; back up or move it manually",
            path.display()
        );
        owned.insert(file.clone());
    }
    Ok(owned)
}

fn check_write(
    path: &Path,
    owned: &BTreeSet<PathBuf>,
    existing: &OptiScalerInstallState,
    adopt: bool,
    report: &mut OptiScalerConfigureReport,
) -> Result<()> {
    let absolute = checked_path(&report.install_dir, path)?;
    if !absolute.exists() || owned.contains(path) {
        return Ok(());
    }
    let rel = absolute.strip_prefix(&report.executable_dir)?;
    let is_proxy_name = rel.to_str().is_some_and(|name| {
        super::OPTISCALER_PROXY_DLLS
            .iter()
            .any(|proxy| proxy.eq_ignore_ascii_case(name))
    });
    let is_known_proxy = rel.to_str().is_some_and(|name| {
        existing
            .proxy_dlls
            .iter()
            .any(|proxy| proxy.eq_ignore_ascii_case(name))
    });
    let is_companion = !is_proxy_name
        && (rel.to_str().is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            super::OPTISCALER_COMPANION_FILES
                .iter()
                .any(|companion| companion.eq_ignore_ascii_case(name))
                || lower.starts_with("amd_fidelityfx_")
                || lower.starts_with("libxess")
                || lower == "libxell.dll"
                || lower == "dlssg_to_fsr3_amd_is_better.dll"
        }) || rel.components().next().is_some_and(|first| {
            first
                .as_os_str()
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(super::OPTISCALER_AGILITY_DIR))
        }));
    let known = rel == Path::new("OptiScaler.ini")
        || rel == Path::new("plugins/OptiPatcher.asi")
        || is_known_proxy
        || is_companion;
    if !(adopt && known) {
        report.blockers.push(format!(
            "Refusing to overwrite an unowned file: {}",
            path.display()
        ));
    }
    Ok(())
}

fn backup_snapshot(
    report: &OptiScalerConfigureReport,
    mut existing: OptiScalerInstallState,
    owned: &BTreeSet<PathBuf>,
) -> Result<OptiScalerInstallState> {
    let mut files = BTreeSet::new();
    files.extend(report.write_files.iter().chain(&report.remove_files));
    existing.recognized_files.clear();
    for file in files {
        let absolute = checked_path(&report.install_dir, file)?;
        if absolute.is_file() {
            existing.recognized_files.push(OptiScalerDetectedFile {
                rel_path: absolute.strip_prefix(&report.executable_dir)?.to_path_buf(),
                hash: Some(file_hash_hex(&absolute)?),
                managed: owned.contains(file),
            });
        }
    }
    Ok(existing)
}

async fn persist(
    db: &ModdeDb,
    id: &GameId,
    report: &mut OptiScalerConfigureReport,
    files: Vec<PathBuf>,
) -> Result<()> {
    let settings = report
        .config
        .settings
        .as_object_mut()
        .context("invalid OptiScaler settings")?;
    settings.remove("force_config_reset");
    settings.remove("_last_applied_settings");
    if files.is_empty() {
        settings.remove(INSTALL_ROOT);
    } else {
        settings.insert(INSTALL_ROOT.into(), json!(report.install_dir));
        // Keep the existing UI's applied-settings comparison in sync.
        let mut signature = settings.clone();
        signature.remove("_game_id");
        signature.remove(MANIFEST);
        settings.insert("_last_applied_settings".into(), Value::Object(signature));
    }
    let manifest = managed_manifest_json(&report.install_dir, &AppliedFiles { files });
    let entries = manifest_files(Some(&manifest))?;
    ensure!(
        entries.iter().all(|(_, hash, _)| hash.is_some()),
        "an applied OptiScaler file is missing or unreadable"
    );
    report.config.set(MANIFEST, manifest);
    let settings = serde_json::to_string(&report.config.settings)?;
    let paths = entries
        .into_iter()
        .map(|(path, _, _)| path.to_string_lossy().replace('\\', "/"))
        .collect::<Vec<_>>();
    db.replace_tool_state(
        id,
        TOOL,
        report.config.enabled,
        &settings,
        match report.action {
            OptiScalerConfigureAction::Apply => "optiscaler:apply",
            OptiScalerConfigureAction::Remove => "optiscaler:remove",
            OptiScalerConfigureAction::Restore => "optiscaler:restore",
        },
        &paths,
    )
    .await?;
    Ok(())
}

pub(in crate::tools) async fn prepare_source(config: &mut ToolConfig) -> Result<()> {
    let mut source = resolve_source_dir(config);
    if source.as_ref().is_none_or(|dir| {
        !dir.join("OptiScaler.dll").is_file() || !dir.join("OptiScaler.ini").is_file()
    }) {
        source = super::releases::download_selected_release(config).await?;
    }
    if config.get_bool("enable_optipatcher")
        && source.is_some_and(|source| !optipatcher_asi_source(&source).is_file())
    {
        super::install_latest_optipatcher().await?;
    }
    Ok(())
}

/// Run the same single-game workflow for each compatible install. The DB's
/// ownership key is per game, not per installation: ambiguous IDs are skipped.
pub async fn configure_all_optiscaler(
    db: &ModdeDb,
    settings: &AppSettings,
    options: &OptiScalerConfigureOptions,
) -> Result<OptiScalerBatchConfigureReport> {
    let (installs, discovery_notices) = if options.registered_only {
        let installs = settings
            .game_paths
            .iter()
            .map(|install| {
                let root =
                    std::fs::canonicalize(&install.path).unwrap_or_else(|_| install.path.clone());
                (root, game_id(install.game_id.as_str()).to_owned())
            })
            .collect();
        (installs, Vec::new())
    } else {
        discover(settings)?
    };
    let mut counts = BTreeMap::new();
    for id in installs.values() {
        *counts.entry(id.as_str()).or_insert(0_u32) += 1;
    }
    let hardware = detect_hardware();
    let mut report = OptiScalerBatchConfigureReport {
        discovery_notices,
        ..Default::default()
    };
    for (install_dir, game_id) in &installs {
        let wiki = wiki::lookup_by_game_id(game_id);
        let skip =
            if wiki.is_none() && crate::optiscaler::default_optiscaler_profile(game_id).is_none() {
                Some("No OptiScaler compatibility profile.".into())
            } else if counts[game_id.as_str()] > 1 {
                Some(
                    "Multiple installs share this game's settings; select an install explicitly."
                        .into(),
                )
            } else if options.action == OptiScalerConfigureAction::Apply {
                policy_block(wiki, options)
            } else {
                None
            };
        if let Some(reason) = skip {
            report.skipped.push(OptiScalerGameIssue {
                game_id: game_id.clone(),
                install_dir: install_dir.clone(),
                reason,
            });
            continue;
        }
        match configure(db, game_id, install_dir, options, hardware).await {
            Ok(game) => report.games.push(game),
            Err(error) => report.errors.push(OptiScalerGameIssue {
                game_id: game_id.clone(),
                install_dir: install_dir.clone(),
                reason: format!("{error:#}"),
            }),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests;

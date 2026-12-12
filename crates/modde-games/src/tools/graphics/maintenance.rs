//! Installation-scoped graphics maintenance. Never infer permission from a title match.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, ensure};
use modde_core::db::ModdeDb;
use modde_core::library::{LibraryPreferences, atomic_json};
use modde_core::resolver::GameId;
use modde_core::settings::AppSettings;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    HdrOutput, State, Upgrade, apply_tool, configure_reshade, current, destination, graphics_lock,
    hash, read_state, reshade_setup, storage,
};
use crate::library::{LibraryGame, Store};
use crate::tools::{
    GameTool, ToolConfig, ToolGameContext,
    optiscaler::{self, wiki, workflow},
    renodx,
    reshade::RESHADE,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Inspect,
    Preview,
    Apply,
    Launch,
}

#[derive(Clone, Debug, Default)]
pub struct Dashboard {
    pub display: String,
    pub gpu: String,
    pub architecture: Option<String>,
    pub versions: BTreeMap<String, String>,
    /// Verification failed; do not load graphics tools from enabled database rows.
    pub launch_blocked: bool,
    pub recommendations: Vec<String>,
    pub warnings: Vec<String>,
    pub rollback: BTreeSet<String>,
}

impl Dashboard {
    fn block_on_drift(mut self, mode: Mode, error: &anyhow::Error) -> Self {
        self.warnings.push(error.to_string());
        self.launch_blocked = true;
        if mode == Mode::Launch {
            self.versions.clear();
        }
        self.rollback.clear();
        self
    }
}

pub fn library_id(game: &LibraryGame) -> Option<&str> {
    if let Some(id) = game.game_id.as_deref() {
        return Some(id);
    }
    match game.store {
        Store::Steam => wiki::lookup_by_steam_app_id(&game.app_id),
        Store::Gog | Store::Epic => wiki::lookup_by_heroic_app(&game.app_id),
        Store::Local | Store::Sideload => None,
    }
    .map(|entry| entry.id)
}

/// Group by canonical install, so an alias is not mistaken for another copy.
pub fn installations(settings: &AppSettings) -> Result<BTreeMap<String, BTreeSet<PathBuf>>> {
    let prefs = LibraryPreferences::load()?;
    let mut result = BTreeMap::<String, BTreeSet<PathBuf>>::new();
    for game in &crate::library::discover(settings, prefs.steam_id.as_deref()).games {
        if let (Some(id), Some(root)) = (library_id(game), &game.install_path) {
            result
                .entry(id.to_owned())
                .or_default()
                .insert(root.canonicalize().unwrap_or_else(|_| root.clone()));
        }
    }
    Ok(result)
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Check {
    display: String,
    executables: BTreeMap<PathBuf, (u64, SystemTime)>,
    receipt: Option<String>,
}

impl Check {
    fn capture(dir: &Path, display: &str, state: &State) -> Result<Self> {
        let mut executables = BTreeMap::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            {
                let meta = entry.metadata()?;
                executables.insert(entry.file_name().into(), (meta.len(), meta.modified()?));
            }
        }
        Ok(Self {
            display: display.into(),
            executables,
            receipt: state.receipt.clone(),
        })
    }

    fn due(&self, path: &Path, report: &mut Dashboard) -> bool {
        let Some(old) = fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Self>(&b).ok())
        else {
            return true;
        };
        if old.executables != self.executables {
            report
                .recommendations
                .push("Game executable changed; recheck compatibility".into());
        }
        if old.display != self.display {
            report.recommendations.push(format!(
                "Output changed: {} to {}",
                old.display, self.display
            ));
        }
        *self != old
            || fs::metadata(path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_none_or(|d| d >= Duration::from_hours(24))
    }
}

struct Missing<'a> {
    source: PathBuf,
    dest: PathBuf,
    digest: &'a str,
    tool: &'a str,
}

// Verify the installed stack even when a preset or compatibility rule forbids updates.
fn drift<'a>(root: &Path, dir: &Path, state: &'a State) -> Result<Vec<Missing<'a>>> {
    let mut missing = Vec::new();
    for (rel, owned) in state
        .files
        .iter()
        .filter(|(p, _)| !state.loader.contains_key(*p))
        .chain(&state.loader)
    {
        let dest = destination(root, rel)?;
        if let Some(actual) = current(&dest)? {
            ensure!(
                actual == owned.installed,
                "{} changed outside modde; review it before upgrading",
                rel.display()
            );
        } else {
            ensure!(
                state.preset.is_none(),
                "{} is missing from the active graphics preset",
                rel.display()
            );
            let source = super::verified_object(dir, &owned.installed)
                .with_context(|| format!("Cannot verify backup for {}", rel.display()))?;
            let tool = if state.loader.contains_key(rel) {
                "reshade"
            } else {
                &owned.tool
            };
            missing.push(Missing {
                source,
                dest,
                digest: &owned.installed,
                tool,
            });
        }
    }
    Ok(missing)
}

// Only repair absent files from verified objects. Never overwrite external changes.
fn repair_missing(
    missing: Vec<Missing<'_>>,
    repair: impl Fn(&str) -> bool,
    report: &mut Dashboard,
) -> Result<()> {
    for file in missing {
        let dest = &file.dest;
        if repair(file.tool) {
            let parent = dest.parent().context("missing graphics directory")?;
            ensure!(
                parent.is_dir(),
                "game directory moved; recheck compatibility"
            );
            let temp = tempfile::NamedTempFile::new_in(parent)?;
            fs::copy(file.source, temp.path())?;
            ensure!(
                hash(temp.path())? == file.digest,
                "backup changed during repair"
            );
            temp.as_file().sync_all()?;
            temp.persist_noclobber(dest)?;
            report
                .recommendations
                .push(format!("Restored {}", dest.display()));
        } else {
            report
                .recommendations
                .push(format!("Restore missing {}", dest.display()));
        }
    }
    Ok(())
}

async fn stored(db: &ModdeDb, game: &GameId, tool: &str) -> Result<Option<ToolConfig>> {
    db.load_tool_config(game, tool)
        .await?
        .map(|row| {
            Ok(ToolConfig {
                tool_id: row.tool_id,
                enabled: row.enabled,
                settings: serde_json::from_str(&row.settings_json)?,
            })
        })
        .transpose()
}

fn automatic(config: &ToolConfig, root: &Path) -> bool {
    config.enabled
        && config.get_str("managed_install_root").map(Path::new) == Some(root)
        && match config.tool_id.as_str() {
            "reshade" => {
                config
                    .get_str("_managed_source")
                    .is_some_and(|p| Some(p) == config.get_str("source_dir"))
                    && config
                        .get_str("_auto_proxy")
                        .is_some_and(|p| Some(p) == config.get_str("dll_name"))
            }
            "optiscaler" => matches!(
                config.get_str("source_mode"),
                Some(
                    optiscaler::OPTISCALER_SOURCE_OFFICIAL
                        | optiscaler::OPTISCALER_SOURCE_GOVERLAY_BUILDS
                )
            ),
            _ => false,
        }
        && config
            .get_str("_auto_release")
            .is_some_and(|tag| Some(tag) == config.get_str("release_tag"))
}

fn version(config: &ToolConfig) -> &str {
    config
        .get_str("release_tag")
        .filter(|s| !s.is_empty())
        .unwrap_or("Local build")
}

fn optiscaler_update(
    stored: Option<ToolConfig>,
    mut recommended: ToolConfig,
) -> Option<ToolConfig> {
    let Some(mut config) = stored else {
        return Some(recommended);
    };
    let tune = config.get_str("hardware_tuning") != Some("manual");
    if version(&config) == version(&recommended)
        && (!tune || config.get_str("fsr4_variant") == recommended.get_str("fsr4_variant"))
    {
        return None;
    }
    for key in ["source_mode", "release_tag", "release_asset"] {
        config.set(key, recommended.settings[key].take());
    }
    if tune {
        for key in ["fsr4_variant", "emulate_fp8"] {
            config.set(key, recommended.settings[key].take());
        }
    }
    Some(config)
}

fn committed_state(dir: &Path) -> Result<State> {
    ensure!(
        !dir.join("pending.json").try_exists()?,
        "Recover the pending graphics transaction first"
    );
    read_state(&dir.join("state.json"))
}

/// Deployment hooks and patchers can change files after launch preparation.
/// Recheck the live stack without attempting repairs or upgrades.
pub fn verify_after_deploy(root: &Path) -> Result<()> {
    let dir = storage(root)?;
    if !dir.try_exists()? {
        return Ok(());
    }
    let _guard = graphics_lock(&dir)?;
    let state = committed_state(&dir)?;
    if let Some(file) = drift(root, &dir, &state)?.first() {
        anyhow::bail!("Missing managed graphics file: {}", file.dest.display());
    }
    Ok(())
}

/// The dashboard is local-only. Preview resolves releases but downloads no payloads.
pub async fn maintain(db: &ModdeDb, id: &str, root: &Path, mode: Mode) -> Result<Dashboard> {
    let root = root.canonicalize()?;
    let dir = storage(&root)?;
    // The first publish writes its journal before the first manifest exists.
    if mode == Mode::Launch
        && !dir.join("pending.json").try_exists()?
        && !dir.join("state.json").try_exists()?
    {
        return Ok(Dashboard::default());
    }
    maintain_installation(db, id, root, dir, mode, HdrOutput::detect()).await
}

async fn maintain_installation(
    db: &ModdeDb,
    id: &str,
    root: PathBuf,
    dir: PathBuf,
    mode: Mode,
    output: HdrOutput,
) -> Result<Dashboard> {
    let game = GameId::from(id);
    let opti = stored(db, &game, "optiscaler").await?;
    let shade = stored(db, &game, "reshade").await?;
    let mut report = Dashboard {
        gpu: format!("{:?}", workflow::detect_hardware()),
        display: match output {
            HdrOutput::Active => "HDR",
            HdrOutput::Sdr => "SDR",
            HdrOutput::Unknown => "Unknown or mixed",
        }
        .into(),
        ..Dashboard::default()
    };
    let write = matches!(mode, Mode::Apply | Mode::Launch);
    let guard = if write && dir.exists() {
        Some(graphics_lock(&dir)?)
    } else {
        None
    };
    let state = committed_state(&dir)?;
    let enrolled = |config: &ToolConfig| {
        automatic(config, &root) && state.files.values().any(|file| file.tool == config.tool_id)
    };
    let auto_opti = opti.as_ref().is_some_and(enrolled);
    let auto_shade = shade.as_ref().is_some_and(enrolled);
    for config in [opti.as_ref(), shade.as_ref()].into_iter().flatten() {
        let files = db.load_applied_files(&game, &config.tool_id).await?;
        if files.is_empty() {
            continue;
        }
        if let Some(path) = config.get_str("managed_install_root")
            && Path::new(path) != root
        {
            report.warnings.push(format!(
                "{} belongs to a different installation",
                config.tool_id
            ));
            report.launch_blocked = true;
            report.versions.clear();
            report.rollback.clear();
            return Ok(report);
        }
        if state.files.values().any(|f| f.tool == config.tool_id)
            && state.preset.is_none()
            && (config.tool_id != "optiscaler" || state.loader.is_empty())
        {
            report.rollback.insert(config.tool_id.clone());
        }
        if (config.tool_id == "reshade" && (auto_shade || renodx::snapshot_path(config).is_some()))
            || (config.tool_id == "optiscaler" && auto_opti)
        {
            let tool = config.tool_id.as_str();
            for (path, file) in &state.files {
                if file.tool != tool {
                    continue;
                }
                let Err(reason) = super::verify_payload(Some(id), config, path, &file.installed)
                else {
                    continue;
                };
                let name = if tool == "reshade" {
                    "ReShade"
                } else {
                    "OptiScaler"
                };
                // OptiScaler can load ReShade too. Don't supply either Wine override.
                report.launch_blocked = true;
                report.versions.clear();
                report
                    .warnings
                    .push(format!("Untrusted {name} installation: {reason}"));
                if let Err(error) = super::check_paths(&state, tool, &root, &[]) {
                    report.rollback.remove(tool);
                    report.warnings.push(error.to_string());
                } else {
                    report
                        .recommendations
                        .push(format!("Roll back {name} before reinstalling"));
                }
                return Ok(report);
            }
        }
        report
            .versions
            .insert(config.tool_id.clone(), version(config).into());
        if let Some(addon) = config.get_str("renodx_addon").filter(|s| !s.is_empty()) {
            let path = Path::new(addon);
            let mut label = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if let Some(digest) = path
                .parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            {
                label.push_str(&format!(" ({})", &digest[..8]));
            }
            report.versions.insert("renodx".into(), label);
        }
    }
    let missing = match drift(&root, &dir, &state) {
        Ok(missing) => missing,
        Err(error) => return Ok(report.block_on_drift(mode, &error)),
    };
    if state.preset.is_some() {
        report
            .warnings
            .push("Active graphics preset. Revert it before changing components.".into());
        return Ok(report);
    }
    let profile = wiki::lookup_by_game_id(id);
    let single = renodx::single_player_app(id).is_some();
    if let Some(entry) = profile {
        if let Some(warning) = entry.online_anticheat_warning {
            report.warnings.push(warning.into());
        }
        if let Some(required) = entry.requires_prerequisite_mod {
            report
                .warnings
                .push(format!("OptiScaler requires {required}"));
        }
        if !entry.auto_apply_safe || !report.warnings.is_empty() {
            if report.warnings.is_empty() {
                report
                    .warnings
                    .push("Manual compatibility review required".into());
            }
            return Ok(report);
        }
    } else if !single {
        report
            .warnings
            .push("No verified automatic graphics profile for this game".into());
        return Ok(report);
    }
    let mut context = ToolGameContext::from_parts(id, id, Some(root.clone()), None);
    context.executable_dir = Some(optiscaler::game_executable_dir(id, &root)?);
    let exe = context
        .executable_dir
        .as_deref()
        .context("missing executable directory")?;
    destination(&root, &exe.strip_prefix(&root)?.join("dxgi.dll"))?;
    let arch = match reshade_setup::architecture(exe) {
        Ok(arch) => arch,
        Err(error) => {
            report.warnings.push(format!("{error:#}"));
            return Ok(report);
        }
    };
    report.architecture = Some(arch.into());
    let mut check = Check::capture(exe, &report.display, &state)?;
    let stamp = dir.join("maintenance.json");
    let due = check.due(&stamp, &mut report);
    if let Err(error) = repair_missing(
        missing,
        |tool| {
            write
                && match tool {
                    "optiscaler" => auto_opti,
                    "reshade" => auto_shade,
                    _ => false,
                }
        },
        &mut report,
    ) {
        return Ok(report.block_on_drift(mode, &error));
    }
    drop(guard);
    let outdated = auto_opti
        && profile
            .zip(opti.as_ref())
            .is_some_and(|(entry, config)| version(config) != entry.recommended_release);
    if mode == Mode::Launch && ((!auto_opti && !auto_shade) || (!due && !outdated)) {
        return Ok(report);
    }
    let enroll = mode != Mode::Launch;
    let mut opti_present = report.versions.contains_key("optiscaler");
    if let Some(entry) = profile {
        if !entry.notes.is_empty() && mode != Mode::Launch {
            report.recommendations.push(entry.notes.into());
        }
        if arch != "64" {
            report
                .warnings
                .push("OptiScaler requires a 64-bit executable".into());
            return Ok(report);
        }
        if auto_opti || (enroll && opti.is_none()) {
            let audit = workflow::audit_game_optiscaler(db, id, &root).await?;
            let recommended = audit
                .recommended_config
                .context("missing recommended profile")?;
            if let Some(mut config) = optiscaler_update(opti.filter(|_| opti_present), recommended)
            {
                let tag = version(&config).to_owned();
                if !state.loader.is_empty() {
                    report.warnings.push(format!(
                        "Revert ReShade before updating OptiScaler to {tag}"
                    ));
                } else if !opti_present
                    && (!audit.detected.recognized_files.is_empty()
                        || exe.join(entry.proxy_dll).try_exists()?)
                {
                    report.warnings.push(
                        "Existing graphics files need manual review; no automatic adoption".into(),
                    );
                    return Ok(report);
                } else {
                    report.recommendations.push(format!(
                        "Install OptiScaler {tag} using {}",
                        config.get_str("proxy_dll").unwrap_or(entry.proxy_dll)
                    ));
                    if write {
                        optiscaler::managed::prepare(&mut config).await?;
                        config.set("managed_install_root", json!(root));
                        let preview = optiscaler::OPTISCALER.preview_apply_for(
                            &root,
                            Some(&context),
                            &config,
                        )?;
                        ensure!(
                            preview.missing_inputs.is_empty(),
                            "{}",
                            preview.missing_inputs.join("; ")
                        );
                        for path in &preview.planned_files {
                            ensure!(
                                state.files.contains_key(path)
                                    || !destination(&root, path)?.try_exists()?,
                                "Unmanaged file: {}",
                                path.display()
                            );
                        }
                        apply_tool(
                            db,
                            &game,
                            &root,
                            Some(&context),
                            &mut config,
                            "graphics:auto",
                            |_, _| Ok(()),
                        )
                        .await?;
                        opti_present = true;
                        report.versions.insert("optiscaler".into(), tag);
                    }
                }
            }
        } else if let Some(config) = &opti
            && version(config) != entry.recommended_release
        {
            report.recommendations.push(format!(
                "OptiScaler {} recommended; keeping manual selection",
                entry.recommended_release
            ));
        }
    }
    if !single {
        report
            .warnings
            .push("ReShade and RenoDX require a verified single-player match".into());
    } else if auto_shade || (enroll && shade.is_none()) {
        let mut config = shade.unwrap_or_else(|| RESHADE.default_config());
        if config
            .get_str("renodx_addon")
            .is_some_and(|p| !p.is_empty() && Some(p) != config.get_str("_auto_renodx"))
        {
            report
                .warnings
                .push("Manual RenoDX selection preserved".into());
            return Ok(report);
        }
        if let Err(error) = configure_reshade(db, &root, &context, &mut config).await {
            report.warnings.push(format!("ReShade: {error:#}"));
            return Ok(report);
        }
        if mode == Mode::Inspect {
            if !report.versions.contains_key("reshade") {
                report
                    .recommendations
                    .push("Set up ReShade for this installation".into());
            }
            if due {
                report.recommendations.push(format!(
                    "Check releases with modde tool graphics --game {id}"
                ));
            }
        } else if mode != Mode::Launch || due {
            let selection =
                tokio::time::timeout(Duration::from_secs(8), Upgrade::select(id, &config, output))
                    .await
                    .context("Graphics catalog timed out")
                    .and_then(|result| result);
            let upgrade = match selection {
                Ok(upgrade) => upgrade,
                Err(error) if mode == Mode::Launch => {
                    report
                        .warnings
                        .push(format!("Keeping installed graphics: {error:#}"));
                    return Ok(report);
                }
                Err(error) => return Err(error),
            };
            if config.get_str("release_asset") != Some(upgrade.asset.as_str())
                || !report.versions.contains_key("reshade")
            {
                report.recommendations.push(format!(
                    "Install {}{}",
                    upgrade.asset,
                    if opti_present { " via OptiScaler" } else { "" }
                ));
            }
            if let Some(addon) = &upgrade.addon {
                report
                    .recommendations
                    .push(format!("HDR match: {}", addon.name()));
            }
            if write {
                let mut selected = upgrade.install(id, config).await?;
                selected.set("managed_install_root", json!(root));
                let old = stored(db, &game, "reshade").await?;
                if old.as_ref().is_none_or(|o| o.settings != selected.settings)
                    || !report.versions.contains_key("reshade")
                {
                    apply_tool(
                        db,
                        &game,
                        &root,
                        Some(&context),
                        &mut selected,
                        "graphics:auto",
                        |_, _| Ok(()),
                    )
                    .await?;
                    report
                        .versions
                        .insert("reshade".into(), version(&selected).into());
                }
            }
        }
    }
    if write && (due || mode == Mode::Apply) && dir.is_dir() {
        check.receipt = read_state(&dir.join("state.json"))?.receipt;
        atomic_json(&stamp, &check)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests;

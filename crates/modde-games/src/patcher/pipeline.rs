//! Patcher pipeline execution and stage runtime.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use modde_core::profile::{Profile, ProfileManager};
use modde_core::{ModdeDb, PatcherStageRow, PatcherStageSettings, paths};

use super::fs_ops::{
    blocked_output_parent, check_output_destination, compute_next_manifest, copy_dir_recursive,
    install_managed_output, output_location, output_path, patcher_cache_key, patcher_time_id,
    profile_generated_dir, project_outputs, remove_dir_if_exists, require_profile_id, snapshot_dir,
    stage_generated_dir, write_load_order,
};
use super::process::{run_command_stage, run_synthesis_stage};

/// Outcome of an enabled patcher pipeline that completed successfully.
#[derive(Debug, Default)]
pub struct PatcherRun {
    pub ran: usize,
    pub skipped: Vec<String>,
}

/// Whether a patcher stage ran or reused its cached output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageOutcome {
    Ran,
    CacheHit,
}

pub async fn run_enabled_pipeline(
    pm: &ProfileManager,
    profile: &Profile,
    game_plugin: &dyn crate::GamePlugin,
    install_dir: &Path,
    prefix: Option<&Path>,
) -> Result<PatcherRun> {
    let profile_id = match profile.id {
        Some(id) => id,
        None => return Ok(PatcherRun::default()),
    };
    let game_mod_dir = game_plugin
        .mod_root_at(install_dir, prefix)
        .context("failed to resolve game mod root for patcher pipeline")?;
    let enabled = validated_enabled_stages(pm, profile, game_plugin).await?;
    if enabled.is_empty() {
        reset_managed_outputs(pm.db(), profile, &enabled, &game_mod_dir).await?;
        return Ok(PatcherRun::default());
    }
    let original_manifests = load_stage_manifests(pm.db(), profile_id, &enabled).await?;
    let owned = plan_output_reset(pm.db(), profile, &enabled, &game_mod_dir).await?;
    let backup = backup_generated_outputs(profile, &enabled)?;
    for (path, _) in owned {
        fs::remove_file(path)?;
    }

    let mut manifests = original_manifests.clone();
    let mut report = PatcherRun::default();
    let mut successes = Vec::new();
    for stage in &enabled {
        match run_stage_inner(
            pm.db(),
            profile,
            game_plugin,
            install_dir,
            prefix,
            &game_mod_dir,
            stage,
            &mut manifests,
        )
        .await
        {
            Ok(Some(key)) => {
                report.ran += 1;
                successes.push((&stage.name, key));
            }
            Ok(None) => report.skipped.push(stage.name.clone()),
            Err(error) => {
                restore_patcher_pipeline(
                    pm.db(),
                    profile,
                    &enabled,
                    &game_mod_dir,
                    &original_manifests,
                    &backup,
                )
                .await
                .with_context(|| {
                    format!("patcher pipeline failed: {error:#}; restoring previous outputs failed")
                })?;
                return Err(error);
            }
        }
    }
    for (stage, key) in successes {
        pm.db()
            .mark_patcher_stage_cache_success(profile_id, stage, &key)
            .await?;
    }
    remove_dir_if_exists(&backup.root)?;

    Ok(report)
}

/// Read and validate only enabled stages from the local profile database.
pub async fn validated_enabled_stages(
    pm: &ProfileManager,
    profile: &Profile,
    plugin: &dyn crate::GamePlugin,
) -> Result<Vec<PatcherStageRow>> {
    let Some(id) = profile.id else {
        return Ok(Vec::new());
    };
    let mut stages = pm.db().list_patcher_stages(id).await?;
    stages.retain(|stage| stage.enabled);
    for stage in &stages {
        validate_stage_definition(stage)?;
        validate_stage_runtime(stage, profile, plugin)?;
    }
    Ok(stages)
}

#[derive(Debug)]
pub(super) struct PatcherPipelineBackup {
    root: PathBuf,
    stage_dirs: HashMap<String, PathBuf>,
}

pub(super) fn backup_generated_outputs(
    profile: &Profile,
    stages: &[PatcherStageRow],
) -> Result<PatcherPipelineBackup> {
    let root = paths::modde_cache_dir()
        .join("patchers")
        .join("backups")
        .join(format!("{}-{}", profile.name, patcher_time_id()));
    if root.exists() {
        fs::remove_dir_all(&root)?;
    }
    fs::create_dir_all(&root)?;
    let mut stage_dirs = HashMap::new();
    for stage in stages {
        let generated = stage_generated_dir(profile, &stage.name);
        if generated.exists() {
            let backup_dir = root.join(&stage.name);
            copy_dir_recursive(&generated, &backup_dir)?;
            stage_dirs.insert(stage.name.clone(), backup_dir);
        }
    }
    Ok(PatcherPipelineBackup { root, stage_dirs })
}

pub(super) async fn restore_patcher_pipeline(
    db: &ModdeDb,
    profile: &Profile,
    stages: &[PatcherStageRow],
    game_mod_dir: &Path,
    manifests: &HashMap<String, Vec<String>>,
    backup: &PatcherPipelineBackup,
) -> Result<()> {
    for (path, _) in plan_output_reset(db, profile, &[], game_mod_dir).await? {
        fs::remove_file(path)?;
    }
    for stage in stages {
        let generated = stage_generated_dir(profile, &stage.name);
        if generated.exists() {
            fs::remove_dir_all(&generated)?;
        }
        if let Some(backup_dir) = backup.stage_dirs.get(&stage.name) {
            copy_dir_recursive(backup_dir, &generated)?;
        }
        db.replace_patcher_stage_outputs(
            require_profile_id(profile)?,
            &stage.name,
            manifests
                .get(&stage.name)
                .map(Vec::as_slice)
                .unwrap_or_default(),
        )
        .await?;
    }
    reset_managed_outputs(db, profile, stages, game_mod_dir).await?;
    remove_dir_if_exists(&backup.root)
}

pub async fn load_stage_manifests(
    db: &ModdeDb,
    profile_id: i64,
    stages: &[PatcherStageRow],
) -> Result<HashMap<String, Vec<String>>> {
    let mut manifests = HashMap::new();
    for stage in stages {
        let rows = db
            .list_patcher_stage_outputs(profile_id, &stage.name)
            .await?;
        manifests.insert(
            stage.name.clone(),
            rows.into_iter().map(|row| row.rel_path).collect(),
        );
    }
    Ok(manifests)
}

pub async fn reset_managed_outputs(
    db: &ModdeDb,
    profile: &Profile,
    stages: &[PatcherStageRow],
    game_mod_dir: &Path,
) -> Result<()> {
    for (path, _) in plan_output_reset(db, profile, stages, game_mod_dir).await? {
        fs::remove_file(path)?;
    }
    let Some(id) = profile.id else {
        return Ok(());
    };
    for (stage, paths) in load_stage_manifests(db, id, stages).await? {
        project_outputs(game_mod_dir, &stage_generated_dir(profile, &stage), &paths)?;
    }
    Ok(())
}

/// Return live links that still point to this profile's tracked patcher outputs.
pub async fn owned_output_links(
    db: &ModdeDb,
    profile: &Profile,
    game_mod_dir: &Path,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    plan_output_reset(db, profile, &[], game_mod_dir).await
}

/// Discover links owned by other profiles of this game at this mod root.
pub async fn other_profile_output_links(
    pm: &ProfileManager,
    selected: &Profile,
    game_mod_dir: &Path,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let mut owned = Vec::new();
    for profile in pm.list_for_game(&selected.game_id).await? {
        if Some(profile.id) != selected.id {
            modde_core::profile::validate_profile_name(&profile.name)?;
            collect_output_links(
                pm.db(),
                profile.id,
                &profile_generated_dir(profile.game_id.as_str(), &profile.name),
                &[],
                game_mod_dir,
                &mut owned,
            )
            .await?;
        }
    }
    Ok(owned)
}

async fn plan_output_reset(
    db: &ModdeDb,
    profile: &Profile,
    enabled: &[PatcherStageRow],
    game_mod_dir: &Path,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let Some(id) = profile.id else {
        return Ok(Vec::new());
    };
    let mut owned = Vec::new();
    collect_output_links(
        db,
        id,
        &profile_generated_dir(profile.game_id.as_str(), &profile.name),
        enabled,
        game_mod_dir,
        &mut owned,
    )
    .await?;
    Ok(owned)
}

async fn collect_output_links(
    db: &ModdeDb,
    id: i64,
    generated_dir: &Path,
    enabled: &[PatcherStageRow],
    game_mod_dir: &Path,
    owned: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<()> {
    for row in db.list_all_patcher_stage_outputs(id).await? {
        let generated = generated_dir.join(&row.stage_name).join(&row.rel_path);
        if enabled.iter().any(|stage| stage.name == row.stage_name) {
            let dest = output_path(game_mod_dir, &row.rel_path)?;
            if fs::read_link(&dest).is_ok_and(|link| link == generated) {
                owned.push((dest, generated));
            } else {
                check_output_destination(&dest, &generated)?;
            }
        } else {
            let dest = output_location(game_mod_dir, &row.rel_path)?;
            if fs::read_link(&dest).is_ok_and(|link| link == generated)
                && blocked_output_parent(game_mod_dir, &dest)?.is_none()
            {
                owned.push((dest, generated));
            }
        }
    }
    Ok(())
}

pub async fn run_stage(
    db: &ModdeDb,
    profile: &Profile,
    game_plugin: &dyn crate::GamePlugin,
    install_dir: &Path,
    prefix: Option<&Path>,
    game_mod_dir: &Path,
    stage: &PatcherStageRow,
    manifests: &mut HashMap<String, Vec<String>>,
) -> Result<StageOutcome> {
    let result = run_stage_inner(
        db,
        profile,
        game_plugin,
        install_dir,
        prefix,
        game_mod_dir,
        stage,
        manifests,
    )
    .await?;
    if let Some(key) = result {
        db.mark_patcher_stage_cache_success(require_profile_id(profile)?, &stage.name, &key)
            .await?;
        Ok(StageOutcome::Ran)
    } else {
        Ok(StageOutcome::CacheHit)
    }
}

async fn run_stage_inner(
    db: &ModdeDb,
    profile: &Profile,
    game_plugin: &dyn crate::GamePlugin,
    install_dir: &Path,
    prefix: Option<&Path>,
    game_mod_dir: &Path,
    stage: &PatcherStageRow,
    manifests: &mut HashMap<String, Vec<String>>,
) -> Result<Option<String>> {
    validate_stage_definition(stage)?;
    validate_stage_runtime(stage, profile, game_plugin)?;

    let generated = stage_generated_dir(profile, &stage.name);
    let previous = manifests
        .get(&stage.name)
        .map(Vec::as_slice)
        .unwrap_or_default();
    project_outputs(game_mod_dir, &generated, previous)?;
    let before = snapshot_dir(game_mod_dir).await?;
    let mut previous_names = HashMap::new();
    for path in previous {
        let dest = output_path(game_mod_dir, path)?;
        let live_name = dest
            .strip_prefix(game_mod_dir)?
            .to_string_lossy()
            .into_owned();
        previous_names.insert(live_name, path);
    }
    let own_before: HashSet<_> = previous_names.keys().cloned().collect();
    let execution = execute_stage(
        db,
        profile,
        game_plugin,
        install_dir,
        prefix,
        game_mod_dir,
        stage,
        &before,
        &own_before,
        previous,
    )
    .await?;
    let Some(cache_key) = execution else {
        tracing::info!(stage = %stage.name, "skipped patcher stage (cache hit)");
        return Ok(None);
    };
    let after = snapshot_dir(game_mod_dir).await?;
    let other_owned = manifests
        .iter()
        .filter(|(stage_name, _)| *stage_name != &stage.name)
        .flat_map(|(_, rel_paths)| rel_paths.iter().cloned())
        .collect::<HashSet<_>>();

    let mut next_manifest =
        compute_next_manifest(&before, &after, &own_before, &other_owned, stage)?;
    for path in &mut next_manifest {
        if let Some(&prior_name) = previous_names.get(path) {
            path.clone_from(prior_name);
        } else {
            anyhow::ensure!(
                output_path(game_mod_dir, path)? == game_mod_dir.join(&*path),
                "ambiguous casing of new patcher output: {path}"
            );
        }
    }
    next_manifest.sort();
    install_managed_output(db, profile, game_mod_dir, stage, previous, &next_manifest).await?;
    manifests.insert(stage.name.clone(), next_manifest);
    Ok(Some(cache_key))
}

pub fn validate_synthesis_game(profile: &Profile) -> Result<()> {
    let game_plugin = crate::resolve_game_plugin(profile.game_id.as_str())
        .ok_or_else(|| anyhow::anyhow!("unsupported game: '{}'", profile.game_id))?;
    if !game_plugin.has_plugin_system() {
        anyhow::bail!(
            "synthesis-cli patchers are only supported on Bethesda plugin-order games in v1; '{}' does not expose plugins.txt-style load order",
            profile.game_id
        );
    }
    Ok(())
}

pub fn validate_stage_definition(stage: &PatcherStageRow) -> Result<()> {
    anyhow::ensure!(
        modde_core::fs::safe_file_name(&stage.name) == Some(stage.name.as_str()),
        "invalid patcher stage name: '{}'",
        stage.name
    );
    match &stage.settings {
        PatcherStageSettings::SynthesisCli(settings) => {
            validate_file(
                &settings.executable,
                "Synthesis CLI executable",
                "Synthesis release zip",
                "download and unpack Synthesis.zip outside the game/Data and modde store directories",
                format!("{} --help", settings.executable.display()),
            )?;
            validate_file(
                &settings.pipeline_settings,
                "Synthesis pipeline settings",
                "Synthesis UI or Synthesis CLI profile export",
                "create or export PipelineSettings.json with Synthesis",
                format!("test -r {}", settings.pipeline_settings.display()),
            )?;
            if settings.synthesis_profile.trim().is_empty() {
                anyhow::bail!(
                    "patcher stage '{}' is missing synthesis_profile",
                    stage.name
                );
            }
        }
        PatcherStageSettings::Command(settings) => {
            validate_file(
                &settings.executable,
                "patcher command executable",
                "the user-authored patcher package or script",
                "install/build the command and update this stage with modde patcher add-command",
                format!("{} --help", settings.executable.display()),
            )?;
        }
        PatcherStageSettings::RustNative => {
            anyhow::bail!(
                "patcher stage '{}' uses rust-native, but rust-native patchers are reserved for a future release",
                stage.name
            );
        }
    }
    Ok(())
}

pub fn validate_stage_runtime(
    stage: &PatcherStageRow,
    profile: &Profile,
    game_plugin: &dyn crate::GamePlugin,
) -> Result<()> {
    if matches!(stage.settings, PatcherStageSettings::SynthesisCli(_))
        && !game_plugin.has_plugin_system()
    {
        anyhow::bail!(
            "patcher stage '{}' uses synthesis-cli, but '{}' does not expose a Bethesda-style plugin load order",
            stage.name,
            profile.game_id
        );
    }
    Ok(())
}

pub(super) fn validate_file(
    path: &Path,
    label: &str,
    producer: &str,
    fix: &str,
    validation: String,
) -> Result<()> {
    if path.is_file() {
        return Ok(());
    }
    anyhow::bail!(
        "missing required {label}: {}. Why required: enabled patcher stages are deployment artifacts and must be reproducible. Upstream producer: {producer}. Regenerate/fix by: {fix}. Validate with: {validation}",
        path.display()
    )
}

pub(super) async fn execute_stage(
    db: &ModdeDb,
    profile: &Profile,
    plugin: &dyn crate::GamePlugin,
    install_dir: &Path,
    prefix: Option<&Path>,
    game_mod_dir: &Path,
    stage: &PatcherStageRow,
    inputs: &HashMap<String, super::FileFingerprint>,
    own_before: &HashSet<String>,
    manifest: &[String],
) -> Result<Option<String>> {
    let work_dir = paths::modde_cache_dir()
        .join("patchers")
        .join(profile.game_id.as_str())
        .join(&profile.name)
        .join(&stage.name);
    fs::create_dir_all(&work_dir)?;
    let load_order_path = work_dir.join("load-order.txt");
    write_load_order(db, profile, &load_order_path, plugin, prefix).await?;
    let load_order = fs::read_to_string(&load_order_path)?;
    let cache_key = patcher_cache_key(stage, &load_order, inputs, own_before)?;
    let generated = stage_generated_dir(profile, &stage.name);
    if stage.last_cache_key.as_deref() == Some(cache_key.as_str())
        && generated.is_dir()
        && manifest.iter().all(|path| generated.join(path).is_file())
    {
        return Ok(None);
    }
    if work_dir.exists() {
        fs::remove_dir_all(&work_dir)?;
    }
    fs::create_dir_all(&work_dir)?;
    fs::write(&load_order_path, load_order)?;

    match &stage.settings {
        PatcherStageSettings::SynthesisCli(settings) => {
            run_synthesis_stage(
                settings,
                game_mod_dir,
                &load_order_path,
                install_dir,
                &stage.name,
                &work_dir,
                stage.timeout_seconds,
            )?;
        }
        PatcherStageSettings::Command(settings) => {
            run_command_stage(
                settings,
                game_mod_dir,
                &load_order_path,
                install_dir,
                profile,
                &stage.name,
                &work_dir,
                stage.timeout_seconds,
            )?;
        }
        PatcherStageSettings::RustNative => unreachable!("validated before execution"),
    }
    Ok(Some(cache_key))
}

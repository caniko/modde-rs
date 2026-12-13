use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use modde_core::ModId;
use modde_core::backup::BackupManager;
use modde_core::db::ExecutableConfigRow;
use modde_core::save::{FingerprintCheck, SaveManager};
use modde_games::library::context;
use modde_games::tools::{self, AppliedFiles, ToolGameContext};
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{ModdeMcpServer, State, ToolResult, dry_run_default, encode, required, respond};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ToolAction {
    ListTools,
    ToolStatus,
    ToolApply,
    ToolRemove,
    ListExecs,
    AddExec,
    RemoveExec,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ToolInput {
    action: ToolAction,
    game_id: Option<String>,
    game_dir: Option<PathBuf>,
    tool_id: Option<String>,
    #[serde(default)]
    settings: Map<String, Value>,
    name: Option<String>,
    executable: Option<PathBuf>,
    working_directory: Option<PathBuf>,
    output_mod: Option<String>,
    #[serde(default)]
    arguments: Vec<String>,
    #[serde(default)]
    environment: HashMap<String, String>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum SavesAction {
    List,
    Adopt,
    Snapshot,
    Diff,
    Restore,
    Branch,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SavesInput {
    action: SavesAction,
    game_id: Option<String>,
    profile: Option<String>,
    revision: Option<String>,
    other_revision: Option<String>,
    target: Option<String>,
    limit: Option<usize>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum BackupAction {
    List,
    Create,
    Verify,
    Restore,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BackupInput {
    action: BackupAction,
    mod_id: String,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum DiagnosticAction {
    Doctor,
    Verify,
    Diagnostics,
    CrashLogs,
    BisectStatus,
    PerfSummary,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DiagnosticInput {
    action: DiagnosticAction,
    game_id: Option<String>,
    profile: Option<String>,
    log_path: Option<PathBuf>,
    crash_format: Option<String>,
    session_id: Option<String>,
    limit: Option<usize>,
}

#[tool_router(router = extras_router, vis = "pub(crate)")]
impl ModdeMcpServer {
    #[tool(
        description = "List, inspect or apply game tools and manage named executable launch targets without launching them."
    )]
    async fn tools_and_exec(&self, Parameters(input): Parameters<ToolInput>) -> ToolResult {
        respond(tools_and_exec(&self.state, input).await)
    }

    #[tool(
        description = "List, adopt existing saves into a first profile, capture, diff, restore, or branch installation-scoped save snapshots. Writes require dry_run=false."
    )]
    async fn saves_manage(&self, Parameters(input): Parameters<SavesInput>) -> ToolResult {
        respond(saves(&self.state, input).await)
    }

    #[tool(
        description = "List, create, validate, or restore a mod store backup. Writes require dry_run=false."
    )]
    async fn backups_manage(&self, Parameters(input): Parameters<BackupInput>) -> ToolResult {
        respond(backups(&self.state, input).await)
    }

    #[tool(
        description = "Diagnose profile state, verify installed mod files, parse crash logs, or summarize bisect and performance captures."
    )]
    async fn diagnostics_run(&self, Parameters(input): Parameters<DiagnosticInput>) -> ToolResult {
        respond(diagnostics(&self.state, input).await)
    }
}

async fn tools_and_exec(state: &State, input: ToolInput) -> Result<Value> {
    let write = !input.dry_run
        && matches!(
            input.action,
            ToolAction::ToolApply
                | ToolAction::ToolRemove
                | ToolAction::AddExec
                | ToolAction::RemoveExec
        );
    let _guard = state.mutation(write).await?;
    if matches!(input.action, ToolAction::ListTools) {
        return Ok(
            json!({"tools": tools::all_tools().iter().map(|t| json!({"tool_id": t.tool_id(), "name": t.display_name(), "category": t.category().to_string(),
            "description": t.description(), "availability": format!("{:?}", t.detect_available())})).collect::<Vec<_>>()}),
        );
    }
    let game = state.game_id(input.game_id).await?;
    match input.action {
        ToolAction::ListExecs => {
            let rows = state.db().load_executable_configs(&game).await?;
            return Ok(
                json!({"executables": rows.iter().map(|r| json!({"name": r.name, "executable": r.executable_path,
                "enabled": r.enabled, "working_directory": r.working_dir, "output_mod": r.output_mod})).collect::<Vec<_>>()}),
            );
        }
        ToolAction::AddExec => {
            let name = required(input.name, "name")?;
            let executable = required(input.executable, "executable")?;
            ensure!(
                executable.is_absolute() && executable.is_file(),
                "executable must be an absolute file path"
            );
            ensure!(
                modde_core::fs::safe_file_name(&name) == Some(name.as_str()),
                "invalid executable name"
            );
            let output_mod = input
                .output_mod
                .unwrap_or_else(|| format!("generated-{name}"));
            ensure!(
                modde_core::fs::safe_file_name(&output_mod) == Some(output_mod.as_str()),
                "invalid output mod ID"
            );
            if write {
                state
                    .db()
                    .save_executable_config(&ExecutableConfigRow {
                        game_id: game.to_string(),
                        name: name.clone(),
                        executable_path: executable.clone(),
                        arguments_json: serde_json::to_string(&input.arguments)?,
                        working_dir: input.working_directory,
                        environment_json: serde_json::to_string(&input.environment)?,
                        wine_dll_overrides: None,
                        output_mod,
                        enabled: true,
                    })
                    .await?;
            }
            return Ok(json!({"dry_run": !write, "name": name, "executable": executable}));
        }
        ToolAction::RemoveExec => {
            let name = required(input.name, "name")?;
            let existing = state
                .db()
                .load_executable_config(&game, &name)
                .await?
                .is_some();
            if write && existing {
                state.db().delete_executable_config(&game, &name).await?;
            }
            return Ok(json!({"dry_run": !write, "name": name, "exists": existing}));
        }
        _ => {}
    }
    let id = required(input.tool_id, "tool_id")?;
    let tool = tools::resolve_tool(&id).context("unknown tool")?;
    let stored = state.db().load_tool_config(&game, &id).await?;
    let applied = state.db().load_applied_files(&game, &id).await?;
    if matches!(input.action, ToolAction::ToolStatus) {
        return Ok(
            json!({"tool": id, "enabled": stored.as_ref().is_some_and(|s| s.enabled), "tracked_files": applied,
            "available": tool.detect_available().is_available()}),
        );
    }
    let root = state.game_dir(&game, input.game_dir).await?;
    let enable = matches!(input.action, ToolAction::ToolApply);
    if id == "optiscaler" {
        use tools::optiscaler::workflow::{
            OptiScalerConfigureAction, OptiScalerConfigureOptions, configure_game_optiscaler,
        };
        let options = OptiScalerConfigureOptions {
            action: if enable {
                OptiScalerConfigureAction::Apply
            } else {
                OptiScalerConfigureAction::Remove
            },
            dry_run: !write,
            overrides: input.settings,
            ..Default::default()
        };
        return encode(
            configure_game_optiscaler(state.db(), game.as_str(), &root, &options).await?,
        );
    }
    let context =
        ToolGameContext::from_parts(game.as_str(), game.as_str(), Some(root.clone()), None);
    let mut config = tool.default_config_for(Some(&context));
    if let Some(stored) = stored {
        config.settings = serde_json::from_str(&stored.settings_json)?;
    }
    if !input.settings.is_empty() {
        config
            .settings
            .as_object_mut()
            .context("tool settings are not an object")?
            .extend(input.settings);
    }
    config.enabled = enable;
    if enable {
        let plan = tool.preview_apply_for(&root, Some(&context), &config)?;
        if !write {
            return Ok(
                json!({"dry_run": true, "planned_files": plan.planned_files, "missing_inputs": plan.missing_inputs}),
            );
        }
        ensure!(
            plan.missing_inputs.is_empty(),
            "missing tool inputs: {:?}",
            plan.missing_inputs
        );
        if id == "reshade" {
            tools::graphics::apply_tool(
                state.db(),
                &game,
                &root,
                Some(&context),
                &mut config,
                "mcp:apply",
                |_, _| Ok(()),
            )
            .await?;
            return Ok(json!({"tool": id, "enabled": true}));
        }
        let files = tool.apply_for(&root, Some(&context), &config)?;
        let paths = files
            .files
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        state.db().save_applied_files(&game, &id, &paths).await?;
    } else {
        if !write {
            return Ok(json!({"dry_run": true, "remove_files": applied}));
        }
        if id == "reshade" {
            tools::graphics::revert_tool(state.db(), &game, &root, &id, true).await?;
            return Ok(json!({"tool": id, "enabled": false}));
        }
        ensure!(
            applied.iter().all(|p| Path::new(p)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))),
            "invalid tracked tool path"
        );
        tool.revert(
            &root,
            &AppliedFiles {
                files: applied.into_iter().map(PathBuf::from).collect(),
            },
        )?;
        state.db().clear_applied_files(&game, &id).await?;
    }
    state
        .db()
        .save_tool_config(
            &game,
            &id,
            enable,
            &serde_json::to_string(&config.settings)?,
        )
        .await?;
    Ok(json!({"tool": id, "enabled": enable}))
}

async fn saves(state: &State, input: SavesInput) -> Result<Value> {
    state.production_paths()?;
    let write = !input.dry_run
        && matches!(
            input.action,
            SavesAction::Adopt | SavesAction::Snapshot | SavesAction::Restore | SavesAction::Branch
        );
    let _guard = state.mutation(write).await?;
    let profile_name = if matches!(input.action, SavesAction::Adopt) {
        Some(required(input.profile, "profile")?)
    } else {
        input.profile
    };
    let profile = state.profile(input.game_id, profile_name).await?;
    let settings = state.settings().await;
    let game_id = profile.game_id.as_str();
    let context = if write {
        context::for_game(&settings, game_id, state.db()).await?
    } else {
        context::preview_for_game(&settings, game_id, state.db()).await?
    };
    context.require_save_management()?;
    let scope = &context.saves.scope;
    match input.action {
        SavesAction::List => {
            let snapshots =
                SaveManager::history(scope, &profile.name, input.limit.unwrap_or(20).min(1000))?;
            Ok(
                json!({"snapshots": snapshots.iter().map(|s| json!({"revision": s.id, "message": s.message,
                "timestamp": s.timestamp, "file_count": s.file_count, "fingerprint": s.fingerprint.as_ref().map(|f| json!({"hash": f.hash, "mod_ids": f.mod_ids}))})).collect::<Vec<_>>()}),
            )
        }
        SavesAction::Adopt => {
            let dir = context
                .saves
                .directory
                .as_deref()
                .context("no saves directory for installation")?;
            let sm = SaveManager::new(state.db());
            let count = sm
                .detect_unadopted(scope, dir)
                .await?
                .context("installation already has an active profile or has no saves to adopt")?;
            let files = if write {
                let id = profile.id.context("profile has no database ID")?;
                let files = sm.adopt(scope, &profile.name, dir)?;
                state.db().set_active_profile(scope, id).await?;
                Some(files)
            } else {
                None
            };
            Ok(json!({
                "dry_run": !write, "game_id": profile.game_id, "profile": profile.name,
                "installation_id": context.game.id, "directory": dir,
                "save_count": count, "files_adopted": files,
            }))
        }
        SavesAction::Snapshot => {
            let path = context
                .saves
                .directory
                .context("no saves directory for installation")?;
            let files = if write {
                let fingerprint = modde_games::save_fingerprint(&profile);
                Some(SaveManager::new(state.db()).capture_with_fingerprint(
                    scope,
                    &profile.name,
                    &path,
                    Some(&fingerprint),
                )?)
            } else {
                None
            };
            Ok(json!({"dry_run": !write, "directory": path, "files_captured": files}))
        }
        SavesAction::Diff => {
            let left = required(input.revision, "revision")?;
            let right = required(input.other_revision, "other_revision")?;
            let diff = SaveManager::snapshot_diff(scope, &left, &right)?;
            Ok(json!({
                "before": left,
                "after": right,
                "added": diff.added,
                "removed": diff.removed,
                "modified": diff.modified,
            }))
        }
        SavesAction::Restore => {
            let revision =
                SaveManager::resolve_snapshot(scope, &required(input.revision, "revision")?)?;
            let current_fp = modde_games::save_fingerprint(&profile);
            let check = SaveManager::check_restore_compatibility(
                scope,
                &profile.name,
                &revision,
                &current_fp,
            )?;
            let compatibility = match &check {
                FingerprintCheck::Mismatch { removed, added } => {
                    json!({"compatible": false, "removed": removed, "added": added})
                }
                _ => json!({"compatible": check.is_compatible()}),
            };
            let restored = if write {
                Some(
                    context
                        .restore_saves(&state.profiles, &profile.name, &revision, Some(&current_fp))
                        .await?,
                )
            } else {
                None
            };
            Ok(
                json!({"dry_run": !write, "revision": revision, "compatibility": compatibility, "restored_files": restored}),
            )
        }
        SavesAction::Branch => {
            let target = required(input.target, "target")?;
            modde_core::profile::validate_profile_name(&target)?;
            let new_id = if write {
                Some(
                    state
                        .profiles
                        .fork_scoped(&profile.name, &target, &context.saves, Default::default())
                        .await?,
                )
            } else {
                None
            };
            Ok(json!({"dry_run": !write, "source": profile.name, "target": target, "id": new_id}))
        }
    }
}

async fn backups(state: &State, input: BackupInput) -> Result<Value> {
    let write =
        !input.dry_run && matches!(input.action, BackupAction::Restore | BackupAction::Create);
    let _guard = state.mutation(write).await?;
    ensure!(
        modde_core::fs::safe_file_name(&input.mod_id) == Some(input.mod_id.as_str()),
        "invalid mod ID"
    );
    let manager = BackupManager::with_dir(state.data_dir.join("backups"));
    let id = ModId::from(input.mod_id);
    let path = state.data_dir.join("store").join(id.as_str());
    match input.action {
        BackupAction::List => Ok(
            json!({"backups": manager.list_mod_backups(&id)?.iter().map(|b| json!({"name": b.name, "path": b.path, "created": b.created})).collect::<Vec<_>>()}),
        ),
        BackupAction::Create => {
            ensure!(path.is_dir(), "mod directory does not exist");
            let backup = if write {
                Some(manager.create_mod_backup(&id, &path)?.path)
            } else {
                None
            };
            Ok(json!({"dry_run": !write, "mod_dir": path, "backup": backup}))
        }
        BackupAction::Verify | BackupAction::Restore => {
            let last = manager
                .list_mod_backups(&id)?
                .pop()
                .context("no mod backup found")?;
            let mut archive = zip::ZipArchive::new(std::fs::File::open(&last.path)?)?;
            let mut bytes = 0;
            for i in 0..archive.len() {
                bytes += std::io::copy(&mut archive.by_index(i)?, &mut std::io::sink())?;
            }
            if write {
                manager.restore_mod_backup(&id, &path)?;
            }
            Ok(
                json!({"backup": last.path, "verified_files": archive.len(), "verified_bytes": bytes, "restored": write}),
            )
        }
    }
}

async fn diagnostics(state: &State, input: DiagnosticInput) -> Result<Value> {
    use modde_core::{crash, diagnostics as core, doctor};
    if matches!(input.action, DiagnosticAction::BisectStatus) {
        let id = required(input.session_id, "session_id")?;
        return Ok(
            json!({"session": state.db().load_bisect_session(&id).await?, "steps": state.db().list_bisect_steps(&id).await?}),
        );
    }
    if matches!(input.action, DiagnosticAction::PerfSummary) {
        let game = state.game_id(input.game_id).await?;
        let rows = state
            .db()
            .list_performance_runs(
                &game,
                input.profile.as_deref(),
                input.limit.unwrap_or(20).min(1000),
            )
            .await?;
        return Ok(
            json!({"runs": rows.iter().map(|r| json!({"run_id": r.run_id, "profile": r.profile_name, "status": r.status,
            "started_at": r.started_at, "summary": r.summary})).collect::<Vec<_>>()}),
        );
    }
    if matches!(input.action, DiagnosticAction::CrashLogs) {
        let log = required(input.log_path, "log_path")?;
        let format = input
            .crash_format
            .as_deref()
            .map_or(
                Some(crash::CrashLogFormat::Auto),
                crash::CrashLogFormat::parse,
            )
            .context("unsupported crash log format")?;
        return encode(crash::parse_crash_log(
            &tokio::fs::read_to_string(log).await?,
            format,
        ));
    }
    let profile = state.profile(input.game_id, input.profile).await?;
    super::deploy::check_mod_ids(&profile)?;
    let store = state.data_dir.join("store");
    if matches!(input.action, DiagnosticAction::Verify) {
        let order = modde_core::resolver::resolve(&profile)?.order;
        return Ok(tokio::task::spawn_blocking(move || verify_store(&store, &order)).await?);
    }
    let hidden = super::deploy::hidden(state, &profile).await?;
    let classifier = modde_games::resolve_collision_classifier(profile.game_id.as_str());
    let analysis = core::analyze_profile_state(&profile, &store, &hidden, classifier.as_deref())?;
    let active_plugins = super::deploy::plugins(state, &profile).await?;
    let names = active_plugins
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.plugin_name.clone())
        .collect::<Vec<_>>();
    let staging = state.data_dir.join("staging");
    let context = core::DiagContext {
        game_id: profile.game_id.as_str(),
        profile: &profile,
        active_plugins: &names,
        conflict_map: &analysis.conflict_map,
        collision_report: analysis.collision_report.as_ref(),
        store_dir: &store,
        staging_dir: &staging,
    };
    let findings = core::base_diagnostics().run_all(&context);
    let issues = findings
        .iter()
        .map(|d| {
            json!({"severity": format!("{:?}", d.severity), "title": d.title,
        "detail": d.detail, "mod_id": d.affected_mod, "file": d.affected_file})
        })
        .collect::<Vec<_>>();
    let recent = if matches!(input.action, DiagnosticAction::Doctor) {
        let id = profile.id.context("missing profile ID")?;
        let snapshots = state.db().recent_profile_state_snapshots(id, 5).await?;
        let current = doctor::DoctorProfileModSnapshot::from_profile(&profile);
        Some(
            snapshots
                .iter()
                .flat_map(|previous| doctor::diff_profile_snapshots(&current, previous))
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };
    Ok(json!({"profile": profile.name, "diagnostics": issues, "recent_profile_diffs": recent}))
}

fn verify_store(store: &Path, order: &[ModId]) -> Value {
    let mut checked_files = 0_u64;
    let mut missing_mods = Vec::new();
    let mut file_errors = Vec::new();
    for id in order {
        let dir = store.join(id.as_str());
        match dir.try_exists() {
            Ok(false) => {
                missing_mods.push(id);
                continue;
            }
            Err(error) => {
                file_errors.push(json!({"mod_id": id, "path": ".", "error": error.to_string()}));
                continue;
            }
            Ok(true) => {}
        }
        let mut files = match modde_core::fs::walk_files_relative(&dir) {
            Ok(files) => files,
            Err(error) => {
                file_errors.push(json!({"mod_id": id, "path": ".", "error": error.to_string()}));
                continue;
            }
        };
        files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for (relative, path) in files {
            match read_store_file(&path) {
                Ok(()) => checked_files += 1,
                Err(error) => file_errors.push(json!({
                    "mod_id": id, "path": relative, "error": error.to_string()
                })),
            }
        }
    }
    json!({"checked_files": checked_files, "missing_mods": missing_mods, "file_errors": file_errors})
}

fn read_store_file(path: &Path) -> std::io::Result<()> {
    if !path.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "store entry is not a regular file",
        ));
    }
    std::io::copy(&mut std::fs::File::open(path)?, &mut std::io::sink())?;
    Ok(())
}

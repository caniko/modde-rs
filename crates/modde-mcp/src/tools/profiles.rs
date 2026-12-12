use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use modde_core::db::HiddenFile;
use modde_core::installer::{InstallStatus, StagedFile};
use modde_core::lockfile::{self, ExportOptions, ModdeLock};
use modde_core::profile::{ForkOptions, LoadOrderLock, LockReason, Profile, validate_profile_name};
use modde_core::{EnabledMod, PluginEntry};
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ModdeMcpServer, State, ToolResult, dry_run_default, required, respond};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    List,
    Get,
    Create,
    Select,
    Clone,
    Diff,
    Lock,
    Unlock,
    Delete,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProfileInput {
    action: Action,
    game_id: Option<String>,
    profile: Option<String>,
    /// Target profile name for clone or diff.
    target: Option<String>,
    note: Option<String>,
    #[serde(default)]
    unlock_clone: bool,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum LockAction {
    Export,
    Verify,
    Import,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LockInput {
    action: LockAction,
    profile: Option<String>,
    game_id: Option<String>,
    path: Option<PathBuf>,
    #[serde(default)]
    allow_incomplete: bool,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[tool_router(router = profiles_router, vis = "pub(crate)")]
impl ModdeMcpServer {
    #[tool(
        description = "List, get, create, select, clone, diff, lock, unlock or delete profiles. Writes require dry_run=false."
    )]
    async fn profile_manage(&self, Parameters(input): Parameters<ProfileInput>) -> ToolResult {
        respond(profile(&self.state, input).await)
    }

    #[tool(
        description = "Export, verify, or import a portable modde lockfile. Import tracks verified local files, reports missing artifacts, and does not install files or restore executable patcher definitions."
    )]
    async fn lockfile_manage(&self, Parameters(input): Parameters<LockInput>) -> ToolResult {
        respond(lockfile(&self.state, input).await)
    }
}

async fn profile(state: &State, input: ProfileInput) -> Result<Value> {
    let pm = &state.profiles;
    if matches!(input.action, Action::List) {
        let game = match input.game_id {
            Some(id) => Some(state.game_id(Some(id)).await?),
            None => None,
        };
        let rows = state.db().list_profiles(game.as_ref()).await?;
        return Ok(
            json!({"profiles": rows.iter().map(|r| json!({"id": r.id, "name": r.name, "game_id": r.game_id,
            "mod_count": r.mod_count, "source_type": r.source_type})).collect::<Vec<_>>()}),
        );
    }
    let _guard = state
        .mutation(!input.dry_run && !matches!(input.action, Action::Get | Action::Diff))
        .await?;
    if matches!(input.action, Action::Create) {
        let name = required(input.profile, "profile")?;
        let game = state.game_id(input.game_id).await?;
        let profile = new_profile(state, name, game)?;
        let id = if input.dry_run {
            None
        } else {
            Some(pm.create(&profile).await?)
        };
        return Ok(json!({"dry_run": input.dry_run, "profile": profile, "id": id}));
    }
    let mut profile = state.profile(input.game_id, input.profile).await?;
    let id = profile.id.context("profile has no database ID")?;
    match input.action {
        Action::Get => return Ok(json!({"profile": profile, "id": id})),
        Action::Diff => {
            let target = pm
                .load(&required(input.target, "target")?, Some(&profile.game_id))
                .await?;
            return Ok(diff(&profile, &target));
        }
        Action::Select if !input.dry_run => {
            if state.isolated {
                state.db().set_active_profile(&profile.game_id, id).await?;
            } else {
                let context = modde_games::library::context::for_game(
                    &state.settings().await,
                    profile.game_id.as_str(),
                    state.db(),
                )
                .await?;
                context.require_save_management()?;
                let fingerprint = if context.saves.directory.is_some() {
                    pm.active(&context.saves.scope)
                        .await?
                        .map(|current| modde_games::save_fingerprint(&current.profile))
                } else {
                    None
                };
                if let modde_core::ActivateResult::AdoptionRequired { save_count } = context
                    .activate_profile(pm, &profile.name, fingerprint.as_ref())
                    .await?
                {
                    return Ok(json!({
                        "selected": false, "adoption_required": true, "save_count": save_count,
                        "installation_id": context.game.id,
                        "adopt_with": {
                            "tool": "saves_manage",
                            "arguments": {
                                "action": "adopt", "game_id": profile.game_id,
                                "profile": profile.name, "dry_run": true,
                            },
                        },
                    }));
                }
            }
            let mut settings = state.settings.lock().await;
            let (_file_lock, mut next) = super::system::settings_for_patch(state, &settings, true)?;
            next.selected_game = Some(profile.game_id.to_string());
            super::system::save_settings(state, &next)?;
            *settings = next;
        }
        Action::Clone => {
            let target = required(input.target, "target")?;
            validate_profile_name(&target)?;
            let new_id = if input.dry_run {
                None
            } else if state.isolated {
                let mut copy = profile.clone();
                copy.id = None;
                copy.overrides = state
                    .data_dir
                    .join("profiles")
                    .join(&target)
                    .join("overrides");
                copy.name.clone_from(&target);
                if input.unlock_clone {
                    copy.load_order_lock = None;
                    for m in &mut copy.mods {
                        m.lock = None;
                    }
                }
                let new_id = pm.create(&copy).await?;
                state.db().copy_profile_auxiliary_state(id, new_id).await?;
                Some(new_id)
            } else {
                let context = modde_games::library::context::for_game(
                    &state.settings().await,
                    profile.game_id.as_str(),
                    state.db(),
                )
                .await?;
                Some(
                    pm.fork_scoped(
                        &profile.name,
                        &target,
                        &context.saves,
                        ForkOptions {
                            unlock: input.unlock_clone,
                        },
                    )
                    .await?,
                )
            };
            return Ok(
                json!({"dry_run": input.dry_run, "profile": profile.name, "target": target, "id": new_id}),
            );
        }
        Action::Lock | Action::Unlock => {
            if matches!(input.action, Action::Lock) {
                ensure!(
                    profile.load_order_lock.is_none(),
                    "profile is already locked"
                );
                profile.load_order_lock =
                    Some(LoadOrderLock::now(LockReason::Manual { note: input.note }));
            } else {
                profile.load_order_lock = None;
            }
            if !input.dry_run {
                pm.update(&profile).await?;
            }
        }
        Action::Delete if !input.dry_run => {
            pm.delete(&profile.name, Some(&profile.game_id)).await?;
        }
        _ => {}
    }
    Ok(json!({"dry_run": input.dry_run, "profile": profile, "id": id}))
}

fn diff(before: &Profile, after: &Profile) -> Value {
    use std::collections::BTreeMap;
    let old: BTreeMap<_, _> = before
        .mods
        .iter()
        .enumerate()
        .map(|(i, m)| (&m.mod_id, (i, m)))
        .collect();
    let new: BTreeMap<_, _> = after
        .mods
        .iter()
        .enumerate()
        .map(|(i, m)| (&m.mod_id, (i, m)))
        .collect();
    let removed: Vec<_> = old.keys().filter(|id| !new.contains_key(**id)).collect();
    let added: Vec<_> = new.keys().filter(|id| !old.contains_key(**id)).collect();
    let changed: Vec<_> = new.iter().filter_map(|(id, (index, m))| {
        let (old_index, old_mod) = old.get(id)?;
        let (old_mod, new_mod) = (json!(old_mod), json!(m));
        (old_index != index || old_mod != new_mod).then(|| json!({"mod_id": id, "old_priority": old_index, "priority": index, "before": old_mod, "after": new_mod}))
    }).collect();
    json!({"before": before.name, "after": after.name, "added": added, "removed": removed, "changed": changed,
        "old_lock": before.load_order_lock, "lock": after.load_order_lock})
}

pub(super) fn new_profile(
    state: &State,
    name: String,
    game_id: modde_core::GameId,
) -> Result<Profile> {
    validate_profile_name(&name)?;
    let overrides = state
        .data_dir
        .join("profiles")
        .join(&name)
        .join("overrides");
    Ok(Profile {
        id: None,
        name,
        game_id,
        source: Default::default(),
        mods: Vec::new(),
        overrides,
        load_order_rules: Default::default(),
        load_order_lock: None,
    })
}

async fn lockfile(state: &State, input: LockInput) -> Result<Value> {
    let _guard = state
        .mutation(!input.dry_run && !matches!(input.action, LockAction::Verify))
        .await?;
    if matches!(input.action, LockAction::Export) {
        let profile = state.profile(input.game_id, input.profile).await?;
        let lock = lockfile::export_profile_lock_at(
            state.db(),
            &profile,
            ExportOptions {
                allow_incomplete: input.allow_incomplete,
            },
            &state.data_dir,
        )
        .await?;
        if !input.dry_run
            && let Some(path) = &input.path
        {
            tokio::fs::write(path, lockfile::to_pretty_json(&lock)?).await?;
        }
        return Ok(json!({"dry_run": input.dry_run, "lock": lock}));
    }
    let path = required(input.path, "path")?;
    let lock: ModdeLock = lockfile::from_json(&tokio::fs::read_to_string(path).await?)?;
    lockfile::validate_lock(&lock)?;
    if let Some(game) = input.game_id {
        ensure!(game == lock.payload.profile.game_id, "lock game mismatch");
    }
    if matches!(input.action, LockAction::Verify) {
        if let Some(profile) = input.profile {
            ensure!(
                profile == lock.payload.profile.name,
                "lock profile mismatch"
            );
        }
        let report = lockfile::verify_lock_against_disk_at(&lock, &state.data_dir).await?;
        return Ok(
            json!({"signature_count": report.signature_count, "checked_files": report.checked_files, "warnings": report.warnings}),
        );
    }
    lockfile::verify_signatures(&lock)?;
    let mut profile = new_profile(
        state,
        input
            .profile
            .unwrap_or_else(|| lock.payload.profile.name.clone()),
        modde_core::GameId::from(lock.payload.profile.game_id.as_str()),
    )?;
    profile.source = lock.payload.profile.source;
    profile.load_order_lock = lock.payload.profile.load_order_lock;
    let mut mods = lock.payload.mods;
    mods.sort_by_key(|m| m.order);
    profile.mods.reserve(mods.len());
    let mut installed = Vec::new();
    let mut missing_artifacts = Vec::new();
    let mut untracked_mods = Vec::new();
    for mut m in mods {
        let missing = lockfile::missing_store_files(&m, &state.data_dir).await?;
        let install_status = if m.files.is_empty() {
            untracked_mods.push(m.mod_id.clone());
            None
        } else if missing.is_empty() {
            if !input.dry_run {
                let files = std::mem::take(&mut m.files)
                    .into_iter()
                    .map(|file| StagedFile {
                        rel_path: file.rel_path,
                        origin_rel_path: file.origin_rel_path,
                        size: file.size,
                        merge_group: file.merge_group,
                    })
                    .collect();
                installed.push((m.mod_id.clone(), files));
            }
            Some(InstallStatus::Installed)
        } else {
            // Partial manifests would make the mod look reproducible on export.
            missing_artifacts.push(json!({"mod_id": m.mod_id, "files": missing}));
            None
        };
        profile.mods.push(EnabledMod {
            mod_id: m.mod_id,
            display_name: m.display_name,
            enabled: m.enabled,
            version: m.version,
            fomod_config: m.fomod_config,
            nexus_mod_id: m.nexus.as_ref().map(|n| n.mod_id.into()),
            nexus_file_id: m.nexus.as_ref().map(|n| n.file_id.into()),
            nexus_game_domain: m.nexus.map(|n| n.game_domain),
            installed_timestamp: None,
            category_id: None,
            notes: None,
            tags: Vec::new(),
            lock: None,
            install_method: m.install_method,
            source_archive_hash: m.source_archive_hash,
            install_status,
        });
    }
    let id = if input.dry_run {
        None
    } else {
        let hidden = lock
            .payload
            .hidden_files
            .into_iter()
            .map(|file| HiddenFile {
                mod_id: file.mod_id,
                rel_path: file.rel_path,
            })
            .collect::<Vec<_>>();
        let plugins = lock
            .payload
            .plugin_order
            .into_iter()
            .map(|plugin| PluginEntry {
                plugin_name: plugin.plugin_name,
                sort_index: plugin.sort_index,
                enabled: plugin.enabled,
            })
            .collect::<Vec<_>>();
        Some(
            state
                .db()
                .create_profile_with_metadata(&profile, &installed, &hidden, &plugins)
                .await?,
        )
    };
    // Embedded signatures establish integrity, not trust in executable definitions.
    let omitted_patchers: Vec<_> = lock
        .payload
        .patchers
        .iter()
        .map(|stage| &stage.name)
        .collect();
    Ok(
        json!({"dry_run": input.dry_run, "profile": profile, "id": id, "reproducible": lock.payload.reproducible, "incomplete_reasons": lock.payload.incomplete_reasons, "omitted_patchers": omitted_patchers, "missing_artifacts": missing_artifacts, "untracked_mods": untracked_mods}),
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use modde_core::hash;
    use modde_core::installer::InstallMethod;
    use modde_core::lockfile::{
        HiddenFileLock, LockedFile, LockedMod, NexusProvenance, PluginEntryLock,
    };
    use modde_core::settings::AppSettings;

    const GAME: &str = "cyberpunk2077";
    const MOD: &str = "fixture";
    const FILE: &str = "archive/pc/mod/main.archive";
    const DATA: &[u8] = b"fixture file";

    struct Fixture {
        root: tempfile::TempDir,
        server: ModdeMcpServer,
        lock: ModdeLock,
        store_file: PathBuf,
    }

    impl Fixture {
        async fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let server =
                ModdeMcpServer::with_settings(AppSettings::default(), root.path().join("modde.db"))
                    .await
                    .unwrap();
            let source = new_profile(&server.state, "source".into(), GAME.into()).unwrap();
            server.state.profiles.create(&source).await.unwrap();
            let exported = super::lockfile(&server.state, export("source"))
                .await
                .unwrap();
            let mut lock: ModdeLock = serde_json::from_value(exported["lock"].clone()).unwrap();
            let store_file = root.path().join("store").join(MOD).join(FILE);
            fs::create_dir_all(store_file.parent().unwrap()).unwrap();
            fs::write(&store_file, DATA).unwrap();
            lock.payload.profile.mod_order.push(MOD.into());
            lock.payload.mods.push(LockedMod {
                order: 0,
                mod_id: MOD.into(),
                display_name: Some("Fixture".into()),
                enabled: true,
                version: None,
                nexus: Some(NexusProvenance {
                    game_domain: GAME.into(),
                    mod_id: 7,
                    file_id: 11,
                }),
                source_archive_hash: Some("feedfacefeedface".into()),
                install_method: Some(InstallMethod::BareExtract),
                fomod_config: None,
                files: vec![LockedFile {
                    rel_path: FILE.into(),
                    origin_rel_path: format!("wrapper/{FILE}"),
                    size: DATA.len() as u64,
                    sha256: hash::sha256_hex(DATA),
                    xxh64: format!("{:016x}", hash::hash_file_xxh64(&store_file).await.unwrap()),
                    xxh3: format!(
                        "{:016x}",
                        hash::hash_file_xxhash(&store_file).await.unwrap()
                    ),
                    merge_group: Some("scripts".into()),
                }],
            });
            lock.payload.hidden_files.push(HiddenFileLock {
                mod_id: MOD.into(),
                rel_path: FILE.into(),
            });
            lock.payload.plugin_order.push(PluginEntryLock {
                plugin_name: "fixture.esp".into(),
                sort_index: 0,
                enabled: true,
            });
            Self {
                root,
                server,
                lock,
                store_file,
            }
        }

        fn add_missing_file(&mut self) {
            let files = &mut self.lock.payload.mods[0].files;
            let mut missing = files[0].clone();
            missing.rel_path = "absent.archive".into();
            files.insert(0, missing);
        }

        async fn import(&self, dry_run: bool) -> Result<Value> {
            let mut lock = self.lock.clone();
            let (secret, _) = lockfile::generate_keypair().unwrap();
            let key =
                lockfile::signing_key_from_secret_file(&lockfile::to_pretty_json(&secret).unwrap())
                    .unwrap();
            lockfile::sign_lock(&mut lock, &key).unwrap();
            self.import_lock(&lock, dry_run).await
        }

        async fn import_lock(&self, lock: &ModdeLock, dry_run: bool) -> Result<Value> {
            let path = self.root.path().join("portable.lock");
            fs::write(&path, lockfile::to_pretty_json(lock).unwrap()).unwrap();
            super::lockfile(
                &self.server.state,
                LockInput {
                    action: LockAction::Import,
                    profile: Some("imported".into()),
                    game_id: Some(GAME.into()),
                    path: Some(path),
                    allow_incomplete: false,
                    dry_run,
                },
            )
            .await
        }

        async fn assert_not_published(&self) {
            let db = self.server.state.db();
            assert!(matches!(
                db.load_profile("imported", &GAME.into()).await,
                Err(modde_core::CoreError::ProfileNotFound(_))
            ));
        }
    }

    fn export(profile: &str) -> LockInput {
        LockInput {
            action: LockAction::Export,
            profile: Some(profile.into()),
            game_id: Some(GAME.into()),
            path: None,
            allow_incomplete: false,
            dry_run: true,
        }
    }

    #[tokio::test]
    async fn lockfile_import_reexports_verified_manifest() {
        let fixture = Fixture::new().await;
        fixture.import(true).await.unwrap();
        fixture.assert_not_published().await;
        fixture.import(false).await.unwrap();
        let result = super::lockfile(&fixture.server.state, export("imported"))
            .await
            .unwrap();
        let reexport: ModdeLock = serde_json::from_value(result["lock"].clone()).unwrap();
        assert!(reexport.payload.reproducible);
        assert_eq!(reexport.payload.mods, fixture.lock.payload.mods);
        assert_eq!(
            reexport.payload.hidden_files,
            fixture.lock.payload.hidden_files
        );
        assert_eq!(
            reexport.payload.plugin_order,
            fixture.lock.payload.plugin_order
        );
        assert_eq!(fs::read(&fixture.store_file).unwrap(), DATA);
    }

    #[tokio::test]
    async fn lockfile_import_reports_missing_without_tracking_partial_manifest() {
        let mut fixture = Fixture::new().await;
        fixture.add_missing_file();
        let report = fixture.import(false).await.unwrap();
        assert_eq!(
            report["missing_artifacts"],
            json!([{"mod_id": MOD, "files": ["absent.archive"]}])
        );
        let id = report["id"].as_i64().unwrap();
        let db = fixture.server.state.db();
        assert_eq!(
            db.installed_files_for_profile(id).await.unwrap(),
            Vec::<(String, StagedFile)>::new()
        );
        assert_eq!(
            db.load_profile_by_id(id).await.unwrap().mods[0].install_status,
            None
        );
        assert!(
            super::lockfile(&fixture.server.state, export("imported"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn lockfile_import_rejects_tampering_even_with_missing_files() {
        let mut fixture = Fixture::new().await;
        fixture.add_missing_file();
        fs::write(&fixture.store_file, b"changed file").unwrap();
        for dry_run in [true, false] {
            let error = fixture.import(dry_run).await.unwrap_err();
            assert!(matches!(
                error.downcast_ref(),
                Some(modde_core::CoreError::HashMismatch { .. })
            ));
            fixture.assert_not_published().await;
        }
    }

    #[tokio::test]
    async fn lockfile_import_rejects_parent_escape() {
        let mut fixture = Fixture::new().await;
        fixture.lock.payload.mods[0].files[0].rel_path = "../outside.archive".into();
        let error = fixture.import_lock(&fixture.lock, false).await.unwrap_err();
        assert!(error.to_string().contains("invalid relative path"));
        fixture.assert_not_published().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn lockfile_import_rejects_symlink_to_matching_file_outside_store() {
        let fixture = Fixture::new().await;
        let outside = fixture.root.path().join("outside.archive");
        fs::rename(&fixture.store_file, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &fixture.store_file).unwrap();
        let error = fixture.import(false).await.unwrap_err();
        assert!(error.to_string().contains("without symlinks"));
        fixture.assert_not_published().await;
    }
}

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use modde_core::installer::InstallMethod;
use modde_core::library::LibraryPreferences;
use modde_core::{
    GameId, Profile, ProfileSource, diagnostics, hot_deploy, resolver, stock::StockGameManager,
    vfs::SymlinkFarm,
};
use modde_games::library::{self, LibraryGame, Store};
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ModdeMcpServer, State, ToolResult, dry_run_default, respond};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    Preview,
    Deploy,
    HotDeploy,
    Rollback,
    Purge,
    Verify,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeployInput {
    action: Action,
    game_id: Option<String>,
    profile: Option<String>,
    game_dir: Option<PathBuf>,
    prefix: Option<PathBuf>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum StockAction {
    Status,
    Snapshot,
    Verify,
    Restore,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StockInput {
    action: StockAction,
    game_id: Option<String>,
    game_dir: Option<PathBuf>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ConflictAction {
    Scan,
    Collisions,
    Plugins,
    LootSort,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConflictInput {
    action: ConflictAction,
    game_id: Option<String>,
    profile: Option<String>,
    game_dir: Option<PathBuf>,
    masterlist: Option<PathBuf>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum PatcherAction {
    List,
    Status,
    Run,
    Restore,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PatcherInput {
    action: PatcherAction,
    game_id: Option<String>,
    profile: Option<String>,
    game_dir: Option<PathBuf>,
    prefix: Option<PathBuf>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[tool_router(router = deploy_router, vis = "pub(crate)")]
impl ModdeMcpServer {
    #[tool(
        description = "Preview, deploy, hot-deploy, roll back, purge or verify profile files. Verify checks staging and live links. Deploy and rollback run enabled local patchers. Writes default to dry-run."
    )]
    async fn deploy_manage(&self, Parameters(input): Parameters<DeployInput>) -> ToolResult {
        respond(deploy(&self.state, input).await)
    }

    #[tool(
        description = "Check, snapshot, verify or restore stock game files. Restore does not remove extra files."
    )]
    async fn stock_manage(&self, Parameters(input): Parameters<StockInput>) -> ToolResult {
        respond(stock(&self.state, input).await)
    }

    #[tool(
        description = "Scan installed mods, analyze collisions, inspect plugins or apply cached LOOT masterlist rules."
    )]
    async fn conflicts_analyze(&self, Parameters(input): Parameters<ConflictInput>) -> ToolResult {
        respond(conflicts(&self.state, input).await)
    }

    #[tool(
        description = "List configured patcher stages, inspect tracked outputs, run the enabled pipeline, or restore generated outputs."
    )]
    async fn patcher_manage(&self, Parameters(input): Parameters<PatcherInput>) -> ToolResult {
        respond(patcher(&self.state, input).await)
    }
}

pub(super) async fn hidden(state: &State, profile: &Profile) -> Result<HashSet<(String, String)>> {
    Ok(state
        .db()
        .list_hidden_files(profile.id.context("missing profile ID")?)
        .await?
        .into_iter()
        .map(|f| (f.mod_id, f.rel_path))
        .collect())
}

pub(super) fn check_mod_ids(profile: &Profile) -> Result<()> {
    ensure!(
        profile
            .mods
            .iter()
            .all(|m| modde_core::fs::safe_file_name(&m.mod_id) == Some(m.mod_id.as_str())),
        "unsafe mod ID in profile"
    );
    Ok(())
}

async fn deploy_installation(
    state: &State,
    game_id: &GameId,
    game_dir: Option<PathBuf>,
    prefix: Option<PathBuf>,
) -> Result<(PathBuf, Option<PathBuf>)> {
    if prefix.is_some() {
        return Ok((state.game_dir(game_id, game_dir).await?, prefix));
    }

    let settings = state.settings().await;
    if game_dir.is_none() && !state.isolated {
        let context = library::context::for_game(&settings, game_id.as_str(), state.db()).await?;
        let install = state.game_dir(game_id, context.game.install_path).await?;
        return Ok((install, context.prefix));
    }

    let install = state.game_dir(game_id, game_dir).await?;
    let game = if state.isolated {
        // Explicit-database servers see only their own configured installations.
        settings
            .game_path(game_id)
            .filter(|path| modde_core::library::normalized_path(path) == install)
            .map(|path| {
                LibraryGame::new(
                    Store::Local,
                    game_id.to_string(),
                    game_id.to_string(),
                    Some(path.clone()),
                )
            })
    } else {
        library::catalogue(&settings)?
            .games
            .into_iter()
            .find(|game| {
                game.game_id.as_deref() == Some(game_id.as_str())
                    && game.install_path.as_deref() == Some(install.as_path())
            })
    };
    let prefix = if let Some(game) = game {
        let preferences = LibraryPreferences::load_at(&state.data_dir.join("library.json"))?;
        library::context::installation_prefix(&game, &preferences.launch_for(&game.id))?
    } else {
        None
    };
    Ok((install, prefix))
}

async fn deploy(state: &State, input: DeployInput) -> Result<Value> {
    let write = !input.dry_run && !matches!(input.action, Action::Verify | Action::Preview);
    let _guard = state.mutation(write).await?;
    let profile = state.profile(input.game_id, input.profile).await?;
    modde_core::profile::validate_profile_name(&profile.name)?;
    check_mod_ids(&profile)?;
    let plugin =
        modde_games::resolve_game_plugin(profile.game_id.as_str()).context("unsupported game")?;
    let (install, prefix) =
        deploy_installation(state, &profile.game_id, input.game_dir, input.prefix).await?;
    let prefix = prefix
        .map(|path| std::path::absolute(path).map(|p| modde_core::library::normalized_path(&p)))
        .transpose()?;
    let prefix = prefix.as_deref();
    let target = plugin.mod_root_at(&install, prefix)?;
    let profiles = state.data_dir.join("profiles");
    let update_patchers = matches!(input.action, Action::Deploy)
        || matches!(input.action, Action::Rollback)
            && !matches!(&profile.source, ProfileSource::Wabbajack { .. });
    let run_patchers = if write && update_patchers {
        let enabled =
            modde_games::patcher::validated_enabled_stages(&state.profiles, &profile, plugin)
                .await?;
        let has_patcher_state = !enabled.is_empty()
            || !state
                .db()
                .list_all_patcher_stage_outputs(profile.id.context("missing profile ID")?)
                .await?
                .is_empty();
        if has_patcher_state {
            state.production_paths()?;
        }
        has_patcher_state
    } else {
        false
    };
    let refresh_patchers = async || -> Result<()> {
        if run_patchers {
            modde_games::patcher::run_enabled_pipeline(
                &state.profiles,
                &profile,
                plugin,
                &install,
                prefix,
            )
            .await
            .context("patcher pipeline failed")?;
        }
        Ok(())
    };
    let other_patchers = async || {
        if state.isolated {
            Ok(Vec::new())
        } else {
            modde_games::patcher::other_profile_output_links(&state.profiles, &profile, &target)
                .await
        }
    };
    if let ProfileSource::Wabbajack { manifest_hash } = &profile.source {
        let package_staging = state.data_dir.join("staging").join(&profile.name);
        if matches!(input.action, Action::Verify) {
            let drift = modde_sources::wabbajack::runner::verify_wabbajack_deployment(
                &state.data_dir.join("staging"),
                &install,
                &profile.game_id,
                &profile.name,
                manifest_hash,
            )
            .await?;
            return Ok(json!({"profile": profile.name, "deployment": drift}));
        }
        ensure!(
            matches!(input.action, Action::Deploy | Action::Preview),
            "use Wabbajack install/update to change tracked Wabbajack deployments"
        );
        let stale_patchers: LinkMap = other_patchers().await?.into_iter().collect();
        let steam_launch_options = if write {
            remove_owned_links(&stale_patchers)?;
            let deployed_staging = modde_sources::wabbajack::runner::deploy_mo2_to_game(
                &package_staging,
                &install,
                false,
            )
            .await?;
            plugin
                .post_deploy_at(&install, prefix)
                .context("post-deployment hook failed after Wabbajack deploy")?;
            let steam_launch_options =
                configure_launcher_for_deploy(state, &profile, &install, &deployed_staging).await?;
            refresh_patchers().await?;
            steam_launch_options
        } else {
            None
        };
        return Ok(
            json!({"dry_run": !write, "profile": profile.name, "staging": package_staging,
                "destination": install, "steam_launch_options": steam_launch_options,
                "replaced_links": stale_patchers.keys().collect::<Vec<_>>()}),
        );
    }
    let scope = modde_core::library::installation_id(
        &prefix.map_or_else(
            || profile.game_id.to_string(),
            |path| modde_core::library::installation_id(profile.game_id.as_str(), path),
        ),
        &install,
    );
    let legacy_dir = profiles.join(&profile.name);
    let scoped = Path::new("deployments").join(scope);
    let dir = legacy_dir.join(&scoped);
    let staging = dir.join("staging");
    let backup = dir.join("staging.bak");
    let legacy_staging = legacy_dir.join("staging");
    let alternate_state = dir.join("alternate-targets.json");
    let alternate_backup = dir.join("alternate-targets.bak.json");
    let store = state.data_dir.join("store");
    let mut normal = BTreeMap::new();
    managed_links(&target, &profiles, &scoped, &mut normal)?;
    // These plugins also project staging entries outside their mod directory.
    if matches!(plugin.game_id(), "death-stranding-dc" | "witcher3") && target != install {
        managed_links(&install, &profiles, &scoped, &mut normal)?;
    }
    let alternate_roots: Vec<_> = plugin
        .deploy_targets()
        .iter()
        .filter_map(|target| plugin.resolve_deploy_target_at(target.id, &install, prefix))
        .map(|path| modde_core::library::normalized_path(&path))
        .collect();
    let (live_alternate, selected_alternate, legacy_alternate) =
        alternate_ownership(&profiles, &scoped, &legacy_dir, &alternate_roots, &store)?;
    let legacy_live = !legacy_alternate.is_empty()
        || normal
            .values()
            .any(|source| source.starts_with(&legacy_staging));
    if matches!(input.action, Action::Purge) {
        normal.retain(|_, source| {
            source.starts_with(&staging) || source.starts_with(&legacy_staging)
        });
        if !state.isolated {
            normal.extend(
                modde_games::patcher::owned_output_links(state.db(), &profile, &target).await?,
            );
        }
        if write {
            remove_owned_links(&normal)?;
            remove_owned_links(&selected_alternate)?;
        }
        let paths: Vec<_> = normal.keys().chain(selected_alternate.keys()).collect();
        return Ok(json!({"dry_run": !write, "links": paths}));
    }
    if matches!(input.action, Action::Rollback) {
        let legacy = !staging.is_dir() && legacy_live;
        let previous = if legacy {
            legacy_dir.join("staging.bak")
        } else {
            backup.clone()
        };
        ensure!(previous.is_dir(), "no previous staging generation");
        let receipt = if legacy {
            legacy_dir.join("alternate-targets.bak.json")
        } else {
            alternate_backup.clone()
        };
        let restored: LinkMap = read_alternate_state(&receipt, &store)?
            .into_iter()
            .filter_map(|(dest, source)| {
                Some((alternate_destination(&dest, &alternate_roots)?, source))
            })
            .collect();
        check_alternate_destinations(&restored, &live_alternate, &store)?;
        normal.extend(other_patchers().await?);
        if !state.isolated {
            normal.extend(
                modde_games::patcher::owned_output_links(state.db(), &profile, &target).await?,
            );
        }
        let steam_launch_options = if write {
            std::fs::create_dir_all(&dir)?;
            let scratch = tempfile::tempdir_in(&dir)?;
            if legacy {
                SymlinkFarm::from_links(staging.clone(), read_farm(&previous)?)
                    .materialize()
                    .await?;
            } else {
                if staging.is_dir() {
                    std::fs::rename(&staging, scratch.path().join("staging"))?;
                }
                std::fs::rename(&backup, &staging)?;
            }
            remove_owned_links(&normal)?;
            plugin.deploy_to_install_at(&staging, &install, prefix)?;
            restore_alternate_links(&live_alternate, &restored, &store, &alternate_state).await?;
            if alternate_backup.try_exists()? {
                std::fs::remove_file(&alternate_backup)?;
            }
            plugin
                .post_deploy_at(&install, prefix)
                .context("post-deployment hook failed after restoring the previous generation")?;
            let steam_launch_options =
                configure_launcher_for_deploy(state, &profile, &install, &staging).await?;
            if let Err(error) = refresh_patchers().await {
                // A failed pipeline can reproject its backup from the newer generation.
                let cleanup = async {
                    let stale =
                        modde_games::patcher::owned_output_links(state.db(), &profile, &target)
                            .await?;
                    remove_owned_links(&stale.into_iter().collect())
                };
                cleanup
                    .await
                    .with_context(|| format!("{error:#}; could not remove stale patcher links"))?;
                return Err(error);
            }
            steam_launch_options
        } else {
            None
        };
        return Ok(
            json!({"dry_run": !write, "staging": staging, "backup": previous,
            "replaced_links": replaced_links(&normal, &live_alternate, &restored),
            "steam_launch_options": steam_launch_options}),
        );
    }
    let active_staging = if !staging.is_dir() && legacy_live {
        &legacy_staging
    } else {
        &staging
    };
    let old = read_farm(active_staging)?;
    let order = resolver::resolve(&profile)?;
    let mut files = HashMap::new();
    let mut missing = Vec::new();
    let mut alternate = BTreeMap::new();
    let hidden = hidden(state, &profile).await?;
    for id in &order.order {
        let dir = store.join(id.as_str());
        if dir.is_dir() {
            let contents = modde_core::fs::walk_files_relative(&dir)?;
            let entry = profile
                .mods
                .iter()
                .find(|m| m.mod_id == id.as_str())
                .context("resolved mod does not belong to profile")?;
            if let Some(InstallMethod::UserConfigOverlay { target_id }) = &entry.install_method {
                let root = plugin
                    .resolve_deploy_target_at(target_id, &install, prefix)
                    .with_context(|| format!("cannot resolve deploy target {target_id}"))?;
                for (relative, source) in contents {
                    if !hidden.contains(&(id.to_string(), relative.clone())) {
                        let dest = modde_core::fs::case_match_path(&root, Path::new(&relative))?;
                        let dest = alternate_destination(&dest, &alternate_roots).context(
                            "alternate target escapes the installation's deployment roots",
                        )?;
                        alternate.insert(dest, source);
                    }
                }
            } else {
                files.insert(id.clone(), contents);
            }
        } else {
            missing.push(id);
        }
    }
    let overrides = modde_core::fs::walk_files_relative(&profile.overrides)?;
    let farm = SymlinkFarm::build(
        &profile.name,
        &order,
        &files,
        Some(&overrides),
        Some(&hidden),
    )?;
    let farm = SymlinkFarm::from_links(staging.clone(), farm.links);
    let patch = hot_deploy::plan_patch(&old, &farm.links);
    if matches!(input.action, Action::Verify) {
        let unreadable = farm
            .links
            .iter()
            .filter(|(_, file)| !file.is_file())
            .map(|(name, _)| name)
            .collect::<Vec<_>>();
        let missing_live_links = check_live_projection(
            plugin.game_id(),
            &install,
            &target,
            active_staging,
            &farm.links,
            &mut normal,
        );
        return Ok(
            json!({"profile": profile.name, "missing_mods": missing, "unreadable_files": unreadable,
            "staging_matches": patch.is_empty(),
            "live_matches": missing_live_links.is_empty() && normal.is_empty(),
            "missing_live_links": missing_live_links, "unexpected_live_links": normal.keys().collect::<Vec<_>>(),
            "alternate_targets_match": alternate.iter().all(|(dest, source)| std::fs::read_link(dest).is_ok_and(|link| link == *source)),
            "file_count": farm.links.len() + alternate.len()}),
        );
    }
    if matches!(input.action, Action::HotDeploy) {
        ensure!(
            alternate.is_empty() && live_alternate.is_empty(),
            "alternate-root mods require a normal deploy"
        );
        ensure!(
            plugin.hot_deploy_capability().is_supported(),
            "game does not support hot deploy"
        );
        ensure!(
            prefix.is_none() || target == plugin.mod_root(&install)?,
            "hot deploy cannot target a custom Wine prefix; use a normal deploy"
        );
        ensure!(
            staging.is_dir()
                && (!normal.is_empty() || old.is_empty())
                && normal.values().all(|source| source.starts_with(&staging)),
            "hot deploy requires a live generation of this profile; use a normal deploy"
        );
        let classifier = modde_games::resolve_collision_classifier(profile.game_id.as_str())
            .context("game has no collision classifier")?;
        hot_deploy::ensure_cosmetic_patch(&patch, classifier.as_ref())?;
    }
    let normal_deploy = matches!(input.action, Action::Deploy | Action::Preview);
    let replaced = if normal_deploy {
        check_alternate_destinations(&alternate, &live_alternate, &store)?;
        normal.extend(other_patchers().await?);
        replaced_links(&normal, &live_alternate, &alternate)
    } else {
        Vec::new()
    };
    let changes = patch
        .changes
        .iter()
        .map(|c| json!({"path": c.rel_path, "before": c.before, "after": c.after}))
        .collect::<Vec<_>>();
    let mut steam_launch_options = None;
    if write {
        ensure!(missing.is_empty(), "missing mod artifacts: {missing:?}");
        if matches!(input.action, Action::HotDeploy) {
            plugin.apply_hot_deploy_patch(&patch, &staging, &install)?;
        } else {
            // Prepare a new generation before replacing the one live links reference.
            std::fs::create_dir_all(&dir)?;
            let scratch = tempfile::tempdir_in(&dir)?;
            let generation = scratch.path().join("staging");
            let farm = SymlinkFarm::from_links(generation.clone(), farm.links)
                .materialize()
                .await?;
            if backup.exists() {
                std::fs::remove_dir_all(&backup)?;
            }
            if staging.exists() {
                let previous = read_alternate_state(&alternate_state, &store)?;
                std::fs::rename(&staging, &backup)?;
                modde_core::library::atomic_json(&alternate_backup, &previous)?;
            } else if legacy_live && legacy_staging.is_dir() {
                // Copy the legacy farm without moving it: it may be live at another install.
                SymlinkFarm::from_links(backup.clone(), old)
                    .materialize()
                    .await?;
                modde_core::library::atomic_json(&alternate_backup, &legacy_alternate)?;
            } else if alternate_backup.try_exists()? {
                std::fs::remove_file(&alternate_backup)?;
            }
            std::fs::rename(&farm.staging_dir, &staging)?;
            remove_owned_links(&normal)?;
            plugin.deploy_to_install_at(&staging, &install, prefix)?;
            restore_alternate_links(&live_alternate, &alternate, &store, &alternate_state).await?;
            plugin.post_deploy_at(&install, prefix)?;
            steam_launch_options =
                configure_launcher_for_deploy(state, &profile, &install, &staging).await?;
        }
        refresh_patchers().await?;
    }
    Ok(
        json!({"dry_run": !write, "profile": profile.name, "target": target, "staging": staging,
        "changes": changes, "alternate_targets": alternate, "missing_mods": missing,
        "replaced_links": replaced, "steam_launch_options": steam_launch_options}),
    )
}

async fn configure_launcher_for_deploy(
    state: &State,
    profile: &Profile,
    install: &Path,
    staging: &Path,
) -> Result<Option<String>> {
    let launcher = modde_sources::wabbajack::runner::configure_wine_overrides(
        &profile.game_id,
        install,
        staging,
        Some(state.db()),
    )
    .await?;
    Ok(match launcher.wine_overrides {
        Some(modde_games::launcher::WineOverrideReport::SteamInstruction { override_value }) => {
            Some(format!("WINEDLLOVERRIDES=\"{override_value}\" %command%"))
        }
        _ => None,
    })
}

fn alternate_link(dest: &Path, store: &Path) -> Result<Option<PathBuf>> {
    match std::fs::read_link(dest) {
        Ok(link)
            if link.strip_prefix(store).is_ok_and(|relative| {
                relative.components().count() >= 2
                    && relative
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
            }) =>
        {
            Ok(Some(link))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => anyhow::bail!(
            "refusing to overwrite an unowned alternate target: {}",
            dest.display()
        ),
    }
}

async fn install_alternate_link(
    dest: &Path,
    source: &Path,
    store: &Path,
    expected: Option<&PathBuf>,
) -> Result<()> {
    let previous = checked_alternate_link(dest, store, expected)?;
    if previous.as_deref() == Some(source) {
        return Ok(());
    }
    let parent = dest.parent().context("missing alternate target parent")?;
    std::fs::create_dir_all(parent)?;
    if previous.is_none() {
        // Creating a symlink directly is already atomic and refuses an occupied name.
        modde_core::fs::symlink_async(source, dest).await?;
    } else {
        let scratch = tempfile::tempdir_in(parent)?;
        let link = scratch.path().join("link");
        modde_core::fs::symlink_async(source, &link).await?;
        ensure!(
            alternate_link(dest, store)? == previous,
            "alternate target changed: {}",
            dest.display()
        );
        std::fs::rename(link, dest)?;
    }
    Ok(())
}

fn read_alternate_state(path: &Path, store: &Path) -> Result<BTreeMap<PathBuf, PathBuf>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Links(BTreeMap<PathBuf, PathBuf>),
        Destinations(Vec<PathBuf>),
    }

    match std::fs::read(path) {
        Ok(data) => match serde_json::from_slice(&data)
            .with_context(|| format!("invalid alternate-target state {}", path.display()))?
        {
            Saved::Links(links) => Ok(links),
            // Older deployments recorded only destinations. Recover their links
            // while that generation is still live.
            Saved::Destinations(destinations) => Ok(destinations
                .into_iter()
                .filter_map(|dest| {
                    let source = alternate_link(&dest, store).ok().flatten()?;
                    Some((dest, source))
                })
                .collect()),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

async fn restore_alternate_links(
    previous: &BTreeMap<PathBuf, PathBuf>,
    restored: &BTreeMap<PathBuf, PathBuf>,
    store: &Path,
    state: &Path,
) -> Result<()> {
    for (dest, source) in restored {
        install_alternate_link(dest, source, store, previous.get(dest)).await?;
    }
    remove_stale_alternate_links(previous, restored, store)?;
    modde_core::library::atomic_json(state, restored)?;
    Ok(())
}

/// Remove owned alternate-target links that the new deployment no longer uses.
fn remove_stale_alternate_links(
    previous: &BTreeMap<PathBuf, PathBuf>,
    current: &BTreeMap<PathBuf, PathBuf>,
    store: &Path,
) -> Result<()> {
    for (dest, source) in previous {
        if !current.contains_key(dest)
            && alternate_link(dest, store).is_ok_and(|link| link.as_ref() == Some(source))
        {
            std::fs::remove_file(dest)?;
        }
    }
    Ok(())
}

type LinkMap = BTreeMap<PathBuf, PathBuf>;

/// Retire matching entries from the observed map, leaving unexpected links behind.
fn check_live_projection(
    game_id: &str,
    install: &Path,
    target: &Path,
    staging: &Path,
    files: &HashMap<String, PathBuf>,
    observed: &mut LinkMap,
) -> Vec<PathBuf> {
    let top_level = game_id == "cyberpunk2077";
    let mut remaining: HashSet<&Path> = files
        .keys()
        .map(|path| Path::new(path))
        .filter_map(|path| {
            if top_level {
                path.iter().next().map(Path::new)
            } else {
                Some(path)
            }
        })
        .collect();
    let install = modde_core::library::normalized_path(install);
    let target = modde_core::library::normalized_path(target);
    // Match multi-root and directory-link projection, not the staging tree layout.
    let base = if game_id == "witcher3"
        && remaining.iter().any(|path| {
            ["mods", "dlc", "bin", "content"]
                .iter()
                .any(|root| path.starts_with(root))
        }) {
        &install
    } else {
        &target
    };
    let destination = |relative: &Path| {
        if game_id == "death-stranding-dc"
            && let Ok(overlay) = relative.strip_prefix("__dll_overlay__")
            && !overlay.as_os_str().is_empty()
        {
            return install.join(overlay);
        }
        base.join(relative)
    };
    observed.retain(|live, source| {
        let Ok(relative) = source.strip_prefix(staging) else {
            return true;
        };
        if !remaining.contains(relative) {
            return true;
        }
        let expected = destination(relative);
        let matches = if top_level {
            live == &expected
        } else {
            live.as_os_str().eq_ignore_ascii_case(expected.as_os_str())
        };
        if matches {
            remaining.remove(relative);
        }
        !matches
    });
    let mut missing: Vec<_> = remaining.into_iter().map(destination).collect();
    missing.sort_unstable();
    missing
}

fn managed_links(root: &Path, profiles: &Path, scoped: &Path, found: &mut LinkMap) -> Result<()> {
    let root = modde_core::library::normalized_path(root);
    let scoped_staging = scoped.join("staging");
    fn recurse(
        root: &Path,
        profiles: &Path,
        scoped_staging: &Path,
        found: &mut LinkMap,
    ) -> Result<()> {
        if !root.is_dir() || root.starts_with(profiles) {
            return Ok(());
        }
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_symlink() {
                let source = std::fs::read_link(&path)?;
                let Ok(relative) = source.strip_prefix(profiles) else {
                    continue;
                };
                let mut parts = relative.components();
                let Some(std::path::Component::Normal(name)) = parts.next() else {
                    continue;
                };
                if name
                    .to_str()
                    .is_none_or(|name| modde_core::profile::validate_profile_name(name).is_err())
                {
                    continue;
                }
                let rest = parts.as_path();
                let stage = if rest.starts_with(scoped_staging) {
                    scoped_staging
                } else {
                    Path::new("staging")
                };
                let Ok(tail) = rest.strip_prefix(stage) else {
                    continue;
                };
                // The normal projections keep the staged leaf name (up to case).
                if !path
                    .file_name()
                    .zip(source.file_name())
                    .is_some_and(|(dest, src)| dest.eq_ignore_ascii_case(src))
                {
                    continue;
                }
                if !tail.as_os_str().is_empty()
                    && tail
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
                    && profiles
                        .join(name)
                        .join(stage)
                        .symlink_metadata()
                        .is_ok_and(|metadata| metadata.is_dir())
                {
                    found.insert(path, source);
                }
            } else if kind.is_dir() {
                recurse(&path, profiles, scoped_staging, found)?;
            }
        }
        Ok(())
    }
    recurse(&root, profiles, &scoped_staging, found)
}

fn normalize_destination(dest: &Path) -> PathBuf {
    match (dest.parent(), dest.file_name()) {
        (Some(parent), Some(name)) => modde_core::library::normalized_path(parent).join(name),
        _ => dest.to_path_buf(),
    }
}

fn alternate_destination(dest: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    if !dest.is_absolute()
        || dest
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return None;
    }
    let dest = normalize_destination(dest);
    roots
        .iter()
        .any(|root| dest != *root && dest.starts_with(root))
        .then_some(dest)
}

fn alternate_ownership(
    profiles: &Path,
    scoped: &Path,
    selected: &Path,
    roots: &[PathBuf],
    store: &Path,
) -> Result<(LinkMap, LinkMap, LinkMap)> {
    let mut all = LinkMap::new();
    let mut selected_live = LinkMap::new();
    let mut selected_legacy = LinkMap::new();
    if roots.is_empty() || !profiles.try_exists()? {
        return Ok((all, selected_live, selected_legacy));
    }
    for entry in std::fs::read_dir(profiles)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir = entry.path();
        for (path, legacy) in [(&dir, true), (&dir.join(scoped), false)] {
            for (dest, source) in read_alternate_state(&path.join("alternate-targets.json"), store)?
            {
                let Some(dest) = alternate_destination(&dest, roots) else {
                    continue;
                };
                if alternate_link(&dest, store).is_ok_and(|link| link.as_ref() == Some(&source)) {
                    if dir == selected {
                        selected_live.insert(dest.clone(), source.clone());
                        if legacy {
                            selected_legacy.insert(dest.clone(), source.clone());
                        }
                    }
                    all.insert(dest, source);
                }
            }
        }
    }
    Ok((all, selected_live, selected_legacy))
}

fn checked_alternate_link(
    dest: &Path,
    store: &Path,
    expected: Option<&PathBuf>,
) -> Result<Option<PathBuf>> {
    let live = alternate_link(dest, store)?;
    ensure!(
        live.is_none() || live.as_ref() == expected,
        "refusing to overwrite an unowned alternate target: {}",
        dest.display()
    );
    Ok(live)
}

fn check_alternate_destinations(next: &LinkMap, owned: &LinkMap, store: &Path) -> Result<()> {
    for dest in next.keys() {
        checked_alternate_link(dest, store, owned.get(dest))?;
    }
    Ok(())
}

fn remove_owned_links(links: &LinkMap) -> Result<()> {
    for (dest, source) in links {
        if std::fs::read_link(dest).is_ok_and(|live| live == *source) {
            std::fs::remove_file(dest)?;
        }
    }
    Ok(())
}

fn replaced_links<'a>(
    normal: &'a LinkMap,
    alternate: &'a LinkMap,
    next: &LinkMap,
) -> Vec<&'a PathBuf> {
    normal
        .keys()
        .chain(alternate.keys().filter(|dest| !next.contains_key(*dest)))
        .collect()
}

fn read_farm(staging: &Path) -> Result<HashMap<String, PathBuf>> {
    modde_core::fs::walk_files_relative(staging)?
        .into_iter()
        .map(|(relative, path)| Ok((relative, std::fs::read_link(path)?)))
        .collect()
}

async fn stock(state: &State, input: StockInput) -> Result<Value> {
    let game = state.game_id(input.game_id).await?;
    let root = state.data_dir.join("stock");
    let manager = StockGameManager::with_db(root.clone(), state.db().clone());
    let _guard = state
        .mutation(
            !input.dry_run && matches!(input.action, StockAction::Snapshot | StockAction::Restore),
        )
        .await?;
    match input.action {
        StockAction::Status => {
            let meta = state.db().get_snapshot(&game).await?;
            Ok(
                json!({"game_id": game, "snapshot": meta.map(|s| json!({"path": s.snapshot_path, "tree_hash": s.tree_hash, "file_count": s.file_count, "created_at": s.created_at}))}),
            )
        }
        StockAction::Verify => Ok(json!({"game_id": game, "valid": manager.verify(&game).await?})),
        StockAction::Snapshot | StockAction::Restore => {
            let install = state.game_dir(&game, input.game_dir).await?;
            let path = root.join(game.as_str());
            ensure!(
                !path.starts_with(&install) && !install.starts_with(&path),
                "snapshot and live destination overlap"
            );
            if matches!(input.action, StockAction::Snapshot) {
                ensure!(!path.exists(), "stock snapshot already exists");
                let hash = if input.dry_run {
                    None
                } else {
                    Some(manager.snapshot(&game, &install).await?.hash)
                };
                return Ok(
                    json!({"dry_run": input.dry_run, "install": install, "snapshot": path, "hash": hash}),
                );
            }
            ensure!(
                manager.verify(&game).await?,
                "snapshot failed integrity verification"
            );
            let files = modde_core::fs::walk_files_relative(&path)?;
            let mut restored = 0;
            for (relative, source) in files {
                if relative == ".modde-tree-hash.toml" {
                    continue;
                }
                let dest = install.join(&relative);
                let parent = dest.parent().context("missing destination directory")?;
                ensure!(
                    modde_core::library::normalized_path(parent).starts_with(&install),
                    "snapshot destination leaves game directory"
                );
                if !input.dry_run {
                    std::fs::create_dir_all(parent)?;
                    let tmp = tempfile::NamedTempFile::new_in(parent)?;
                    std::fs::copy(source, tmp.path())?;
                    tmp.persist(dest)?;
                }
                restored += 1;
            }
            Ok(json!({"dry_run": input.dry_run, "destination": install, "files": restored}))
        }
    }
}

async fn conflicts(state: &State, input: ConflictInput) -> Result<Value> {
    let _guard = state
        .mutation(!input.dry_run && matches!(input.action, ConflictAction::LootSort))
        .await?;
    let profile = state.profile(input.game_id, input.profile).await?;
    check_mod_ids(&profile)?;
    match input.action {
        ConflictAction::Scan | ConflictAction::Collisions => {
            let classifier = modde_games::resolve_collision_classifier(profile.game_id.as_str());
            let analysis = diagnostics::analyze_profile_state(
                &profile,
                &state.data_dir.join("store"),
                &hidden(state, &profile).await?,
                classifier.as_deref(),
            )?;
            let conflicts = analysis
                .conflict_map
                .conflicts()
                .into_iter()
                .map(|(path, providers)| json!({"path": path, "providers": providers}))
                .collect::<Vec<_>>();
            let collisions = analysis.collision_report.map(|r| json!({"total": r.total_collisions, "pairs": r.pairs.iter().map(|p| json!({
                "winner": p.winner, "loser": p.loser, "severity": p.max_severity.to_string(), "files": p.files.iter().map(|f| json!({"path": f.file_path, "severity": f.severity.to_string(), "hidden": f.is_loser_hidden})).collect::<Vec<_>>()
            })).collect::<Vec<_>>(), "redundant_files": r.redundant_files}));
            Ok(
                json!({"resolved_order": analysis.resolved_order, "conflicts": conflicts, "missing_mods": analysis.missing_store_mods, "collisions": collisions}),
            )
        }
        ConflictAction::Plugins => {
            let plugins = plugins(state, &profile).await?;
            let install = input.game_dir;
            Ok(
                json!({"game_dir": install, "plugins": plugins.iter().map(|p| json!({"name": p.plugin_name, "order": p.sort_index, "enabled": p.enabled})).collect::<Vec<_>>()}),
            )
        }
        ConflictAction::LootSort => {
            loot_sort(
                state,
                &profile,
                input.game_dir,
                input.masterlist,
                input.dry_run,
            )
            .await
        }
    }
}

pub(super) async fn plugins(
    state: &State,
    profile: &Profile,
) -> Result<Vec<modde_core::PluginEntry>> {
    let mut order = state
        .db()
        .get_plugin_order(profile.id.context("missing profile ID")?)
        .await?;
    if order.is_empty()
        && !state.isolated
        && modde_games::resolve_game_plugin(profile.game_id.as_str())
            .is_some_and(modde_games::GamePlugin::has_plugin_system)
    {
        order = modde_games::read_native_plugin_order(profile.game_id.as_str())?;
    }
    Ok(order)
}

#[cfg(feature = "bethesda")]
async fn loot_sort(
    state: &State,
    profile: &Profile,
    game_dir: Option<PathBuf>,
    masterlist: Option<PathBuf>,
    dry_run: bool,
) -> Result<Value> {
    use modde_games::bethesda::{
        loot::{LootMasterlist, masterlist_cache_path},
        plugins_txt::{PluginEntry, read_plugins_txt_from, write_plugins_txt_to},
    };
    let path = masterlist.unwrap_or_else(|| masterlist_cache_path(profile.game_id.as_str()));
    let masterlist = LootMasterlist::from_file(&path)?;
    let id = profile.id.context("missing profile ID")?;
    let native_path = if state.isolated {
        None
    } else {
        let (_, prefix) = deploy_installation(state, &profile.game_id, game_dir, None).await?;
        let folder = modde_games::resolve_game_plugin(profile.game_id.as_str())
            .and_then(modde_games::GamePlugin::plugins_txt_folder)
            .context("game does not expose plugins.txt")?;
        let local_data = match prefix {
            Some(prefix) => modde_core::fs::case_match_path(
                &prefix,
                Path::new("drive_c/users/steamuser/AppData/Local"),
            )?,
            #[cfg(windows)]
            None => {
                PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?)
            }
            #[cfg(not(windows))]
            None => anyhow::bail!("configure a Wine prefix for the selected installation"),
        };
        Some(modde_core::fs::case_match_path(
            &local_data,
            &Path::new(folder).join("plugins.txt"),
        )?)
    };
    let mut order = state.db().get_plugin_order(id).await?;
    if order.is_empty()
        && let Some(path) = &native_path
    {
        order = read_plugins_txt_from(path)?
            .into_iter()
            .enumerate()
            .map(|(index, plugin)| modde_core::PluginEntry {
                plugin_name: plugin.name,
                sort_index: index as i64,
                enabled: plugin.enabled,
            })
            .collect();
    }
    let names = order
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.plugin_name.as_str())
        .collect::<Vec<_>>();
    let rules = masterlist.rules_for_plugins(&names);
    let mut candidate = profile.clone();
    candidate.mods = order
        .iter()
        .map(|p| modde_core::EnabledMod {
            mod_id: p.plugin_name.clone(),
            enabled: p.enabled,
            ..Default::default()
        })
        .collect();
    candidate.load_order_rules = rules.iter().cloned().collect();
    let resolved = resolver::resolve(&candidate)?;
    let mut sorted = order;
    sorted.sort_by_key(|p| {
        resolved
            .order
            .iter()
            .position(|id| id.as_str().eq_ignore_ascii_case(&p.plugin_name))
            .unwrap_or(usize::MAX)
    });
    for (i, p) in sorted.iter_mut().enumerate() {
        p.sort_index = i64::try_from(i)?;
    }
    if !dry_run {
        ensure!(profile.load_order_lock.is_none(), "profile order is locked");
        state.db().set_plugin_order(id, &sorted).await?;
        if let Some(path) = &native_path {
            let entries: Vec<_> = sorted
                .iter()
                .map(|plugin| PluginEntry {
                    name: plugin.plugin_name.clone(),
                    enabled: plugin.enabled,
                })
                .collect();
            write_plugins_txt_to(path, &entries)?;
        }
    }
    Ok(
        json!({"dry_run": dry_run, "rules": rules, "plugins": sorted.iter().map(|p| &p.plugin_name).collect::<Vec<_>>()}),
    )
}

#[cfg(not(feature = "bethesda"))]
async fn loot_sort(
    _: &State,
    _: &Profile,
    _: Option<PathBuf>,
    _: Option<PathBuf>,
    _: bool,
) -> Result<Value> {
    anyhow::bail!("LOOT requires modde's bethesda feature")
}

async fn patcher(state: &State, input: PatcherInput) -> Result<Value> {
    let write =
        !input.dry_run && matches!(input.action, PatcherAction::Run | PatcherAction::Restore);
    let _guard = state.mutation(write).await?;
    let profile = state.profile(input.game_id, input.profile).await?;
    let id = profile.id.context("missing profile ID")?;
    let stages = state.db().list_patcher_stages(id).await?;
    let outputs = state.db().list_all_patcher_stage_outputs(id).await?;
    let rows = stages.iter().map(|s| json!({"name": s.name, "enabled": s.enabled, "kind": s.stage_kind.as_str(), "output_mod": s.output_mod, "last_cache_key": s.last_cache_key})).collect::<Vec<_>>();
    let files = outputs
        .iter()
        .map(|o| json!({"stage": o.stage_name, "path": o.rel_path}))
        .collect::<Vec<_>>();
    if !write {
        return Ok(
            json!({"profile": profile.name, "dry_run": true, "stages": rows, "outputs": files}),
        );
    }
    state.production_paths()?;
    let plugin =
        modde_games::resolve_game_plugin(profile.game_id.as_str()).context("unsupported game")?;
    let (install, prefix) =
        deploy_installation(state, &profile.game_id, input.game_dir, input.prefix).await?;
    let prefix = prefix.as_deref();
    if matches!(input.action, PatcherAction::Run) {
        let report = modde_games::patcher::run_enabled_pipeline(
            &state.profiles,
            &profile,
            plugin,
            &install,
            prefix,
        )
        .await?;
        Ok(json!({"ran": report.ran, "profile": profile.name}))
    } else {
        let root = plugin.mod_root_at(&install, prefix)?;
        let enabled = stages.into_iter().filter(|s| s.enabled).collect::<Vec<_>>();
        modde_games::patcher::reset_managed_outputs(state.db(), &profile, &enabled, &root).await?;
        Ok(json!({"restored": files, "profile": profile.name}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn profile_switch_retires_only_owned_links_at_the_selected_installation() {
        let Some(plugin) = modde_games::resolve_game_plugin("stellar-blade") else {
            return;
        };
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let first = root.join("first");
        let second = root.join("second");
        let prefix = root.join("prefix");
        let other_prefix = root.join("other-prefix");
        for path in [&first, &second, &prefix, &other_prefix] {
            std::fs::create_dir(path).unwrap();
        }
        let server = ModdeMcpServer::with_settings(
            modde_core::settings::AppSettings::default(),
            root.join("db.sqlite"),
        )
        .await
        .unwrap();
        let state = &server.state;
        let game_id = GameId::from(plugin.game_id());
        let target_id = "ue4-saved-config";
        let mut a =
            super::super::profiles::new_profile(state, "a".into(), game_id.clone()).unwrap();
        a.mods.push(modde_core::profile::EnabledMod {
            mod_id: "a-config".into(),
            enabled: true,
            install_method: Some(InstallMethod::UserConfigOverlay {
                target_id: target_id.into(),
            }),
            ..Default::default()
        });
        state.profiles.create(&a).await.unwrap();
        let b = super::super::profiles::new_profile(state, "b".into(), game_id.clone()).unwrap();
        state.profiles.create(&b).await.unwrap();

        let run = async |action, profile: &str, install: &Path, prefix: &Path, dry_run| {
            deploy(
                state,
                DeployInput {
                    action,
                    game_id: Some(game_id.to_string()),
                    profile: Some(profile.into()),
                    game_dir: Some(install.to_path_buf()),
                    prefix: Some(prefix.to_path_buf()),
                    dry_run,
                },
            )
            .await
            .unwrap()
        };
        let a_file = a.overrides.join("A.pak");
        let b_file = b.overrides.join("B.pak");
        let a_config = root.join("store/a-config/A.ini");
        let control = root.join("store/manual/Control.ini");
        for (path, contents) in [
            (&a_file, b"A".as_slice()),
            (&b_file, b"B"),
            (&a_config, b"A config"),
            (&control, b"manually linked"),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }

        let mods = plugin.mod_root_at(&first, Some(&prefix)).unwrap();
        let config = plugin
            .resolve_deploy_target_at(target_id, &first, Some(&prefix))
            .unwrap();
        let other_mods = plugin.mod_root_at(&second, Some(&other_prefix)).unwrap();
        let other_config = plugin
            .resolve_deploy_target_at(target_id, &second, Some(&other_prefix))
            .unwrap();
        // The first installation was deployed by an older MCP; the second
        // uses the same profile through its own scoped staging and receipt.
        let legacy = root.join("profiles/a/staging");
        for dir in [&legacy, &mods, &config] {
            std::fs::create_dir_all(dir).unwrap();
        }
        modde_core::fs::symlink(&a_file, &legacy.join("A.pak")).unwrap();
        modde_core::fs::symlink(&legacy.join("A.pak"), &mods.join("A.pak")).unwrap();
        modde_core::fs::symlink(&a_config, &config.join("A.ini")).unwrap();
        let regular = mods.join("Regular.pak");
        std::fs::write(&regular, b"untracked").unwrap();
        modde_core::fs::symlink(&control, &config.join("Control.ini")).unwrap();
        modde_core::library::atomic_json(
            &root.join("profiles/a/alternate-targets.json"),
            &BTreeMap::from([
                (config.join("A.ini"), &a_config),
                // This receipt no longer matches the actual link.
                (config.join("Control.ini"), &a_config),
            ]),
        )
        .unwrap();
        let legacy_verify = run(Action::Verify, "a", &first, &prefix, false).await;
        assert_eq!(legacy_verify["staging_matches"], true);
        assert_eq!(legacy_verify["live_matches"], true);
        run(Action::Deploy, "a", &second, &other_prefix, false).await;

        let preview = run(Action::Deploy, "b", &first, &prefix, true).await;
        for path in [mods.join("A.pak"), config.join("A.ini")] {
            assert!(
                preview["replaced_links"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(path))
            );
            assert!(path.is_symlink());
        }
        assert!(!mods.join("B.pak").exists());
        run(Action::Deploy, "b", &first, &prefix, false).await;
        assert!(!mods.join("A.pak").is_symlink());
        assert!(!config.join("A.ini").is_symlink());
        assert_eq!(std::fs::read(mods.join("B.pak")).unwrap(), b"B");

        let next = b.overrides.join("Next.pak");
        std::fs::rename(&b_file, &next).unwrap();
        run(Action::Deploy, "b", &first, &prefix, false).await;
        assert!(!mods.join("B.pak").is_symlink());
        assert_eq!(std::fs::read(mods.join("Next.pak")).unwrap(), b"B");
        // Restore the old farm's source before reactivating its generation.
        std::fs::write(&b_file, b"B").unwrap();
        run(Action::Rollback, "b", &first, &prefix, true).await;
        assert!(mods.join("Next.pak").is_symlink());
        run(Action::Deploy, "a", &first, &prefix, false).await;
        assert_ne!(
            std::fs::read_link(mods.join("A.pak")).unwrap(),
            std::fs::read_link(other_mods.join("A.pak")).unwrap()
        );
        assert_eq!(std::fs::read(config.join("A.ini")).unwrap(), b"A config");
        run(Action::Rollback, "b", &first, &prefix, false).await;
        assert!(!mods.join("Next.pak").is_symlink());
        assert!(!mods.join("A.pak").is_symlink());
        assert!(!config.join("A.ini").is_symlink());
        assert_eq!(std::fs::read(mods.join("B.pak")).unwrap(), b"B");
        assert_eq!(std::fs::read(regular).unwrap(), b"untracked");
        assert_eq!(
            std::fs::read_link(config.join("Control.ini")).unwrap(),
            control
        );
        assert_eq!(std::fs::read(legacy.join("A.pak")).unwrap(), b"A");
        assert_eq!(std::fs::read(other_mods.join("A.pak")).unwrap(), b"A");
        assert_eq!(
            std::fs::read(other_config.join("A.ini")).unwrap(),
            b"A config"
        );
    }

    #[tokio::test]
    async fn verify_reports_missing_and_retargeted_live_links_even_when_staging_matches() {
        for (game_id, paths, projected) in [
            (
                "baldurs-gate3",
                ["layer/First.pak", "Second.pak"],
                ["LAYER/First.pak", "Second.pak"],
            ),
            (
                "cyberpunk2077",
                ["First/a.txt", "Second/b.txt"],
                ["First", "Second"],
            ),
            (
                "witcher3",
                ["dlc/First/a.txt", "mods/Second/b.txt"],
                ["dlc/First/a.txt", "mods/Second/b.txt"],
            ),
            (
                "death-stranding-dc",
                ["__dll_overlay__/xinput1_3.dll", "second.stream"],
                ["xinput1_3.dll", "second.stream"],
            ),
        ] {
            let Some(plugin) = modde_games::resolve_game_plugin(game_id) else {
                continue;
            };
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let install = root.join("game");
            let prefix = root.join("prefix");
            let target = plugin.mod_root_at(&install, Some(&prefix)).unwrap();
            std::fs::create_dir(&install).unwrap();
            let server = ModdeMcpServer::with_settings(
                modde_core::settings::AppSettings::default(),
                root.join("db.sqlite"),
            )
            .await
            .unwrap();
            let state = &server.state;
            let profile =
                super::super::profiles::new_profile(state, "fixture".into(), GameId::from(game_id))
                    .unwrap();
            state.profiles.create(&profile).await.unwrap();
            for path in paths {
                let source = profile.overrides.join(path);
                std::fs::create_dir_all(source.parent().unwrap()).unwrap();
                std::fs::write(source, path).unwrap();
            }
            if game_id == "baldurs-gate3" {
                std::fs::create_dir_all(target.join("LAYER")).unwrap();
            }
            let first = if matches!(game_id, "witcher3" | "death-stranding-dc") {
                &install
            } else {
                &target
            }
            .join(projected[0]);
            let second = if game_id == "witcher3" {
                &install
            } else {
                &target
            }
            .join(projected[1]);
            let run = async |action| {
                deploy(
                    state,
                    DeployInput {
                        action,
                        game_id: Some(game_id.into()),
                        profile: Some(profile.name.clone()),
                        game_dir: Some(install.clone()),
                        prefix: Some(prefix.clone()),
                        dry_run: false,
                    },
                )
                .await
                .unwrap()
            };

            run(Action::Deploy).await;
            let intact = run(Action::Verify).await;
            assert_eq!(intact["live_matches"], true, "{game_id}: {intact}");
            assert!(first.is_symlink() && second.is_symlink());

            let wrong_source = std::fs::read_link(&second).unwrap();
            let stray = target.join("stray").join(second.file_name().unwrap());
            std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
            modde_core::fs::symlink(&wrong_source, &stray).unwrap();
            std::fs::remove_file(&first).unwrap();
            std::fs::remove_file(&second).unwrap();
            modde_core::fs::symlink(&wrong_source, &first).unwrap();
            let drift = run(Action::Verify).await;
            assert_eq!(drift["staging_matches"], true);
            assert_eq!(drift["live_matches"], false);
            let missing_first = if game_id == "baldurs-gate3" {
                target.join(paths[0])
            } else {
                first.clone()
            };
            let mut missing = [missing_first, second.clone()];
            missing.sort_unstable();
            assert_eq!(drift["missing_live_links"], json!(missing), "{game_id}");
            assert_eq!(drift["unexpected_live_links"], json!([stray]));
            assert_eq!(std::fs::read_link(&first).unwrap(), wrong_source);

            std::fs::remove_file(&first).unwrap();
            run(Action::Deploy).await;
            run(Action::Purge).await;
            let purged = run(Action::Verify).await;
            assert_eq!(purged["staging_matches"], true);
            assert_eq!(purged["live_matches"], false);
            assert_eq!(purged["missing_live_links"], json!(missing));
            assert_eq!(purged["unexpected_live_links"], json!([]));
        }
    }

    #[tokio::test]
    async fn wabbajack_deploy_refreshes_generated_state_in_the_selected_prefix() {
        if modde_games::resolve_game_plugin("baldurs-gate3").is_none() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let game = root.join("game");
        let prefix = game.join("prefix");
        std::fs::create_dir(&game).unwrap();
        let server = ModdeMcpServer::with_settings(
            modde_core::settings::AppSettings::default(),
            root.join("db.sqlite"),
        )
        .await
        .unwrap();
        let state = &server.state;
        let game_id = GameId::from("baldurs-gate3");
        let mut profile =
            super::super::profiles::new_profile(state, "fixture".into(), game_id.clone()).unwrap();
        profile.source = ProfileSource::Wabbajack {
            manifest_hash: "manifest".into(),
        };
        state.profiles.create(&profile).await.unwrap();

        let data =
            Path::new("drive_c/users/steamuser/AppData/Local/Larian Studios/Baldur's Gate 3");
        let pak = data.join("Mods/Packaged.pak");
        let staged = root.join("staging/fixture/mods/Fixture/prefix").join(&pak);
        std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
        std::fs::write(&staged, b"packaged mod").unwrap();
        let settings = prefix
            .join(data)
            .join("PlayerProfiles/Public/modsettings.lsx");

        for dry_run in [true, false] {
            deploy(
                state,
                DeployInput {
                    action: Action::Deploy,
                    game_id: Some(game_id.to_string()),
                    profile: Some(profile.name.clone()),
                    game_dir: Some(game.clone()),
                    prefix: Some(prefix.clone()),
                    dry_run,
                },
            )
            .await
            .unwrap();
            if dry_run {
                assert!(!prefix.join(&pak).exists());
                assert!(!settings.exists());
            } else {
                assert_eq!(std::fs::read(prefix.join(&pak)).unwrap(), b"packaged mod");
                assert!(
                    std::fs::read_to_string(&settings)
                        .unwrap()
                        .contains("value=\"Packaged\"")
                );
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn wabbajack_deploy_returns_steam_options_for_staged_proxy_dll() {
        let game_id = GameId::from("cyberpunk2077");
        if modde_games::resolve_game_plugin(game_id.as_str()).is_none() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let steam = root.join("steamapps");
        let game = steam.join("common/Cyberpunk 2077");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(
            steam.join("appmanifest_1091500.acf"),
            r#""AppState" { "installdir" "Cyberpunk 2077" }"#,
        )
        .unwrap();
        let server = ModdeMcpServer::with_settings(
            modde_core::settings::AppSettings::default(),
            root.join("db.sqlite"),
        )
        .await
        .unwrap();
        let state = &server.state;
        let mut profile =
            super::super::profiles::new_profile(state, "fixture".into(), game_id.clone()).unwrap();
        profile.source = ProfileSource::Wabbajack {
            manifest_hash: "manifest".into(),
        };
        state.profiles.create(&profile).await.unwrap();

        let dll = "bin/x64/version.dll";
        let staged = root.join("staging/fixture/mods/Fixture").join(dll);
        std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
        std::fs::write(staged, b"packaged proxy").unwrap();
        for dry_run in [true, false] {
            let result = deploy(
                state,
                DeployInput {
                    action: Action::Deploy,
                    game_id: Some(game_id.to_string()),
                    profile: Some(profile.name.clone()),
                    game_dir: Some(game.clone()),
                    prefix: None,
                    dry_run,
                },
            )
            .await
            .unwrap();
            if dry_run {
                assert!(result["steam_launch_options"].is_null());
                assert!(!game.join(dll).exists());
            } else {
                assert_eq!(
                    result["steam_launch_options"],
                    r#"WINEDLLOVERRIDES="version=n,b" %command%"#,
                );
                assert_eq!(std::fs::read(game.join(dll)).unwrap(), b"packaged proxy");
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rollback_returns_steam_options_for_the_restored_proxy_dll() {
        let game_id = GameId::from("death-stranding-dc");
        if modde_games::resolve_game_plugin(game_id.as_str()).is_none() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let steam = root.join("steamapps");
        let game = steam.join("common/DEATH STRANDING DIRECTOR'S CUT");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(
            steam.join("appmanifest_1850570.acf"),
            r#""AppState" { "installdir" "DEATH STRANDING DIRECTOR'S CUT" }"#,
        )
        .unwrap();
        let server = ModdeMcpServer::with_settings(
            modde_core::settings::AppSettings::default(),
            root.join("db.sqlite"),
        )
        .await
        .unwrap();
        let state = &server.state;
        let mut profile =
            super::super::profiles::new_profile(state, "fixture".into(), game_id.clone()).unwrap();
        profile.id = Some(state.profiles.create(&profile).await.unwrap());
        let run = async |action, dry_run| {
            deploy(
                state,
                DeployInput {
                    action,
                    game_id: Some(game_id.to_string()),
                    profile: Some("fixture".into()),
                    game_dir: Some(game.clone()),
                    prefix: None,
                    dry_run,
                },
            )
            .await
            .unwrap()
        };

        for dll in ["version", "winmm"] {
            let artifact = root.join("store").join(dll).join("__dll_overlay__");
            std::fs::create_dir_all(&artifact).unwrap();
            std::fs::write(artifact.join(format!("{dll}.dll")), dll).unwrap();
            profile.mods = vec![modde_core::profile::EnabledMod {
                mod_id: dll.into(),
                enabled: true,
                ..Default::default()
            }];
            state.profiles.update(&profile).await.unwrap();
            assert_eq!(
                run(Action::Deploy, false).await["steam_launch_options"],
                format!(r#"WINEDLLOVERRIDES="{dll}=n,b" %command%"#)
            );
        }
        let old_proxy = game.join("version.dll");
        let new_proxy = game.join("winmm.dll");
        assert!(run(Action::Rollback, true).await["steam_launch_options"].is_null());
        assert!(!old_proxy.is_symlink() && new_proxy.is_symlink());
        assert_eq!(
            run(Action::Rollback, false).await["steam_launch_options"],
            r#"WINEDLLOVERRIDES="version=n,b" %command%"#
        );
        assert_eq!(std::fs::read(old_proxy).unwrap(), b"version");
        assert!(!new_proxy.is_symlink());
    }

    #[tokio::test]
    async fn preview_uses_only_the_target_installations_prefix() {
        if modde_games::resolve_game_plugin("baldurs-gate3").is_none() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let registered = root.join("registered");
        let other = root.join("other");
        let configured_prefix = root.join("configured-prefix");
        let explicit_prefix = root.join("explicit-prefix");
        for path in [&registered, &other, &configured_prefix, &explicit_prefix] {
            std::fs::create_dir(path).unwrap();
        }
        let game_id = GameId::from("baldurs-gate3");
        let mut settings = modde_core::settings::AppSettings::default();
        settings.set_game_path(&game_id, registered.clone());
        let installation_id =
            modde_core::library::installation_id("local:baldurs-gate3", &registered);
        LibraryPreferences::update_at(&root.join("library.json"), |prefs| {
            prefs.launches.insert(
                installation_id,
                modde_core::library::LaunchSettings {
                    prefix: Some(configured_prefix.clone()),
                    ..Default::default()
                },
            );
        })
        .unwrap();
        let server = ModdeMcpServer::with_settings(settings, root.join("db.sqlite"))
            .await
            .unwrap();
        let state = &server.state;
        let profile =
            super::super::profiles::new_profile(state, "fixture".into(), game_id.clone()).unwrap();
        state.profiles.create(&profile).await.unwrap();

        let wine_mods =
            Path::new("drive_c/users/steamuser/AppData/Local/Larian Studios/Baldur's Gate 3/Mods");
        for (game_dir, prefix, expected) in [
            (None, None, configured_prefix.join(wine_mods)),
            (Some(registered), None, configured_prefix.join(wine_mods)),
            (
                None,
                Some(explicit_prefix.clone()),
                explicit_prefix.join(wine_mods),
            ),
            (
                Some(other.clone()),
                None,
                other.join("Larian Studios/Baldur's Gate 3/Mods"),
            ),
        ] {
            let result = deploy(
                state,
                DeployInput {
                    action: Action::Preview,
                    game_id: Some(game_id.to_string()),
                    profile: Some(profile.name.clone()),
                    game_dir,
                    prefix,
                    dry_run: true,
                },
            )
            .await
            .unwrap();
            assert_eq!(result["target"], json!(expected));
        }

        std::fs::create_dir_all(root.join("profiles/fixture/staging")).unwrap();
        let error = deploy(
            state,
            DeployInput {
                action: Action::HotDeploy,
                game_id: Some(game_id.to_string()),
                profile: Some(profile.name),
                game_dir: None,
                prefix: None,
                dry_run: true,
            },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("use a normal deploy"));
    }

    #[tokio::test]
    async fn alternate_target_refuses_foreign_file_and_replaces_store_link() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("config.ini");
        let store = temp.path().join("store");
        let old = store.join("old/config.ini");
        let new = store.join("new/config.ini");
        std::fs::write(&dest, b"user config").unwrap();
        let error = install_alternate_link(&dest, &new, &store, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("unowned alternate target"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"user config");
        std::fs::remove_file(&dest).unwrap();
        install_alternate_link(&dest, &old, &store, None)
            .await
            .unwrap();
        install_alternate_link(&dest, &new, &store, Some(&old))
            .await
            .unwrap();
        assert_eq!(std::fs::read_link(&dest).unwrap(), new);
    }

    #[tokio::test]
    async fn stale_alternate_links_are_removed_on_redeploy() {
        let temp = tempfile::tempdir().unwrap();
        let store = temp.path().join("store");
        let old = store.join("old/config.ini");
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::write(&old, b"old").unwrap();
        let stale = temp.path().join("stale/config.ini");
        let kept = temp.path().join("kept/config.ini");
        for dest in [&stale, &kept] {
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            modde_core::fs::symlink_async(&old, dest).await.unwrap();
        }
        let previous = BTreeMap::from([(stale.clone(), old.clone()), (kept.clone(), old.clone())]);
        let current = BTreeMap::from([(kept.clone(), old)]);
        remove_stale_alternate_links(&previous, &current, &store).unwrap();
        assert!(!stale.exists());
        assert!(kept.is_symlink());
    }

    #[tokio::test]
    async fn alternate_rollback_restores_replaced_link_and_removes_new_link() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let store = root.join("store");
        let shared = root.join("config.ini");
        let added = root.join("new.ini");
        let old = store.join("old/config.ini");
        let new = store.join("new/config.ini");
        let state = root.join("alternate-targets.json");
        let backup = root.join("alternate-targets.bak.json");
        install_alternate_link(&shared, &old, &store, None)
            .await
            .unwrap();
        modde_core::library::atomic_json(&state, &[&shared]).unwrap();
        let original = read_alternate_state(&state, &store).unwrap();
        modde_core::library::atomic_json(&backup, &original).unwrap();
        let next = BTreeMap::from([(shared.clone(), new.clone()), (added.clone(), new)]);
        restore_alternate_links(&original, &next, &store, &state)
            .await
            .unwrap();
        let current = read_alternate_state(&state, &store).unwrap();
        let restored = read_alternate_state(&backup, &store).unwrap();
        restore_alternate_links(&current, &restored, &store, &state)
            .await
            .unwrap();
        assert_eq!(std::fs::read_link(shared).unwrap(), old);
        assert!(!added.is_symlink());
    }
}

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use modde_core::library::LibraryPreferences;
use modde_core::settings::GamePath;
use modde_games::{
    generic::{manage, spec::GameSpec},
    library::{self, LibraryGame, Store},
    registry,
};
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ModdeMcpServer, State, ToolResult, dry_run_default, required, respond};
use modde_games::tools::optiscaler::wiki;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GamesInput {
    game_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum GameAction {
    AddCustom,
    RemoveCustom,
    RegisterInstance,
    SelectInstance,
    ListInstances,
    RemoveInstance,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GameInput {
    action: GameAction,
    game_id: Option<String>,
    install_path: Option<PathBuf>,
    /// A generic game definition in the modde games TOML format.
    game_spec: Option<String>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum LibraryAction {
    List,
    Sync,
    Inspect,
    LaunchCommand,
    SetGpu,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LibraryInput {
    action: LibraryAction,
    installation_id: Option<String>,
    steam_id: Option<String>,
    /// Render device path; omit to reset to the host default.
    render_node: Option<PathBuf>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[tool_router(router = games_router, vis = "pub(crate)")]
impl ModdeMcpServer {
    #[tool(
        description = "Detect registered game installs from Steam, Heroic and modde settings, including executable directories, prefixes and Wiki matches."
    )]
    async fn detect_games(&self, Parameters(input): Parameters<GamesInput>) -> ToolResult {
        respond(detect(&self.state, input).await)
    }

    #[tool(
        description = "List built-in and custom games with engine, launcher IDs, Nexus IDs, modding capabilities and registered installations."
    )]
    async fn games_list(&self, Parameters(input): Parameters<GamesInput>) -> ToolResult {
        respond(list(&self.state, input).await)
    }

    #[tool(
        description = "Add/remove custom game definitions or list, register, select and remove install directories. Writes require dry_run=false."
    )]
    async fn game_manage(&self, Parameters(input): Parameters<GameInput>) -> ToolResult {
        respond(manage_game(&self.state, input).await)
    }

    #[tool(
        description = "List or sync launcher libraries, inspect an installation, preview its launch command (environment entries are assignments or null to unset), or set its GPU."
    )]
    async fn library_manage(&self, Parameters(input): Parameters<LibraryInput>) -> ToolResult {
        respond(library_manage(&self.state, input).await)
    }
}

async fn list(state: &State, input: GamesInput) -> Result<Value> {
    let settings = state.settings().await;
    let games = registry::all_games().iter().filter(|g| input.game_id.as_deref().is_none_or(|id| id == g.game_id)).map(|game| {
        let profiles: Vec<_> = modde_games::optiscaler::resolve_optiscaler_profiles(game.game_id).iter().map(|p| json!({
            "id": p.id, "name": p.name, "source_url": p.source_url, "tested_version": p.tested_optiscaler_version, "proxy_dll": p.proxy_dll,
            "ini_overrides": p.ini_overrides, "notes": p.notes})).collect();
        json!({"game_id": game.game_id, "display_name": game.display_name, "engine": format!("{:?}", game.engine),
            "custom": !registry::GAME_REGISTRY.iter().any(|g| g.game_id == game.game_id),
            "launcher": {"steam_app_id": game.launcher.steam_app_id, "steam_dir": game.launcher.steam_dir,
                "heroic_gog_app_id": game.launcher.heroic_gog_app_id, "heroic_epic_app_id": game.launcher.heroic_epic_app_id},
            "nexus_game_id": game.nexus_game_id, "nexus_domain": game.nexus_domain, "wabbajack_names": game.wabbajack_names,
            "capabilities": {"scan": game.scanner.is_some(), "save_profiles": game.supports_save_profiles,
                "save_dependency_analysis": game.save_dependency_analyzer.is_some(), "collisions": game.collision_classifier.is_some(),
                "hot_deploy": format!("{:?}", game.hot_deploy)}, "optiscaler_wiki": wiki::lookup_by_game_id(game.game_id),
            "optiscaler_profiles": profiles, "instances": settings.game_paths.iter().filter(|p| p.game_id.as_str() == game.game_id).collect::<Vec<_>>()})
    }).collect::<Vec<_>>();
    Ok(json!({"games": games}))
}

async fn detect(state: &State, input: GamesInput) -> Result<Value> {
    let settings = state.settings().await;
    let candidates = if state.isolated {
        settings
            .game_paths
            .iter()
            .map(|p| {
                LibraryGame::new(
                    Store::Local,
                    p.game_id.to_string(),
                    p.game_id.to_string(),
                    Some(p.path.clone()),
                )
            })
            .collect()
    } else {
        library::catalogue(&settings)?.games
    };
    let prefs = LibraryPreferences::load_at(&state.data_dir.join("library.json"))?;
    let mut installations = Vec::new();
    for game in candidates {
        let (Some(path), Some(id)) = (&game.install_path, &game.game_id) else {
            continue;
        };
        if input.game_id.as_ref().is_some_and(|filter| filter != id) {
            continue;
        }
        let launch = prefs.launch_for(&game.id);
        let executable_dir = modde_games::resolve_game_plugin(id).map(|p| p.executable_dir(path));
        let executable = launch
            .executable
            .or_else(|| executable_dir.as_deref().and_then(single_executable));
        let prefix = library::context::installation_prefix(&game, &prefs.launch_for(&game.id))?;
        installations.push(
            json!({"installation": game, "executable_dir": executable_dir, "executable": executable,
            "proton_prefix": prefix, "optiscaler_wiki": wiki::lookup_by_game_id(id)}),
        );
    }
    Ok(json!({"installations": installations}))
}

fn single_executable(dir: &Path) -> Option<PathBuf> {
    let mut executables = std::fs::read_dir(dir)
        .ok()?
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        });
    let first = executables.next()?;
    executables.next().is_none().then_some(first)
}

async fn manage_game(state: &State, input: GameInput) -> Result<Value> {
    let _guard = state
        .mutation(!input.dry_run && !matches!(input.action, GameAction::ListInstances))
        .await?;
    if matches!(input.action, GameAction::AddCustom) {
        let spec: GameSpec = toml::from_str(&required(input.game_spec, "game_spec")?)?;
        spec.validate()?;
        let path = if input.dry_run {
            manage::user_game_path(&spec.id)
        } else {
            state.production_paths()?;
            let result = manage::add_user_game(&spec, false)?;
            registry::reload_registry();
            result.path
        };
        return Ok(json!({"dry_run": input.dry_run, "game_id": spec.id, "path": path}));
    }
    let id = state.game_id(input.game_id).await?;
    if matches!(input.action, GameAction::RemoveCustom) {
        let (path, _) =
            manage::read_user_game_spec(id.as_str())?.context("no custom game with that ID")?;
        if !input.dry_run {
            state.production_paths()?;
            manage::remove_user_game(id.as_str())?;
            registry::reload_registry();
        }
        return Ok(json!({"dry_run": input.dry_run, "path": path}));
    }
    let mut settings = state.settings.lock().await;
    if matches!(input.action, GameAction::ListInstances) {
        return Ok(
            json!({"instances": settings.game_paths.iter().filter(|p| p.game_id == id).collect::<Vec<_>>(),
            "selected": settings.game_path(&id)}),
        );
    }
    let path = std::path::absolute(required(input.install_path, "install_path")?)?;
    let path = modde_core::library::normalized_path(&path);
    let (_file_lock, mut next) =
        super::system::settings_for_patch(state, &settings, !input.dry_run)?;
    let index = next
        .game_paths
        .iter()
        .position(|p| p.game_id == id && modde_core::library::normalized_path(&p.path) == path);
    match input.action {
        GameAction::RegisterInstance => {
            ensure!(path.is_dir(), "install_path is not a directory");
            ensure!(index.is_none(), "installation is already registered");
            next.game_paths.push(GamePath {
                game_id: id.clone(),
                path: path.clone(),
            });
        }
        GameAction::SelectInstance => {
            let entry = next
                .game_paths
                .remove(index.context("installation is not registered")?);
            next.game_paths.insert(0, entry);
            next.selected_game = Some(id.to_string());
        }
        GameAction::RemoveInstance => {
            next.game_paths
                .remove(index.context("installation is not registered")?);
        }
        _ => unreachable!(),
    }
    if !input.dry_run {
        super::system::save_settings(state, &next)?;
        *settings = next;
    }
    Ok(json!({"dry_run": input.dry_run, "game_id": id, "path": path}))
}

async fn library_manage(state: &State, input: LibraryInput) -> Result<Value> {
    state.production_paths()?;
    let _guard = state
        .mutation(
            !input.dry_run && matches!(input.action, LibraryAction::Sync | LibraryAction::SetGpu),
        )
        .await?;
    if matches!(input.action, LibraryAction::Sync) {
        let prefs = LibraryPreferences::load()?;
        let id = required(input.steam_id.or(prefs.steam_id), "steam_id")?;
        ensure!(
            id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty(),
            "invalid Steam account ID"
        );
        if input.dry_run {
            return Ok(json!({"dry_run": true, "steam_id": id}));
        }
        let key = std::env::var("MODDE_STEAM_API_KEY")
            .context("set MODDE_STEAM_API_KEY in the server environment")?;
        let count = library::sync_steam(&id, &key).await?;
        return Ok(json!({"steam_id": id, "count": count}));
    }
    let catalogue = library::catalogue(&state.settings().await)?;
    if matches!(input.action, LibraryAction::List) {
        return Ok(json!({"games": catalogue.games, "notices": catalogue.notices}));
    }
    let id = required(input.installation_id, "installation_id")?;
    let game = catalogue
        .games
        .iter()
        .find(|g| g.id == id)
        .context("unknown installation ID")?;
    let prefs = LibraryPreferences::load()?;
    let mut launch = library::context::effective_settings(game, &catalogue.games, &prefs)?;
    match input.action {
        LibraryAction::Inspect => Ok(
            json!({"game": game, "launch": {"executable": launch.executable, "prefix": launch.prefix,
            "gpu_render_node": launch.gpu_render_node, "profile": launch.profile, "save_directory": launch.save_directory}}),
        ),
        LibraryAction::LaunchCommand => {
            if launch.executable.is_none() {
                return Ok(json!({"via_store": game.store.key(), "app_id": game.app_id}));
            }
            library::launch::validate(game, &launch, &catalogue.games)?;
            let command = library::launch::direct_command(game, &launch)?;
            let environment = command
                .get_envs()
                .map(|(key, value)| {
                    (
                        key.to_string_lossy(),
                        value.map(std::ffi::OsStr::to_string_lossy),
                    )
                })
                .collect::<std::collections::BTreeMap<_, _>>();
            Ok(
                json!({"program": command.get_program().to_string_lossy(), "args": command.get_args().map(std::ffi::OsStr::to_string_lossy).collect::<Vec<_>>(),
                "working_directory": command.get_current_dir(), "environment": environment}),
            )
        }
        LibraryAction::SetGpu => {
            launch.gpu_render_node.clone_from(&input.render_node);
            library::gpu::resolve(&launch)?;
            if !input.dry_run {
                LibraryPreferences::update(|p| {
                    p.launches
                        .entry(id)
                        .or_default()
                        .gpu_render_node
                        .clone_from(&input.render_node);
                })?;
            }
            Ok(json!({"dry_run": input.dry_run, "render_node": input.render_node}))
        }
        _ => unreachable!(),
    }
}

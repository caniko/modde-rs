//! In-process MCP front end for modde.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use modde_core::library::PendingSession;
use modde_core::profile::ProfileManager;
use modde_core::settings::{AppSettings, DbBackend};
use modde_core::{GameId, ModdeDb, Profile};
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Json};
use rmcp::model::{
    Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt, tool_handler};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Mutex, OwnedMutexGuard};

mod tools;

#[derive(Clone)]
pub struct ModdeMcpServer {
    state: Arc<State>,
    tool_router: ToolRouter<Self>,
}

struct State {
    profiles: ProfileManager,
    settings: Mutex<AppSettings>,
    config_path: Option<PathBuf>,
    mutations: Arc<Mutex<()>>,
    data_dir: PathBuf,
    db_path: Option<PathBuf>,
    isolated: bool,
}

impl ModdeMcpServer {
    /// Open the same settings, data directory and database as the CLI.
    pub async fn open() -> Result<Self> {
        let settings = AppSettings::load();
        let backend = std::env::var("MODDE_DATABASE_BACKEND")
            .ok()
            .as_deref()
            .and_then(DbBackend::parse)
            .unwrap_or(settings.database.backend);
        let db_path = (backend == DbBackend::Sqlite).then(modde_core::paths::db_path);
        let db = ModdeDb::open_with_settings(&settings).await?;
        Ok(Self::new(
            db,
            settings,
            modde_core::paths::modde_data_dir(),
            db_path,
            false,
        ))
    }

    /// Open an explicit SQLite database, without using the configured database
    /// backend or persisting settings to the user's configuration directory.
    pub async fn with_settings(settings: AppSettings, db_path: impl AsRef<Path>) -> Result<Self> {
        let db_path = std::path::absolute(db_path)?;
        let data_dir = db_path
            .parent()
            .context("database path has no parent")?
            .to_path_buf();
        let db = ModdeDb::open_at(&db_path).await?;
        Ok(Self::new(db, settings, data_dir, Some(db_path), true))
    }

    fn new(
        db: ModdeDb,
        settings: AppSettings,
        data_dir: PathBuf,
        db_path: Option<PathBuf>,
        isolated: bool,
    ) -> Self {
        Self {
            state: Arc::new(State {
                profiles: ProfileManager::with_db(db),
                settings: Mutex::new(settings),
                config_path: (!isolated).then(AppSettings::config_path),
                mutations: Arc::default(),
                data_dir,
                db_path,
                isolated,
            }),
            tool_router: Self::system_router()
                + Self::games_router()
                + Self::profiles_router()
                + Self::mods_router()
                + Self::deploy_router()
                + Self::nexus_router()
                + Self::wabbajack_router()
                + Self::optiscaler_router()
                + Self::extras_router(),
        }
    }
}

impl State {
    fn db(&self) -> &ModdeDb {
        self.profiles.db()
    }

    async fn settings(&self) -> AppSettings {
        self.settings.lock().await.clone()
    }

    async fn game_id(&self, game: Option<String>) -> Result<GameId> {
        let id = match game {
            Some(id) => id,
            None => self
                .settings
                .lock()
                .await
                .selected_game
                .clone()
                .context("specify game_id or select a game first")?,
        };
        ensure!(
            id.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                && !id.is_empty(),
            "invalid game ID"
        );
        Ok(GameId::from(
            modde_games::registry::resolve_game(&id).map_or(id.as_str(), |g| g.game_id),
        ))
    }

    async fn game_dir(&self, game: &GameId, game_dir: Option<PathBuf>) -> Result<PathBuf> {
        let settings = self.settings().await;
        let root = game_dir
            .or_else(|| settings.game_path(game).cloned())
            .or_else(|| {
                (!self.isolated)
                    .then(|| modde_games::detection::find_game_install(game))
                    .flatten()
            })
            .context("no install directory; register the game or provide game_dir")?;
        ensure!(
            root.is_dir(),
            "game directory does not exist: {}",
            root.display()
        );
        Ok(root.canonicalize()?)
    }

    async fn profile(&self, game: Option<String>, name: Option<String>) -> Result<Profile> {
        if let Some(name) = name {
            let game = match game {
                Some(id) => Some(self.game_id(Some(id)).await?),
                None => None,
            };
            return Ok(self.profiles.load(&name, game.as_ref()).await?);
        }
        let game_id = self.game_id(game).await?;
        let (id, _) = self
            .active_profile(&game_id)
            .await?
            .context("no active profile")?;
        Ok(self.db().load_profile_by_id(id).await?)
    }

    async fn active_profile(&self, game_id: &GameId) -> Result<Option<(i64, String)>> {
        let settings = self.settings().await;
        if !self.isolated {
            let configured = settings.game_path(game_id).is_some();
            match modde_games::library::context::for_game(&settings, game_id.as_str(), self.db())
                .await
            {
                Ok(context) => {
                    return Ok(self.db().get_active_profile(&context.saves.scope).await?);
                }
                Err(error) if configured => return Err(error),
                // No installation to scope by; keep the legacy game-wide key.
                Err(_) => {}
            }
        }
        Ok(self.db().get_active_profile(game_id).await?)
    }

    fn downloads(&self, settings: &AppSettings) -> PathBuf {
        settings
            .download_dir
            .clone()
            .unwrap_or_else(|| self.data_dir.join("downloads"))
    }

    async fn mutation(&self, write: bool) -> Result<Option<Mutation>> {
        if !write {
            return Ok(None);
        }
        let local = self.mutations.clone().lock_owned().await;
        let file = if self.isolated {
            None
        } else {
            let lock = modde_core::library::mutation_lock()?;
            ensure!(
                PendingSession::load_blocking()?.is_none(),
                "finish or recover the pending library session first"
            );
            Some(lock)
        };
        Ok(Some(Mutation {
            _local: local,
            _file: file,
        }))
    }

    fn production_paths(&self) -> Result<()> {
        ensure!(
            !self.isolated,
            "this operation uses the process-wide modde paths; use a server opened with isolated process data and config directories"
        );
        Ok(())
    }
}

struct Mutation {
    _local: OwnedMutexGuard<()>,
    _file: Option<std::fs::File>,
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for ModdeMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("modde-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions("Modde game mod management. Mutation tools default to dry-run; inspect the plan before passing dry_run=false.")
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        // The router cannot infer the shared output schema through ToolResult.
        let tools = self
            .tool_router
            .list_all()
            .into_iter()
            .map(rmcp::model::Tool::with_output_schema::<ToolOutput>)
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }
}

/// Start the MCP JSON-RPC server. Configure logging to stderr before calling.
pub async fn serve_stdio() -> Result<()> {
    ModdeMcpServer::open()
        .await?
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

#[derive(Serialize, JsonSchema)]
struct ToolOutput {
    /// Action-specific structured report.
    data: Value,
}

type ToolResult = std::result::Result<Json<ToolOutput>, ErrorData>;

fn respond(result: Result<Value>) -> ToolResult {
    result
        .map(|data| Json(ToolOutput { data }))
        .map_err(|error| ErrorData::internal_error(format!("{error:#}"), None))
}

fn encode(data: impl Serialize) -> Result<Value> {
    Ok(serde_json::to_value(data)?)
}

fn required<T>(value: Option<T>, field: &str) -> Result<T> {
    value.with_context(|| format!("{field} is required for this action"))
}

const fn dry_run_default() -> bool {
    true
}

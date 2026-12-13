use std::path::PathBuf;

use anyhow::Result;
use modde_games::tools::optiscaler::{self, wiki, workflow};
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{ModdeMcpServer, State, ToolResult, dry_run_default, encode, respond};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CatalogInput {
    game_id: Option<String>,
    /// Query upstream release providers, not only the local cache.
    #[serde(default)]
    upstream: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Scope {
    All,
    Game,
}

#[derive(Deserialize, JsonSchema)]
struct Target {
    scope: Scope,
    game_id: Option<String>,
    game_dir: Option<PathBuf>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    Apply,
    Remove,
    Restore,
}

#[derive(Deserialize, JsonSchema)]
#[allow(clippy::struct_excessive_bools)]
struct ConfigureInput {
    #[serde(flatten)]
    target: Target,
    action: Action,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
    #[serde(default)]
    allow_download: bool,
    #[serde(default)]
    include_prerequisites: bool,
    /// Accept online/anti-cheat warnings and include those games in the run.
    #[serde(default)]
    include_online_warnings: bool,
    #[serde(default)]
    adopt_unmanaged: bool,
    profile_id: Option<String>,
    /// Tool settings, including `ini_overrides`, `proxy_dll`, `release_tag` and `release_asset`.
    #[serde(default)]
    overrides: Map<String, Value>,
}

#[tool_router(router = optiscaler_router, vis = "pub(crate)")]
impl ModdeMcpServer {
    #[tool(
        description = "Browse the verified OptiScaler Wiki catalogue, cached releases, optional upstream releases and GPU recommendations."
    )]
    async fn optiscaler_catalog(&self, Parameters(input): Parameters<CatalogInput>) -> ToolResult {
        respond(catalog(&self.state, input).await)
    }

    #[tool(
        description = "Audit one installation or all detected installed games against verified OptiScaler configurations."
    )]
    async fn optiscaler_audit(&self, Parameters(input): Parameters<Target>) -> ToolResult {
        respond(audit(&self.state, input).await)
    }

    #[tool(
        description = "Plan or apply OptiScaler changes, remove managed files, or restore a backup for one or all installations."
    )]
    async fn optiscaler_configure(
        &self,
        Parameters(input): Parameters<ConfigureInput>,
    ) -> ToolResult {
        respond(configure(&self.state, input).await)
    }
}

async fn catalog(state: &State, input: CatalogInput) -> Result<Value> {
    let entries = match input.game_id {
        Some(id) => wiki::lookup_by_game_id(&id).into_iter().collect::<Vec<_>>(),
        None => wiki::all_wiki_entries().iter().collect(),
    };
    let releases = if input.upstream {
        Some(optiscaler::list_optiscaler_releases().await?.into_iter().map(|r| json!({"tag": r.tag, "assets": r.assets.iter().map(|a| &a.name).collect::<Vec<_>>() })).collect::<Vec<_>>())
    } else {
        None
    };
    let mut cached = match std::fs::read_dir(state.data_dir.join("tools/optiscaler")) {
        Ok(entries) => entries
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    cached.sort();
    Ok(
        json!({"wiki": entries, "hardware": workflow::detect_hardware(), "upstream_releases": releases, "cached": cached}),
    )
}

async fn audit(state: &State, target: Target) -> Result<Value> {
    match target.scope {
        Scope::All => encode(
            workflow::audit_installed_games_optiscaler(state.db(), &state.settings().await).await?,
        ),
        Scope::Game => {
            let id = state.game_id(target.game_id).await?;
            let root = state.game_dir(&id, target.game_dir).await?;
            encode(workflow::audit_game_optiscaler(state.db(), id.as_str(), &root).await?)
        }
    }
}

async fn configure(state: &State, input: ConfigureInput) -> Result<Value> {
    let _guard = state.mutation(!input.dry_run).await?;
    let options = workflow::OptiScalerConfigureOptions {
        action: match input.action {
            Action::Apply => workflow::OptiScalerConfigureAction::Apply,
            Action::Remove => workflow::OptiScalerConfigureAction::Remove,
            Action::Restore => workflow::OptiScalerConfigureAction::Restore,
        },
        dry_run: input.dry_run,
        allow_download: input.allow_download && !input.dry_run && !state.isolated,
        allow_prerequisite_mod: input.include_prerequisites,
        allow_online: input.include_online_warnings,
        adopt_unmanaged: input.adopt_unmanaged,
        profile_id: input.profile_id,
        backup_data_dir: state.isolated.then(|| state.data_dir.clone()),
        registered_only: state.isolated,
        overrides: input.overrides,
    };
    match input.target.scope {
        Scope::All => encode(
            workflow::configure_all_optiscaler(state.db(), &state.settings().await, &options)
                .await?,
        ),
        Scope::Game => {
            let id = state.game_id(input.target.game_id).await?;
            let root = state.game_dir(&id, input.target.game_dir).await?;
            encode(
                workflow::configure_game_optiscaler(state.db(), id.as_str(), &root, &options)
                    .await?,
            )
        }
    }
}

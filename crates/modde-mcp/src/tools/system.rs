use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use modde_core::GameId;
use modde_core::settings::AppSettings;
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ModdeMcpServer, State, ToolResult, dry_run_default, respond};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    Get,
    Set,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConfigInput {
    action: Action,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
    download_dir: Option<PathBuf>,
    #[serde(default)]
    clear_download_dir: bool,
    selected_game: Option<String>,
    theme: Option<String>,
    update_check_enabled: Option<bool>,
}

#[tool_router(router = system_router, vis = "pub(crate)")]
impl ModdeMcpServer {
    #[tool(
        description = "Report modde version, active profile, storage paths, Nexus authentication source, and host GPU."
    )]
    async fn modde_status(&self, Parameters(_): Parameters<Empty>) -> ToolResult {
        respond(status(&self.state).await)
    }

    #[tool(
        description = "Read or update safe application settings. Set defaults to a dry run. Credentials are never returned."
    )]
    async fn config_manage(&self, Parameters(input): Parameters<ConfigInput>) -> ToolResult {
        respond(config(&self.state, input).await)
    }
}

async fn status(state: &State) -> Result<Value> {
    use modde_core::{instance::InstanceRegistry, library::LaunchSettings};
    let settings = state.settings().await;
    let active = match settings.selected_game.as_deref() {
        Some(id) => state.active_profile(&GameId::from(id)).await?,
        None => None,
    };
    let launch = LaunchSettings::default();
    let instance = (!state.isolated)
        .then(InstanceRegistry::load)
        .and_then(|r| r.active);
    let backend = if state.db_path.is_some() {
        "sqlite"
    } else {
        "postgres"
    };
    let url = if backend == "postgres" {
        std::env::var("MODDE_DATABASE_URL")
            .ok()
            .or(settings.database.url.clone())
            .as_deref()
            .and_then(safe_url)
    } else {
        None
    };
    Ok(
        json!({"version": env!("CARGO_PKG_VERSION"), "database": {"backend": backend, "path": state.db_path, "url": url},
            "active_game": settings.selected_game, "active_instance": instance,
            "active_profile": active.map(|(id, name)| json!({"id": id, "name": name})),
            "data_dir": state.data_dir, "download_dir": state.downloads(&settings), "staging_dir": state.data_dir.join("staging"),
            "nexus_auth": super::nexus::auth_status(state).await,
            "gpu": modde_games::gpu::detect_gpu_arch(), "render_node": modde_games::library::gpu::configured_node(&launch),
            "manager_bin": std::env::var_os("MODDE_MANAGER_BIN").map(PathBuf::from),
            "manager_config": std::env::var_os("MODDE_MANAGER_CONFIG").map(PathBuf::from)
        }),
    )
}

fn safe_url(raw: &str) -> Option<String> {
    let mut url = url::Url::parse(raw).ok()?;
    url.set_password(None).ok()?;
    url.set_username("").ok()?;
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

fn view(settings: &AppSettings) -> Value {
    json!({"download_dir": settings.download_dir, "selected_game": settings.selected_game,
        "theme": settings.theme, "game_paths": settings.game_paths, "update_check": settings.update_check,
        "database": {"backend": settings.database.backend, "url": settings.database.url.as_deref().and_then(safe_url),
            "host": settings.database.host, "port": settings.database.port, "dbname": settings.database.dbname, "user": settings.database.user},
        "doctor": {"local_model": settings.doctor.llm.local_model, "remote_model": settings.doctor.llm.remote_model,
            "timeout_seconds": settings.doctor.llm.timeout_seconds, "max_context_bytes": settings.doctor.llm.max_context_bytes}
    })
}

async fn config(state: &State, input: ConfigInput) -> Result<Value> {
    if matches!(input.action, Action::Get) {
        return Ok(view(&state.settings().await));
    }
    let _guard = state.mutation(!input.dry_run).await?;
    ensure!(
        !(input.clear_download_dir && input.download_dir.is_some()),
        "choose either download_dir or clear_download_dir"
    );
    let selected = match input.selected_game {
        Some(game) => Some(state.game_id(Some(game)).await?.to_string()),
        None => None,
    };
    let mut settings = state.settings.lock().await;
    let (_file_lock, mut next) = settings_for_patch(state, &settings, !input.dry_run)?;
    if input.clear_download_dir {
        next.download_dir = None;
    }
    if let Some(path) = input.download_dir {
        next.download_dir = Some(std::path::absolute(path)?);
    }
    if let Some(game) = selected {
        next.selected_game = Some(game);
    }
    if let Some(theme) = input.theme {
        next.theme = theme;
    }
    if let Some(enabled) = input.update_check_enabled {
        next.update_check.enabled = enabled;
    }
    let report = json!({"dry_run": input.dry_run, "settings": view(&next)});
    if !input.dry_run {
        save_settings(state, &next)?;
        *settings = next;
    }
    Ok(report)
}

pub(super) fn settings_for_patch(
    state: &State,
    in_memory: &AppSettings,
    write: bool,
) -> Result<(Option<std::fs::File>, AppSettings)> {
    let Some(path) = &state.config_path else {
        return Ok((None, in_memory.clone()));
    };
    let lock = write
        .then(|| modde_core::library::lock_file(&path.with_extension("lock")))
        .transpose()?;
    let settings = match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => AppSettings::default(),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    Ok((lock, settings))
}

pub(super) fn save_settings(state: &State, settings: &AppSettings) -> Result<()> {
    let Some(path) = &state.config_path else {
        return Ok(());
    };
    persist_settings(path, settings)
}

fn persist_settings(path: &Path, settings: &AppSettings) -> Result<()> {
    let dir = path.parent().context("missing settings directory")?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(toml::to_string_pretty(settings)?.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn database_url_never_exposes_userinfo_or_query_credentials() {
        let url = super::safe_url(
            "postgresql://dbuser:secret@localhost:5432/modde?password=other#secret",
        );
        assert_eq!(url.as_deref(), Some("postgresql://localhost:5432/modde"));
    }

    #[tokio::test]
    async fn config_set_preserves_cli_changes_made_after_server_startup() {
        use super::*;
        let temp = tempfile::tempdir().unwrap();
        let mut server =
            ModdeMcpServer::with_settings(AppSettings::default(), temp.path().join("db.sqlite"))
                .await
                .unwrap();
        let path = temp.path().join("settings.toml");
        std::sync::Arc::get_mut(&mut server.state)
            .unwrap()
            .config_path = Some(path.clone());
        let cli = AppSettings {
            download_dir: Some(temp.path().join("cli-downloads")),
            selected_game: Some("cyberpunk2077".into()),
            ..AppSettings::default()
        };
        cli.save_to(&path);
        config(
            &server.state,
            serde_json::from_value(json!({
                "action": "set", "dry_run": false, "theme": "dark"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        let saved = AppSettings::load_from(&path);
        assert_eq!(saved.theme, "dark");
        assert_eq!(saved.download_dir, cli.download_dir);
        assert_eq!(saved.selected_game, cli.selected_game);
    }
}

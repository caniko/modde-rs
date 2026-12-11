use std::time::Duration;

use anyhow::{Context, Result, ensure};
use modde_core::nexus_id::validate_game_domain;
use modde_core::{EnabledMod, GameId, LoadOrderLock, LockReason, NexusModId, ProfileSource};
use modde_sources::nexus::{
    api::{NexusApi, NexusMod, NexusModFile},
    auth, cdn,
};
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ModdeMcpServer, State, ToolResult, dry_run_default, encode, required, respond};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    AuthStatus,
    Search,
    ModInfo,
    ModFiles,
    CollectionInfo,
    CollectionPreflight,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BrowseInput {
    action: Action,
    game_id: Option<String>,
    domain: Option<String>,
    query: Option<String>,
    page: Option<u32>,
    mod_id: Option<u64>,
    slug: Option<String>,
    revision: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CollectionInput {
    slug: String,
    revision: Option<u64>,
    profile: Option<String>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[tool_router(router = nexus_router, vis = "pub(crate)")]
impl ModdeMcpServer {
    #[tool(
        description = "Inspect Nexus authentication, search games' mods, browse mod files and preview a collection transaction."
    )]
    async fn nexus_browse(&self, Parameters(input): Parameters<BrowseInput>) -> ToolResult {
        respond(browse(&self.state, input).await)
    }

    #[tool(
        description = "Resolve a Nexus Collection revision and plan its locked profile. Set dry_run=false to download and install."
    )]
    async fn nexus_collection(&self, Parameters(input): Parameters<CollectionInput>) -> ToolResult {
        respond(collection(&self.state, input).await)
    }
}

pub(super) fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_mins(5))
        .build()?)
}

async fn credentials(state: &State) -> Result<(String, &'static str)> {
    if state.isolated {
        let key = state.settings.lock().await.nexus_api_key.trim().to_owned();
        ensure!(
            !key.is_empty(),
            "no Nexus credentials configured in injected settings"
        );
        return Ok((key, "settings.toml"));
    }
    let loaded = auth::load_api_key_with_source()?;
    Ok((loaded.key, loaded.source.label()))
}

pub(super) async fn auth_status(state: &State) -> Value {
    match credentials(state).await {
        Ok((_, source)) => json!({"configured": true, "source": source}),
        Err(_) => json!({"configured": false}),
    }
}

pub(super) async fn api(state: &State) -> Result<(reqwest::Client, String, NexusApi)> {
    let client = client()?;
    let (key, _) = credentials(state).await?;
    let api = NexusApi::new(client.clone(), key.clone());
    Ok((client, key, api))
}

pub(super) fn domain(game_id: &GameId) -> Result<&str> {
    let domain = modde_games::registry::resolve_game(game_id.as_str())
        .and_then(|g| g.nexus_domain)
        .unwrap_or(game_id.as_str());
    validate_game_domain(domain)?;
    Ok(domain)
}

fn mod_info(m: &NexusMod) -> Value {
    json!({"mod_id": m.mod_id, "name": m.name, "summary": m.summary, "description": m.description,
        "version": m.version, "author": m.author, "picture_url": m.picture_url, "domain": m.domain_name, "endorsements": m.endorsement_count})
}

fn mod_file(f: &NexusModFile) -> Value {
    json!({"file_id": f.file_id, "name": f.name, "file_name": f.file_name, "version": f.version,
        "size_kb": f.size_kb, "category": f.category_name, "uploaded_timestamp": f.uploaded_timestamp})
}

fn validate_slug(slug: &str) -> Result<()> {
    ensure!(
        !slug.is_empty() && slug.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
        "invalid collection slug"
    );
    Ok(())
}

async fn browse(state: &State, input: BrowseInput) -> Result<Value> {
    if matches!(input.action, Action::AuthStatus) {
        return Ok(auth_status(state).await);
    }
    let (_, _, api) = api(state).await?;
    if matches!(
        input.action,
        Action::CollectionInfo | Action::CollectionPreflight
    ) {
        let slug = required(input.slug, "slug")?;
        validate_slug(&slug)?;
        let manifest = api.get_collection_by_slug(&slug, input.revision).await?;
        return if matches!(input.action, Action::CollectionInfo) {
            encode(manifest)
        } else {
            encode(modde_sources::resolution::preflight_collection_transaction(
                &manifest,
            )?)
        };
    }
    let domain = match input.domain {
        Some(domain) => domain,
        None => domain(&state.game_id(input.game_id).await?)?.to_owned(),
    };
    validate_game_domain(&domain)?;
    match input.action {
        Action::ModInfo => Ok(mod_info(
            &api.get_mod(&domain, NexusModId::from(required(input.mod_id, "mod_id")?))
                .await?,
        )),
        Action::ModFiles => {
            let files = api
                .get_mod_files(&domain, NexusModId::from(required(input.mod_id, "mod_id")?))
                .await?;
            Ok(json!({"files": files.files.iter().map(mod_file).collect::<Vec<_>>()}))
        }
        Action::Search => {
            let query = required(input.query, "query")?;
            let page = input.page.unwrap_or(1);
            let mods = api.search_mods_gql(&domain, &query, page).await?;
            Ok(json!({
                "page": page,
                "mods": mods.iter().map(|m| json!({
                    "mod_id": m.mod_id, "name": m.name, "summary": m.summary,
                    "version": m.version, "author": m.author, "picture_url": m.picture_url,
                    "endorsements": m.endorsements, "game_domain": m.game_domain,
                })).collect::<Vec<_>>()
            }))
        }
        _ => unreachable!(),
    }
}

async fn collection(state: &State, input: CollectionInput) -> Result<Value> {
    use modde_core::{TransactionPackage, TransactionVersion};
    validate_slug(&input.slug)?;
    let _guard = state.mutation(!input.dry_run).await?;
    let (client, key, api) = api(state).await?;
    let manifest = api
        .get_collection_by_slug(&input.slug, input.revision)
        .await?;
    let plan = modde_sources::resolution::preflight_collection_transaction(&manifest)?;
    let domain = &manifest.game.domain_name;
    validate_game_domain(domain)?;
    let game_id = modde_games::registry::resolve_game_by_nexus_domain(domain)
        .map_or(domain.as_str(), |g| g.game_id);
    let profile_name = input.profile.unwrap_or_else(|| input.slug.clone());
    let mut profile = super::profiles::new_profile(state, profile_name, GameId::from(game_id))?;
    let version = manifest.version.version;
    profile.source = ProfileSource::NexusCollection {
        slug: input.slug.clone(),
        version: version.clone(),
    };
    profile.load_order_lock = Some(LoadOrderLock::now(LockReason::NexusCollection {
        slug: input.slug,
        version,
    }));
    if input.dry_run {
        return Ok(json!({"dry_run": true, "profile": profile, "transaction": plan}));
    }
    ensure!(
        !manifest.mods.iter().any(|m| m.patch.is_some()),
        "this collection requires patch artifacts; import it with a patch-aware installer"
    );
    let store = state.data_dir.join("store");
    for artifact in plan.artifacts {
        let (
            TransactionPackage::NexusMod { mod_id, .. },
            TransactionVersion::NexusFile { file_id },
        ) = (artifact.package, artifact.version)
        else {
            anyhow::bail!("collection resolved to a non-Nexus artifact");
        };
        let id = super::mods::nexus_artifact_id(
            domain,
            mod_id,
            file_id,
            super::mods::NexusArtifact::CollectionRaw,
        );
        let destination = store.join(&id);
        if !destination.is_dir() {
            let file = api
                .get_mod_files(domain, mod_id)
                .await?
                .files
                .into_iter()
                .find(|f| f.file_id == file_id)
                .context("collection file not found")?;
            let filename = modde_core::fs::safe_file_name(&file.file_name)
                .context("invalid archive file name")?;
            let url = cdn::generate_download_link(&client, &key, domain, mod_id, file_id).await?;
            let tmp = tempfile::tempdir()?;
            let archive = tmp.path().join(filename);
            super::mods::download(&client, &url, &archive).await?;
            stage_collection_archive(&store, &archive, &destination).await?;
        }
        profile.mods.push(EnabledMod {
            mod_id: id,
            display_name: Some(artifact.display_name),
            enabled: artifact.enabled_by_default,
            version: artifact.display_version,
            nexus_mod_id: Some(mod_id),
            nexus_file_id: Some(file_id),
            nexus_game_domain: Some(domain.clone()),
            ..Default::default()
        });
    }
    let id = state.profiles.create(&profile).await?;
    Ok(json!({"dry_run": false, "id": id, "profile": profile}))
}

pub(super) async fn stage_collection_archive(
    store: &std::path::Path,
    archive: &std::path::Path,
    destination: &std::path::Path,
) -> Result<()> {
    tokio::fs::create_dir_all(store).await?;
    let stage = tempfile::tempdir_in(store)?;
    modde_core::installer::extract_archive(archive, stage.path())?;
    tokio::fs::rename(stage.path(), destination).await?;
    Ok(())
}

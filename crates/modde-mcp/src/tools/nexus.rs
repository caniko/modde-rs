use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use fomod_oxide::{DeclarativeConfig, ModuleConfig};
use modde_core::installer::{self, InstallMethod, InstallProbe};
use modde_core::nexus_id::validate_game_domain;
use modde_core::{EnabledMod, GameId, LoadOrderLock, LockReason, NexusModId, ProfileSource};
use modde_sources::nexus::{
    api::{NexusApi, NexusMod, NexusModFile},
    auth, cdn,
};
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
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
    let mut guard = state.mutation(!input.dry_run).await?;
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
            super::mods::NexusArtifact::CollectionAnalyzed,
        );
        let destination = store.join(&id);
        let receipt = state
            .data_dir
            .join("collection-installs")
            .join(format!("{id}.json"));
        let install = match read_collection_install(&destination, &receipt)? {
            Some(install) => install,
            None => {
                let file = api
                    .get_mod_files(domain, mod_id)
                    .await?
                    .files
                    .into_iter()
                    .find(|f| f.file_id == file_id)
                    .context("collection file not found")?;
                let filename = modde_core::fs::safe_file_name(&file.file_name)
                    .context("invalid archive file name")?;
                let url =
                    cdn::generate_download_link(&client, &key, domain, mod_id, file_id).await?;
                let tmp = tempfile::tempdir()?;
                let archive = tmp.path().join(filename);
                super::mods::download(&client, &url, &archive).await?;
                let game = profile.game_id.clone();
                let (install, held_guard) = tokio::task::spawn_blocking(move || {
                    let _tmp = tmp;
                    let install =
                        stage_collection_archive(&game, &archive, &destination, &receipt)?;
                    Ok::<_, anyhow::Error>((install, guard))
                })
                .await??;
                guard = held_guard;
                install
            }
        };
        profile.mods.push(EnabledMod {
            mod_id: id,
            display_name: Some(artifact.display_name),
            enabled: artifact.enabled_by_default,
            version: artifact.display_version,
            nexus_mod_id: Some(mod_id),
            nexus_file_id: Some(file_id),
            nexus_game_domain: Some(domain.clone()),
            fomod_config: match &install.method {
                InstallMethod::Fomod { config_toml, .. } => config_toml.clone(),
                _ => None,
            },
            install_method: Some(install.method),
            source_archive_hash: Some(install.source_archive_hash),
            ..Default::default()
        });
    }
    let id = state.profiles.create(&profile).await?;
    Ok(json!({"dry_run": false, "id": id, "profile": profile}))
}

#[derive(Debug, Deserialize, Serialize)]
struct CollectionInstall {
    method: InstallMethod,
    source_archive_hash: String,
}

fn read_collection_install(
    destination: &Path,
    receipt: &Path,
) -> Result<Option<CollectionInstall>> {
    match destination.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(metadata) => ensure!(
            metadata.is_dir(),
            "collection artifact path is not a directory: {}",
            destination.display()
        ),
    }
    let data = std::fs::read(receipt).with_context(|| {
        format!(
            "cannot read collection install metadata {}",
            receipt.display()
        )
    })?;
    Ok(Some(serde_json::from_slice(&data).with_context(|| {
        format!("invalid collection install metadata {}", receipt.display())
    })?))
}

fn stage_collection_archive(
    game: &GameId,
    archive: &Path,
    destination: &Path,
    receipt: &Path,
) -> Result<CollectionInstall> {
    let extracted = tempfile::tempdir()?;
    installer::extract_archive(archive, extracted.path())?;
    let probe = modde_games::resolve_game_plugin(game.as_str())
        .map_or_else(InstallProbe::noop, modde_games::game_probe);
    let hash = installer::xxh64_file_hex(archive)?;
    let mut plan = installer::analyze(extracted.path(), &probe, hash)?;
    if let InstallMethod::Fomod {
        module_config,
        config_toml,
    } = &mut plan.method
        && config_toml.is_none()
    {
        let source_root = extracted.path().join(
            plan.strip_prefix
                .as_deref()
                .unwrap_or_else(|| Path::new("")),
        );
        let xml = std::fs::read_to_string(source_root.join(module_config))?;
        let config = ModuleConfig::parse(&xml)?;
        let defaults = DeclarativeConfig::from_defaults(&xml, &config.module_name.value, &config);
        defaults
            .apply(&xml, &mut fomod_oxide::Installer::new(config))
            .with_context(|| {
                format!(
                    "collection artifact requires installer choices (fomod); import it standalone: {}",
                    archive.display()
                )
            })?;
        *config_toml = Some(toml::to_string(&defaults)?);
    }
    ensure!(
        plan.method.is_ready(),
        "collection artifact requires installer choices or a supported layout ({}); import it standalone: {}",
        plan.method.label(),
        archive.display()
    );
    let store = destination
        .parent()
        .context("missing collection store path")?;
    std::fs::create_dir_all(store)?;
    let stage = tempfile::tempdir_in(store)?;
    // Some installers use the final store basename as the deployed mod name.
    let staged = stage.path().join(
        destination
            .file_name()
            .context("missing collection artifact ID")?,
    );
    installer::execute(&mut plan, extracted.path(), &staged)?;
    let install = CollectionInstall {
        method: plan.method,
        source_archive_hash: plan.source_archive_hash,
    };
    // Readers require the directory too; an interrupted rename can be retried.
    modde_core::library::atomic_json(receipt, &install)?;
    std::fs::rename(staged, destination)?;
    Ok(install)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn write_archive(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for &(name, contents) in files {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(contents).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn collection_archive_stages_wrapper_overlay_without_touching_raw_artifact() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("mod.zip");
        write_archive(&archive, &[("Wrapper/mod.dll", b"mod data")]);
        let store = temp.path().join("store");
        let raw = store.join("nexus-collection-raw_test_1_2");
        std::fs::create_dir_all(raw.join("Wrapper")).unwrap();
        std::fs::write(raw.join("Wrapper/mod.dll"), b"published raw data").unwrap();
        let id = super::super::mods::nexus_artifact_id(
            "test",
            1_u64.into(),
            2_u64.into(),
            super::super::mods::NexusArtifact::CollectionAnalyzed,
        );
        let destination = store.join(&id);
        let receipt = temp.path().join(format!("{id}.json"));
        stage_collection_archive(
            &GameId::from("unknown-game"),
            &archive,
            &destination,
            &receipt,
        )
        .unwrap();
        let cached = read_collection_install(&destination, &receipt)
            .unwrap()
            .unwrap();
        assert!(matches!(cached.method, InstallMethod::DllOverlay { .. }));
        assert_eq!(
            cached.source_archive_hash,
            installer::xxh64_file_hex(&archive).unwrap()
        );
        assert_eq!(
            std::fs::read(destination.join("__dll_overlay__/mod.dll")).unwrap(),
            b"mod data"
        );
        assert!(!destination.join("Wrapper").exists());
        assert_eq!(
            std::fs::read(raw.join("Wrapper/mod.dll")).unwrap(),
            b"published raw data"
        );
    }

    #[test]
    fn collection_archive_only_publishes_executable_fomod_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let game = GameId::from("unknown-game");
        for (plugin_type, executable) in [("Recommended", true), ("Optional", false)] {
            let xml = format!(
                r#"<config><moduleName>Fixture</moduleName>
                <installSteps order="Explicit"><installStep name="Textures">
                <optionalFileGroups order="Explicit"><group name="Mode" type="SelectExactlyOne">
                <plugins order="Explicit">
                <plugin name="High"><description>High</description>
                <files><file source="hi.dds" destination="textures/tex.dds"/></files>
                <typeDescriptor><type name="{plugin_type}"/></typeDescriptor></plugin>
                <plugin name="Low"><description>Low</description>
                <files><file source="lo.dds" destination="textures/tex.dds"/></files>
                <typeDescriptor><type name="Optional"/></typeDescriptor></plugin>
                </plugins></group></optionalFileGroups></installStep></installSteps></config>"#
            );
            let archive = temp.path().join(format!("{plugin_type}.zip"));
            write_archive(
                &archive,
                &[
                    ("Wrapper/fomod/ModuleConfig.xml", xml.as_bytes()),
                    ("Wrapper/hi.dds", b"high"),
                    ("Wrapper/lo.dds", b"low"),
                ],
            );
            let destination = temp.path().join("store").join(plugin_type);
            let receipt = temp.path().join(format!("{plugin_type}.json"));
            let result = stage_collection_archive(&game, &archive, &destination, &receipt);
            if executable {
                assert!(matches!(
                    result.unwrap().method,
                    InstallMethod::Fomod {
                        config_toml: Some(_),
                        ..
                    }
                ));
                assert_eq!(
                    std::fs::read(destination.join("textures/tex.dds")).unwrap(),
                    b"high"
                );
                assert!(!destination.join("fomod").exists());
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("requires installer choices")
                );
                assert!(!destination.exists());
                assert!(!receipt.exists());
            }
        }
    }
}

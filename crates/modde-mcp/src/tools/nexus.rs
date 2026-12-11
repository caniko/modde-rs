use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Component, Path};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use fomod_oxide::{DeclarativeConfig, ModuleConfig};
use modde_core::installer::{
    self, InstallMethod, InstallPlan, InstallProbe, InstallStatus, StagedFile,
};
use modde_core::nexus_id::validate_game_domain;
use modde_core::profile::Profile;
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
    let mut collection = CollectionProfile {
        profile,
        installed: Vec::with_capacity(plan.artifacts.len()),
    };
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
                let game = collection.profile.game_id.clone();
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
        collection.add(
            EnabledMod {
                mod_id: id,
                display_name: Some(artifact.display_name),
                enabled: artifact.enabled_by_default,
                version: artifact.display_version,
                nexus_mod_id: Some(mod_id),
                nexus_file_id: Some(file_id),
                nexus_game_domain: Some(domain.clone()),
                ..Default::default()
            },
            install,
        );
    }
    let id = collection.publish(state).await?;
    Ok(json!({"dry_run": false, "id": id, "profile": collection.profile}))
}

struct CollectionProfile {
    profile: Profile,
    installed: Vec<(String, Vec<StagedFile>)>,
}

impl CollectionProfile {
    fn add(&mut self, mut entry: EnabledMod, plan: InstallPlan) {
        if let InstallMethod::Fomod { config_toml, .. } = &plan.method {
            entry.fomod_config.clone_from(config_toml);
        }
        entry.install_method = Some(plan.method);
        entry.source_archive_hash = Some(plan.source_archive_hash);
        entry.install_status = Some(InstallStatus::Installed);
        self.installed
            .push((entry.mod_id.clone(), plan.staged_files));
        self.profile.mods.push(entry);
    }

    async fn publish(&self, state: &State) -> Result<i64> {
        Ok(state
            .db()
            .create_profile_with_metadata(&self.profile, &self.installed, &[], &[])
            .await?)
    }
}

fn read_collection_install(destination: &Path, receipt: &Path) -> Result<Option<InstallPlan>> {
    match destination.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(metadata) => ensure!(
            metadata.is_dir(),
            "collection artifact path is not a directory: {}",
            destination.display()
        ),
    }
    ensure!(
        receipt.symlink_metadata()?.is_file(),
        "collection install metadata is not a regular file: {}",
        receipt.display()
    );
    let data = std::fs::read(receipt).with_context(|| {
        format!(
            "cannot read collection install metadata {}",
            receipt.display()
        )
    })?;
    let plan = serde_json::from_slice(&data)
        .with_context(|| format!("invalid collection install metadata {}", receipt.display()))?;
    validate_collection_install(&plan, destination)
        .with_context(|| format!("invalid collection install metadata {}", receipt.display()))?;
    Ok(Some(plan))
}

fn collection_relative_path(path: &str) -> Result<&Path> {
    let relative = Path::new(path);
    ensure!(
        !path.is_empty()
            && !path.contains(['\\', '\0'])
            && relative
                .components()
                .all(|component| matches!(component, Component::Normal(_))),
        "invalid collection file path: {path}"
    );
    Ok(relative)
}

fn validate_collection_install(plan: &InstallPlan, destination: &Path) -> Result<()> {
    ensure!(
        !plan.staged_files.is_empty(),
        "collection artifact has no executed file manifest: {}",
        destination.display()
    );
    ensure!(
        plan.method.is_ready()
            && plan.source_archive_hash.len() == 16
            && plan
                .source_archive_hash
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit()),
        "collection artifact has invalid installer provenance: {}",
        destination.display()
    );
    let mut seen = HashSet::with_capacity(plan.staged_files.len());
    let mut path = destination.to_path_buf();
    for file in &plan.staged_files {
        let relative = collection_relative_path(&file.rel_path)?;
        collection_relative_path(&file.origin_rel_path)?;
        ensure!(
            seen.insert(relative),
            "duplicate collection file: {}",
            file.rel_path
        );
        let mut components = relative.components().peekable();
        while let Some(component) = components.next() {
            path.push(component);
            let metadata = path
                .symlink_metadata()
                .with_context(|| format!("cannot inspect collection file {}", path.display()))?;
            ensure!(
                if components.peek().is_some() {
                    metadata.is_dir()
                } else {
                    metadata.is_file() && metadata.len() == file.size
                },
                "collection file differs from executed install: {}",
                path.display()
            );
        }
        path.clear();
        path.push(destination);
    }
    Ok(())
}

fn stage_collection_archive(
    game: &GameId,
    archive: &Path,
    destination: &Path,
    receipt: &Path,
) -> Result<InstallPlan> {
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
    validate_collection_install(&plan, &staged)?;
    // Readers require the directory too; an interrupted rename can be retried.
    modde_core::library::atomic_json(receipt, &plan)?;
    std::fs::rename(staged, destination)?;
    Ok(plan)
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

    #[tokio::test]
    async fn collection_archive_exports_hashed_manifests_for_fresh_and_cached_installs() {
        use modde_core::lockfile::{ExportOptions, export_profile_lock_at};
        use modde_core::settings::AppSettings;

        let temp = tempfile::tempdir().unwrap();
        let server =
            ModdeMcpServer::with_settings(AppSettings::default(), temp.path().join("modde.db"))
                .await
                .unwrap();
        let state = &server.state;
        let game = GameId::from("unknown-game");
        let archive = temp.path().join("mod.zip");
        write_archive(&archive, &[("Wrapper/mod.dll", b"mod data")]);
        let hash = installer::xxh64_file_hex(&archive).unwrap();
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
        assert!(
            read_collection_install(&destination, &receipt)
                .unwrap()
                .is_none()
        );
        let fresh = stage_collection_archive(&game, &archive, &destination, &receipt).unwrap();
        std::fs::remove_file(archive).unwrap();
        let cached = read_collection_install(&destination, &receipt)
            .unwrap()
            .unwrap();
        assert_eq!(cached.strip_prefix, fresh.strip_prefix);
        for (name, plan) in [("fresh", fresh), ("cached", cached)] {
            let mut profile =
                super::super::profiles::new_profile(state, name.into(), game.clone()).unwrap();
            profile.source = ProfileSource::NexusCollection {
                slug: "fixture".into(),
                version: "1".into(),
            };
            let mut collection = CollectionProfile {
                profile,
                installed: Vec::new(),
            };
            collection.add(
                EnabledMod {
                    mod_id: id.clone(),
                    enabled: true,
                    nexus_mod_id: Some(1_u64.into()),
                    nexus_file_id: Some(2_u64.into()),
                    nexus_game_domain: Some("test".into()),
                    ..Default::default()
                },
                plan,
            );
            collection.publish(state).await.unwrap();
            let persisted = state.db().load_profile(name, &game).await.unwrap();
            assert_eq!(
                persisted.mods[0].install_status,
                Some(InstallStatus::Installed)
            );
            let lock = export_profile_lock_at(
                state.db(),
                &persisted,
                ExportOptions {
                    allow_incomplete: false,
                },
                temp.path(),
            )
            .await
            .unwrap();
            assert!(lock.payload.reproducible);
            let entry = &lock.payload.mods[0];
            assert!(matches!(
                entry.install_method,
                Some(InstallMethod::DllOverlay { .. })
            ));
            assert_eq!(entry.source_archive_hash.as_deref(), Some(hash.as_str()));
            let [file] = entry.files.as_slice() else {
                panic!("expected one locked file");
            };
            assert_eq!(file.rel_path, "__dll_overlay__/mod.dll");
            assert_eq!(file.origin_rel_path, "Wrapper/mod.dll");
            assert_eq!(file.size, 8);
            assert_eq!(file.sha256, modde_core::hash::sha256_hex(b"mod data"));
        }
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
    fn collection_archive_rejects_receipts_without_an_executed_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("mod.zip");
        write_archive(&archive, &[("Wrapper/mod.dll", b"mod data")]);
        let destination = temp.path().join("store").join("fixture");
        let receipt = temp.path().join("receipt.json");
        let plan =
            stage_collection_archive(&"unknown-game".into(), &archive, &destination, &receipt)
                .unwrap();
        modde_core::library::atomic_json(
            &receipt,
            &json!({"method": plan.method, "source_archive_hash": plan.source_archive_hash}),
        )
        .unwrap();
        let error = read_collection_install(&destination, &receipt).unwrap_err();
        assert!(format!("{error:#}").contains("no executed file manifest"));
    }

    #[cfg(unix)]
    #[test]
    fn collection_archive_rejects_unconfined_cached_manifest_files() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("mod.zip");
        write_archive(&archive, &[("Wrapper/mod.dll", b"mod data")]);
        let destination = temp.path().join("store").join("fixture");
        let receipt = temp.path().join("receipt.json");
        let mut plan =
            stage_collection_archive(&"unknown-game".into(), &archive, &destination, &receipt)
                .unwrap();
        let rel_path = std::mem::replace(&mut plan.staged_files[0].rel_path, "../outside".into());
        modde_core::library::atomic_json(&receipt, &plan).unwrap();
        let error = read_collection_install(&destination, &receipt).unwrap_err();
        assert!(format!("{error:#}").contains("invalid collection file path"));

        plan.staged_files[0].rel_path = rel_path;
        modde_core::library::atomic_json(&receipt, &plan).unwrap();
        let outside = temp.path().join("outside");
        let overlay = destination.join("__dll_overlay__");
        std::fs::rename(&overlay, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &overlay).unwrap();
        let error = read_collection_install(&destination, &receipt).unwrap_err();
        assert!(format!("{error:#}").contains("differs from executed install"));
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

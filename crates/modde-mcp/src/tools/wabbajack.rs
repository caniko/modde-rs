use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use modde_core::ProfileSource;
use modde_core::manifest::wabbajack::read_wabbajack_package;
use modde_sources::wabbajack::{
    catalog::{CatalogFilter, CatalogSource, fetch_catalog, filter_entries, find_entry},
    impact::MissingArchiveImpact,
    import::import_archives,
    readiness::{WabbajackReadinessOptions, assess_wabbajack_readiness},
    runner::{WabbajackInstallOptions, build_http_client, install_wabbajack},
    update::{
        WabbajackInstalledProfile, WabbajackUpdatePlanOptions, WabbajackUpdateTarget,
        check_wabbajack_updates, plan_wabbajack_update,
    },
};
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ModdeMcpServer, State, ToolResult, dry_run_default, encode, required, respond};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum CatalogAction {
    Search,
    ListForGame,
    CheckUpdates,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CatalogInput {
    action: CatalogAction,
    query: Option<String>,
    game_id: Option<String>,
    profile: Option<String>,
    installed_package: Option<PathBuf>,
    installed_machine_id: Option<String>,
    #[serde(default)]
    include_authored: bool,
    #[serde(default)]
    include_nsfw: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadinessInput {
    manifest: Option<PathBuf>,
    machine_id: Option<String>,
    game_id: Option<String>,
    game_dir: Option<PathBuf>,
    profile: Option<String>,
    installed_game_version: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportInput {
    manifest: PathBuf,
    archives: Vec<PathBuf>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum InstallAction {
    Plan,
    Apply,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InstallInput {
    action: InstallAction,
    manifest: Option<PathBuf>,
    machine_id: Option<String>,
    /// Exact authored-files catalogue filename, instead of a gallery machine ID.
    authored_file: Option<String>,
    game_id: Option<String>,
    game_dir: Option<PathBuf>,
    profile: Option<String>,
    installed_package: Option<PathBuf>,
    installed_game_version: Option<String>,
    /// Package SHA-256 returned by the plan. Required to apply a local package.
    expected_package_sha256: Option<String>,
    /// Trusted package XXH64 in Wabbajack's base64 format for multipart authored-file downloads.
    expected_authored_package_xxhash64_b64: Option<String>,
    #[serde(default)]
    no_deploy: bool,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[tool_router(router = wabbajack_router, vis = "pub(crate)")]
impl ModdeMcpServer {
    #[tool(
        description = "Search Wabbajack galleries or compare an installed Wabbajack profile with its lineage and current alternatives."
    )]
    async fn wabbajack_catalog(&self, Parameters(input): Parameters<CatalogInput>) -> ToolResult {
        respond(catalog(&self.state, input).await)
    }

    #[tool(
        description = "Assess an installed game and local Wabbajack package or gallery machine ID for install readiness, missing archives and omission impact."
    )]
    async fn wabbajack_readiness(
        &self,
        Parameters(input): Parameters<ReadinessInput>,
    ) -> ToolResult {
        respond(readiness(&self.state, input).await)
    }

    #[tool(
        description = "Validate the hashes of manually obtained archives and import matching archives into the Wabbajack store."
    )]
    async fn wabbajack_import_archive(
        &self,
        Parameters(input): Parameters<ImportInput>,
    ) -> ToolResult {
        respond(import(&self.state, input).await)
    }

    #[tool(
        description = "Plan or apply a Wabbajack install or update in content-digest scoped staging; deploy only after validation."
    )]
    async fn wabbajack_install_or_update(
        &self,
        Parameters(input): Parameters<InstallInput>,
    ) -> ToolResult {
        respond(install(self.state.clone(), input).await)
    }
}

async fn catalog(state: &State, input: CatalogInput) -> Result<Value> {
    let client = build_http_client()?;
    if matches!(input.action, CatalogAction::CheckUpdates) {
        let (profile_name, game_id, manifest_hash) =
            if let (None, Some(path)) = (&input.profile, &input.installed_package) {
                let (manifest, _, digests) = read_wabbajack_package(path)?;
                let normalized =
                    modde_games::normalize_wabbajack_game(&manifest.game).unwrap_or(&manifest.game);
                let game_id = state
                    .game_id(Some(input.game_id.unwrap_or_else(|| normalized.into())))
                    .await?;
                ensure!(
                    game_id.as_str() == normalized,
                    "package game differs from requested game"
                );
                (manifest.name, game_id, digests.manifest_id)
            } else {
                let profile = state.profile(input.game_id, input.profile).await?;
                let ProfileSource::Wabbajack { manifest_hash } = profile.source else {
                    anyhow::bail!("not a Wabbajack profile");
                };
                (profile.name, profile.game_id, manifest_hash)
            };
        let installed = WabbajackInstalledProfile {
            profile_name,
            game_id,
            manifest_hash,
            cached_package: input.installed_package,
            machine_id: input.installed_machine_id,
            staging_path: None,
            installed_game_version: None,
            download_url: None,
        };
        return encode(check_wabbajack_updates(&client, &installed).await?);
    }
    let game = if matches!(input.action, CatalogAction::ListForGame) {
        Some(state.game_id(input.game_id).await?.to_string())
    } else {
        input.game_id
    };
    let entries = fetch_catalog(
        &client,
        if input.include_authored {
            CatalogSource::Both
        } else {
            CatalogSource::Official
        },
    )
    .await?;
    Ok(
        json!({"lists": filter_entries(&entries, &CatalogFilter { game, query: input.query, include_nsfw: input.include_nsfw, ..Default::default() })}),
    )
}

async fn readiness(state: &State, input: ReadinessInput) -> Result<Value> {
    ensure!(
        input.manifest.is_some() ^ input.machine_id.is_some(),
        "provide exactly one of manifest or machine_id"
    );
    let client = build_http_client()?;
    let scratch = tempfile::tempdir()?;
    let manifest = if let Some(path) = input.manifest {
        path
    } else {
        let machine = required(input.machine_id, "machine_id")?;
        let entries = fetch_catalog(&client, CatalogSource::Both).await?;
        let row = find_entry(&entries, &machine).context("machine ID not found in gallery")?;
        ensure!(!row.force_down, "gallery list is unavailable");
        modde_sources::wabbajack::catalog::download_wabbajack_file(
            &client,
            &row.download_url,
            scratch.path(),
        )
        .await?
    };
    let (list, metadata, digests) = read_wabbajack_package(&manifest)?;
    #[derive(Deserialize)]
    struct GameVersion {
        #[serde(rename = "GameVersion", alias = "RequiredGameVersion")]
        required: Option<String>,
    }
    let game_version: GameVersion = serde_json::from_slice(&metadata)?;
    let id = modde_games::normalize_wabbajack_game(&list.game).unwrap_or(&list.game);
    let game_id = state
        .game_id(Some(input.game_id.unwrap_or_else(|| id.to_owned())))
        .await?;
    ensure!(
        game_id.as_str().eq_ignore_ascii_case(id),
        "package game differs from requested game"
    );
    let settings = state.settings().await;
    let game_dir = input
        .game_dir
        .or_else(|| settings.game_path(&game_id).cloned());
    let store_dir = state.data_dir.join("store");
    let nexus = super::nexus::auth_status(state).await;
    let report = assess_wabbajack_readiness(WabbajackReadinessOptions {
        manifest_path: manifest,
        profile_name: input.profile,
        game_dir,
        store_dir: store_dir.clone(),
        staging_root: state.data_dir.join("staging"),
        nexus_credentials_available: nexus["configured"].as_bool(),
    })
    .await?;
    let impact = MissingArchiveImpact::analyze(&list, &store_dir);
    let bytes_needed: u64 = list
        .archives
        .iter()
        .filter(|a| report.store_missing.iter().any(|m| m.name == a.name))
        .map(|a| a.size)
        .sum();
    let available = |path: &std::path::Path| {
        path.ancestors()
            .find(|ancestor| ancestor.is_dir())
            .and_then(|ancestor| fs2::available_space(ancestor).ok())
    };
    Ok(
        json!({"readiness": report, "digests": digests, "omission_impact": impact,
            "missing_archive_bytes": bytes_needed, "nexus_auth": nexus,
            "disk_space": {
                "store_available_bytes": available(&store_dir),
                "staging_available_bytes": available(&state.data_dir.join("staging"))
            },
            "game_version": {"required": game_version.required, "installed": input.installed_game_version}
        }),
    )
}

async fn import(state: &State, input: ImportInput) -> Result<Value> {
    let _guard = state.mutation(!input.dry_run).await?;
    let (manifest, _, _) = read_wabbajack_package(&input.manifest)?;
    if input.dry_run {
        let mut files = Vec::new();
        for path in input.archives {
            let hash = modde_core::hash::hash_file_xxh64(&path).await?;
            let matched = manifest.archives.iter().find(|a| a.hash == hash);
            files.push(json!({"path": path, "xxh64": format!("{hash:016x}"), "matched_archive": matched.map(|a| &a.name)}));
        }
        return Ok(json!({"dry_run": true, "archives": files}));
    }
    let result = import_archives(&manifest, &state.data_dir.join("store"), &input.archives).await?;
    Ok(
        json!({"dry_run": false, "archives": result.iter().map(|r| json!({"path": r.source_path,
        "status": format!("{:?}", r.status), "xxh64": format!("{:016x}", r.computed_xxh64),
        "matched_archive": r.matched_archive, "store_path": r.store_path})).collect::<Vec<_>>()}),
    )
}

async fn install(state: std::sync::Arc<State>, input: InstallInput) -> Result<Value> {
    let apply = matches!(input.action, InstallAction::Apply) && !input.dry_run;
    ensure!(
        !apply || input.manifest.is_none() || input.expected_package_sha256.is_some(),
        "applying a local Wabbajack package requires the expected_package_sha256 from its plan"
    );
    let _guard = state.mutation(apply).await?;
    if apply || input.machine_id.is_some() || input.authored_file.is_some() {
        state.production_paths()?;
    }
    let client = build_http_client()?;
    let (target, local_list) = match (input.manifest, input.machine_id, input.authored_file) {
        (Some(path), None, None) => {
            let (manifest, _, _) = read_wabbajack_package(&path)?;
            (WabbajackUpdateTarget::Local(path), Some(manifest))
        }
        (None, Some(machine_id), None) => (WabbajackUpdateTarget::Gallery { machine_id }, None),
        (None, None, Some(filename)) => {
            let catalogue = fetch_catalog(&client, CatalogSource::Authored).await?;
            let row = catalogue
                .iter()
                .find(|row| row.title.eq_ignore_ascii_case(&filename))
                .context("filename not found in the Wabbajack authored-files catalogue")?;
            let scratch = tempfile::tempdir()?;
            let expected = input
                .expected_authored_package_xxhash64_b64
                .as_deref()
                .map(|hash| {
                    modde_core::manifest::wabbajack::parse_b64_hash(hash)
                        .context("invalid expected authored package XXH64")
                })
                .transpose()?;
            let package = modde_sources::wabbajack::catalog::download_wabbajack_file_verified(
                &client,
                &row.download_url,
                scratch.path(),
                expected,
            )
            .await?;
            let (manifest, _, digests) = read_wabbajack_package(&package)?;
            let path = modde_core::manifest::wabbajack::cache_wabbajack_file_by_digest(
                &package, &digests,
            )?;
            (WabbajackUpdateTarget::Local(path), Some(manifest))
        }
        _ => anyhow::bail!("provide exactly one of manifest, machine_id or authored_file"),
    };
    let game_id = state
        .game_id(input.game_id.or_else(|| {
            local_list.as_ref().map(|m| {
                modde_games::normalize_wabbajack_game(&m.game)
                    .unwrap_or(&m.game)
                    .to_owned()
            })
        }))
        .await?;
    let profile = input
        .profile
        .or_else(|| local_list.as_ref().map(|m| m.name.clone()))
        .context("profile is required for gallery installs")?;
    modde_core::profile::validate_profile_name(&profile)?;
    let manifest_hash = match state.db().load_profile(&profile, &game_id).await {
        Ok(existing) => match existing.source {
            ProfileSource::Wabbajack { manifest_hash } => manifest_hash,
            _ => anyhow::bail!("refusing to overwrite an existing non-Wabbajack profile"),
        },
        Err(modde_core::CoreError::ProfileNotFound(_)) => String::new(),
        Err(error) => return Err(error.into()),
    };
    let settings = state.settings().await;
    let game_dir = input
        .game_dir
        .or_else(|| settings.game_path(&game_id).cloned());
    ensure!(
        !apply || input.no_deploy || game_dir.as_ref().is_some_and(|p| p.is_dir()),
        "provide game_dir or explicitly set no_deploy"
    );
    let installed = WabbajackInstalledProfile {
        profile_name: profile,
        game_id,
        manifest_hash,
        cached_package: input.installed_package,
        staging_path: None,
        installed_game_version: input.installed_game_version,
        machine_id: None,
        download_url: None,
    };
    let plan = plan_wabbajack_update(
        &client,
        &installed,
        WabbajackUpdatePlanOptions {
            target,
            game_dir: game_dir.clone(),
            store_dir: state.data_dir.join("store"),
            staging_root: state.data_dir.join("staging"),
            nexus_credentials_available: super::nexus::auth_status(&state).await["configured"]
                .as_bool(),
        },
    )
    .await?;
    ensure!(
        input
            .expected_package_sha256
            .as_ref()
            .is_none_or(|digest| *digest == plan.package.package_sha256),
        "Wabbajack package SHA-256 does not match the approved plan"
    );
    if !apply {
        return encode(plan);
    }
    ensure!(
        plan.readiness.install_ready,
        "Wabbajack install blocked: {:?}",
        plan.readiness.hard_blockers
    );
    let options = WabbajackInstallOptions {
        db: Some(state.db().clone()),
        path: plan.package_path,
        expected_package_sha256: Some(plan.package.package_sha256),
        profile_name: Some(installed.profile_name),
        game_dir,
        force: false,
        no_deploy: input.no_deploy,
        safety: Default::default(),
        diagnostics: None,
        archive_retention: Default::default(),
        missing_archive_policy: Default::default(),
    };
    // The Wabbajack runner is not Send. Keep the mutation lease in the worker
    // even if the client drops the request while an install is in progress.
    let runtime = tokio::runtime::Handle::current();
    let report = tokio::task::spawn_blocking(move || {
        let _guard = _guard;
        runtime.block_on(async move {
            let report = install_wabbajack(options, None).await?;
            *state.settings.lock().await = modde_core::settings::AppSettings::load();
            Ok::<_, anyhow::Error>(report)
        })
    })
    .await??;
    Ok(
        json!({"profile": report.profile_name, "list": report.modlist_name, "game_id": report.game_id,
        "mod_count": report.mod_count, "manifest_hash": report.manifest_hash, "deployed": !input.no_deploy}),
    )
}

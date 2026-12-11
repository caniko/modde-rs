use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use fomod_oxide::{DeclarativeConfig, ModuleConfig};
use modde_core::installer::{self, InstallMethod, InstallProbe, InstallStatus};
use modde_core::library::SaveContext;
use modde_core::profile::{ReorderDirection, try_reorder};
use modde_core::resolver::LoadOrderRule;
use modde_core::{EnabledMod, GameId, ModId, NexusFileId, NexusModId, Profile};
use modde_games::{ModSafety, SaveDependencyAnalyzer, SaveRemovalGateReport};
use modde_sources::nexus::{
    api::{NexusApi, NexusModFile},
    cdn,
    updates::{TrackedMod, check_updates},
};
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;

use crate::{ModdeMcpServer, State, ToolResult, dry_run_default, required, respond};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListInput {
    game_id: Option<String>,
    profile: Option<String>,
    filter: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", tag = "source")]
enum Source {
    Local {
        path: PathBuf,
    },
    Url {
        url: String,
        filename: Option<String>,
    },
    Nexus {
        mod_id: Option<u64>,
        file_id: Option<u64>,
        nxm_url: Option<String>,
    },
    Github {
        owner: String,
        repo: String,
        tag: String,
        asset: String,
    },
}

#[derive(Deserialize, JsonSchema)]
struct InstallInput {
    game_id: Option<String>,
    profile: Option<String>,
    #[serde(flatten)]
    source: Source,
    /// FOMOD declarative configuration in the shape returned by `fomod_inspect`.
    fomod_choices: Option<Value>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FomodInput {
    path: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    Inspect,
    Enable,
    Disable,
    SetPriority,
    Reorder,
    Rename,
    Uninstall,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ManageInput {
    action: Action,
    game_id: Option<String>,
    profile: Option<String>,
    mod_id: String,
    /// Zero-based load priority, used by `set_priority` and `reorder`.
    priority: Option<usize>,
    name: Option<String>,
    /// Accept permanent save contamination when uninstall reports blockers.
    #[serde(default)]
    force_contaminate: bool,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum UpdateAction {
    Check,
    Apply,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdatesInput {
    action: UpdateAction,
    game_id: Option<String>,
    profile: Option<String>,
    mod_id: Option<String>,
    period: Option<String>,
    #[serde(default = "dry_run_default")]
    dry_run: bool,
}

#[tool_router(router = mods_router, vis = "pub(crate)")]
impl ModdeMcpServer {
    #[tool(
        description = "List a profile's mods in load order, including install status, source metadata, and store file counts."
    )]
    async fn mods_list(&self, Parameters(input): Parameters<ListInput>) -> ToolResult {
        respond(list(&self.state, input).await)
    }

    #[tool(
        description = "Plan or install a mod from a local archive, HTTP URL, Nexus mod/file or NXM URI, or GitHub release asset."
    )]
    async fn mod_install(&self, Parameters(input): Parameters<InstallInput>) -> ToolResult {
        respond(install(&self.state, input).await)
    }

    #[tool(
        description = "Inspect an archive's FOMOD steps, groups and choices and return its declarative defaults."
    )]
    async fn fomod_inspect(&self, Parameters(input): Parameters<FomodInput>) -> ToolResult {
        respond(
            tokio::task::spawn_blocking(move || inspect_fomod(&input.path))
                .await
                .map_err(anyhow::Error::from)
                .and_then(|result| result),
        )
    }

    #[tool(
        description = "Inspect, enable, disable, reorder, rename or uninstall a mod without deleting shared artifacts. Preview uninstall for save dependencies; a blocked removal requires force_contaminate."
    )]
    async fn mod_manage(&self, Parameters(input): Parameters<ManageInput>) -> ToolResult {
        respond(manage(&self.state, input).await)
    }

    #[tool(
        description = "Check installed Nexus mods for updates, or replace a selected mod in place. Locked profiles cannot be updated."
    )]
    async fn mod_updates(&self, Parameters(input): Parameters<UpdatesInput>) -> ToolResult {
        respond(updates(&self.state, input).await)
    }
}

fn artifact_path(state: &State, id: &str) -> Result<PathBuf> {
    ensure!(
        modde_core::fs::safe_file_name(id) == Some(id),
        "invalid mod ID"
    );
    Ok(state.data_dir.join("store").join(id))
}

async fn list(state: &State, input: ListInput) -> Result<Value> {
    let profile = state.profile(input.game_id, input.profile).await?;
    let filter = input.filter.map(|s| s.to_lowercase());
    let mut mods = Vec::new();
    for (priority, m) in profile.mods.iter().enumerate() {
        if filter.as_ref().is_some_and(|s| {
            !m.mod_id.to_lowercase().contains(s)
                && !m
                    .display_name
                    .as_ref()
                    .is_some_and(|n| n.to_lowercase().contains(s))
        }) {
            continue;
        }
        let count = modde_core::fs::count_files(&artifact_path(state, &m.mod_id)?)?;
        mods.push(json!({"priority": priority, "file_count": count, "mod": m}));
    }
    Ok(json!({"profile": profile.name, "source": profile.source, "mods": mods}))
}

fn unlocked(profile: &Profile) -> Result<()> {
    ensure!(
        profile.load_order_lock.is_none(),
        "profile order is locked; clone or unlock it explicitly first"
    );
    Ok(())
}

async fn manage(state: &State, input: ManageInput) -> Result<Value> {
    let _guard = state
        .mutation(!input.dry_run && !matches!(input.action, Action::Inspect))
        .await?;
    let mut profile = state.profile(input.game_id, input.profile).await?;
    let index = profile
        .mods
        .iter()
        .position(|m| m.mod_id == input.mod_id)
        .context("mod not in profile")?;
    if matches!(input.action, Action::Inspect) {
        return Ok(json!({"mod": profile.mods[index], "priority": index,
            "files": modde_core::fs::walk_files_relative(&artifact_path(state, &input.mod_id)?)?}));
    }
    let mut priority = Some(index);
    let changed = match input.action {
        Action::Enable | Action::Disable => {
            unlocked(&profile)?;
            ensure!(profile.mods[index].lock.is_none(), "mod is pinned");
            profile.mods[index].enabled = matches!(input.action, Action::Enable);
            &profile.mods[index]
        }
        Action::SetPriority | Action::Reorder => {
            let target = required(input.priority, "priority")?;
            ensure!(target < profile.mods.len(), "priority out of range");
            for i in index.min(target)..index.max(target) {
                let direction = if index <= i && index < target {
                    ReorderDirection::Down
                } else {
                    ReorderDirection::Up
                };
                try_reorder(&mut profile, &input.mod_id, direction)
                    .map_err(|e| anyhow::anyhow!("reorder refused: {e:?}"))?;
            }
            priority = Some(target);
            &profile.mods[target]
        }
        Action::Rename => {
            let name = required(input.name, "name")?;
            ensure!(!name.trim().is_empty(), "name must not be empty");
            profile.mods[index].display_name = Some(name);
            &profile.mods[index]
        }
        Action::Uninstall => {
            unlocked(&profile)?;
            ensure!(
                profile.mods[index..].iter().all(|m| m.lock.is_none()),
                "uninstall would remove or shift a pinned mod"
            );
            let save_gate = save_removal_gate(state, &profile, &input.mod_id).await?;
            return uninstall(
                state,
                profile,
                index,
                save_gate,
                input.dry_run,
                input.force_contaminate,
            )
            .await;
        }
        Action::Inspect => unreachable!(),
    };
    let report = json!({"dry_run": input.dry_run, "mod": changed, "priority": priority});
    if !input.dry_run {
        state.profiles.update(&profile).await?;
    }
    Ok(report)
}

async fn save_removal_gate(
    state: &State,
    profile: &Profile,
    mod_id: &str,
) -> Result<Option<SaveRemovalGateReport>> {
    let Some(analyzer) = modde_games::resolve_save_dependency_analyzer(profile.game_id.as_str())
    else {
        return Ok(None);
    };
    state.production_paths()?;
    let context = modde_games::library::context::for_game(
        &state.settings().await,
        profile.game_id.as_str(),
        state.db(),
    )
    .await
    .context("resolve installation for save removal gate")?;
    Ok(Some(
        analyze_save_removal(state, &context.saves, mod_id, analyzer).await?,
    ))
}

async fn analyze_save_removal(
    state: &State,
    saves: &SaveContext,
    mod_id: &str,
    analyzer: &'static dyn SaveDependencyAnalyzer,
) -> Result<SaveRemovalGateReport> {
    let mod_dir = artifact_path(state, mod_id)?;
    let mod_id = mod_id.to_owned();
    let live = saves
        .directory
        .clone()
        .context("configure this installation's save_directory before uninstalling")?;
    let vault = state.data_dir.join("saves").join(saves.scope.as_str());
    tokio::task::spawn_blocking(move || {
        let roots = [live, vault];
        for root in &roots {
            match std::fs::read_dir(root) {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("read save root {}", root.display()));
                }
            }
        }
        analyzer.analyze_mod_removal(&mod_id, &mod_dir, &roots)
    })
    .await?
    .context("analyze save dependencies before uninstall")
}

async fn uninstall(
    state: &State,
    mut profile: Profile,
    index: usize,
    save_gate: Option<SaveRemovalGateReport>,
    dry_run: bool,
    force_contaminate: bool,
) -> Result<Value> {
    let blocked = save_gate
        .as_ref()
        .is_some_and(SaveRemovalGateReport::is_blocked);
    ensure!(
        dry_run || !blocked || force_contaminate,
        "uninstall blocked by save dependencies; preview with dry_run=true or set force_contaminate=true to accept permanent save contamination"
    );
    let gate = save_gate.map(|report| {
        let safety = match report.safety {
            ModSafety::SaveBreaking => "save_breaking",
            ModSafety::SaveSafe => "save_safe",
            ModSafety::Unknown => "unknown",
        };
        let findings = report
            .blocking_findings
            .iter()
            .map(|finding| {
                json!({
                    "save_path": finding.save_path,
                    "profile": finding.profile,
                    "dependency_kind": finding.dependency_kind.label(),
                    "symbol": finding.symbol,
                    "source_file": finding.source_file,
                    "confidence": finding.confidence,
                })
            })
            .collect::<Vec<_>>();
        json!({
            "safety": safety,
            "analyzed_saves": report.analyzed_saves,
            "blocked": blocked,
            "blocking_findings": findings,
            "warnings": report.warnings,
        })
    });
    let removed = profile.mods.remove(index);
    if !dry_run {
        state.profiles.update(&profile).await?;
    }
    Ok(json!({
        "dry_run": dry_run,
        "mod": removed,
        "priority": null,
        "save_gate": gate,
        "forced": !dry_run && blocked && force_contaminate,
    }))
}

fn inspect_fomod(path: &Path) -> Result<Value> {
    let scratch = tempfile::tempdir()?;
    installer::extract_archive(path, scratch.path())?;
    let config = installer::find_fomod_config(scratch.path())
        .context("archive has no FOMOD ModuleConfig.xml")?;
    let xml = std::fs::read_to_string(config)?;
    let config = ModuleConfig::parse(&xml)?;
    let steps = config.install_steps.iter().flat_map(|steps| &steps.steps).map(|step| {
        let groups: Vec<_> = step.optional_file_groups.iter().flat_map(|groups| &groups.groups).map(|group| {
            let plugins: Vec<_> = group.plugins.plugins.iter().map(|plugin| json!({"name": plugin.name,
                "description": plugin.description, "type": format!("{:?}", plugin.plugin_type()),
                "files": plugin.files.as_ref().map_or(0, |f| f.items.len())})).collect();
            json!({"name": group.name, "type": format!("{:?}", group.group_type), "plugins": plugins})
        }).collect();
        json!({"name": step.name, "groups": groups})
    }).collect::<Vec<_>>();
    let defaults = DeclarativeConfig::from_defaults(&xml, &config.module_name.value, &config);
    Ok(json!({"module": config.module_name.value, "steps": steps, "defaults": defaults}))
}

pub(super) async fn download(client: &reqwest::Client, url: &str, path: &Path) -> Result<()> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?
        .error_for_status()
        .map_err(reqwest::Error::without_url)?;
    let mut file = tokio::io::BufWriter::new(tokio::fs::File::create(path).await?);
    while let Some(bytes) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        file.write_all(&bytes).await?;
    }
    file.flush().await?;
    Ok(())
}

fn filename(name: &str) -> Result<&str> {
    modde_core::fs::safe_file_name(name).context("invalid archive file name")
}

fn nxm(raw: &str) -> Result<(String, NexusModId, NexusFileId)> {
    let uri = url::Url::parse(raw).context("invalid NXM URI")?;
    ensure!(uri.scheme() == "nxm", "expected an nxm:// URI");
    let host = uri.host_str().context("missing NXM game domain")?;
    modde_core::nexus_id::validate_game_domain(host)?;
    let parts: Vec<_> = uri.path().split('/').collect();
    let ["", "mods", id, "files", file] = parts.as_slice() else {
        anyhow::bail!("invalid NXM URI path");
    };
    Ok((
        host.to_owned(),
        id.parse::<u64>()?.into(),
        file.parse::<u64>()?.into(),
    ))
}

async fn nexus_release(
    api: &NexusApi,
    domain: &str,
    mod_id: NexusModId,
    file_id: Option<NexusFileId>,
) -> Result<NexusModFile> {
    let files = api.get_mod_files(domain, mod_id).await?.files;
    match file_id {
        Some(id) => files.into_iter().find(|f| f.file_id == id),
        None => files
            .into_iter()
            .filter(|f| f.category_name.as_deref() == Some("MAIN"))
            .max_by_key(|f| f.uploaded_timestamp),
    }
    .context("no matching Nexus file; specify file_id if there is no MAIN file")
}

async fn install(state: &State, input: InstallInput) -> Result<Value> {
    let _guard = state.mutation(!input.dry_run).await?;
    let mut profile = state.profile(input.game_id, input.profile).await?;
    unlocked(&profile)?;
    let scratch = tempfile::tempdir()?;
    let mut entry = EnabledMod {
        enabled: true,
        ..Default::default()
    };
    let archive = match input.source {
        Source::Local { path } => {
            entry.display_name = path.file_stem().map(|s| s.to_string_lossy().into_owned());
            path
        }
        Source::Url {
            url,
            filename: name,
        } => {
            let parsed = url::Url::parse(&url)?;
            ensure!(
                matches!(parsed.scheme(), "https" | "http"),
                "only HTTP and HTTPS archives are supported"
            );
            let name = name
                .as_deref()
                .or_else(|| parsed.path_segments()?.next_back())
                .context("provide filename for this URL")?;
            let dest = scratch.path().join(filename(name)?);
            if input.dry_run {
                return Ok(
                    json!({"dry_run": true, "profile": profile.name, "filename": name, "source": "url"}),
                );
            }
            download(&super::nexus::client()?, &url, &dest).await?;
            entry.display_name = Some(name.to_owned());
            dest
        }
        Source::Github {
            owner,
            repo,
            tag,
            asset,
        } => {
            let dest = scratch.path().join(filename(&asset)?);
            let github = modde_sources::github::GitHubSource::new(super::nexus::client()?);
            if input.dry_run {
                let release = github.release_by_tag(&owner, &repo, &tag).await?;
                let info = release
                    .assets
                    .iter()
                    .find(|a| a.name == asset)
                    .context("asset not found in release")?;
                return Ok(
                    json!({"dry_run": true, "profile": profile.name, "tag": tag, "asset": asset, "size": info.size}),
                );
            }
            github
                .download_release_asset(&owner, &repo, &tag, &asset, &dest)
                .await?;
            entry.display_name = Some(asset);
            entry.version = Some(tag);
            dest
        }
        Source::Nexus {
            mod_id,
            file_id,
            nxm_url,
        } => {
            let domain = super::nexus::domain(&profile.game_id)?;
            let (id, file_id) = if let Some(raw) = nxm_url {
                ensure!(
                    mod_id.is_none() && file_id.is_none(),
                    "use either nxm_url or mod_id/file_id"
                );
                let (nxm_domain, id, f) = nxm(&raw)?;
                ensure!(nxm_domain == domain, "NXM game does not match the profile");
                (id, Some(f))
            } else {
                (
                    NexusModId::from(required(mod_id, "mod_id")?),
                    file_id.map(NexusFileId::from),
                )
            };
            let (client, key, api) = super::nexus::api(state).await?;
            let file = nexus_release(&api, domain, id, file_id).await?;
            if input.dry_run {
                return Ok(
                    json!({"dry_run": true, "profile": profile.name, "domain": domain, "mod_id": id,
                "file_id": file.file_id, "filename": file.file_name, "size_kb": file.size_kb}),
                );
            }
            let info = api.get_mod(domain, id).await?;
            entry.mod_id = nexus_artifact_id(domain, id, file.file_id, NexusArtifact::Processed);
            entry.display_name = Some(info.name);
            entry.version = file.version.clone().or(Some(info.version));
            entry.nexus_mod_id = Some(id);
            entry.nexus_file_id = Some(file.file_id);
            entry.nexus_game_domain = Some(domain.to_owned());
            let dest = scratch.path().join(filename(&file.file_name)?);
            download(
                &client,
                &cdn::generate_download_link(&client, &key, domain, id, file.file_id).await?,
                &dest,
            )
            .await?;
            dest
        }
    };
    let store = state.data_dir.join("store");
    let game_id = profile.game_id.clone();
    let dry_run = input.dry_run;
    let choices = input.fomod_choices;
    let ((entry, plan), _guard) = tokio::task::spawn_blocking(move || {
        let _scratch = scratch;
        let result = stage(&store, &game_id, entry, &archive, choices, dry_run)?;
        Ok::<_, anyhow::Error>((result, _guard))
    })
    .await??;
    if !dry_run {
        ensure!(
            !profile.mods.iter().any(|m| m.mod_id == entry.mod_id),
            "artifact already belongs to profile"
        );
        profile.mods.push(entry.clone());
        persist_install(state, &profile, &entry.mod_id, None, &plan).await?;
    }
    Ok(json!({"dry_run": dry_run, "profile": profile.name, "mod": entry, "plan": plan}))
}

async fn persist_install(
    state: &State,
    profile: &Profile,
    mod_id: &str,
    previous_mod_id: Option<&str>,
    plan: &installer::InstallPlan,
) -> Result<()> {
    let previous_mod_id = previous_mod_id.map(ModId::from);
    state
        .db()
        .update_profile_with_install(
            profile,
            &ModId::from(mod_id),
            previous_mod_id.as_ref(),
            plan,
        )
        .await
        .context("persist executed install manifest")
}

pub(super) enum NexusArtifact {
    Processed,
    CollectionAnalyzed,
}

pub(super) fn nexus_artifact_id(
    domain: &str,
    mod_id: NexusModId,
    file_id: NexusFileId,
    variant: NexusArtifact,
) -> String {
    // Do not reuse the ambiguous legacy or raw collection namespaces.
    let prefix = match variant {
        NexusArtifact::Processed => "nexus-processed",
        NexusArtifact::CollectionAnalyzed => "nexus-collection-analyzed",
    };
    format!("{prefix}_{domain}_{mod_id}_{file_id}")
}

fn stage(
    store: &Path,
    game: &GameId,
    mut entry: EnabledMod,
    archive: &Path,
    choices: Option<Value>,
    dry_run: bool,
) -> Result<(EnabledMod, installer::InstallPlan)> {
    let extracted = tempfile::tempdir()?;
    installer::extract_archive(archive, extracted.path())?;
    let probe = modde_games::resolve_game_plugin(game.as_str())
        .map_or_else(InstallProbe::noop, modde_games::game_probe);
    let hash = installer::xxh64_file_hex(archive)?;
    let mut plan = installer::analyze(extracted.path(), &probe, hash.clone())?;
    if let Some(choices) = choices {
        let InstallMethod::Fomod { config_toml, .. } = &mut plan.method else {
            anyhow::bail!("archive is not a FOMOD");
        };
        let config: DeclarativeConfig = serde_json::from_value(choices)?;
        let toml = toml::to_string(&config)?;
        entry.fomod_config = Some(toml.clone());
        *config_toml = Some(toml);
    }
    if entry.mod_id.is_empty() {
        entry.mod_id = format!("{}_{hash}", game.as_str());
    }
    if let Some(config) = &entry.fomod_config {
        let variant = modde_core::hash::sha256_hex(config.as_bytes());
        entry.mod_id.push('_');
        entry.mod_id.push_str(&variant[..16]);
    }
    if !dry_run {
        ensure!(
            plan.method.is_ready(),
            "installer requires choices or an identifiable layout: {}",
            plan.method.label()
        );
        let destination = store.join(&entry.mod_id);
        std::fs::create_dir_all(store)?;
        let stage = tempfile::tempdir_in(store)?;
        // Some installers derive their layout from the destination basename.
        let staged = stage.path().join(&entry.mod_id);
        installer::execute(&mut plan, extracted.path(), &staged)?;
        match destination.symlink_metadata() {
            Ok(meta) => {
                ensure!(
                    meta.is_dir(),
                    "invalid cached artifact: {}",
                    destination.display()
                );
                verify_cached_artifact(&destination, &staged, &plan)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::rename(staged, destination)?;
            }
            Err(error) => return Err(error.into()),
        }
        entry.install_status = Some(InstallStatus::Installed);
        entry.installed_timestamp = Some(i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs(),
        )?);
    }
    entry.install_method = Some(plan.method.clone());
    entry.source_archive_hash = Some(hash);
    Ok((entry, plan))
}

fn verify_cached_artifact(
    destination: &Path,
    staged: &Path,
    plan: &installer::InstallPlan,
) -> Result<()> {
    let mismatch = || {
        format!(
            "cached artifact differs from executed install: {}",
            destination.display()
        )
    };
    // Keep the shared artifact untouched. Verify replayed paths and contents
    // before recording this plan's archive provenance for it.
    ensure!(
        modde_core::fs::count_files(destination)? == plan.staged_files.len() as u64,
        "{}",
        mismatch()
    );
    for file in &plan.staged_files {
        let cached = destination.join(&file.rel_path);
        let meta = cached.symlink_metadata().with_context(mismatch)?;
        ensure!(meta.is_file() && meta.len() == file.size, "{}", mismatch());
        ensure!(
            installer::xxh64_file_hex(&cached)?
                == installer::xxh64_file_hex(&staged.join(&file.rel_path))?,
            "{}",
            mismatch()
        );
    }
    Ok(())
}

async fn updates(state: &State, input: UpdatesInput) -> Result<Value> {
    let apply = matches!(input.action, UpdateAction::Apply);
    let _guard = state.mutation(apply && !input.dry_run).await?;
    let mut profile = state.profile(input.game_id, input.profile).await?;
    if apply {
        unlocked(&profile)?;
    }
    let period = input.period.as_deref().unwrap_or("1m");
    ensure!(
        matches!(period, "1d" | "1w" | "1m"),
        "period must be 1d, 1w or 1m"
    );
    let tracked = profile
        .mods
        .iter()
        .filter(|m| input.mod_id.as_ref().is_none_or(|id| id == &m.mod_id))
        .filter_map(|m| {
            Some(TrackedMod {
                mod_id: m.mod_id.clone(),
                nexus_mod_id: m.nexus_mod_id?,
                nexus_game_domain: m.nexus_game_domain.clone()?,
                installed_version: m.version.clone(),
                installed_timestamp: m.installed_timestamp.unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    if tracked.is_empty() {
        return Ok(json!({"updates": []}));
    }
    let (client, key, api) = super::nexus::api(state).await?;
    let updates = check_updates(&api, &tracked, period).await?;
    if !apply {
        return Ok(json!({"updates": updates}));
    }
    let id = required(input.mod_id, "mod_id")?;
    let Some(update) = updates.iter().find(|u| u.mod_id == id) else {
        return Ok(json!({"updates": [], "applied": false}));
    };
    let index = profile
        .mods
        .iter()
        .position(|m| m.mod_id == id)
        .context("mod no longer in profile")?;
    let old = &profile.mods[index];
    ensure!(old.lock.is_none(), "mod is pinned");
    let domain = old
        .nexus_game_domain
        .clone()
        .context("missing Nexus domain")?;
    modde_core::nexus_id::validate_game_domain(&domain)?;
    let f = nexus_release(&api, &domain, update.nexus_mod_id, None).await?;
    if input.dry_run || old.nexus_file_id == Some(f.file_id) {
        return Ok(
            json!({"dry_run": input.dry_run, "applied": false, "mod_id": id, "file_id": f.file_id, "version": f.version}),
        );
    }
    let scratch = tempfile::tempdir()?;
    let archive = scratch.path().join(filename(&f.file_name)?);
    download(
        &client,
        &cdn::generate_download_link(&client, &key, &domain, update.nexus_mod_id, f.file_id)
            .await?,
        &archive,
    )
    .await?;
    let mut entry = old.clone();
    entry.mod_id = nexus_artifact_id(
        &domain,
        update.nexus_mod_id,
        f.file_id,
        NexusArtifact::Processed,
    );

    entry.nexus_file_id = Some(f.file_id);
    entry.version = f.version;
    let choices = entry
        .fomod_config
        .take()
        .map(|config| -> Result<_> {
            let config: DeclarativeConfig = toml::from_str(&config)?;
            Ok(serde_json::to_value(config)?)
        })
        .transpose()?;
    let game = profile.game_id.clone();
    let store = state.data_dir.join("store");
    let ((entry, plan), _guard) = tokio::task::spawn_blocking(move || {
        let _scratch = scratch;
        let result = stage(&store, &game, entry, &archive, choices, false)?;
        Ok::<_, anyhow::Error>((result, _guard))
    })
    .await??;
    persist_update(state, &mut profile, index, &entry, &plan).await?;
    Ok(json!({"applied": true, "mod": entry}))
}

async fn persist_update(
    state: &State,
    profile: &mut Profile,
    index: usize,
    entry: &EnabledMod,
    plan: &installer::InstallPlan,
) -> Result<()> {
    ensure!(
        !profile.mods.iter().any(|m| m.mod_id == entry.mod_id),
        "target file already belongs to profile"
    );
    let previous = std::mem::replace(&mut profile.mods[index], entry.clone());
    let mut replacement = None;
    for rule in &mut profile.load_order_rules {
        let (left, right) = match rule {
            LoadOrderRule::LoadAfter { mod_id, after } => (mod_id, after),
            LoadOrderRule::LoadBefore { mod_id, before } => (mod_id, before),
            LoadOrderRule::Incompatible { mod_a, mod_b } => (mod_a, mod_b),
        };
        for endpoint in [left, right] {
            if endpoint.as_str() == previous.mod_id {
                endpoint.clone_from(
                    replacement.get_or_insert_with(|| ModId::from(entry.mod_id.as_str())),
                );
            }
        }
    }
    persist_install(state, profile, &entry.mod_id, Some(&previous.mod_id), plan).await
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    #[tokio::test]
    async fn processed_install_ignores_raw_collection_and_ambiguous_legacy_cache() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("mod.zip");
        write_dll_archive(&archive);
        let store = temp.path().join("store");
        let game = GameId::from("unknown-game");
        let (mod_id, file_id) = (NexusModId::from(1), NexusFileId::from(2));
        let raw = store.join("nexus-collection-raw_test_1_2");
        std::fs::create_dir_all(raw.join("Wrapper")).unwrap();
        std::fs::write(raw.join("Wrapper/mod.dll"), b"mod data").unwrap();
        let legacy = store.join("test_1_2");
        std::fs::create_dir(&legacy).unwrap();
        std::fs::write(legacy.join("mod.dll"), b"legacy raw bytes").unwrap();
        let entry = EnabledMod {
            mod_id: nexus_artifact_id("test", mod_id, file_id, NexusArtifact::Processed),
            ..EnabledMod::default()
        };
        let (installed, fresh) =
            stage(&store, &game, entry.clone(), &archive, None, false).unwrap();
        let (_, reused) = stage(&store, &game, entry.clone(), &archive, None, false).unwrap();
        assert_eq!(fresh.staged_files, reused.staged_files);
        assert_eq!(reused.staged_files[0].rel_path, "__dll_overlay__/mod.dll");
        assert_eq!(reused.staged_files[0].origin_rel_path, "Wrapper/mod.dll");
        let processed = store.join(installed.mod_id);
        assert_eq!(
            std::fs::read(processed.join("__dll_overlay__/mod.dll")).unwrap(),
            b"mod data"
        );
        assert!(!processed.join("Wrapper").exists());
        assert_eq!(
            std::fs::read(raw.join("Wrapper/mod.dll")).unwrap(),
            b"mod data"
        );
        // Same-size drift must not be recorded as if it came from this archive.
        let dll = processed.join("__dll_overlay__/mod.dll");
        std::fs::write(&dll, b"tampered").unwrap();
        let error = stage(&store, &game, entry, &archive, None, false).unwrap_err();
        assert!(error.to_string().contains("cached artifact differs"));
        assert_eq!(std::fs::read(dll).unwrap(), b"tampered");
    }

    fn write_dll_archive(path: &Path) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        zip.start_file("Wrapper/mod.dll", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"mod data").unwrap();
        zip.finish().unwrap();
    }

    async fn fixture_profile(
        state: &State,
        game: &str,
        name: &str,
        mods: Vec<EnabledMod>,
    ) -> Profile {
        let mut profile = Profile {
            id: None,
            name: name.into(),
            game_id: GameId::from(game),
            source: Default::default(),
            mods,
            overrides: state.data_dir.join(name).join("overrides"),
            load_order_rules: Default::default(),
            load_order_lock: None,
        };
        profile.id = Some(state.profiles.create(&profile).await.unwrap());
        profile
    }

    #[tokio::test]
    async fn local_install_records_transformed_files_for_each_profile() {
        let temp = tempfile::tempdir().unwrap();
        let server = ModdeMcpServer::with_settings(
            modde_core::settings::AppSettings::default(),
            temp.path().join("db.sqlite"),
        )
        .await
        .unwrap();
        let state = &server.state;
        let archive = temp.path().join("mod.zip");
        write_dll_archive(&archive);
        for name in ["first", "second"] {
            let profile = fixture_profile(state, "unknown-game", name, Vec::new()).await;
            let result = install(
                state,
                InstallInput {
                    game_id: None,
                    profile: Some(name.into()),
                    source: Source::Local {
                        path: archive.clone(),
                    },
                    fomod_choices: None,
                    dry_run: false,
                },
            )
            .await
            .unwrap();
            let id = ModId::from(result["mod"]["mod_id"].as_str().unwrap());
            let files = state
                .db()
                .installed_files_for_mod(profile.id.unwrap(), &id)
                .await
                .unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].rel_path, "__dll_overlay__/mod.dll");
            assert_eq!(files[0].origin_rel_path, "Wrapper/mod.dll");
            assert_eq!(files[0].size, 8);
        }
    }

    #[tokio::test]
    async fn nexus_update_moves_hidden_files_and_manifest_only_in_selected_profile() {
        let temp = tempfile::tempdir().unwrap();
        let server = ModdeMcpServer::with_settings(
            modde_core::settings::AppSettings::default(),
            temp.path().join("db.sqlite"),
        )
        .await
        .unwrap();
        let state = &server.state;
        let db = state.db();
        let archive = temp.path().join("mod.zip");
        write_dll_archive(&archive);
        let store = state.data_dir.join("store");
        let game = GameId::from("unknown-game");
        let stage_file = |file_id| {
            let file_id = NexusFileId::from(file_id);
            let entry = EnabledMod {
                mod_id: nexus_artifact_id("test", 1.into(), file_id, NexusArtifact::Processed),
                nexus_mod_id: Some(1.into()),
                nexus_file_id: Some(file_id),
                nexus_game_domain: Some("test".into()),
                enabled: true,
                ..EnabledMod::default()
            };
            stage(&store, &game, entry, &archive, None, false).unwrap()
        };
        let (old, old_plan) = stage_file(2_u64);
        let (new, new_plan) = stage_file(3_u64);
        let old_id = ModId::from(old.mod_id.as_str());
        let new_id = ModId::from(new.mod_id.as_str());
        let path = "__dll_overlay__/mod.dll";
        let mut selected =
            fixture_profile(state, game.as_str(), "selected", vec![old.clone()]).await;
        let other = fixture_profile(state, game.as_str(), "other", vec![old]).await;
        let selected_id = selected.id.unwrap();
        let other_id = other.id.unwrap();
        for profile in [&selected, &other] {
            persist_install(state, profile, old_id.as_str(), None, &old_plan)
                .await
                .unwrap();
        }
        db.hide_file(selected_id, &old_id, path).await.unwrap();
        db.hide_file(other_id, &old_id, "other-exclusion")
            .await
            .unwrap();

        // A manifest write failure must roll back the profile and both metadata changes.
        let mut invalid_plan = new_plan.clone();
        invalid_plan
            .staged_files
            .push(new_plan.staged_files[0].clone());
        let mut rejected = selected.clone();
        assert!(
            persist_update(state, &mut rejected, 0, &new, &invalid_plan)
                .await
                .is_err()
        );
        assert_eq!(
            db.load_profile_by_id(selected_id).await.unwrap().mods[0].mod_id,
            old_id.as_str()
        );
        assert_eq!(
            db.installed_files_for_mod(selected_id, &old_id)
                .await
                .unwrap(),
            old_plan.staged_files
        );
        let hidden = super::super::deploy::hidden(state, &selected)
            .await
            .unwrap();
        assert_eq!(hidden, [(old_id.to_string(), path.to_owned())].into());

        persist_update(state, &mut selected, 0, &new, &new_plan)
            .await
            .unwrap();
        assert_eq!(
            db.installed_files_for_mod(selected_id, &old_id)
                .await
                .unwrap(),
            Vec::<modde_core::installer::StagedFile>::new()
        );
        assert_eq!(
            db.list_hidden_files_for_mod(selected_id, &old_id)
                .await
                .unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            db.list_hidden_files_for_mod(other_id, &old_id)
                .await
                .unwrap(),
            ["other-exclusion"],
        );
        for (profile_id, artifact, expected_files, visible) in [
            (selected_id, &new_id, &new_plan.staged_files, false),
            (other_id, &old_id, &old_plan.staged_files, true),
        ] {
            let profile = db.load_profile_by_id(profile_id).await.unwrap();
            assert_eq!(profile.mods[0].mod_id, artifact.as_str());
            let files = db
                .installed_files_for_mod(profile_id, artifact)
                .await
                .unwrap();
            assert_eq!(&files, expected_files);
            let mod_files = [(
                artifact.clone(),
                files
                    .into_iter()
                    .map(|file| {
                        let source = store.join(artifact.as_str()).join(&file.rel_path);
                        (file.rel_path, source)
                    })
                    .collect(),
            )]
            .into();
            let hidden = super::super::deploy::hidden(state, &profile).await.unwrap();
            let farm = modde_core::vfs::SymlinkFarm::build(
                &profile.name,
                &modde_core::resolver::resolve(&profile).unwrap(),
                &mod_files,
                None,
                Some(&hidden),
            )
            .unwrap();
            assert_eq!(farm.links.contains_key(path), visible);
        }
    }

    #[tokio::test]
    async fn nexus_update_keeps_load_order_and_incompatibility_rules_effective() {
        let temp = tempfile::tempdir().unwrap();
        let server = ModdeMcpServer::with_settings(
            modde_core::settings::AppSettings::default(),
            temp.path().join("db.sqlite"),
        )
        .await
        .unwrap();
        let state = &server.state;
        let game = GameId::from("unknown-game");
        let old = EnabledMod {
            mod_id: "old-artifact".into(),
            enabled: true,
            ..EnabledMod::default()
        };
        let peer = EnabledMod {
            mod_id: "peer".into(),
            enabled: true,
            ..EnabledMod::default()
        };
        let archive = temp.path().join("mod.zip");
        write_dll_archive(&archive);
        let (new, plan) = stage(
            &state.data_dir.join("store"),
            &game,
            EnabledMod {
                mod_id: "new-artifact".into(),
                ..old.clone()
            },
            &archive,
            None,
            false,
        )
        .unwrap();
        let old_id = || ModId::from(old.mod_id.as_str());
        let peer_id = || ModId::from(peer.mod_id.as_str());
        let cases = [
            (
                LoadOrderRule::LoadAfter {
                    mod_id: old_id(),
                    after: peer_id(),
                },
                Some(false),
            ),
            (
                LoadOrderRule::LoadAfter {
                    mod_id: peer_id(),
                    after: old_id(),
                },
                Some(true),
            ),
            (
                LoadOrderRule::LoadBefore {
                    mod_id: old_id(),
                    before: peer_id(),
                },
                Some(true),
            ),
            (
                LoadOrderRule::LoadBefore {
                    mod_id: peer_id(),
                    before: old_id(),
                },
                Some(false),
            ),
            (
                LoadOrderRule::Incompatible {
                    mod_a: old_id(),
                    mod_b: peer_id(),
                },
                None,
            ),
            (
                LoadOrderRule::Incompatible {
                    mod_a: peer_id(),
                    mod_b: old_id(),
                },
                None,
            ),
        ];
        let new_id = ModId::from(new.mod_id.as_str());
        for (case, (rule, new_first)) in cases.into_iter().enumerate() {
            // Put the expected winner first in the input, so it only wins
            // after the resolver applies the constraint.
            let index = usize::from(new_first == Some(true));
            let mut mods = vec![old.clone(), peer.clone()];
            mods.swap(0, index);
            let mut profile =
                fixture_profile(state, game.as_str(), &format!("case-{case}"), mods).await;
            profile.load_order_rules.push(rule);
            state.profiles.update(&profile).await.unwrap();
            persist_update(state, &mut profile, index, &new, &plan)
                .await
                .unwrap();
            let profile = state
                .db()
                .load_profile_by_id(profile.id.unwrap())
                .await
                .unwrap();
            let resolved = modde_core::resolver::resolve(&profile);
            match new_first {
                Some(true) => assert_eq!(
                    resolved.unwrap().order.as_slice(),
                    [new_id.clone(), peer_id()]
                ),
                Some(false) => assert_eq!(
                    resolved.unwrap().order.as_slice(),
                    [peer_id(), new_id.clone()]
                ),
                None => {
                    let modde_core::CoreError::FileConflict { mods, .. } = resolved.unwrap_err()
                    else {
                        panic!("expected incompatible mods");
                    };
                    assert!(mods.iter().any(|id| id == &new.mod_id));
                    assert!(mods.iter().any(|id| id == &peer.mod_id));
                }
            }
        }
    }

    #[cfg(feature = "bethesda")]
    #[tokio::test]
    async fn scoped_uninstall_previews_parked_and_vault_dependencies_and_requires_force() {
        let temp = tempfile::tempdir().unwrap();
        let server = ModdeMcpServer::with_settings(
            modde_core::settings::AppSettings::default(),
            temp.path().join("db.sqlite"),
        )
        .await
        .unwrap();
        let state = &server.state;
        let entry = EnabledMod {
            mod_id: "fixture-mod".into(),
            enabled: true,
            ..EnabledMod::default()
        };
        let profile = fixture_profile(state, "skyrim-se", "selected", vec![entry.clone()]).await;
        let other_profile = fixture_profile(state, "skyrim-se", "other", vec![entry]).await;
        let mod_dir = artifact_path(state, "fixture-mod").unwrap();
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(mod_dir.join("Quest.esp"), b"plugin").unwrap();
        let live = temp.path().join("live");
        let parked = live.join("parked").join("earlier.ess");
        let vault = temp.path().join("saves/selected-scope/vault.ess");
        let unrelated = temp.path().join("saves/other-scope/unrelated.ess");
        for save in [&parked, &vault, &unrelated] {
            std::fs::create_dir_all(save.parent().unwrap()).unwrap();
            std::fs::write(
                save,
                b"TESV_SAVEGAME\x01\0\0\0\0\0\0\0\0\0 plugins Quest.esp ",
            )
            .unwrap();
        }
        let saves = SaveContext {
            game_id: profile.game_id.clone(),
            scope: GameId::from("selected-scope"),
            directory: Some(live),
        };
        let analyzer = modde_games::resolve_save_dependency_analyzer("skyrim-se").unwrap();
        let gate = analyze_save_removal(state, &saves, "fixture-mod", analyzer)
            .await
            .unwrap();
        let preview = uninstall(state, profile.clone(), 0, Some(gate.clone()), true, false)
            .await
            .unwrap();
        let findings = preview["save_gate"]["blocking_findings"]
            .as_array()
            .unwrap();
        assert_eq!(findings.len(), 2);
        for path in [parked, vault] {
            assert!(
                findings
                    .iter()
                    .any(|finding| finding["save_path"] == json!(path))
            );
        }
        let refused = uninstall(state, profile.clone(), 0, Some(gate.clone()), false, false)
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("force_contaminate=true"));
        let profile_id = profile.id.unwrap();
        assert_eq!(
            state
                .db()
                .load_profile_by_id(profile_id)
                .await
                .unwrap()
                .mods
                .len(),
            1
        );
        let forced = uninstall(state, profile, 0, Some(gate), false, true)
            .await
            .unwrap();
        assert_eq!(forced["forced"], true);
        assert!(
            state
                .db()
                .load_profile_by_id(profile_id)
                .await
                .unwrap()
                .mods
                .is_empty()
        );
        assert_eq!(
            state
                .db()
                .load_profile_by_id(other_profile.id.unwrap())
                .await
                .unwrap()
                .mods
                .len(),
            1
        );
        assert_eq!(std::fs::read(mod_dir.join("Quest.esp")).unwrap(), b"plugin");
    }
}

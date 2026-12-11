use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use fomod_oxide::{DeclarativeConfig, ModuleConfig};
use modde_core::installer::{self, InstallMethod, InstallProbe, InstallStatus};
use modde_core::profile::{ReorderDirection, try_reorder};
use modde_core::{EnabledMod, GameId, NexusFileId, NexusModId, Profile};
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
        description = "Inspect, enable, disable, reorder, rename or uninstall a mod from the selected profile without deleting shared artifacts."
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
            priority = None;
            let removed = profile.mods.remove(index);
            if !input.dry_run {
                state.profiles.update(&profile).await?;
            }
            return Ok(json!({"dry_run": input.dry_run, "mod": removed, "priority": priority}));
        }
        Action::Inspect => unreachable!(),
    };
    let report = json!({"dry_run": input.dry_run, "mod": changed, "priority": priority});
    if !input.dry_run {
        state.profiles.update(&profile).await?;
    }
    Ok(report)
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
        state.profiles.update(&profile).await?;
    }
    Ok(json!({"dry_run": dry_run, "profile": profile.name, "mod": entry, "plan": plan}))
}

pub(super) enum NexusArtifact {
    Processed,
    CollectionRaw,
}

pub(super) fn nexus_artifact_id(
    domain: &str,
    mod_id: NexusModId,
    file_id: NexusFileId,
    variant: NexusArtifact,
) -> String {
    // Neither variant may reuse the old, ambiguous cache namespace.
    let prefix = match variant {
        NexusArtifact::Processed => "nexus-processed",
        NexusArtifact::CollectionRaw => "nexus-collection-raw",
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
        if !destination.exists() {
            std::fs::create_dir_all(store)?;
            let stage = tempfile::tempdir_in(store)?;
            installer::execute(&mut plan, extracted.path(), stage.path())?;
            std::fs::rename(stage.path(), destination)?;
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
    let ((entry, _), _guard) = tokio::task::spawn_blocking(move || {
        let _scratch = scratch;
        let result = stage(&store, &game, entry, &archive, choices, false)?;
        Ok::<_, anyhow::Error>((result, _guard))
    })
    .await??;
    ensure!(
        !profile.mods.iter().any(|m| m.mod_id == entry.mod_id),
        "target file already belongs to profile"
    );
    profile.mods[index] = entry.clone();
    state.profiles.update(&profile).await?;
    Ok(json!({"applied": true, "mod": entry}))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    #[tokio::test]
    async fn processed_install_ignores_raw_collection_and_ambiguous_legacy_cache() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("mod.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        zip.start_file("Wrapper/mod.dll", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"mod data").unwrap();
        zip.finish().unwrap();
        let store = temp.path().join("store");
        let game = GameId::from("unknown-game");
        let (mod_id, file_id) = (NexusModId::from(1), NexusFileId::from(2));
        let raw = store.join(nexus_artifact_id(
            "test",
            mod_id,
            file_id,
            NexusArtifact::CollectionRaw,
        ));
        super::super::nexus::stage_collection_archive(&store, &archive, &raw)
            .await
            .unwrap();
        let legacy = store.join("test_1_2");
        std::fs::create_dir(&legacy).unwrap();
        std::fs::write(legacy.join("mod.dll"), b"legacy raw bytes").unwrap();
        let entry = EnabledMod {
            mod_id: nexus_artifact_id("test", mod_id, file_id, NexusArtifact::Processed),
            ..EnabledMod::default()
        };
        let (entry, _) = stage(&store, &game, entry, &archive, None, false).unwrap();
        let processed = store.join(entry.mod_id);
        assert_eq!(
            std::fs::read(processed.join("__dll_overlay__/mod.dll")).unwrap(),
            b"mod data"
        );
        assert!(!processed.join("Wrapper").exists());
        assert_eq!(
            std::fs::read(raw.join("Wrapper/mod.dll")).unwrap(),
            b"mod data"
        );
    }
}

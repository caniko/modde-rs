use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use modde_core::db::{ModdeDb, ToolChange};
use modde_core::resolver::GameId;
use serde::{Deserialize, Serialize};

use super::{
    Files, ToolConfig, ToolGameContext, Transaction, check_legacy, check_paths, key, optiscaler,
    paths, read_state, storage,
};
use crate::tools::resolve_tool;

#[derive(Clone, Serialize, Deserialize)]
struct Settings {
    previous: Option<(bool, String)>,
    installed: (bool, String),
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Snapshot {
    pub(super) files: Files,
    tools: BTreeMap<String, Settings>,
}

impl Snapshot {
    pub(super) fn contains(&self, tool: &str) -> bool {
        self.tools.contains_key(tool)
    }
}

fn file_tool(tool: &str) -> bool {
    matches!(tool, "reshade" | "optiscaler")
}

async fn settings(db: &ModdeDb, game: &GameId, tool: &str) -> Result<Option<(bool, String)>> {
    Ok(db
        .load_tool_config(game, tool)
        .await?
        .map(|row| (row.enabled, row.settings_json)))
}

/// Activate a single overlay on the current stack, preserving a complete undo point.
pub async fn apply_preset(
    db: &ModdeDb,
    root: &Path,
    context: &ToolGameContext,
    mut configs: Vec<ToolConfig>,
    dry_run: bool,
) -> Result<Vec<String>> {
    let game = GameId::from(context.game_id.as_str());
    let dir = storage(root)?;
    ensure!(!configs.is_empty(), "empty graphics preset");
    let mut transaction = if dry_run {
        ensure!(
            !dir.join("pending.json").try_exists()?,
            "graphics transaction pending recovery"
        );
        None
    } else {
        Some(Transaction::managed(root, db).await?)
    };
    let state = read_state(&dir.join("state.json"))?;
    ensure!(
        state.preset.is_none(),
        "revert the active graphics preset first"
    );
    let mut names = BTreeSet::new();
    let mut claims = BTreeMap::new();
    let mut plan = Vec::new();
    for config in &mut configs {
        config.set("_game_id", serde_json::json!(game.as_str()));
        let id = config.tool_id.as_str();
        ensure!(
            id != "reshade"
                || (state.loader.is_empty()
                    && config.get_str("dll_name") != Some(super::reshade::SIDELOAD)),
            "manage OptiScaler side-loading with `tool setup reshade` outside a preset"
        );
        let tool = resolve_tool(id).context("unregistered graphics tool")?;
        ensure!(names.insert(id.to_owned()), "duplicate preset tool {id}");
        plan.push(format!("Enable {}", tool.display_name()));
        if let Some(generated) = tool.generate_config(config) {
            let tools = crate::tools::tool_config_dir("");
            let rel = generated.path.strip_prefix(&tools)?;
            let dest = super::destination(&tools, rel)?;
            plan.push(format!("  {}", dest.display()));
            if let Some(tx) = transaction.as_mut() {
                let original = super::current(&dest)?;
                if let Some(digest) = &original {
                    tx.save(&dest, digest)?;
                }
                let mut tmp = tempfile::NamedTempFile::new_in(&tx.dir)?;
                std::io::Write::write_all(&mut tmp, generated.content.as_bytes())?;
                let installed = modde_core::hash::sha256_hex(generated.content.as_bytes());
                tx.save(tmp.path(), &installed)?;
                tx.next.generated.insert(
                    rel.to_path_buf(),
                    super::Owned {
                        tool: id.to_owned(),
                        installed,
                        original,
                    },
                );
            }
        }
        if file_tool(id) {
            let preview = tool.preview_apply_for(root, Some(context), config)?;
            ensure!(
                preview.missing_inputs.is_empty(),
                "{id}: {}",
                preview.missing_inputs.join("; ")
            );
            for path in preview.planned_files {
                if let Some(other) = claims.insert(key(&path), id) {
                    anyhow::bail!("{} claimed by both {other} and {id}", path.display());
                }
            }
            for path in preview.changed_files {
                plan.push(format!("  {}", path.display()));
            }
        }
    }
    let rows = db.load_all_applied_file_rows(&game).await?;
    for row in &rows {
        if let Some(owner) = claims.get(&key(Path::new(&row.rel_path))) {
            ensure!(
                **owner == row.tool_id,
                "{} already recorded for {}",
                row.rel_path,
                row.tool_id
            );
        }
    }
    for id in names.iter().filter(|id| file_tool(id)) {
        let baseline: BTreeSet<_> = paths(&state.files, id).into_iter().collect();
        ensure!(
            baseline
                == rows
                    .iter()
                    .filter(|r| &r.tool_id == id)
                    .map(|r| r.rel_path.clone())
                    .collect(),
            "{id} files have no matching ownership manifest for this installation"
        );
    }
    let Some(mut tx) = transaction.take() else {
        return Ok(plan);
    };
    let files = state
        .files
        .into_iter()
        .filter(|(_, file)| names.contains(&file.tool))
        .collect();
    let mut snapshot = Snapshot {
        files,
        tools: BTreeMap::new(),
    };
    let mut changes = Vec::new();
    let mut applied_files = BTreeMap::new();
    for config in &configs {
        let id = config.tool_id.clone();
        if file_tool(&id) {
            applied_files.insert(id.clone(), tx.stage(&id, Some(context), config)?);
        }
    }
    check_legacy(db, &game, &tx.next.files).await?;
    tx.publish()?;
    for config in &mut configs {
        let id = config.tool_id.clone();
        let previous = settings(db, &game, &id).await?;
        if id == "optiscaler"
            && let Some(applied) = applied_files.get(&id)
        {
            config.set(
                "managed_manifest",
                optiscaler::managed_manifest_json(root, applied),
            );
        }
        let applied = file_tool(&id).then(|| paths(&tx.next.files, &id));
        config.set("_graphics_preset", serde_json::Value::Bool(true));
        let installed = (true, serde_json::to_string(&config.settings)?);
        changes.push(ToolChange {
            tool_id: id.clone(),
            config: Some(installed.clone()),
            files: applied,
        });
        snapshot.tools.insert(
            id,
            Settings {
                previous,
                installed,
            },
        );
    }
    tx.next.preset = Some(snapshot);
    modde_core::library::atomic_json(&tx.dir.join("pending.json"), &tx.next)?;
    tx.commit(db, &game, &changes, "graphics:apply-preset")
        .await?;
    Ok(plan)
}

/// Restore only the participants, without re-reading a preset or redownloading a release.
pub async fn revert_preset(
    db: &ModdeDb,
    root: &Path,
    game: &GameId,
    dry_run: bool,
) -> Result<Vec<String>> {
    let dir = storage(root)?;
    let mut transaction = if dry_run {
        ensure!(
            !dir.join("pending.json").try_exists()?,
            "graphics transaction pending recovery"
        );
        None
    } else {
        Some(Transaction::managed(root, db).await?)
    };
    let mut state = read_state(&dir.join("state.json"))?;
    let snapshot = state
        .preset
        .take()
        .context("no active graphics preset for this installation")?;
    let tools = crate::tools::tool_config_dir("");
    for (rel, file) in &state.generated {
        let dest = super::destination(&tools, rel)?;
        ensure!(
            super::current(&dest)?.as_ref() == Some(&file.installed),
            "{} was modified outside modde",
            dest.display()
        );
    }
    // A proxy switch may have restored an original or vacated its path.
    // Check it before publishing an undo journal, including in dry-run.
    for (rel, previous) in &snapshot.files {
        if !state.files.contains_key(rel) {
            let dest = super::destination(root, rel)?;
            ensure!(
                super::current(&dest)? == previous.original,
                "{} was modified outside modde; refusing to restore over it",
                dest.display()
            );
        }
    }
    state.generated.clear();
    let mut changes = Vec::new();
    let mut plan = Vec::new();
    for (id, cached) in snapshot.tools {
        ensure!(
            settings(db, game, &id).await?.as_ref() == Some(&cached.installed),
            "{id} settings were modified after applying the preset"
        );
        check_paths(&state, &id, root, &[])?;
        state.files.retain(|_, f| f.tool != id);
        plan.push(format!("Restore {id}"));
        changes.push(ToolChange {
            files: file_tool(&id).then(|| paths(&snapshot.files, &id)),
            tool_id: id,
            config: cached.previous,
        });
    }
    for (path, file) in snapshot.files {
        ensure!(
            !state.files.contains_key(&path),
            "{} is owned by a different tool",
            path.display()
        );
        state.files.insert(path, file);
    }
    if let Some(mut tx) = transaction.take() {
        state.receipt.clone_from(&tx.next.receipt);
        tx.next = state;
        tx.publish()?;
        tx.commit(db, game, &changes, "graphics:revert-preset")
            .await?;
    }
    Ok(plan)
}

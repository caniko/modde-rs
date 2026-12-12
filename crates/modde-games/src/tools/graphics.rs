//! Per-install graphics file ownership. Stage every payload before replacing a live file.
//! The database indexes the result; only the installation manifest authorizes removal.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use modde_core::db::{ModdeDb, ToolChange};
use modde_core::library::atomic_json;
use modde_core::resolver::GameId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use super::{AppliedFiles, ToolApplyPreview, ToolConfig, ToolGameContext, optiscaler, reshade};

mod hdr;
pub mod maintenance;
mod release;
pub use release::Upgrade;
mod presets;
mod reshade_setup;
pub use hdr::HdrOutput;
pub use presets::{apply_preset, revert_preset};
pub use reshade_setup::configure_reshade;
pub(super) use reshade_setup::loader_ini;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Owned {
    tool: String,
    installed: String,
    original: Option<String>,
}

type Files = BTreeMap<PathBuf, Owned>;

#[derive(Clone, Default, Serialize, Deserialize)]
struct State {
    files: Files,
    generated: Files,
    // Temporary override of OptiScaler's INI. Its base ownership never changes.
    #[serde(default)]
    loader: Files,
    preset: Option<presets::Snapshot>,
    receipt: Option<String>,
}

fn storage(root: &Path) -> Result<PathBuf> {
    let path = root.canonicalize()?;
    let key = modde_core::hash::sha256_hex(path.as_os_str().as_encoded_bytes());
    Ok(modde_core::paths::modde_data_dir()
        .join("graphics")
        .join(key))
}

fn read_state(path: &Path) -> Result<State> {
    match fs::read(path) {
        Ok(data) => serde_json::from_slice(&data)
            .with_context(|| format!("invalid graphics manifest {}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn hash(path: &Path) -> Result<String> {
    let mut input = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buf = [0; 16 * 1024];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    use std::fmt::Write;
    let mut result = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(&mut result, "{byte:02x}")?;
    }
    Ok(result)
}

fn verify_payload(
    game: Option<&str>,
    config: &ToolConfig,
    path: &Path,
    digest: &str,
) -> Result<()> {
    match config.tool_id.as_str() {
        "reshade" => {
            if let Some(expected) = reshade::proxy_digest(config, path)? {
                ensure!(digest == expected, "ReShade proxy SHA-256 mismatch");
            }
            super::renodx::verify_snapshot_file(game, config, path, digest)?;
        }
        "optiscaler" if config.get_str("_auto_release").is_some() => {
            optiscaler::managed::verify_file(config, path, digest)?;
        }
        _ => {}
    }
    Ok(())
}

fn current(path: &Path) -> Result<Option<String>> {
    if path.try_exists()? {
        Ok(Some(hash(path)?))
    } else {
        Ok(None)
    }
}

pub(super) fn same_file_contents(src: &Path, dest: &Path) -> Result<bool> {
    Ok(dest.try_exists()?
        && src.metadata()?.len() == dest.metadata()?.len()
        && hash(src)? == hash(dest)?)
}

// Refuse aliases instead of following links into deployed mods or creating a second
// spelling of a foreign DLL that Wine would treat as the same file.
pub(super) fn destination(root: &Path, rel: &Path) -> Result<PathBuf> {
    ensure!(
        rel.to_str().is_some() && rel.file_name().is_some(),
        "invalid graphics path {}",
        rel.display()
    );
    let mut path = root.to_path_buf();
    let mut parts = rel.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            bail!("unsafe graphics path {}", rel.display())
        };
        let text = name.to_string_lossy();
        ensure!(
            !text.contains([':', '\\']) && !text.ends_with(['.', ' ']),
            "ambiguous graphics path {}",
            rel.display()
        );
        let next = path.join(name);
        match next.symlink_metadata() {
            Ok(m) => ensure!(
                if parts.peek().is_some() {
                    m.is_dir()
                } else {
                    m.is_file()
                },
                "refusing link or unexpected file type: {}",
                next.display()
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if path.is_dir() {
                    ensure!(
                        modde_core::fs::case_match_path(&path, Path::new(name))? == next,
                        "case conflict at {}",
                        next.display()
                    );
                }
            }
            Err(e) => return Err(e.into()),
        }
        path = next;
    }
    Ok(path)
}

fn key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/").to_lowercase()
}

fn check_paths(state: &State, tool: &str, root: &Path, files: &[PathBuf]) -> Result<()> {
    ensure!(
        !state.preset.as_ref().is_some_and(|p| p.contains(tool)),
        "{tool} is controlled by an active graphics preset; revert it first"
    );
    if !state.loader.is_empty() {
        ensure!(
            !matches!(tool, "optiscaler" | "backup"),
            "revert ReShade before changing its OptiScaler loader"
        );
        if tool == "reshade" {
            for (rel, file) in &state.loader {
                ensure!(
                    current(&destination(root, rel)?)?.as_ref() == Some(&file.installed),
                    "{} was modified outside modde",
                    rel.display()
                );
            }
        }
    }
    let mut names = BTreeMap::new();
    if let Some(snapshot) = &state.preset {
        for path in snapshot.files.keys() {
            names.insert(key(path), "the previous graphics preset state");
        }
    }
    for (rel, owned) in &state.files {
        if owned.tool == tool {
            let dest = destination(root, rel)?;
            ensure!(
                current(&dest)?.as_ref() == Some(&owned.installed),
                "{} was modified outside modde; refusing to replace or remove it",
                dest.display()
            );
        } else {
            names.insert(key(rel), owned.tool.as_str());
        }
    }
    for rel in files {
        destination(root, rel)?;
        if let Some(owner) = names.insert(key(rel), tool) {
            bail!(
                "{} already claimed by {owner}; cannot deploy {tool}",
                rel.display()
            );
        }
    }
    Ok(())
}

pub(super) struct GraphicsLock(File);

impl Drop for GraphicsLock {
    fn drop(&mut self) {
        // A concurrent fork can keep the file description alive until exec.
        // Closing our descriptor alone would leave the next transaction locked out.
        if let Err(error) = self.0.unlock() {
            tracing::warn!(%error, "could not release graphics lock");
        }
    }
}

fn graphics_lock(dir: &Path) -> Result<GraphicsLock> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))?;
    lock.try_lock()
        .context("another graphics transaction is active")?;
    Ok(GraphicsLock(lock))
}

// Both MCP removal commands use the Wiki workflow, but only graphics
// transactions know which files to restore rather than delete.
pub(super) fn plan_optiscaler_removal(
    report: &mut optiscaler::OptiScalerConfigureReport,
    applied: &BTreeSet<PathBuf>,
) -> Result<bool> {
    let root = &report.install_dir;
    let dir = storage(root)?;
    let state = read_state(&dir.join("state.json"))?;
    let mut owned = state
        .files
        .iter()
        .filter(|(_, file)| file.tool == "optiscaler")
        .peekable();
    if owned.peek().is_none() {
        return Ok(false);
    }
    if report.dry_run {
        if dir.join("pending.json").try_exists()? {
            report.blockers.push("graphics recovery required".into());
        }
        if let Err(error) = check_paths(&state, "optiscaler", root, &[]) {
            report.blockers.push(error.to_string());
        }
        if !owned.clone().map(|(path, _)| path).eq(applied) {
            report
                .blockers
                .push("OptiScaler ownership cannot be verified for this installation".into());
        }
    }
    for (path, file) in owned {
        if file.original.is_some() {
            report.write_files.push(path.clone());
        } else {
            report.remove_files.push(path.clone());
        }
    }
    Ok(true)
}

// The Wiki workflow keeps its own backups. Serialize writers and protect
// managed rollback data without creating a lock during previews.
pub(super) fn guard_workflow(
    root: &Path,
    write: bool,
    files: &[PathBuf],
) -> Result<Option<GraphicsLock>> {
    let dir = storage(root)?;
    let guard = if write {
        fs::create_dir_all(&dir)?;
        Some(graphics_lock(&dir)?)
    } else {
        None
    };
    ensure!(
        !dir.join("pending.json").try_exists()?,
        "graphics recovery required"
    );
    let state = read_state(&dir.join("state.json"))?;
    ensure!(
        !state.files.values().any(|f| f.tool == "optiscaler"),
        "use tool setup or revert for this managed OptiScaler installation"
    );
    check_paths(&state, "optiscaler", root, files)?;
    Ok(guard)
}

// The Wiki manifest hashes the base INI. Only compare with that backup if
// the live file is still exactly the loader overlay published by ReShade.
pub(super) fn loader_base(root: &Path, rel: &Path) -> Result<Option<PathBuf>> {
    let dir = storage(root)?;
    let state = read_state(&dir.join("state.json"))?;
    let Some(loader) = state.loader.get(rel) else {
        return Ok(None);
    };
    if current(&destination(root, rel)?)?.as_ref() != Some(&loader.installed) {
        return Ok(None);
    }
    let digest = loader
        .original
        .as_deref()
        .context("missing loader backup")?;
    let source = verified_object(&dir, digest)?;
    Ok(Some(source))
}

fn verified_object(dir: &Path, digest: &str) -> Result<PathBuf> {
    let source = dir.join("objects").join(digest);
    ensure!(
        digest.len() == 64
            && digest.bytes().all(|b| b.is_ascii_hexdigit())
            && hash(&source)? == digest,
        "invalid graphics backup"
    );
    Ok(source)
}

pub(super) fn check_preview(tool: &str, root: &Path, preview: &mut ToolApplyPreview) -> Result<()> {
    if !root.is_dir() {
        return Ok(());
    }
    let dir = storage(root)?;
    let state = read_state(&dir.join("state.json"))?;
    if dir.join("pending.json").try_exists()? {
        preview
            .missing_inputs
            .push("graphics transaction pending recovery".into());
    }
    if let Err(e) = check_paths(&state, tool, root, &preview.planned_files) {
        preview.missing_inputs.push(e.to_string());
    }
    for (path, file) in state.files {
        if file.tool == tool && !preview.planned_files.contains(&path) {
            preview.changed_files.push(path);
        }
    }
    Ok(())
}

struct Transaction<'a> {
    root: &'a Path,
    dir: PathBuf,
    _lock: GraphicsLock,
    before: State,
    next: State,
    pending: bool,
}

pub(super) fn foreign_paths(root: &Path, dir: &Path, tool: &str) -> Result<BTreeSet<String>> {
    if !root.is_dir() {
        return Ok(BTreeSet::new());
    }
    let state = read_state(&storage(root)?.join("state.json"))?;
    Ok(state
        .files
        .iter()
        .chain(&state.loader)
        .chain(state.preset.iter().flat_map(|preset| &preset.files))
        .filter(|(_, file)| file.tool != tool)
        .filter_map(|(path, _)| root.join(path).strip_prefix(dir).ok().map(key))
        .collect())
}

impl<'a> Transaction<'a> {
    fn lock(root: &'a Path) -> Result<Self> {
        let dir = storage(root)?;
        fs::create_dir_all(dir.join("objects"))?;
        let lock = graphics_lock(&dir)?;
        let before = read_state(&dir.join("state.json"))?;
        Ok(Self {
            root,
            dir,
            _lock: lock,
            next: before.clone(),
            before,
            pending: false,
        })
    }

    fn installation(&self) -> &str {
        self.dir
            .file_name()
            .and_then(|v| v.to_str())
            .expect("hex installation key")
    }

    fn open(root: &'a Path) -> Result<Self> {
        let mut tx = Self::lock(root)?;
        tx.recover(None)?;
        tx.next.receipt = None;
        Ok(tx)
    }

    async fn managed(root: &'a Path, db: &ModdeDb) -> Result<Self> {
        let mut tx = Self::lock(root)?;
        let last = db.graphics_receipt(tx.installation()).await?;
        let last = last.as_deref().unwrap_or("0");
        tx.recover(Some(last))?;
        let generation = last.parse::<u64>()?;
        tx.next.receipt = Some(
            generation
                .checked_add(1)
                .context("graphics generation exhausted")?
                .to_string(),
        );
        Ok(tx)
    }

    fn recover(&mut self, decision: Option<&str>) -> Result<()> {
        let pending = self.dir.join("pending.json");
        if !pending.try_exists()? {
            return Ok(());
        }
        let interrupted = read_state(&pending)?;
        if let Some(receipt) = interrupted.receipt.as_deref()
            && decision.context("resume graphics recovery through modde tool")? == receipt
        {
            // The database committed even if the process stopped before retiring the journal.
            atomic_json(&self.dir.join("state.json"), &interrupted)?;
            self.before = interrupted;
            self.next = self.before.clone();
        } else {
            self.transition(&interrupted, &self.before, true)?;
        }
        fs::remove_file(pending)?;
        Ok(())
    }

    fn object(&self, digest: &str) -> Result<PathBuf> {
        ensure!(
            digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit()),
            "invalid graphics object hash"
        );
        Ok(self.dir.join("objects").join(digest))
    }

    fn save(&self, src: &Path, digest: &str) -> Result<()> {
        let object = self.object(digest)?;
        if object.try_exists()? {
            ensure!(
                hash(&object)? == digest,
                "corrupt graphics backup: {}",
                object.display()
            );
        } else {
            copy_verified(src, &object, digest)?;
        }
        Ok(())
    }

    fn stage(
        &mut self,
        tool: &str,
        context: Option<&ToolGameContext>,
        config: &ToolConfig,
    ) -> Result<AppliedFiles> {
        if tool == "reshade" {
            if config.get_str("dll_name") == Some(reshade::SIDELOAD) {
                ensure!(
                    self.next.receipt.is_some(),
                    "OptiScaler side-loading requires managed setup"
                );
            } else {
                ensure!(
                    self.next.loader.is_empty(),
                    "revert ReShade before switching proxies"
                );
            }
        }
        let stage = tempfile::tempdir_in(&self.dir)?;
        let applied = match tool {
            "reshade" => reshade::stage(self.root, context, config, stage.path())?,
            "optiscaler" => optiscaler::stage(self.root, context, config, stage.path())?,
            _ => bail!("not a graphics file tool: {tool}"),
        };
        ensure!(!applied.files.is_empty(), "{tool} has no deployable files");
        check_paths(&self.next, tool, self.root, &applied.files)?;
        self.next.files.retain(|_, f| f.tool != tool);
        for path in &applied.files {
            let dest = destination(self.root, path)?;
            let src = destination(stage.path(), path)?;
            let installed = hash(&src)?;
            verify_payload(
                context.map(|ctx| ctx.game_id.as_str()),
                config,
                path,
                &installed,
            )?;
            let original = if let Some(previous) = self.before.files.get(path) {
                ensure!(
                    previous.tool == tool,
                    "{} owned by {}",
                    path.display(),
                    previous.tool
                );
                previous.original.clone()
            } else {
                let original = current(&dest)?;
                if let Some(original) = &original {
                    self.save(&dest, original)?;
                }
                original
            };
            self.save(&src, &installed)?;
            self.next.files.insert(
                path.clone(),
                Owned {
                    tool: tool.to_owned(),
                    installed,
                    original,
                },
            );
        }
        Ok(applied)
    }

    fn remove(&mut self, tool: &str, applied: &AppliedFiles) -> Result<()> {
        check_paths(&self.before, tool, self.root, &[])?;
        let tracked: BTreeSet<_> = self
            .before
            .files
            .iter()
            .filter(|(_, file)| file.tool == tool)
            .map(|(path, _)| path)
            .collect();
        ensure!(
            tracked == applied.files.iter().collect(),
            "{tool} ownership cannot be verified for this installation; refusing path-only removal"
        );
        self.next.files.retain(|_, file| file.tool != tool);
        if tool == "reshade" {
            self.next.loader.clear();
        }
        Ok(())
    }

    fn transition(&self, from: &State, to: &State, recovery: bool) -> Result<()> {
        self.replace(self.root, &from.files, &to.files, recovery)?;
        self.replace(self.root, &from.loader, &to.loader, recovery)?;
        self.replace(
            &super::tool_config_dir(""),
            &from.generated,
            &to.generated,
            recovery,
        )
    }

    fn replace(&self, root: &Path, from: &Files, to: &Files, recovery: bool) -> Result<()> {
        let paths: BTreeSet<_> = from.keys().chain(to.keys()).collect();
        for rel in paths {
            let old = from.get(rel);
            let new = to.get(rel);
            if old == new {
                continue;
            }
            let original = old.or(new).and_then(|f| f.original.as_ref());
            let expected = old.map(|f| &f.installed).or(original);
            let desired = new.map(|f| &f.installed).or(original);
            let dest = destination(root, rel)?;
            let live = current(&dest)?;
            if recovery && live.as_ref() == desired {
                continue;
            }
            ensure!(
                live.as_ref() == expected,
                "{} changed during graphics transaction",
                dest.display()
            );
            if desired == expected {
                continue;
            }
            if let Some(digest) = desired {
                copy_verified(&self.object(digest)?, &dest, digest)?;
            } else {
                fs::remove_file(dest)?;
            }
        }
        Ok(())
    }

    fn publish(&mut self) -> Result<()> {
        atomic_json(&self.dir.join("pending.json"), &self.next)?;
        self.pending = true;
        self.transition(&self.before, &self.next, false)?;
        if self.next.receipt.is_none() {
            atomic_json(&self.dir.join("state.json"), &self.next)?;
        }
        Ok(())
    }

    async fn commit(
        mut self,
        db: &ModdeDb,
        game: &GameId,
        changes: &[ToolChange],
        reason: &str,
    ) -> Result<()> {
        let receipt = self
            .next
            .receipt
            .as_deref()
            .context("missing graphics receipt")?;
        // A cancelled database future may already have committed. Leave the journal
        // for recovery until the outcome is known instead of guessing on drop.
        self.pending = false;
        if let Err(error) = db
            .commit_tool_changes(game, changes, reason, self.installation(), receipt)
            .await
        {
            self.pending =
                db.graphics_receipt(self.installation()).await?.as_deref() != Some(receipt);
            return Err(error.into());
        }
        atomic_json(&self.dir.join("state.json"), &self.next)?;
        self.accept();
        Ok(())
    }

    fn accept(mut self) {
        self.pending = false;
        if let Err(error) = fs::remove_file(self.dir.join("pending.json")) {
            tracing::warn!(%error, "could not retire committed graphics journal");
        } else if let Err(error) = self.prune() {
            tracing::warn!(%error, "could not prune obsolete graphics objects");
        }
    }

    fn prune(&self) -> Result<()> {
        let mut keep = BTreeSet::new();
        for file in self
            .next
            .files
            .values()
            .chain(self.next.generated.values())
            .chain(self.next.loader.values())
            .chain(self.next.preset.iter().flat_map(|p| p.files.values()))
        {
            keep.insert(file.installed.as_str());
            keep.extend(file.original.as_deref());
        }
        for entry in fs::read_dir(self.dir.join("objects"))? {
            let entry = entry?;
            if !keep.contains(entry.file_name().to_string_lossy().as_ref()) {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if self.pending {
            let restore = || -> Result<()> {
                atomic_json(&self.dir.join("state.json"), &self.before)?;
                self.transition(&self.next, &self.before, true)?;
                fs::remove_file(self.dir.join("pending.json"))?;
                Ok(())
            };
            if let Err(error) = restore() {
                tracing::error!(%error, "graphics rollback incomplete; retaining journal");
            }
        }
    }
}

fn copy_verified(source: &Path, dest: &Path, expected: &str) -> Result<()> {
    let parent = dest
        .parent()
        .context("graphics destination missing parent")?;
    fs::create_dir_all(parent)?;
    let tmp = NamedTempFile::new_in(parent)?;
    fs::copy(source, tmp.path())?;
    ensure!(
        hash(tmp.path())? == expected,
        "graphics file changed or corrupt: {}",
        source.display()
    );
    tmp.as_file().sync_all()?;
    tmp.persist(dest)?;
    Ok(())
}

pub(super) fn apply(
    tool: &str,
    root: &Path,
    context: Option<&ToolGameContext>,
    config: &ToolConfig,
) -> Result<AppliedFiles> {
    let mut tx = Transaction::open(root)?;
    let applied = tx.stage(tool, context, config)?;
    tx.publish()?;
    tx.accept();
    Ok(applied)
}

pub(super) fn revert(tool: &str, root: &Path, applied: &AppliedFiles) -> Result<()> {
    let mut tx = Transaction::open(root)?;
    tx.remove(tool, applied)?;
    tx.publish()?;
    tx.accept();
    Ok(())
}

fn paths(files: &Files, tool: &str) -> Vec<String> {
    files
        .iter()
        .filter(|(_, f)| f.tool == tool)
        .map(|(path, _)| path.to_string_lossy().replace('\\', "/"))
        .collect()
}

/// Apply and validate a payload before committing its settings and ownership index.
pub async fn apply_tool(
    db: &ModdeDb,
    game_id: &GameId,
    root: &Path,
    context: Option<&ToolGameContext>,
    config: &mut ToolConfig,
    reason: &str,
    validate: impl FnOnce(&mut ToolConfig, &AppliedFiles) -> Result<()>,
) -> Result<AppliedFiles> {
    if !matches!(config.tool_id.as_str(), "reshade" | "optiscaler") {
        let applied = AppliedFiles::default();
        validate(config, &applied)?;
        db.save_tool_config_with_reason(
            game_id,
            &config.tool_id,
            config.enabled,
            &serde_json::to_string(&config.settings)?,
            reason,
        )
        .await?;
        return Ok(applied);
    }
    let mut tx = Transaction::managed(root, db).await?;
    let applied = tx.stage(&config.tool_id, context, config)?;
    if config.tool_id == "reshade" {
        tx.prepare_reshade(db, game_id, context, config).await?;
    }
    check_legacy(db, game_id, &tx.next.files).await?;
    tx.publish()?;
    if config.tool_id == "optiscaler" {
        config.set(
            "managed_manifest",
            optiscaler::managed_manifest_json(root, &applied),
        );
    }
    validate(config, &applied)?;
    let change = ToolChange {
        tool_id: config.tool_id.clone(),
        config: Some((config.enabled, serde_json::to_string(&config.settings)?)),
        files: Some(paths(&tx.next.files, &config.tool_id)),
    };
    tx.commit(db, game_id, &[change], reason).await?;
    Ok(applied)
}

/// Paths in the executable directory reserved by graphics tools. Launch-time
/// restore hooks must not replace these with copies from a mod deployment.
pub fn reserved_paths(root: &Path, dir: &Path) -> Result<BTreeSet<String>> {
    foreign_paths(root, dir, "")
}

/// A root overlay can contain both mods and executable-directory files. Check
/// the entire overlay before deploying any of it, including case aliases.
pub(crate) fn check_root_overlay(staging: &Path, install: &Path) -> Result<()> {
    for path in reserved_paths(install, install)? {
        let staged = modde_core::fs::case_match_path(staging, Path::new(&path))?;
        match staged.symlink_metadata() {
            Ok(_) => bail!("Profile conflicts with managed graphics file: {path}"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Register existing files without treating them as disposable on revert.
pub async fn adopt_optiscaler(
    db: &ModdeDb,
    game: &GameId,
    root: &Path,
    config: &mut ToolConfig,
) -> Result<usize> {
    let mut tx = Transaction::managed(root, db).await?;
    let scan = optiscaler::scan_optiscaler_install(game.as_str(), root, &BTreeSet::new())?;
    ensure!(
        scan.proxy_dlls.len() == 1 && scan.config_path.is_some(),
        "expected one OptiScaler proxy and OptiScaler.ini"
    );
    let dir = scan.executable_dir.strip_prefix(root)?;
    let applied = AppliedFiles {
        files: scan
            .recognized_files
            .iter()
            .map(|f| dir.join(&f.rel_path))
            .collect(),
    };
    check_paths(&tx.before, "optiscaler", root, &applied.files)?;
    for path in &applied.files {
        if tx.before.files.contains_key(path) {
            continue;
        }
        let src = destination(root, path)?;
        let installed = hash(&src)?;
        tx.save(&src, &installed)?;
        tx.next.files.insert(
            path.clone(),
            Owned {
                tool: "optiscaler".into(),
                original: Some(installed.clone()),
                installed,
            },
        );
    }
    check_legacy(db, game, &tx.next.files).await?;
    config.set(
        "managed_manifest",
        optiscaler::managed_manifest_json(root, &applied),
    );
    let change = ToolChange {
        tool_id: "optiscaler".into(),
        config: Some((true, serde_json::to_string(&config.settings)?)),
        files: Some(paths(&tx.next.files, "optiscaler")),
    };
    tx.publish()?;
    tx.commit(db, game, &[change], "ui:adopt").await?;
    Ok(applied.files.len())
}

/// A manual backup restore leaves the restored files unmanaged. The pending
/// journal is its undo log until all copies succeed.
pub(super) fn restore_backup(root: &Path, sources: &[(PathBuf, PathBuf)]) -> Result<()> {
    let mut tx = Transaction::open(root)?;
    let targets: Vec<_> = sources.iter().map(|(_, dest)| dest.clone()).collect();
    check_paths(&tx.before, "backup", root, &targets)?;
    for (source, path) in sources {
        let dest = destination(root, path)?;
        let original = current(&dest)?;
        if let Some(digest) = &original {
            tx.save(&dest, digest)?;
        }
        let installed = hash(source)?;
        tx.save(source, &installed)?;
        tx.next.files.insert(
            path.clone(),
            Owned {
                tool: "backup".into(),
                installed,
                original,
            },
        );
    }
    let journal = tx.dir.join("pending.json");
    atomic_json(&journal, &tx.next)?;
    tx.pending = true;
    tx.transition(&tx.before, &tx.next, false)?;
    fs::remove_file(journal)?;
    tx.pending = false;
    tx.next = tx.before.clone();
    tx.prune()
}

async fn check_legacy(db: &ModdeDb, game: &GameId, files: &Files) -> Result<()> {
    let owners: BTreeMap<_, _> = files.iter().map(|(p, f)| (key(p), &f.tool)).collect();
    for row in db.load_all_applied_file_rows(game).await? {
        if let Some(owner) = owners.get(&key(Path::new(&row.rel_path))) {
            ensure!(
                **owner == row.tool_id,
                "{} already recorded for {}",
                row.rel_path,
                row.tool_id
            );
        }
    }
    Ok(())
}

pub(super) fn clear_managed_settings(settings: &mut serde_json::Value) {
    if let Some(map) = settings.as_object_mut() {
        map.remove("managed_manifest");
        map.remove("_last_applied_settings");
        map.remove("_auto_release");
    }
}

/// Restore prior files and clear only this tool's index, optionally disabling it.
pub async fn revert_tool(
    db: &ModdeDb,
    game: &GameId,
    root: &Path,
    tool: &str,
    disable: bool,
) -> Result<usize> {
    let mut tx = Transaction::managed(root, db).await?;
    let files = db.load_applied_files(game, tool).await?;
    let count = files.len();
    tx.remove(
        tool,
        &AppliedFiles {
            files: files.into_iter().map(PathBuf::from).collect(),
        },
    )?;
    if count == 0 && !disable {
        return Ok(0);
    }
    let config = if let Some(row) = db.load_tool_config(game, tool).await? {
        let mut settings: serde_json::Value = serde_json::from_str(&row.settings_json)?;
        if tool == "reshade" {
            super::renodx::clear_automatic(&mut settings);
        }
        clear_managed_settings(&mut settings);
        Some((row.enabled && !disable, serde_json::to_string(&settings)?))
    } else {
        None
    };
    let change = ToolChange {
        tool_id: tool.to_owned(),
        config,
        files: Some(Vec::new()),
    };
    tx.publish()?;
    tx.commit(db, game, &[change], "graphics:revert").await?;
    Ok(count)
}

#[cfg(test)]
mod tests;

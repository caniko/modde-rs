use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use modde_core::db::ModdeDb;
use modde_core::resolver::GameId;
use serde_json::json;
use tempfile::NamedTempFile;

use super::{
    Owned, State, ToolConfig, ToolGameContext, Transaction, current, destination, key, optiscaler,
    read_state, reshade::SIDELOAD, storage,
};
use crate::tools::renodx::pe_machine;

fn architecture(dir: &Path) -> Result<&'static str> {
    let mut arch = None;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            continue;
        }
        ensure!(
            entry.file_type()?.is_file(),
            "not a regular executable: {}",
            path.display()
        );
        let found = match pe_machine(&mut File::open(&path)?)
            .with_context(|| format!("reading {}", path.display()))?
        {
            (0x8664, false) => "64",
            (0x14c, false) => "32",
            _ => bail!("unsupported executable: {}", path.display()),
        };
        ensure!(
            arch.is_none_or(|a| a == found),
            "mixed 32/64-bit executables; configure ReShade manually"
        );
        arch = Some(found);
    }
    arch.context("no Windows executable found; configure ReShade manually")
}

/// Pick a concrete DLL for the launch environment. Recheck the same decision
/// under the graphics lock when applying previously saved settings.
pub async fn configure_reshade(
    db: &ModdeDb,
    root: &Path,
    context: &ToolGameContext,
    config: &mut ToolConfig,
) -> Result<()> {
    let dir = storage(root)?;
    ensure!(
        !dir.join("pending.json").try_exists()?,
        "graphics transaction pending recovery"
    );
    let state = read_state(&dir.join("state.json"))?;
    let game = GameId::from(context.game_id.as_str());
    let (arch, dll) = select(db, &game, root, context, &state).await?;
    let exe_dir = context
        .executable_dir
        .as_deref()
        .context("missing game executable directory")?;
    let rel = exe_dir.strip_prefix(root)?;
    super::check_paths(&state, "reshade", root, &[rel.join(dll)])?;
    if dll == SIDELOAD {
        loader_ini(root, &rel.join("OptiScaler.ini"))?;
    }
    config.set("architecture", json!(arch));
    config.set("dll_name", json!(dll));
    config.set("_auto_proxy", json!(dll));
    config.enabled = true;
    Ok(())
}

async fn select(
    db: &ModdeDb,
    game: &GameId,
    root: &Path,
    context: &ToolGameContext,
    state: &State,
) -> Result<(&'static str, &'static str)> {
    let dir = context
        .executable_dir
        .as_deref()
        .context("missing game executable directory")?;
    let rel = dir.strip_prefix(root)?;
    let dxgi = rel.join("dxgi.dll");
    destination(root, &dxgi)?;
    let arch = architecture(dir)?;
    for name in ["d3d11.dll", "dinput8.dll"] {
        let path = rel.join(name);
        ensure!(
            state.files.get(&path).is_none_or(|f| f.tool != "reshade"),
            "revert your custom ReShade proxy {name} before using setup"
        );
    }
    let rows = db.load_all_applied_file_rows(game).await?;
    let mut owners = std::collections::BTreeMap::new();
    for row in &rows {
        ensure!(
            owners
                .insert(key(Path::new(&row.rel_path)), row.tool_id.as_str())
                .is_none(),
            "multiple owners for {}",
            row.rel_path
        );
    }
    let owner = |path: &Path| owners.get(&key(path)).copied();
    let available = |path: &Path| -> Result<bool> {
        let file = destination(root, path)?;
        Ok(match (owner(path), state.files.get(path)) {
            (None, None) => !file.try_exists()?,
            (Some("reshade"), Some(record)) => record.tool == "reshade",
            _ => false,
        })
    };
    let ini = rel.join("OptiScaler.ini");
    let side = rel.join(SIDELOAD);
    if available(&dxgi)? {
        ensure!(
            state.loader.is_empty()
                && !destination(root, &ini)?.try_exists()?
                && !destination(root, &side)?.try_exists()?,
            "existing graphics loader; configure ReShade manually"
        );
        return Ok((arch, "dxgi.dll"));
    }
    ensure!(
        owner(&dxgi) == Some("optiscaler") && owner(&ini) == Some("optiscaler"),
        "dxgi.dll is occupied; cannot verify OptiScaler ownership of dxgi.dll and OptiScaler.ini"
    );
    ensure!(
        arch == "64",
        "OptiScaler side-loading requires a 64-bit game"
    );
    ensure!(
        available(&side)?,
        "ReShade64.dll is occupied; refusing to overwrite it"
    );
    verify_optiscaler(db, game, root, state, &ini, &dxgi).await?;
    Ok((arch, SIDELOAD))
}

async fn verify_optiscaler(
    db: &ModdeDb,
    game: &GameId,
    root: &Path,
    state: &State,
    ini: &Path,
    dxgi: &Path,
) -> Result<()> {
    let proxy = destination(root, dxgi)?;
    ensure!(
        state.loader.is_empty() || state.loader.contains_key(ini),
        "OptiScaler loader directory changed; revert ReShade first"
    );
    ensure!(
        !state
            .preset
            .as_ref()
            .is_some_and(|p| p.contains("optiscaler")),
        "revert the active OptiScaler preset first"
    );
    let row = db
        .load_tool_config(game, "optiscaler")
        .await?
        .filter(|r| r.enabled)
        .context("OptiScaler is not enabled")?;
    let config = ToolConfig {
        tool_id: row.tool_id,
        enabled: true,
        settings: serde_json::from_str(&row.settings_json)?,
    };
    ensure!(
        config.get_str("proxy_dll").unwrap_or("dxgi.dll") == "dxgi.dll",
        "OptiScaler is not configured for dxgi.dll"
    );
    match (state.files.get(dxgi), state.files.get(ini)) {
        (Some(dll), Some(base)) => {
            let live = state.loader.get(ini).unwrap_or(base);
            ensure!(
                dll.tool == "optiscaler"
                    && base.tool == "optiscaler"
                    && current(&proxy)?.as_ref() == Some(&dll.installed)
                    && current(&destination(root, ini)?)?.as_ref() == Some(&live.installed),
                "OptiScaler files were modified outside modde"
            );
        }
        (None, None) => ensure!(
            optiscaler::matches_proxy_source(&config, &proxy)?,
            "legacy dxgi.dll does not match the selected OptiScaler source; verify and adopt the install first"
        ),
        _ => bail!("incomplete OptiScaler ownership manifest"),
    }
    Ok(())
}

// Only touch the documented switch. Do not normalize the user's INI, synthesize
// support for an older loader or override an explicit opt-out.
pub(in crate::tools) fn loader_ini(root: &Path, ini: &Path) -> Result<bool> {
    enable_loader(&mut fs::read_to_string(destination(root, ini)?)?)
}

fn enable_loader(text: &mut String) -> Result<bool> {
    let mut plugins = false;
    let mut setting = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start_matches('\u{feff}').trim();
        if trimmed.starts_with('[') {
            plugins = trimmed.eq_ignore_ascii_case("[Plugins]");
        } else if plugins
            && let Some((name, value)) = line.split_once('=')
            && name.trim().eq_ignore_ascii_case("LoadReshade")
        {
            ensure!(
                setting.is_none(),
                "ambiguous Plugins.LoadReshade in OptiScaler.ini"
            );
            let value_start = offset + name.len() + 1 + value.len() - value.trim_start().len();
            let value = value.split([';', '#']).next().unwrap_or_default().trim();
            ensure!(
                value.eq_ignore_ascii_case("auto") || value.eq_ignore_ascii_case("true"),
                "OptiScaler.ini: Plugins.LoadReshade must be auto or true"
            );
            setting = Some((value_start, value.eq_ignore_ascii_case("auto")));
        }
        offset += line.len();
    }
    let (start, changed) = setting.context("OptiScaler.ini lacks Plugins.LoadReshade")?;
    if changed {
        text.replace_range(start..start + "auto".len(), "true");
    }
    Ok(changed)
}

impl Transaction<'_> {
    fn check_addons(&self, dir: &Path) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("addon64")
                    || ext.eq_ignore_ascii_case("addon32")
                    || ext.eq_ignore_ascii_case("addon")
            }) {
                ensure!(
                    self.before
                        .files
                        .get(path.strip_prefix(self.root)?)
                        .is_some_and(|f| f.tool == "reshade"),
                    "refusing to enable an unmanaged ReShade add-on: {}",
                    path.display()
                );
            }
        }
        Ok(())
    }

    pub(super) async fn prepare_reshade(
        &mut self,
        db: &ModdeDb,
        game: &GameId,
        context: Option<&ToolGameContext>,
        config: &ToolConfig,
    ) -> Result<()> {
        let dll = config.get_str("dll_name").unwrap_or("dxgi.dll");
        if dll != SIDELOAD && config.get_str("_auto_proxy") != Some(dll) {
            return Ok(());
        }
        let context = context.context("ReShade setup requires a game installation")?;
        if config.get_str("_auto_renodx").is_some() {
            self.check_addons(
                context
                    .executable_dir
                    .as_deref()
                    .context("missing executable directory")?,
            )?;
        }
        let selected = select(db, game, self.root, context, &self.before).await?;
        ensure!(
            selected == (config.get_str("architecture").unwrap_or("64"), dll),
            "graphics layout changed; rerun `tool setup reshade`"
        );
        if dll != SIDELOAD || !self.before.loader.is_empty() {
            return Ok(());
        }
        let ini = context
            .executable_dir
            .as_deref()
            .context("missing executable directory")?
            .strip_prefix(self.root)?
            .join("OptiScaler.ini");
        let path = destination(self.root, &ini)?;
        let mut text = fs::read_to_string(&path)?;
        let original = modde_core::hash::sha256_hex(text.as_bytes());
        if let Some(base) = self.before.files.get(&ini) {
            ensure!(
                base.installed == original,
                "OptiScaler.ini changed during setup"
            );
        }
        let changed = enable_loader(&mut text)?;
        self.save(&path, &original)?;
        let installed = modde_core::hash::sha256_hex(text.as_bytes());
        if changed {
            let mut tmp = NamedTempFile::new_in(&self.dir)?;
            tmp.write_all(text.as_bytes())?;
            self.save(tmp.path(), &installed)?;
        }
        self.next.loader.insert(
            ini,
            Owned {
                tool: "optiscaler".into(),
                original: Some(original),
                installed,
            },
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loader_only_changes_the_documented_auto_value() {
        let mut ini = "\u{feff}[Plugins]\r\n; LoadReshade=false\r\nLoadReshade = auto ; note\r\n[Other]\r\nLoadReshade=auto".to_owned();
        assert!(enable_loader(&mut ini).unwrap());
        assert_eq!(
            ini,
            "\u{feff}[Plugins]\r\n; LoadReshade=false\r\nLoadReshade = true ; note\r\n[Other]\r\nLoadReshade=auto"
        );
        assert!(!enable_loader(&mut ini).unwrap());
        for invalid in [
            "[Other]\nLoadReshade=auto",
            "[Plugins]\nLoadReshade=false",
            "[Plugins]\nLoadReshade=auto\nloadreshade=true",
        ] {
            assert!(enable_loader(&mut invalid.to_owned()).is_err());
        }
    }
}

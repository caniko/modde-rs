use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use modde_core::db::ModdeDb;
use modde_core::resolver::GameId;
use modde_games::tools::{
    ToolSettingKind, graphics, graphics::HdrOutput, graphics::maintenance, renodx,
};
use serde::Deserialize;

use super::{
    load_tool_for_game, parse_setting_value, save_tool_config, set_config_value,
    unknown_setting_error,
};

pub async fn handle_graphics(game: Option<&str>, apply: bool) -> Result<()> {
    let db = ModdeDb::open().await?;
    let settings = modde_core::settings::AppSettings::load();
    let mut installs = maintenance::installations(&settings)?;
    if let Some(id) = game {
        installs.retain(|key, _| key == id);
        ensure!(!installs.is_empty(), "No matching installation for {id}");
    }
    let mode = if apply {
        maintenance::Mode::Apply
    } else {
        maintenance::Mode::Preview
    };
    let mut failures = 0;
    for (id, roots) in installs {
        if roots.len() != 1 {
            eprintln!("{id}: multiple installations; not changing shared tool settings");
            failures += 1;
            continue;
        }
        let root = roots.first().context("missing installation")?;
        println!("{id}: {}", root.display());
        let result = async {
            let _lock = if apply {
                let key = modde_core::library::installation_id("resource", root);
                Some(modde_core::library::lock_file(
                    &modde_core::paths::modde_config_dir()
                        .join("sessions")
                        .join(format!("{key}.lock")),
                )?)
            } else {
                None
            };
            maintenance::maintain(&db, &id, root, mode).await
        }
        .await;
        match result {
            Ok(report) => {
                println!("  {} · {}", report.gpu, report.display);
                for (tool, version) in report.versions {
                    println!("  {tool}: {version}");
                }
                for item in report.recommendations {
                    println!("  {item}");
                }
                for warning in report.warnings {
                    println!("  Review: {warning}");
                }
            }
            Err(err) => {
                failures += 1;
                eprintln!("  Skipped: {err:#}");
            }
        }
    }
    ensure!(
        failures == 0,
        "{failures} installation(s) could not be processed"
    );
    Ok(())
}

pub(super) async fn setup_reshade(options: super::ToolSetupOptions) -> Result<()> {
    ensure!(
        options.profile.is_none()
            && options.hardware_tuning == "auto"
            && options.release_asset.is_none()
            && options.release_tag.is_none(),
        "ReShade setup accepts --local-source-dir or --upgrade; use install-release to pin a build"
    );
    ensure!(
        matches!(options.source.as_str(), "auto" | "local"),
        "ReShade source must be auto or local"
    );
    ensure!(
        options.source != "local" || options.local_source_dir.is_some(),
        "--source local requires --local-source-dir"
    );
    ensure!(
        !options.upgrade || options.local_source_dir.is_none(),
        "cannot upgrade a local ReShade build"
    );
    let db = ModdeDb::open().await?;
    let game = &options.game;
    let super::LoadedTool {
        tool,
        install_dir: root,
        context,
        mut config,
        ..
    } = load_tool_for_game(&db, "reshade", game).await?;
    graphics::configure_reshade(&db, &root, &context, &mut config).await?;
    let dll = config.get_str("dll_name").context("missing ReShade DLL")?;
    let arch = config
        .get_str("architecture")
        .context("missing ReShade architecture")?;
    let prefix = if options.dry_run { "[dry-run] " } else { "" };
    println!("{prefix}ReShade setup for {game}: {arch}-bit, {dll}");
    let output = HdrOutput::detect();
    println!(
        "  HDR output: {}",
        match output {
            HdrOutput::Active => "active",
            HdrOutput::Sdr => "SDR",
            HdrOutput::Unknown => "unknown or mixed; no automatic HDR",
        }
    );
    if dll == "ReShade64.dll" {
        println!(
            "  Keep OptiScaler's dxgi.dll and Wine override; use [Plugins] LoadReshade=true in OptiScaler.ini"
        );
    } else {
        println!("  Standalone proxy with Wine override dxgi");
    }
    if let Some(source) = options.local_source_dir {
        renodx::clear_automatic(&mut config.settings);
        if let Some(settings) = config.settings.as_object_mut() {
            settings.remove("_auto_release");
        }
        config.set("source_dir", serde_json::json!(source.canonicalize()?));
    } else if options.upgrade
        || (options.apply && config.get_str("source_dir").is_none_or(str::is_empty))
    {
        let selection = graphics::Upgrade::select(game, &config, output).await?;
        println!("  Release: {}", selection.asset);
        if let Some(addon) = &selection.addon {
            println!("  Automatic RenoDX: {} (single-player only)", addon.name());
        } else if selection.manual {
            println!("  Keeping manually selected RenoDX add-on (single-player only)");
        } else if output == HdrOutput::Active {
            println!("  No unique stable single-player RenoDX match; using standard ReShade");
        }
        if options.dry_run {
            println!("  Installer and add-on binaries are not downloaded during preview");
            return Ok(());
        }
        config = selection.install(game, config).await?;
        config.set(
            "managed_install_root",
            serde_json::json!(root.canonicalize()?),
        );
    }
    ensure!(
        config.get_str("source_dir").is_some_and(|s| !s.is_empty()),
        "select a ReShade release first, or pass --upgrade or --local-source-dir"
    );
    let preview = tool.preview_apply_for(&root, Some(&context), &config)?;
    ensure!(
        preview.missing_inputs.is_empty(),
        "ReShade setup blocked: {}",
        preview.missing_inputs.join("; ")
    );
    for path in &preview.changed_files {
        println!("  Change: {}", path.display());
    }
    println!(
        "  Preview: {} changed, {} unchanged",
        preview.changed_files.len(),
        preview.unchanged_files.len()
    );
    if options.dry_run {
        return Ok(());
    }
    if options.apply || options.upgrade {
        graphics::apply_tool(
            &db,
            &GameId::from(game.as_str()),
            &root,
            Some(&context),
            &mut config,
            "setup",
            |_, _| Ok(()),
        )
        .await?;
        println!("Applied ReShade to {}", root.display());
    } else {
        save_tool_config(&db, game, "reshade", &config).await?;
        println!("Saved settings only. Run `modde tool apply reshade --game {game}` to deploy.");
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preset {
    version: u32,
    tools: BTreeMap<String, BTreeMap<String, toml::Value>>,
}

pub async fn handle_preset(game: &str, file: Option<&Path>, dry_run: bool) -> Result<()> {
    let db = ModdeDb::open().await?;
    let id = GameId::from(game);
    let target = load_tool_for_game(&db, "reshade", game).await?;
    let plan = if let Some(path) = file {
        let preset: Preset = toml::from_str(&std::fs::read_to_string(path)?)
            .with_context(|| format!("invalid graphics preset {}", path.display()))?;
        ensure!(
            preset.version == 1,
            "unsupported graphics preset version {}",
            preset.version
        );
        let mut configs = Vec::new();
        for (tool, settings) in preset.tools {
            let mut loaded = load_tool_for_game(&db, &tool, game).await?;
            for (key, value) in settings {
                let specs = loaded
                    .tool
                    .settings_schema_for(Some(&loaded.context), &loaded.config);
                let spec = specs
                    .iter()
                    .find(|spec| spec.key == key)
                    .ok_or_else(|| unknown_setting_error(&key, &specs))?;
                let text = match (&spec.kind, value) {
                    (_, toml::Value::String(s)) => s,
                    (
                        ToolSettingKind::Bool | ToolSettingKind::TriStateBool,
                        toml::Value::Boolean(v),
                    ) => v.to_string(),
                    (
                        ToolSettingKind::Number { .. },
                        v @ (toml::Value::Integer(_) | toml::Value::Float(_)),
                    ) => v.to_string(),
                    _ => anyhow::bail!("invalid value type for {tool}.{key}"),
                };
                let parsed = parse_setting_value(spec, &text)?;
                set_config_value(&mut loaded.config, &key, parsed);
                if tool == "optiscaler" && key == "optiscaler_profile" {
                    modde_games::tools::optiscaler::apply_profile_by_id(
                        &mut loaded.config,
                        game,
                        &text,
                    );
                }
            }
            loaded.config.enabled = true;
            configs.push(loaded.config);
        }
        graphics::apply_preset(&db, &target.install_dir, &target.context, configs, dry_run).await?
    } else {
        graphics::revert_preset(&db, &target.install_dir, &id, dry_run).await?
    };
    if dry_run {
        println!("Graphics preset preview for {game} (no changes):");
    } else {
        println!(
            "Graphics preset {} for {game}:",
            if file.is_some() {
                "applied"
            } else {
                "reverted"
            }
        );
    }
    for line in plan {
        println!("{line}");
    }
    Ok(())
}

pub async fn handle_renodx(game: &str, asset: Option<&str>) -> Result<()> {
    let db = ModdeDb::open().await?;
    let mut loaded = load_tool_for_game(&db, "reshade", game).await?;
    let app = modde_games::registry::resolve_game(game)
        .and_then(|g| g.launcher.steam_app_id)
        .context("no registered Steam ID; use a local renodx_addon path instead")?;
    if let Some(name) = asset {
        renodx::check_support(&loaded.config)?;
        let path = renodx::download(
            app,
            name,
            loaded.config.get_str("architecture").unwrap_or("64"),
        )
        .await?;
        renodx::clear_automatic(&mut loaded.config.settings);
        loaded.config.set("renodx_addon", serde_json::json!(path));
        save_tool_config(&db, game, "reshade", &loaded.config).await?;
        println!(
            "Selected {name}. Single-player only. Run `modde tool apply reshade --game {game}` to deploy."
        );
    } else {
        let assets = renodx::list(app).await?;
        if assets.is_empty() {
            println!("No matching RenoDX snapshot for {game}.");
            return Ok(());
        }
        println!(
            "RenoDX snapshots (verify game and architecture before selecting; single-player only):"
        );
        for asset in assets {
            println!("  {} ({} bytes)", asset.name, asset.size);
        }
    }
    Ok(())
}

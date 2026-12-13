//! End-to-end tests for `modde tool` against a fake Cyberpunk 2077 install.
//!
//! Everything runs offline: tool availability is only reported, and the
//! `ReShade` / `OptiScaler` payloads come from local fixture directories.
//! `tool releases` is not covered because it queries upstream servers.

#![cfg(all(unix, feature = "cyberpunk", feature = "linux-integrations"))]

mod common;

use std::path::{Path, PathBuf};
use std::process::Output;

use common::Fixture;
use modde_core::GameId;
use modde_core::settings::AppSettings;
use serde_json::Value;

const GAME: &str = "cyberpunk2077";

/// Point the fixture's settings at a fake install with Cyberpunk's
/// `bin/x64` executable directory.
fn sandbox() -> (Fixture, PathBuf) {
    let fx = Fixture::new();
    let install = fx.root().join("install");
    std::fs::create_dir_all(install.join("bin/x64")).unwrap();
    let mut settings = AppSettings::default();
    settings.set_game_path(&GameId::from(GAME), install.clone());
    settings.save_to(&fx.home().join(".config/modde/settings.toml"));
    (fx, install)
}

fn tool(fx: &Fixture, args: &[&str]) -> Output {
    // `--game` goes right after the subcommand so it never lands after `--`.
    let (subcommand, rest) = args.split_first().expect("tool subcommand");
    let mut cmd = fx.cmd();
    cmd.args(["tool", subcommand]);
    if !args.contains(&"--game") {
        cmd.args(["--game", GAME]);
    }
    cmd.args(rest).output().expect("spawn modde tool")
}

fn ok(output: &Output) -> String {
    assert!(
        output.status.success(),
        "command failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn err(output: &Output) -> String {
    assert!(!output.status.success(), "command unexpectedly succeeded");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json(output: &Output) -> Value {
    serde_json::from_str(&ok(output)).expect("valid JSON output")
}

fn write_files(dir: &Path, files: &[&str]) {
    for file in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }
}

fn files_under(dir: &Path) -> Vec<String> {
    let mut files: Vec<String> = walkdir(dir)
        .into_iter()
        .map(|p| p.strip_prefix(dir).unwrap().display().to_string())
        .collect();
    files.sort();
    files
}

fn walkdir(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walkdir(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn list_and_status_describe_the_install() {
    let (fx, install) = sandbox();

    let list = ok(&tool(&fx, &["list"]));
    assert!(
        list.contains(&format!("Install: {}", install.display())),
        "{list}"
    );
    assert!(list.contains("Detected tools:"), "{list}");

    let status = ok(&tool(&fx, &["status"]));
    for name in [
        "MangoHud",
        "vkBasalt",
        "GameMode",
        "ReShade",
        "OptiScaler",
        "Proton",
    ] {
        assert!(status.contains(name), "{name} missing from:\n{status}");
    }
    assert!(status.contains("OptiScaler install: absent"), "{status}");
}

#[test]
fn show_and_settings_report_effective_values() {
    let (fx, install) = sandbox();

    let show = json(&tool(&fx, &["show", "mangohud", "--json"]));
    assert_eq!(show["game"], GAME);
    assert_eq!(show["enabled"], false);
    assert_eq!(show["installDir"], install.display().to_string());
    assert_eq!(show["effectiveSettings"]["position"], "top-left");
    assert!(ok(&tool(&fx, &["show", "mangohud"])).contains("MangoHud"));

    let settings = json(&tool(&fx, &["settings", "mangohud", "--json"]));
    let keys: Vec<&str> = settings["settings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["key"].as_str())
        .collect();
    assert!(keys.contains(&"fps_limit") && keys.contains(&"position"));
    assert!(ok(&tool(&fx, &["settings", "mangohud"])).contains("fps_limit"));
}

#[test]
fn enable_configure_reset_and_disable_round_trip() {
    let (fx, _install) = sandbox();
    let conf = fx.data_dir().join("tools").join(GAME).join("MangoHud.conf");

    assert!(ok(&tool(&fx, &["enable", "mangohud"])).contains("Enabled MangoHud"));
    assert!(conf.is_file());

    ok(&tool(
        &fx,
        &[
            "configure",
            "mangohud",
            "--",
            "fps_limit=60",
            "position=top-right",
        ],
    ));
    let show = json(&tool(&fx, &["show", "mangohud", "--json"]));
    assert_eq!(show["enabled"], true);
    assert_eq!(show["effectiveSettings"]["position"], "top-right");
    assert!(
        std::fs::read_to_string(&conf)
            .unwrap()
            .contains("fps_limit=60")
    );

    assert!(
        err(&tool(&fx, &["configure", "mangohud", "--", "nope=1"]))
            .contains("unknown setting 'nope'")
    );
    assert!(
        err(&tool(
            &fx,
            &["configure", "mangohud", "--", "position=middle"]
        ))
        .contains("must be one of")
    );
    ok(&tool(
        &fx,
        &["configure", "mangohud", "--reset-key", "position"],
    ));
    let show = json(&tool(&fx, &["show", "mangohud", "--json"]));
    assert_eq!(show["effectiveSettings"]["position"], "top-left");

    ok(&tool(&fx, &["disable", "mangohud"]));
    assert_eq!(
        json(&tool(&fx, &["show", "mangohud", "--json"]))["enabled"],
        false
    );
}

#[test]
fn reshade_preview_apply_and_revert() {
    let (fx, install) = sandbox();
    let bin = install.join("bin/x64");

    // Without a source the plan reports missing inputs and apply refuses.
    assert!(
        ok(&tool(&fx, &["preview", "reshade"]))
            .contains("reshade: source directory is not configured")
    );
    assert!(ok(&tool(&fx, &["apply", "reshade", "--dry-run"])).contains("Missing inputs"));
    assert!(err(&tool(&fx, &["apply", "reshade"])).contains("'source_dir' setting is required"));

    let source = fx.root().join("reshade");
    write_files(&source, &["dxgi.dll", "ReShade.ini"]);
    let source_arg = format!("source_dir={}", source.display());
    ok(&tool(&fx, &["configure", "reshade", "--", &source_arg]));

    assert!(ok(&tool(&fx, &["preview", "reshade"])).contains("Changed files: 2"));
    assert!(ok(&tool(&fx, &["apply", "reshade"])).contains("Applied ReShade (2 files)"));
    assert_eq!(files_under(&bin), ["ReShade.ini", "dxgi.dll"]);
    assert!(
        ok(&tool(&fx, &["apply", "reshade", "--dry-run"]))
            .contains("All 2 planned file(s) already current")
    );

    assert!(ok(&tool(&fx, &["revert", "reshade"])).contains("Reverted ReShade (2 files)"));
    assert_eq!(files_under(&bin), [] as [&str; 0]);
    assert!(ok(&tool(&fx, &["revert", "reshade"])).contains("No applied files to revert"));
}

#[test]
fn graphics_preset_restores_files_and_settings_without_sources() {
    let (fx, install) = sandbox();
    let source = fx.root().join("shaders");
    write_files(&source, &["dxgi.dll", "reshade-shaders/effect.fx"]);
    let proxy = install.join("bin/x64/dxgi.dll");
    std::fs::write(&proxy, b"original").unwrap();
    let conf = fx.data_dir().join("tools").join(GAME).join("MangoHud.conf");
    let file = fx.root().join("preset.toml");
    let apply = ["preset", "--apply", file.to_str().unwrap()];
    let body = format!(
        "version = 1\n[tools.mangohud]\nposition = 'bottom-right'\n[tools.reshade]\nsource_dir = '{}'\n",
        source.display()
    );
    std::fs::write(&file, format!("{body}typo = true")).unwrap();
    assert!(err(&tool(&fx, &apply)).contains("unknown setting"));
    std::fs::write(&file, body).unwrap();
    let preview = ok(&tool(&fx, &[&apply[..], &["--dry-run"]].concat()));
    assert!(preview.contains("dxgi.dll") && preview.contains("MangoHud"));
    assert_eq!(std::fs::read(&proxy).unwrap(), b"original");
    assert!(!conf.exists());
    ok(&tool(&fx, &apply));
    assert_eq!(std::fs::read(&proxy).unwrap(), b"x");
    assert!(
        std::fs::read_to_string(&conf)
            .unwrap()
            .contains("position=bottom-right")
    );
    assert!(err(&tool(&fx, &apply)).contains("active graphics preset"));
    assert!(err(&tool(&fx, &["disable", "mangohud"])).contains("graphics preset"));
    assert!(err(&tool(&fx, &["revert", "reshade"])).contains("graphics preset"));
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir_all(source).unwrap();
    std::fs::write(&proxy, b"user change").unwrap();
    assert!(err(&tool(&fx, &["preset", "--revert"])).contains("modified outside modde"));
    assert_eq!(std::fs::read(&proxy).unwrap(), b"user change");
    std::fs::write(&proxy, b"x").unwrap();
    ok(&tool(&fx, &["preset", "--revert", "--dry-run"]));
    assert!(conf.exists());
    ok(&tool(&fx, &["preset", "--revert"]));
    assert_eq!(std::fs::read(proxy).unwrap(), b"original");
    assert!(!conf.exists());
    assert!(!install.join("bin/x64/reshade-shaders/effect.fx").exists());
    for id in ["mangohud", "reshade"] {
        assert_eq!(json(&tool(&fx, &["show", id, "--json"]))["enabled"], false);
    }
}

fn windows_binary(machine: u16, library: bool) -> [u8; 128] {
    let mut dll = [0u8; 128];
    dll[..2].copy_from_slice(b"MZ");
    dll[60] = 64;
    dll[64..66].copy_from_slice(b"PE");
    dll[68..70].copy_from_slice(&machine.to_le_bytes());
    dll[86] = 2;
    dll[87] = if library { 0x20 } else { 0 };
    dll
}

#[test]
fn reshade_setup_checks_architecture_and_rechecks_saved_plans() {
    let (fx, install) = sandbox();
    let bin = install.join("bin/x64");
    let source = fx.root().join("source");
    std::fs::create_dir(&source).unwrap();
    let setup = [
        "setup",
        "reshade",
        "--local-source-dir",
        source.to_str().unwrap(),
    ];
    let exe = bin.join("game.EXE");
    let proxy = bin.join("dxgi.dll");
    std::fs::write(&exe, windows_binary(0x14c, false)).unwrap();
    std::fs::write(bin.join("helper.exe"), windows_binary(0x8664, false)).unwrap();
    assert!(err(&tool(&fx, &setup)).contains("mixed 32/64-bit"));
    std::fs::remove_file(bin.join("helper.exe")).unwrap();
    let payload = source.join("ReShade32.dll");
    std::fs::write(&payload, windows_binary(0x8664, true)).unwrap();
    assert!(err(&tool(&fx, &setup)).contains("mismatched"));
    std::fs::write(&payload, windows_binary(0x14c, true)).unwrap();
    assert!(ok(&tool(&fx, &setup)).contains("32-bit, dxgi.dll"));
    assert!(!proxy.exists());
    std::fs::write(&proxy, b"foreign").unwrap();
    assert!(err(&tool(&fx, &["apply", "reshade"])).contains("occupied"));
    assert!(err(&tool(&fx, &setup)).contains("occupied"));
    assert_eq!(std::fs::read(&proxy).unwrap(), b"foreign");
    std::fs::remove_file(&proxy).unwrap();
    ok(&tool(&fx, &["apply", "reshade"]));
    assert_eq!(std::fs::read(&proxy).unwrap(), windows_binary(0x14c, true));
    let show = json(&tool(&fx, &["show", "reshade", "--json"]));
    assert_eq!(show["wineDllOverrides"], serde_json::json!(["dxgi"]));
    ok(&tool(&fx, &["revert", "reshade"]));
    assert!(!proxy.exists());
}

#[test]
fn reshade_setup_uses_optiscaler_without_replacing_its_proxy() {
    let (fx, install) = sandbox();
    let bin = install.join("bin/x64");
    let opti = fx.root().join("optiscaler");
    optiscaler_source(&opti);
    std::fs::write(
        opti.join("OptiScaler.ini"),
        "[Plugins]\nLoadReshade=auto\n[Other]\nLoadReshade=false\n",
    )
    .unwrap();
    ok(&tool(
        &fx,
        &[
            "setup",
            "optiscaler",
            "--apply",
            "--local-source-dir",
            opti.to_str().unwrap(),
        ],
    ));
    let ini = bin.join("OptiScaler.ini");
    let original = std::fs::read_to_string(&ini).unwrap();
    let source = fx.root().join("reshade");
    std::fs::create_dir(&source).unwrap();
    let dll = windows_binary(0x8664, true);
    std::fs::write(bin.join("game.exe"), windows_binary(0x8664, false)).unwrap();
    std::fs::write(source.join("dxgi.dll"), dll).unwrap();
    let side = bin.join("ReShade64.dll");
    let setup = |mode| {
        tool(
            &fx,
            &[
                "setup",
                "reshade",
                "--local-source-dir",
                source.to_str().unwrap(),
                mode,
            ],
        )
    };
    std::fs::write(&side, b"foreign").unwrap();
    assert!(err(&setup("--apply")).contains("occupied"));
    assert_eq!(std::fs::read(&side).unwrap(), b"foreign");
    std::fs::remove_file(&side).unwrap();
    let plan = ok(&setup("--dry-run"));
    assert!(plan.contains("64-bit, ReShade64.dll") && plan.contains("LoadReshade=true"));
    assert_eq!(
        json(&tool(&fx, &["show", "reshade", "--json"]))["enabled"],
        false
    );
    assert!(!side.exists());
    assert_eq!(std::fs::read_to_string(&ini).unwrap(), original);
    ok(&setup("--apply"));
    let patched = original.replace("LoadReshade=auto", "LoadReshade=true");
    assert_eq!(std::fs::read_to_string(&ini).unwrap(), patched);
    assert_eq!(std::fs::read(&side).unwrap(), dll);
    assert_eq!(std::fs::read(bin.join("dxgi.dll")).unwrap(), b"x");
    let show = json(&tool(&fx, &["show", "reshade", "--json"]));
    assert_eq!(show["wineDllOverrides"], serde_json::json!([]));
    assert!(show["effectiveSettings"]["renodx_addon"].is_null());
    assert!(ok(&setup("--apply")).contains("0 changed"));
    assert!(err(&tool(&fx, &["revert", "optiscaler"])).contains("revert ReShade"));
    std::fs::write(&ini, b"custom").unwrap();
    assert!(err(&tool(&fx, &["revert", "reshade"])).contains("modified outside modde"));
    assert_eq!(std::fs::read(&ini).unwrap(), b"custom");
    assert!(side.exists());
    std::fs::write(&ini, patched).unwrap();
    ok(&tool(&fx, &["revert", "reshade"]));
    assert!(!side.exists());
    assert_eq!(std::fs::read_to_string(&ini).unwrap(), original);
    ok(&tool(&fx, &["revert", "optiscaler"]));
    assert!(!bin.join("dxgi.dll").exists());
}

#[test]
fn renodx_rejects_cross_game_selection_and_rechecks_manual_snapshot_at_apply() {
    let (fx, install) = sandbox();
    let source = fx.root().join("local");
    std::fs::create_dir(&source).unwrap();
    let dll = windows_binary(0x8664, true);
    std::fs::write(source.join("ReShade64.dll"), dll).unwrap();
    ok(&tool(
        &fx,
        &[
            "configure",
            "reshade",
            "--",
            &format!("source_dir={}", source.display()),
            "addon_support=true",
        ],
    ));
    let error = err(&tool(
        &fx,
        &["renodx", "--asset", "renodx-fallout4.addon64"],
    ));
    assert!(error.contains("No trusted RenoDX build"), "{error}");

    // A prior explicit selection has no automatic flag. Even a valid PE in a
    // cache directory named after its actual digest must match the shipped pin.
    let dir = fx
        .data_dir()
        .join("tools/renodx")
        .join(modde_core::hash::sha256_hex(&dll));
    std::fs::create_dir_all(&dir).unwrap();
    let addon = dir.join("renodx-cp2077.addon64");
    std::fs::write(&addon, dll).unwrap();
    ok(&tool(
        &fx,
        &[
            "configure",
            "reshade",
            "--",
            &format!("renodx_addon={}", addon.display()),
        ],
    ));
    let error = err(&tool(&fx, &["apply", "reshade"]));
    assert!(error.contains("RenoDX SHA-256 mismatch"), "{error}");
    assert_eq!(files_under(&install.join("bin/x64")).len(), 0);
}

#[test]
fn renodx_requires_matching_full_addon_build_and_reverts_with_reshade() {
    let (fx, install) = sandbox();
    let source = fx.root().join("local");
    std::fs::create_dir(&source).unwrap();
    let mut dll = windows_binary(0x8664, true);
    std::fs::write(source.join("ReShade64.dll"), dll).unwrap();
    let addon = source.join("renodx-test.addon64");
    dll[68..70].copy_from_slice(&0x14c_u16.to_le_bytes());
    std::fs::write(&addon, dll).unwrap();
    ok(&tool(
        &fx,
        &[
            "configure",
            "reshade",
            "--",
            &format!("source_dir={}", source.display()),
            &format!("renodx_addon={}", addon.display()),
        ],
    ));
    assert!(err(&tool(&fx, &["apply", "reshade"])).contains("full add-on support"));
    ok(&tool(
        &fx,
        &["configure", "reshade", "--", "addon_support=true"],
    ));
    assert!(err(&tool(&fx, &["apply", "reshade"])).contains("mismatched"));
    let bin = install.join("bin/x64");
    assert_eq!(files_under(&bin).len(), 0);
    std::fs::copy(source.join("ReShade64.dll"), &addon).unwrap();
    ok(&tool(&fx, &["apply", "reshade"]));
    assert_eq!(files_under(&bin), ["dxgi.dll", "renodx-test.addon64"]);
    assert_eq!(
        json(&tool(&fx, &["diagnose", "optiscaler", "--json"]))["installStatus"],
        "absent"
    );
    ok(&tool(&fx, &["revert", "reshade"]));
    assert_eq!(files_under(&bin).len(), 0);
}

#[test]
fn mangohud_has_no_game_files_to_apply() {
    let (fx, _install) = sandbox();
    assert!(ok(&tool(&fx, &["apply", "mangohud"])).contains("No files to apply for MangoHud"));
    assert!(
        ok(&tool(&fx, &["apply", "mangohud", "--dry-run"]))
            .contains("All 0 planned file(s) already current")
    );
}

#[test]
fn optiscaler_inspection_commands() {
    let (fx, _install) = sandbox();

    let diagnose = json(&tool(&fx, &["diagnose", "optiscaler", "--json"]));
    assert_eq!(diagnose["tool"], "optiscaler");
    assert_eq!(diagnose["installStatus"], "absent");
    assert!(ok(&tool(&fx, &["diagnose", "optiscaler"])).contains("absent"));

    let profiles = json(&tool(&fx, &["profiles", "optiscaler", "--json"]));
    assert!(
        profiles.to_string().contains("community-dxgi"),
        "{profiles}"
    );
    assert!(ok(&tool(&fx, &["profiles", "optiscaler"])).contains("community-dxgi"));

    let sources = json(&tool(&fx, &["sources", "optiscaler", "--json"]));
    assert_eq!(sources["currentSourceDir"], Value::Null);
    ok(&tool(&fx, &["sources", "optiscaler"]));
}

#[test]
fn doctor_reports_every_tool_and_single_tools() {
    let (fx, install) = sandbox();
    ok(&tool(&fx, &["enable", "mangohud"]));

    let doctor = json(&tool(&fx, &["doctor", "--json"]));
    assert_eq!(doctor["installDir"], install.display().to_string());
    let reports = doctor["reports"].as_array().unwrap();
    assert!(
        reports
            .iter()
            .any(|r| r["displayName"] == "MangoHud" && r["enabled"] == true)
    );

    let single = ok(&tool(&fx, &["doctor", "mangohud"]));
    assert!(
        single.contains("Tool doctor for Cyberpunk 2077"),
        "{single}"
    );
    assert!(single.contains("mangohud:"), "{single}");
}

fn optiscaler_source(source: &Path) {
    write_files(
        source,
        &[
            "OptiScaler.dll",
            "OptiScaler.ini",
            "OptiPatcher.asi",
            "FSR4_INT8/amd_fidelityfx_upscaler_dx12.dll",
            "FSR4_LATEST/amd_fidelityfx_upscaler_dx12.dll",
        ],
    );
}

#[tokio::test]
async fn optiscaler_manual_source_replaces_automatic_selection_before_apply() {
    for setup in [true, false] {
        let (fx, install) = sandbox();
        let source = fx.root().join("manual");
        optiscaler_source(&source);
        let db = modde_core::ModdeDb::open_at(&fx.data_dir().join("modde.db"))
            .await
            .unwrap();
        let settings = serde_json::json!({
            "optiscaler_profile": "community-dxgi",
            "source_mode": "github_release",
            "release_tag": "official:v0.9.5",
            "_auto_release": "official:v0.9.5",
            "managed_install_root": install,
        });
        db.save_tool_config(
            &GameId::from(GAME),
            "optiscaler",
            true,
            &settings.to_string(),
        )
        .await
        .unwrap();
        if setup {
            ok(&tool(
                &fx,
                &[
                    "setup",
                    "optiscaler",
                    "--local-source-dir",
                    source.to_str().unwrap(),
                    "--apply",
                    "--yes",
                ],
            ));
        } else {
            ok(&tool(
                &fx,
                &[
                    "configure",
                    "optiscaler",
                    "--",
                    "source_mode=local_dir",
                    &format!("local_source_dir={}", source.display()),
                ],
            ));
            ok(&tool(&fx, &["apply", "optiscaler"]));
        }
        let show = json(&tool(&fx, &["show", "optiscaler", "--json"]));
        let saved = &show["savedSettings"];
        assert_eq!(saved["source_mode"], "local_dir");
        assert!(saved.get("_auto_release").is_none());
        assert_eq!(
            saved["managed_install_root"],
            settings["managed_install_root"]
        );
        assert_eq!(
            std::fs::read(install.join("bin/x64/dxgi.dll")).unwrap(),
            b"x"
        );
    }
}

#[tokio::test]
async fn profile_launch_rejects_untrusted_or_uncommitted_graphics_before_dispatch() {
    use modde_core::library::LaunchSettings;
    use std::os::unix::fs::PermissionsExt;

    let (fx, install) = sandbox();
    let source = fx.root().join("optiscaler");
    optiscaler_source(&source);
    ok(&tool(
        &fx,
        &[
            "setup",
            "optiscaler",
            "--apply",
            "--yes",
            "--local-source-dir",
            source.to_str().unwrap(),
        ],
    ));
    let db = modde_core::ModdeDb::open_at(&fx.data_dir().join("modde.db"))
        .await
        .unwrap();
    let game = GameId::from(GAME);
    let row = db
        .load_tool_config(&game, "optiscaler")
        .await
        .unwrap()
        .unwrap();
    let mut settings: Value = serde_json::from_str(&row.settings_json).unwrap();
    let root = install.canonicalize().unwrap();
    settings["managed_install_root"] = serde_json::json!(root);
    settings["source_mode"] = "github_release".into();
    settings["release_tag"] = "official:v0.9.5".into();
    settings["_auto_release"] = settings["release_tag"].clone();
    db.save_tool_config(&game, "optiscaler", true, &settings.to_string())
        .await
        .unwrap();

    let run = |args: &[&str]| fx.cmd().args(args).output().unwrap();
    ok(&run(&["profile", "create", "original", "--game", GAME]));
    let catalog = json(&run(&["library", "list", "--json"]));
    let id = catalog["games"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["game_id"] == GAME)
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let exe = install.join("game-executable");
    std::fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    let saves = fx.root().join("saves");
    std::fs::create_dir(&saves).unwrap();
    std::fs::write(saves.join("slot.sav"), b"save").unwrap();
    let mut launch = LaunchSettings {
        executable: Some(exe),
        save_directory: Some(saves),
        profile: Some("original".into()),
        ..Default::default()
    };
    let path = fx.root().join("launch.json");
    let configure = |launch: &LaunchSettings| {
        std::fs::write(&path, serde_json::to_vec(launch).unwrap()).unwrap();
        ok(&run(&[
            "library",
            "configure",
            id,
            "--file",
            path.to_str().unwrap(),
        ]));
    };
    configure(&launch);
    ok(&run(&["library", "adopt", id, "--profile", "original"]));
    let key = modde_core::hash::sha256_hex(root.as_os_str().as_encoded_bytes());
    let graphics = fx.data_dir().join("graphics").join(key);
    let state = graphics.join("state.json");
    let pending = graphics.join("pending.json");
    for active in [false, true] {
        if active {
            launch.profile = None;
            launch.use_active_profile = true;
            configure(&launch);
        }
        let error = err(&run(&["library", "play", id]));
        assert!(error.contains("Untrusted OptiScaler"), "{error}");
        assert!(error.contains("Graphics verification failed"), "{error}");

        // Simulate interruption after the first publish but before manifest commit.
        std::fs::rename(&state, &pending).unwrap();
        let error = err(&run(&["library", "play", id]));
        assert!(
            error.contains("Recover the pending graphics transaction first"),
            "{error}"
        );
        assert!(!state.exists());
        std::fs::rename(&pending, &state).unwrap();
    }
}

#[test]
fn optiscaler_local_setup_applies_and_reverts() {
    let (fx, install) = sandbox();
    let source = fx.root().join("optiscaler");
    optiscaler_source(&source);
    let source = source.display().to_string();
    let local = ["--source", "local", "--local-source-dir", &source];

    let dry_run = ok(&tool(
        &fx,
        &[&["setup", "optiscaler", "--dry-run"][..], &local].concat(),
    ));
    assert!(dry_run.contains("[dry-run] OptiScaler setup"), "{dry_run}");
    assert_eq!(files_under(&install.join("bin/x64")), [] as [&str; 0]);

    let applied = ok(&tool(
        &fx,
        &[&["setup", "optiscaler", "--apply", "--yes"][..], &local].concat(),
    ));
    assert!(applied.contains("Applied OptiScaler"), "{applied}");
    assert_eq!(
        files_under(&install.join("bin/x64")),
        [
            "OptiScaler.ini",
            "amd_fidelityfx_upscaler_dx12.dll",
            "dxgi.dll",
        ]
    );
    let sources = json(&tool(&fx, &["sources", "optiscaler", "--json"]));
    assert_eq!(sources["currentSourceDir"], source);
    let shaders = fx.root().join("reshade");
    std::fs::create_dir(&shaders).unwrap();
    std::fs::write(shaders.join("dxgi.dll"), b"ReShade").unwrap();
    ok(&tool(
        &fx,
        &[
            "configure",
            "reshade",
            "--",
            &format!("source_dir={}", shaders.display()),
        ],
    ));
    assert!(err(&tool(&fx, &["apply", "reshade"])).contains("claimed by optiscaler"));
    assert_eq!(
        std::fs::read(install.join("bin/x64/dxgi.dll")).unwrap(),
        b"x"
    );

    ok(&tool(&fx, &["revert", "optiscaler"]));
    assert_eq!(files_under(&install.join("bin/x64")), [] as [&str; 0]);
}

#[test]
fn optiscaler_setup_refuses_sources_missing_the_selected_fsr4_variant() {
    let (fx, install) = sandbox();
    let source = fx.root().join("partial");
    write_files(
        &source,
        &[
            "OptiScaler.dll",
            "OptiScaler.ini",
            "amd_fidelityfx_upscaler_dx12.dll",
        ],
    );
    let source = source.display().to_string();

    for action in ["--dry-run", "--apply"] {
        let output = tool(
            &fx,
            &[
                "setup",
                "optiscaler",
                "--source",
                "local",
                "--local-source-dir",
                &source,
                action,
            ],
        );
        let stderr = err(&output);
        assert!(stderr.contains("setup has missing inputs"), "{stderr}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("selected FSR4 variant") && stdout.contains("not found"),
            "{stdout}"
        );
        assert_eq!(files_under(&install.join("bin/x64")), [] as [&str; 0]);
    }
}

#[test]
fn rejects_unknown_tools_games_and_missing_installs() {
    let (fx, _install) = sandbox();
    assert!(err(&tool(&fx, &["show", "nope"])).contains("unknown tool: 'nope'"));
    assert!(
        err(&tool(&fx, &["show", "mangohud", "--game", "not-a-game"]))
            .contains("unsupported game: 'not-a-game'")
    );
    assert!(
        err(&tool(&fx, &["show", "mangohud", "--game", "witcher3"]))
            .contains("could not detect install dir")
    );
    assert!(err(&tool(&fx, &["apply", "nope"])).contains("unknown tool: 'nope'"));
}

/// Write an executable `/bin/sh` script under the fixture root.
fn script(fx: &Fixture, name: &str, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;

    let path = fx.root().join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_string()
}

#[test]
fn saved_executables_run_with_overwrite_capture() {
    let (fx, install) = sandbox();
    std::fs::create_dir_all(install.join("mods/captured")).unwrap();
    ok(&fx
        .cmd()
        .args(["profile", "create", "main", "--game", GAME])
        .output()
        .unwrap());
    // Shell builtins only: the script writes one file into the mod root.
    let writer = script(
        &fx,
        "writer.sh",
        "echo \"$* $FOO $WINEDLLOVERRIDES\" > mods/captured/out.txt",
    );

    ok(&tool(
        &fx,
        &[
            "add-executable",
            "writer",
            &writer,
            "--output-mod",
            "captured_mod",
            "--wine-dll-overrides",
            "dinput8=n,b",
            "--env",
            "FOO=bar",
            "--",
            "first",
        ],
    ));
    let run = ok(&tool(
        &fx,
        &[
            "run-executable",
            "writer",
            "--profile",
            "main",
            "--",
            "second",
        ],
    ));
    assert!(run.contains("  FOO=<configured>"), "{run}");
    assert!(run.contains("  WINEDLLOVERRIDES=dinput8=n,b"), "{run}");
    assert!(
        run.contains("Tool wrote 1 new file(s). Moving to output mod 'captured_mod':"),
        "{run}"
    );
    assert!(!install.join("mods/captured/out.txt").exists());
    assert_eq!(
        std::fs::read_to_string(fx.data_dir().join("store/captured_mod/captured/out.txt")).unwrap(),
        "first second bar dinput8=n,b\n"
    );

    // A tool that writes nothing leaves no output mod behind.
    let quiet = script(&fx, "quiet.sh", "exit 3");
    let out = ok(&tool(&fx, &["run", &quiet]));
    assert!(
        out.contains("Tool completed. No new files written to mod directory."),
        "{out}"
    );
    assert!(!fx.data_dir().join("store/__overwrite__").exists());

    let missing = err(&tool(&fx, &["run", "/nonexistent/tool"]));
    assert!(missing.contains("failed to execute"), "{missing}");
}

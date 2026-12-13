use std::io::Write as _;
use std::path::Path;

use modde_core::{GameId, settings::AppSettings};
use modde_mcp::ModdeMcpServer;
use rmcp::{RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService};
use serde_json::{Value, json};

#[cfg(target_os = "linux")]
#[tokio::test]
async fn standalone_stdio_starts_with_a_json_rpc_response() {
    use std::{process::Stdio, time::Duration};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    let root = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_modde-mcp"))
        .env("XDG_DATA_HOME", root.path())
        .env("XDG_CONFIG_HOME", root.path())
        .env("MODDE_DATABASE_BACKEND", "sqlite")
        .env_remove("MODDE_DATABASE_URL")
        .env("RUST_LOG", "rmcp=debug,modde_mcp=debug")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    input
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{},\"clientInfo\":{\"name\":\"fixture\",\"version\":\"1\"}}}\n",
        )
        .await
        .unwrap();
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), output.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("stdout: {line}"));
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"]["serverInfo"]["name"], "modde-mcp");
    child.kill().await.unwrap();
}

const TOOLS: &[&str] = &[
    "backups_manage",
    "config_manage",
    "conflicts_analyze",
    "deploy_manage",
    "detect_games",
    "diagnostics_run",
    "fomod_inspect",
    "game_manage",
    "games_list",
    "library_manage",
    "lockfile_manage",
    "mod_install",
    "mod_manage",
    "mod_updates",
    "modde_status",
    "mods_list",
    "nexus_browse",
    "nexus_collection",
    "optiscaler_audit",
    "optiscaler_catalog",
    "optiscaler_configure",
    "patcher_manage",
    "profile_manage",
    "saves_manage",
    "stock_manage",
    "tools_and_exec",
    "wabbajack_catalog",
    "wabbajack_import_archive",
    "wabbajack_install_or_update",
    "wabbajack_readiness",
];

type Client = RunningService<RoleClient, ()>;

async fn session(settings: AppSettings, dir: &Path) -> (Client, tokio::task::JoinHandle<()>) {
    let server = ModdeMcpServer::with_settings(settings, dir.join("db.sqlite"))
        .await
        .unwrap();
    let (a, b) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        server.serve(a).await.unwrap().waiting().await.unwrap();
    });
    (().serve(b).await.unwrap(), server)
}

async fn call(client: &Client, name: &'static str, input: Value) -> Value {
    let result = client
        .call_tool(
            CallToolRequestParams::new(name).with_arguments(input.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{name}: {result:?}");
    result
        .structured_content
        .unwrap_or_else(|| panic!("{name} returned no structured content"))["data"]
        .clone()
}

#[tokio::test]
async fn initialize_lists_all_tools_and_profiles_persist() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    std::fs::create_dir(&game).unwrap();
    let mut settings = AppSettings::default();
    settings.set_game_path(&GameId::from("cyberpunk2077"), game);
    let (client, server) = session(settings, root.path()).await;
    let info = client.peer_info().unwrap();
    assert_eq!(info.server_info.as_ref().unwrap().name, "modde-mcp");
    let mut tools = client.list_all_tools().await.unwrap();
    tools.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(
        tools.iter().map(|t| t.name.as_ref()).collect::<Vec<_>>(),
        TOOLS
    );
    for t in tools {
        assert_eq!(t.input_schema["type"], "object", "{}", t.name);
        assert_eq!(
            t.output_schema.as_ref().unwrap()["type"],
            "object",
            "{}",
            t.name
        );
    }
    let status = call(&client, "modde_status", json!({})).await;
    assert_eq!(status["database"]["backend"], "sqlite");
    assert_eq!(
        status["database"]["path"],
        json!(root.path().join("db.sqlite"))
    );
    assert_eq!(status["nexus_auth"]["configured"], false);
    let games = call(&client, "games_list", json!({})).await;
    let games = games["games"].as_array().unwrap();
    #[cfg(feature = "all-games")]
    for id in [
        "death-stranding-dc",
        "cyberpunk2077",
        "stellar-blade",
        "witcher3",
    ] {
        assert!(games.iter().any(|g| g["game_id"] == id), "{id}");
    }
    #[cfg(not(feature = "all-games"))]
    assert!(games.iter().all(|game| game["game_id"].is_string()));
    let profile = json!({"action":"create", "game_id":"cyberpunk2077", "profile":"fixture"});
    assert_eq!(
        call(&client, "profile_manage", profile.clone()).await["dry_run"],
        true
    );
    assert_eq!(
        call(&client, "profile_manage", json!({"action":"list"})).await["profiles"],
        json!([])
    );
    let mut apply = profile;
    apply["dry_run"] = json!(false);
    let created = call(&client, "profile_manage", apply).await;
    assert_eq!(
        call(&client, "profile_manage", json!({"action":"list"})).await["profiles"][0]["id"],
        created["id"]
    );
    for action in ["select", "lock", "unlock"] {
        call(
            &client,
            "profile_manage",
            json!({"action":action, "profile":"fixture", "dry_run":false}),
        )
        .await;
        let current = call(&client, "profile_manage", json!({"action":"get"})).await;
        assert_eq!(current["profile"]["name"], "fixture");
        assert_eq!(
            !current["profile"]["load_order_lock"].is_null(),
            action == "lock"
        );
    }
    assert_eq!(
        call(&client, "modde_status", json!({})).await["active_profile"]["name"],
        "fixture"
    );
    client.cancel().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn lockfile_import_omits_signed_patcher_definitions() {
    use modde_core::lockfile::{self, ModdeLock};
    use modde_core::patcher::{CommandSettings, PatcherStageKind, PatcherStageSettings};

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile.lock.json");
    let (client, server) = session(AppSettings::default(), root.path()).await;
    let game_id = "cyberpunk2077";
    call(
        &client,
        "profile_manage",
        json!({"action": "create", "game_id": game_id, "profile": "source", "dry_run": false}),
    )
    .await;
    let exported = call(
        &client,
        "lockfile_manage",
        json!({"action": "export", "game_id": game_id, "profile": "source"}),
    )
    .await;
    let mut lock: ModdeLock = serde_json::from_value(exported["lock"].clone()).unwrap();
    lock.payload.patchers.push(lockfile::PatcherStageLock {
        name: "local-tool".into(),
        stage_kind: PatcherStageKind::Command,
        enabled: true,
        sort_index: 0,
        settings: PatcherStageSettings::Command(CommandSettings {
            executable: root.path().join("not-installed"),
            args: Vec::new(),
            environment: Default::default(),
            working_dir: None,
        }),
        output_mod: "generated-output".into(),
        outputs: Vec::new(),
    });
    let (secret, _) = lockfile::generate_keypair().unwrap();
    let key = lockfile::signing_key_from_secret_file(&lockfile::to_pretty_json(&secret).unwrap())
        .unwrap();
    lockfile::sign_lock(&mut lock, &key).unwrap();
    std::fs::write(&path, lockfile::to_pretty_json(&lock).unwrap()).unwrap();

    for dry_run in [true, false] {
        let imported = call(
            &client,
            "lockfile_manage",
            json!({"action": "import", "path": path, "profile": "imported", "dry_run": dry_run}),
        )
        .await;
        assert_eq!(imported["omitted_patchers"], json!(["local-tool"]));
        assert_eq!(imported["id"].is_null(), dry_run);
    }
    let patchers = call(
        &client,
        "patcher_manage",
        json!({"action": "list", "game_id": game_id, "profile": "imported"}),
    )
    .await;
    assert_eq!(patchers["stages"], json!([]));
    client.cancel().await.unwrap();
    server.await.unwrap();
}

fn archive(path: &Path, entries: &[(&str, &[u8])]) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, data) in entries {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn diagnostics_verify_reports_broken_store_links_and_missing_mods() {
    let root = tempfile::tempdir().unwrap();
    let (client, server) = session(AppSettings::default(), root.path()).await;
    let game_id = "cyberpunk2077";
    let profile = "verify-files";
    call(
        &client,
        "profile_manage",
        json!({"action":"create", "game_id":game_id, "profile":profile, "dry_run":false}),
    )
    .await;
    let path = root.path().join("overlay.zip");
    archive(&path, &[("version.dll", b"fixture file")]);
    let installed = call(
        &client,
        "mod_install",
        json!({"source":"local", "path":path, "game_id":game_id, "profile":profile, "dry_run":false}),
    )
    .await;
    let id = installed["mod"]["mod_id"].as_str().unwrap();
    let dir = root.path().join("store").join(id);
    std::os::unix::fs::symlink("__dll_overlay__/version.dll", dir.join("readable.dll")).unwrap();
    std::os::unix::fs::symlink("absent.dll", dir.join("broken.dll")).unwrap();

    let verify = json!({"action":"verify", "game_id":game_id, "profile":profile});
    let report = call(&client, "diagnostics_run", verify.clone()).await;
    assert_eq!(report["checked_files"], 2);
    assert_eq!(report["missing_mods"], json!([]));
    let [error] = report["file_errors"].as_array().unwrap().as_slice() else {
        panic!("expected one broken file: {report}");
    };
    assert_eq!(error["mod_id"], id);
    assert_eq!(error["path"], "broken.dll");

    std::fs::rename(dir, root.path().join("offline-artifact")).unwrap();
    let report = call(&client, "diagnostics_run", verify).await;
    assert_eq!(report["checked_files"], 0);
    assert_eq!(report["missing_mods"], json!([id]));
    assert_eq!(report["file_errors"], json!([]));
    client.cancel().await.unwrap();
    server.await.unwrap();
}

#[cfg(target_os = "linux")]
async fn production_session(
    root: &Path,
    game_id: &str,
    game: &Path,
) -> (Client, tokio::process::Child, String) {
    use std::process::Stdio;

    let config = root.join("config");
    let mut settings = AppSettings::default();
    settings.set_game_path(&GameId::from(game_id), game.to_path_buf());
    settings.save_to(&config.join("modde/settings.toml"));
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_modde-mcp"))
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", config)
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("MODDE_DATABASE_BACKEND", "sqlite")
        .env_remove("MODDE_DATABASE_URL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let client =
        ().serve((child.stdout.take().unwrap(), child.stdin.take().unwrap()))
            .await
            .unwrap();
    let games = call(&client, "library_manage", json!({"action":"list"})).await;
    let installation = games["games"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["install_path"] == json!(game))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    (client, child, installation)
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn launch_command_reports_environment_assignments_and_removals() {
    use modde_core::library::{LaunchSettings, LibraryPreferences, atomic_json};

    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    let prefix = root.path().join("wine-prefix");
    std::fs::create_dir(&game).unwrap();
    let (client, mut child, installation) =
        production_session(root.path(), "cyberpunk2077", &game).await;
    let program = std::env::current_exe().unwrap();
    let mut prefs = LibraryPreferences::default();
    prefs.launches.insert(
        installation.clone(),
        LaunchSettings {
            executable: Some(program.clone()),
            prefix: Some(prefix.clone()),
            environment: [("MODDE_FIXTURE".to_owned(), "value with spaces".to_owned())].into(),
            ..Default::default()
        },
    );
    atomic_json(&root.path().join("data/modde/library.json"), &prefs).unwrap();
    let result = call(
        &client,
        "library_manage",
        json!({"action":"launch_command", "installation_id":installation}),
    )
    .await;
    assert_eq!(result["program"], json!(program));
    let env = result["environment"].as_object().unwrap();
    assert_eq!(env["WINEPREFIX"], json!(prefix));
    assert_eq!(env["MODDE_FIXTURE"], "value with spaces");
    assert_eq!(env.get("STEAM_COMPAT_DATA_PATH"), Some(&Value::Null));
    assert_eq!(env.get("MODDE_STEAM_API_KEY"), Some(&Value::Null));
    client.cancel().await.unwrap();
    child.kill().await.unwrap();
}

#[cfg(all(target_os = "linux", feature = "bethesda"))]
#[tokio::test]
async fn loot_sort_uses_selected_configured_and_secondary_steam_prefixes() {
    use modde_core::library::{LaunchSettings, LibraryPreferences, atomic_json};
    use modde_games::bethesda::plugins_txt::read_plugins_txt_from;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let game_id = "skyrim-se";
    let configured = root.join("custom-install");
    let steam = root.join(".local/share/Steam/steamapps");
    let external = root.join("external");
    let steamapps = external.join("steamapps");
    let secondary = steamapps.join("common/Skyrim Special Edition");
    let relative = "drive_c/users/steamuser/AppData/Local/Skyrim Special Edition/Plugins.txt";
    let custom_order = root.join("custom-wine").join(relative);
    let secondary_order = steamapps.join("compatdata/489830/pfx").join(relative);
    let default_order = steam.join("compatdata/489830/pfx").join(relative);
    let initial = "*Patch.esp\n*Base.esm\nInactive.esp\n";
    for (path, content) in [
        (&custom_order, initial),
        (&secondary_order, initial),
        (&default_order, "*WrongInstallation.esp\n"),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    std::fs::create_dir_all(&configured).unwrap();
    std::fs::create_dir_all(&secondary).unwrap();
    std::fs::write(
        steam.join("libraryfolders.vdf"),
        format!(
            "\"libraryfolders\"\n{{\n \"1\"\n {{\n  \"path\" \"{}\"\n }}\n}}",
            external.display()
        ),
    )
    .unwrap();
    std::fs::write(
        steamapps.join("appmanifest_489830.acf"),
        "\"AppState\"\n{\n \"appid\" \"489830\"\n \"name\" \"Skyrim Special Edition\"\n \"installdir\" \"Skyrim Special Edition\"\n}",
    )
    .unwrap();
    let (client, mut child, installation) = production_session(root, game_id, &configured).await;
    let prefs_path = root.join("data/modde/library.json");
    let mut prefs = LibraryPreferences::load_at(&prefs_path).unwrap();
    prefs.launches.insert(
        installation,
        LaunchSettings {
            prefix: Some(root.join("custom-wine")),
            ..Default::default()
        },
    );
    atomic_json(&prefs_path, &prefs).unwrap();
    let masterlist = root.join("loot.yaml");
    std::fs::write(
        &masterlist,
        "plugins:\n  - name: Patch.esp\n    after: [Base.esm]\n",
    )
    .unwrap();
    for (profile, game_dir, order) in [
        ("custom", None, custom_order),
        ("secondary", Some(secondary), secondary_order),
    ] {
        call(
            &client,
            "profile_manage",
            json!({"action":"create", "game_id":game_id, "profile":profile, "dry_run":false}),
        )
        .await;
        for dry_run in [true, false] {
            let result = call(
                &client,
                "conflicts_analyze",
                json!({"action":"loot_sort", "game_id":game_id, "profile":profile, "game_dir":game_dir,
                    "masterlist":masterlist, "dry_run":dry_run}),
            )
            .await;
            assert_eq!(
                result["plugins"],
                json!(["Base.esm", "Patch.esp", "Inactive.esp"])
            );
            if dry_run {
                assert_eq!(std::fs::read_to_string(&order).unwrap(), initial);
            } else {
                let entries = read_plugins_txt_from(&order).unwrap();
                assert_eq!(
                    entries
                        .iter()
                        .map(|p| (p.name.as_str(), p.enabled))
                        .collect::<Vec<_>>(),
                    [
                        ("Base.esm", true),
                        ("Patch.esp", true),
                        ("Inactive.esp", false)
                    ],
                );
            }
            assert_eq!(
                std::fs::read_to_string(&default_order).unwrap(),
                "*WrongInstallation.esp\n"
            );
        }
    }
    client.cancel().await.unwrap();
    child.kill().await.unwrap();
}

#[cfg(all(target_os = "linux", feature = "bg3"))]
#[tokio::test]
async fn rollback_refreshes_generated_state_in_the_selected_prefix() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    let prefix = root.path().join("wine-prefix");
    let game_id = "baldurs-gate3";
    std::fs::create_dir(&game).unwrap();
    let (client, mut child, _) = production_session(root.path(), game_id, &game).await;
    call(
        &client,
        "profile_manage",
        json!({"action":"create", "game_id":game_id, "profile":"restore", "dry_run":false}),
    )
    .await;
    let data = root.path().join("data/modde");
    let current = data.join("profiles/restore/staging");
    let previous = data.join("profiles/restore/staging.bak");
    let store = data.join("store/fixture");
    for path in [&current, &previous, &store] {
        std::fs::create_dir_all(path).unwrap();
    }
    let pak = store.join("Restored.pak");
    std::fs::write(&pak, b"restored mod").unwrap();
    std::os::unix::fs::symlink(pak, previous.join("Restored.pak")).unwrap();
    let mods = prefix.join("drive_c/users/steamuser/AppData/Local/Larian Studios/Baldur's Gate 3");
    let replaced = store.join("Replaced.pak");
    std::fs::write(&replaced, b"live mod").unwrap();
    let staged = current.join("Replaced.pak");
    std::os::unix::fs::symlink(replaced, &staged).unwrap();
    let live = mods.join("Mods/Replaced.pak");
    std::fs::create_dir_all(live.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&staged, &live).unwrap();
    let settings = mods.join("PlayerProfiles/Public/modsettings.lsx");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, "newer generation").unwrap();
    for dry_run in [true, false] {
        call(
            &client,
            "deploy_manage",
            json!({"action":"rollback", "game_id":game_id, "profile":"restore", "prefix":prefix, "dry_run":dry_run}),
        )
        .await;
        if dry_run {
            assert_eq!(
                std::fs::read_to_string(&settings).unwrap(),
                "newer generation"
            );
            assert!(previous.is_dir());
            assert_eq!(std::fs::read(&live).unwrap(), b"live mod");
        } else {
            assert!(!live.is_symlink());
            assert_eq!(std::fs::read(&staged).unwrap(), b"live mod");
            assert!(
                std::fs::read_to_string(&settings)
                    .unwrap()
                    .contains("value=\"Restored\"")
            );
            assert_eq!(
                std::fs::read(mods.join("Mods/Restored.pak")).unwrap(),
                b"restored mod"
            );
        }
    }
    client.cancel().await.unwrap();
    child.kill().await.unwrap();
}

#[cfg(all(target_os = "linux", feature = "cyberpunk"))]
#[tokio::test]
async fn adoption_continues_first_selection_without_changing_live_saves() {
    use modde_core::library::{LaunchSettings, LibraryPreferences, atomic_json};

    let root = tempfile::tempdir().unwrap();
    let game_id = "cyberpunk2077";
    let game = root.path().join("game");
    let saves = root.path().join("saves");
    for path in [&game, &saves] {
        std::fs::create_dir(path).unwrap();
    }
    let save = saves.join("existing.sav");
    std::fs::write(&save, b"existing save").unwrap();
    let (client, mut child, installation) = production_session(root.path(), game_id, &game).await;
    let mut prefs = LibraryPreferences::default();
    prefs.launches.insert(
        installation.clone(),
        LaunchSettings {
            save_directory: Some(saves),
            ..Default::default()
        },
    );
    let data = root.path().join("data/modde");
    atomic_json(&data.join("library.json"), &prefs).unwrap();
    for profile in ["original", "next"] {
        call(
            &client,
            "profile_manage",
            json!({"action":"create", "game_id":game_id, "profile":profile, "dry_run":false}),
        )
        .await;
    }
    let selection =
        json!({"action":"select", "game_id":game_id, "profile":"original", "dry_run":false});
    let blocked = call(&client, "profile_manage", selection.clone()).await;
    assert_eq!(blocked["adoption_required"], true);
    assert_eq!(blocked["installation_id"], json!(installation));
    let mut adopt = blocked["adopt_with"]["arguments"].clone();
    let preview = call(&client, "saves_manage", adopt.clone()).await;
    assert_eq!(preview["save_count"], 1);
    assert!(preview["files_adopted"].is_null());
    assert!(!data.join("saves").exists());
    assert_eq!(std::fs::read(&save).unwrap(), b"existing save");
    adopt["dry_run"] = json!(false);
    let applied = call(&client, "saves_manage", adopt.clone()).await;
    assert_eq!(applied["files_adopted"], 1);
    assert_eq!(applied["installation_id"], json!(installation));
    assert_eq!(std::fs::read(&save).unwrap(), b"existing save");
    let history = call(
        &client,
        "saves_manage",
        json!({"action":"list", "game_id":game_id, "profile":"original"}),
    )
    .await;
    assert_eq!(history["snapshots"][0]["file_count"], 1);
    let selected = call(&client, "profile_manage", selection).await;
    assert_eq!(selected["profile"]["name"], "original");

    adopt["profile"] = json!("next");
    let repeat = client
        .call_tool(
            CallToolRequestParams::new("saves_manage")
                .with_arguments(adopt.as_object().unwrap().clone()),
        )
        .await
        .unwrap_err();
    assert!(repeat.to_string().contains("already has an active profile"));
    client.cancel().await.unwrap();
    child.kill().await.unwrap();
}

#[cfg(all(target_os = "linux", feature = "cyberpunk"))]
#[tokio::test]
async fn select_snapshots_the_outgoing_profiles_mod_fingerprint() {
    use modde_core::library::{LaunchSettings, LibraryPreferences, atomic_json};

    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    let saves = root.path().join("saves");
    let game_id = "cyberpunk2077";
    for path in [&game, &saves] {
        std::fs::create_dir(path).unwrap();
    }
    let (client, mut child, installation) = production_session(root.path(), game_id, &game).await;
    let mut preferences = LibraryPreferences::default();
    preferences.launches.insert(
        installation,
        LaunchSettings {
            save_directory: Some(saves.clone()),
            ..Default::default()
        },
    );
    atomic_json(&root.path().join("data/modde/library.json"), &preferences).unwrap();
    for (action, profile) in [
        ("create", "outgoing"),
        ("create", "incoming"),
        ("select", "outgoing"),
    ] {
        call(
            &client,
            "profile_manage",
            json!({"action":action, "game_id":game_id, "profile":profile, "dry_run":false}),
        )
        .await;
    }
    let path = root.path().join("script.zip");
    archive(&path, &[("r6/scripts/test.reds", b"module Fixture")]);
    let installed = call(
        &client,
        "mod_install",
        json!({"source":"local", "path":path, "game_id":game_id, "profile":"outgoing", "dry_run":false}),
    )
    .await;
    let mod_id = &installed["mod"]["mod_id"];
    std::fs::write(saves.join("slot.sav"), b"outgoing save bytes").unwrap();
    call(
        &client,
        "profile_manage",
        json!({"action":"select", "game_id":game_id, "profile":"incoming", "dry_run":false}),
    )
    .await;
    let snapshots = call(
        &client,
        "saves_manage",
        json!({"action":"list", "game_id":game_id, "profile":"outgoing"}),
    )
    .await;
    let snapshot = &snapshots["snapshots"][0];
    call(
        &client,
        "mod_manage",
        json!({"action":"disable", "game_id":game_id, "profile":"outgoing", "mod_id":mod_id, "dry_run":false}),
    )
    .await;
    let preview = call(
        &client,
        "saves_manage",
        json!({"action":"restore", "game_id":game_id, "profile":"outgoing", "revision":snapshot["revision"]}),
    )
    .await;
    assert_eq!(
        preview["compatibility"],
        json!({"compatible":false, "removed":[mod_id], "added":[]})
    );
    client.cancel().await.unwrap();
    child.kill().await.unwrap();
}

#[tokio::test]
async fn tool_remove_reverts_graphics_owned_optiscaler_and_disables_it() {
    use modde_games::tools::{GameTool, graphics, optiscaler::OPTISCALER};
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    std::fs::create_dir(&game).unwrap();
    std::fs::write(root.path().join("OptiScaler.dll"), b"test proxy").unwrap();
    let ini = game.join("OptiScaler.ini");
    std::fs::write(&ini, b"original settings").unwrap();
    std::fs::write(
        root.path().join("OptiScaler.ini"),
        b"[Plugins]\nLoadReshade=auto\n",
    )
    .unwrap();
    let id = GameId::from("control-ultimate-edition");
    let mut settings = AppSettings::default();
    settings.set_game_path(&id, game.clone());
    let db = modde_core::ModdeDb::open_at(&root.path().join("db.sqlite"))
        .await
        .unwrap();
    let mut config = OPTISCALER.default_config();
    config.enabled = true;
    config.set("source_mode", json!("local_dir"));
    config.set("local_source_dir", json!(root.path()));
    config.set("proxy_dll", json!("dxgi.dll"));
    config.set("enable_optipatcher", json!(false));
    graphics::apply_tool(&db, &id, &game, None, &mut config, "setup", |_, _| Ok(()))
        .await
        .unwrap();
    let proxy = game.join("dxgi.dll");
    let (client, server) = session(settings, root.path()).await;
    // Minimal builds have the dedicated API but no platform tool registry.
    let (method, mut input) = if modde_games::tools::resolve_tool("optiscaler").is_some() {
        (
            "tools_and_exec",
            json!({"game_id":id.as_str(), "action":"tool_remove", "tool_id":"optiscaler"}),
        )
    } else {
        (
            "optiscaler_configure",
            json!({"scope":"game", "game_id":id.as_str(), "action":"remove"}),
        )
    };
    let plan = call(&client, method, input.clone()).await;
    assert_eq!(plan["blockers"], json!([]));
    assert_eq!(plan["write_files"], json!(["OptiScaler.ini"]));
    assert!(
        plan["remove_files"]
            .as_array()
            .unwrap()
            .contains(&json!("dxgi.dll"))
    );
    assert_eq!(std::fs::read(&proxy).unwrap(), b"test proxy");
    assert_ne!(std::fs::read(&ini).unwrap(), b"original settings");
    std::fs::write(&proxy, b"user edit").unwrap();
    let blocked = call(
        &client,
        "optiscaler_configure",
        json!({"scope":"game", "game_id":id.as_str(), "action":"remove"}),
    )
    .await;
    assert!(
        blocked["blockers"]
            .to_string()
            .contains("modified outside modde")
    );
    assert_eq!(std::fs::read(&proxy).unwrap(), b"user edit");
    std::fs::write(&proxy, b"test proxy").unwrap();
    input["dry_run"] = json!(false);
    call(&client, method, input).await;
    assert!(!proxy.exists());
    assert_eq!(std::fs::read(&ini).unwrap(), b"original settings");
    assert!(
        !db.load_tool_config(&id, "optiscaler")
            .await
            .unwrap()
            .unwrap()
            .enabled
    );
    assert_eq!(
        db.load_applied_files(&id, "optiscaler").await.unwrap(),
        Vec::<String>::new()
    );
    client.cancel().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn optiscaler_audit_and_configure_and_wabbajack_readiness() {
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("control");
    let src = root.path().join("cached-release");
    let archive_path = root.path().join("OptiScaler.zip");
    std::fs::create_dir(&game).unwrap();
    archive(
        &archive_path,
        &[
            ("OptiScaler.dll", b"fixture OptiScaler"),
            ("OptiScaler.ini", b"[Plugins]\nLoadAsiPlugins=auto\n"),
        ],
    );
    modde_games::tools::optiscaler::extract_optiscaler_archive_flat(&archive_path, &src).unwrap();
    let game_id = "control-ultimate-edition";
    let mut settings = AppSettings::default();
    settings.set_game_path(&GameId::from(game_id), game.clone());
    let (client, server) = session(settings, root.path()).await;
    let catalog = call(&client, "optiscaler_catalog", json!({"game_id":game_id})).await;
    assert_eq!(catalog["wiki"][0]["id"], game_id);
    let audit = call(
        &client,
        "optiscaler_audit",
        json!({"scope":"game", "game_id":game_id}),
    )
    .await;
    assert_eq!(audit["status"], "missing");
    let audit = call(&client, "optiscaler_audit", json!({"scope":"all"})).await;
    assert!(
        audit["games"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["game_id"] == game_id && row["status"] == "missing")
    );
    let mut input = json!({"scope":"game", "game_id":game_id, "action":"apply", "overrides": {"source_mode":"local_dir", "local_source_dir":src, "proxy_dll":"dxgi.dll"}});
    let preview = call(&client, "optiscaler_configure", input.clone()).await;
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["blockers"], json!([]));
    assert!(!game.join("dxgi.dll").exists());
    input["dry_run"] = json!(false);
    call(&client, "optiscaler_configure", input).await;
    assert_eq!(
        std::fs::read(game.join("dxgi.dll")).unwrap(),
        b"fixture OptiScaler"
    );
    let removed = call(
        &client,
        "optiscaler_configure",
        json!({"scope":"game", "game_id":game_id, "action":"remove", "dry_run":false}),
    )
    .await;
    assert!(!game.join("dxgi.dll").exists());
    call(
        &client,
        "optiscaler_configure",
        json!({"scope":"game", "game_id":game_id, "action":"restore", "dry_run":false}),
    )
    .await;
    assert_eq!(
        std::fs::read(game.join("dxgi.dll")).unwrap(),
        b"fixture OptiScaler"
    );
    assert!(Path::new(removed["backup_dir"].as_str().unwrap()).starts_with(root.path()));
    let package = root.path().join("3077.wabbajack");
    archive(
        &package,
        &[(
            "modlist",
            include_bytes!("../../modde-sources/tests/fixtures/3077_manifest.json"),
        )],
    );
    let readiness = call(&client, "wabbajack_readiness", json!({"manifest":package})).await;
    assert_eq!(readiness["readiness"]["normalized_game"], "cyberpunk2077");
    assert!(readiness["readiness"]["archives"].as_u64().unwrap() > 0);
    assert_eq!(
        readiness["digests"]["package_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    client.cancel().await.unwrap();
    server.await.unwrap();
}

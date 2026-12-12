#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use modde_core::{
    CommandSettings, GameId, ModdeDb, PatcherStageRow, PatcherStageSettings, Profile, ProfileSource,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

struct Mcp {
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Mcp {
    async fn start(root: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_modde-mcp"))
            .env("XDG_DATA_HOME", root)
            .env("XDG_CONFIG_HOME", root)
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("MODDE_DATABASE_BACKEND", "sqlite")
            .env_remove("MODDE_DATABASE_URL")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut mcp = Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
            _child: child,
        };
        let reply = mcp
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "fixture", "version": "1"}
                }),
            )
            .await;
        assert_eq!(reply["result"]["serverInfo"]["name"], "modde-mcp");
        mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        mcp
    }

    async fn send(&mut self, message: Value) {
        self.input
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let mut line = String::new();
                assert_ne!(self.output.read_line(&mut line).await.unwrap(), 0);
                let value: Value = serde_json::from_str(&line).unwrap();
                if value["id"] == 1 {
                    return value;
                }
            }
        })
        .await
        .unwrap()
    }

    async fn deploy(
        &mut self,
        profile: &Profile,
        install: &Path,
        prefix: &Path,
        action: &str,
        dry_run: bool,
    ) -> Value {
        self.request(
            "tools/call",
            json!({
                "name": "deploy_manage",
                "arguments": {"game_id": profile.game_id, "profile": profile.name,
                    "game_dir": install, "prefix": prefix, "action": action, "dry_run": dry_run}
            }),
        )
        .await
    }
}

fn assert_success(reply: &Value) {
    assert!(
        reply["result"].is_object() && reply["result"]["isError"] != true,
        "{reply}"
    );
}

async fn setup(root: &Path, source: ProfileSource) -> (ModdeDb, Profile) {
    fs::create_dir(root.join("modde")).unwrap();
    let db = ModdeDb::open_at(&root.join("modde/modde.db"))
        .await
        .unwrap();
    let mut profile = Profile {
        id: None,
        name: "fixture".into(),
        game_id: GameId::from("baldurs-gate3"),
        source,
        mods: Vec::new(),
        overrides: root.join("modde/profiles/fixture/overrides"),
        load_order_rules: Default::default(),
        load_order_lock: None,
    };
    profile.id = Some(db.create_profile(&profile).await.unwrap());
    (db, profile)
}

fn command(
    profile: &Profile,
    name: &str,
    enabled: bool,
    index: i64,
    shell: PathBuf,
    script: &str,
) -> PatcherStageRow {
    PatcherStageRow::new(
        profile.id.unwrap(),
        name,
        enabled,
        index,
        PatcherStageSettings::Command(CommandSettings {
            executable: shell,
            args: vec!["-ec".into(), script.into()],
            environment: Default::default(),
            working_dir: None,
        }),
        format!("{name}-output"),
    )
    .unwrap()
}

const SH: &str = "/bin/sh";

#[tokio::test]
async fn switching_profiles_retires_generated_links_only_at_the_selected_installation() {
    let Some(plugin) = modde_games::resolve_game_plugin("baldurs-gate3") else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let (db, outgoing) = setup(root.path(), ProfileSource::default()).await;
    let mut incoming = Profile {
        id: None,
        name: "incoming".into(),
        overrides: root.path().join("modde/profiles/incoming/overrides"),
        ..outgoing.clone()
    };
    incoming.id = Some(db.create_profile(&incoming).await.unwrap());
    let first = root.path().join("game");
    let second = root.path().join("other-game");
    let prefix = root.path().join("prefix");
    let other_prefix = root.path().join("other-prefix");
    for path in [&first, &second, &outgoing.overrides, &incoming.overrides] {
        fs::create_dir_all(path).unwrap();
    }
    db.save_patcher_stage(&command(
        &outgoing,
        "patch",
        true,
        0,
        SH.into(),
        r#"cd "$MODDE_PATCHER_DATA_DIR"; printf patch > patched.txt; printf patch > replaced.txt"#,
    ))
    .await
    .unwrap();
    let mods = plugin.mod_root_at(&first, Some(&prefix)).unwrap();
    let other_mods = plugin.mod_root_at(&second, Some(&other_prefix)).unwrap();
    let output = mods.join("patched.txt");
    let foreign = mods.join("replaced.txt");
    let mut mcp = Mcp::start(root.path()).await;
    for (install, prefix) in [(&first, &prefix), (&second, &other_prefix)] {
        assert_success(
            &mcp.deploy(&outgoing, install, prefix, "deploy", false)
                .await,
        );
    }
    let generated = fs::read_link(&output).unwrap();
    fs::remove_file(&foreign).unwrap();
    fs::write(&foreign, b"foreign").unwrap();

    let preview = mcp.deploy(&incoming, &first, &prefix, "deploy", true).await;
    assert_success(&preview);
    assert_eq!(
        preview["result"]["structuredContent"]["data"]["replaced_links"],
        json!([output])
    );
    assert_eq!(fs::read_link(&output).unwrap(), generated);
    for _ in 0..2 {
        assert_success(
            &mcp.deploy(&incoming, &first, &prefix, "deploy", false)
                .await,
        );
        assert!(!output.is_symlink());
    }
    assert_eq!(fs::read(&foreign).unwrap(), b"foreign");
    assert_eq!(
        fs::read_link(other_mods.join("patched.txt")).unwrap(),
        generated
    );
    assert_eq!(fs::read(&generated).unwrap(), b"patch");

    fs::remove_file(&foreign).unwrap();
    assert_success(
        &mcp.deploy(&outgoing, &first, &prefix, "deploy", false)
            .await,
    );
    assert_eq!(fs::read_link(&output).unwrap(), generated);
    assert_success(
        &mcp.deploy(&incoming, &first, &prefix, "rollback", false)
            .await,
    );
    assert!(!output.is_symlink());
    assert_eq!(fs::read(&generated).unwrap(), b"patch");
    assert!(other_mods.join("patched.txt").is_symlink());
}

#[tokio::test]
async fn rollback_regenerates_and_purge_removes_only_owned_patcher_links() {
    let Some(plugin) = modde_games::resolve_game_plugin("baldurs-gate3") else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let (db, mut profile) = setup(root.path(), ProfileSource::default()).await;
    let install = root.path().join("game");
    let prefix = root.path().join("prefix");
    let mods = plugin.mod_root_at(&install, Some(&prefix)).unwrap();
    fs::create_dir(&install).unwrap();
    fs::create_dir_all(&profile.overrides).unwrap();
    db.save_patcher_stage(&command(
        &profile,
        "patch",
        true,
        0,
        SH.into(),
        r#"printf x >> runs; cd "$MODDE_PATCHER_DATA_DIR"; cat base.txt > patched.txt; cat base.txt > replaced.txt"#,
    ))
    .await
    .unwrap();
    let mut mcp = Mcp::start(root.path()).await;
    for version in ["first", "second"] {
        let artifact = root.path().join("modde/store").join(version);
        fs::create_dir_all(&artifact).unwrap();
        fs::write(artifact.join("base.txt"), version).unwrap();
        profile.mods = vec![modde_core::profile::EnabledMod {
            mod_id: version.into(),
            enabled: true,
            ..Default::default()
        }];
        db.update_profile(&profile).await.unwrap();
        assert_success(
            &mcp.deploy(&profile, &install, &prefix, "deploy", false)
                .await,
        );
        assert_eq!(
            fs::read(mods.join("patched.txt")).unwrap(),
            version.as_bytes()
        );
    }

    assert_success(
        &mcp.deploy(&profile, &install, &prefix, "rollback", true)
            .await,
    );
    assert_eq!(fs::read(mods.join("patched.txt")).unwrap(), b"second");
    assert_eq!(fs::read(install.join("runs")).unwrap(), b"xx");
    assert_success(
        &mcp.deploy(&profile, &install, &prefix, "rollback", false)
            .await,
    );
    assert_eq!(fs::read(mods.join("base.txt")).unwrap(), b"first");
    assert_eq!(fs::read(mods.join("patched.txt")).unwrap(), b"first");
    assert_eq!(fs::read(install.join("runs")).unwrap(), b"xxx");

    let generated = fs::read_link(mods.join("patched.txt")).unwrap();
    fs::remove_file(mods.join("replaced.txt")).unwrap();
    fs::write(mods.join("replaced.txt"), b"foreign").unwrap();
    let preview = mcp.deploy(&profile, &install, &prefix, "purge", true).await;
    assert_success(&preview);
    let preview = preview.to_string();
    assert!(preview.contains("base.txt") && preview.contains("patched.txt"));
    assert!(!preview.contains("replaced.txt"));
    assert_eq!(fs::read(mods.join("patched.txt")).unwrap(), b"first");
    assert_success(
        &mcp.deploy(&profile, &install, &prefix, "purge", false)
            .await,
    );
    assert!(!mods.join("base.txt").is_symlink());
    assert!(!mods.join("patched.txt").is_symlink());
    assert_eq!(fs::read(mods.join("replaced.txt")).unwrap(), b"foreign");
    assert_eq!(fs::read(generated).unwrap(), b"first");
    assert_eq!(fs::read(install.join("runs")).unwrap(), b"xxx");
}

#[tokio::test]
async fn normal_deploy_validates_then_projects_patchers_and_refreshes_stale_cache() {
    let Some(plugin) = modde_games::resolve_game_plugin("baldurs-gate3") else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let (db, profile) = setup(root.path(), ProfileSource::default()).await;
    let install = root.path().join("game");
    let other_install = root.path().join("other-game");
    let prefix = root.path().join("prefix");
    let other_prefix = root.path().join("other-prefix");
    let mods = plugin.mod_root_at(&install, Some(&prefix)).unwrap();
    let other_mods = plugin
        .mod_root_at(&other_install, Some(&other_prefix))
        .unwrap();
    for path in [&install, &other_install, &profile.overrides] {
        fs::create_dir_all(path).unwrap();
    }
    let base = profile.overrides.join("base.txt");
    fs::write(&base, b"base-v1").unwrap();
    db.save_patcher_stage(&command(&profile, "first", true, 0, SH.into(),
        r#"cat "$MODDE_PATCHER_DATA_DIR/base.txt" > "$MODDE_PATCHER_DATA_DIR/intermediate.txt"; printf x >> first-runs"#)).await.unwrap();
    let unavailable = root.path().join("not-installed");
    db.save_patcher_stage(&command(
        &profile,
        "second",
        true,
        1,
        unavailable.clone(),
        "exit 97",
    ))
    .await
    .unwrap();
    let mut mcp = Mcp::start(root.path()).await;
    for (action, dry_run) in [("preview", false), ("deploy", true), ("verify", false)] {
        assert_success(
            &mcp.deploy(&profile, &install, &prefix, action, dry_run)
                .await,
        );
    }
    let reply = mcp
        .deploy(&profile, &install, &prefix, "deploy", false)
        .await;
    assert!(
        reply
            .to_string()
            .contains("missing required patcher command executable"),
        "{reply}"
    );
    assert!(!mods.exists());
    assert!(!install.join("first-runs").exists());

    db.save_patcher_stage(&command(&profile, "second", true, 1, SH.into(),
        r#"cat "$MODDE_PATCHER_DATA_DIR/intermediate.txt" > "$MODDE_PATCHER_DATA_DIR/final.txt"; printf x >> second-runs"#)).await.unwrap();
    db.save_patcher_stage(&command(
        &profile,
        "disabled",
        false,
        2,
        unavailable,
        "exit 98",
    ))
    .await
    .unwrap();
    assert_success(
        &mcp.deploy(&profile, &install, &prefix, "deploy", false)
            .await,
    );
    assert_eq!(fs::read(mods.join("final.txt")).unwrap(), b"base-v1");
    assert_eq!(fs::read(install.join("first-runs")).unwrap(), b"x");
    assert_eq!(fs::read(install.join("second-runs")).unwrap(), b"x");

    fs::create_dir_all(&other_mods).unwrap();
    let other_output = other_mods.join("final.txt");
    fs::write(&other_output, b"unowned").unwrap();
    let reply = mcp
        .deploy(&profile, &other_install, &other_prefix, "deploy", false)
        .await;
    assert!(reply.to_string().contains("unowned file"), "{reply}");
    assert_eq!(fs::read(&other_output).unwrap(), b"unowned");
    assert!(!other_install.join("first-runs").exists());
    fs::remove_file(&other_output).unwrap();
    assert_success(
        &mcp.deploy(&profile, &other_install, &other_prefix, "deploy", false)
            .await,
    );
    assert_eq!(fs::read(&other_output).unwrap(), b"base-v1");
    assert!(!other_install.join("first-runs").exists());
    assert!(!other_install.join("second-runs").exists());

    fs::write(&base, b"base-v2").unwrap();
    assert_success(
        &mcp.deploy(&profile, &install, &prefix, "deploy", false)
            .await,
    );
    assert_eq!(fs::read(mods.join("final.txt")).unwrap(), b"base-v2");
    assert_eq!(fs::read(install.join("first-runs")).unwrap(), b"xx");
    assert_eq!(fs::read(install.join("second-runs")).unwrap(), b"xx");

    for stage in ["first", "second"] {
        db.set_patcher_stage_enabled(profile.id.unwrap(), stage, false)
            .await
            .unwrap();
    }
    assert_success(
        &mcp.deploy(&profile, &install, &prefix, "deploy", true)
            .await,
    );
    assert!(mods.join("final.txt").is_symlink());
    assert_success(
        &mcp.deploy(&profile, &install, &prefix, "deploy", false)
            .await,
    );
    for output in ["final.txt", "intermediate.txt"] {
        let path = mods.join(output);
        assert!(!path.exists() && !path.is_symlink());
    }
    assert!(other_output.is_symlink());
    assert_eq!(fs::read(install.join("first-runs")).unwrap(), b"xx");
    assert_eq!(fs::read(install.join("second-runs")).unwrap(), b"xx");
}

#[tokio::test]
async fn wabbajack_redeploy_reports_patcher_failures_after_projecting_base() {
    let Some(plugin) = modde_games::resolve_game_plugin("baldurs-gate3") else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let (db, profile) = setup(
        root.path(),
        ProfileSource::Wabbajack {
            manifest_hash: "a".repeat(64),
        },
    )
    .await;
    let install = root.path().join("game");
    let prefix = root.path().join("prefix");
    let mods = plugin.mod_root_at(&install, Some(&prefix)).unwrap();
    let wabbajack = root.path().join("modde/staging/fixture/mods/base");
    for path in [&install, &wabbajack, &mods] {
        fs::create_dir_all(path).unwrap();
    }
    fs::write(wabbajack.join("wabbajack.txt"), b"package").unwrap();
    let mut mcp = Mcp::start(root.path()).await;
    let mut previous = Profile {
        id: None,
        name: "previous".into(),
        source: ProfileSource::default(),
        overrides: root.path().join("modde/profiles/previous/overrides"),
        ..profile.clone()
    };
    previous.id = Some(db.create_profile(&previous).await.unwrap());
    fs::create_dir_all(&previous.overrides).unwrap();
    db.save_patcher_stage(&command(
        &previous,
        "patch",
        true,
        0,
        SH.into(),
        r#"printf previous > "$MODDE_PATCHER_DATA_DIR/generated.txt""#,
    ))
    .await
    .unwrap();
    assert_success(
        &mcp.deploy(&previous, &install, &prefix, "deploy", false)
            .await,
    );
    let outgoing = fs::read_link(mods.join("generated.txt")).unwrap();
    db.save_patcher_stage(&command(
        &profile,
        "package",
        true,
        0,
        root.path().join("missing"),
        "exit 98",
    ))
    .await
    .unwrap();
    let failed = mcp
        .deploy(&profile, &install, &prefix, "deploy", false)
        .await;
    assert!(
        failed
            .to_string()
            .contains("missing required patcher command executable"),
        "{failed}"
    );
    assert!(!install.join("wabbajack.txt").exists());
    assert_eq!(fs::read_link(mods.join("generated.txt")).unwrap(), outgoing);
    db.save_patcher_stage(&command(
        &profile,
        "package",
        true,
        0,
        SH.into(),
        "test -f wabbajack.txt && exit 97; exit 98",
    ))
    .await
    .unwrap();
    let failed = mcp
        .deploy(&profile, &install, &prefix, "deploy", false)
        .await;
    assert!(failed.to_string().contains("Some(97)"), "{failed}");
    assert!(!mods.join("generated.txt").is_symlink());
    assert_eq!(fs::read(outgoing).unwrap(), b"previous");
    db.save_patcher_stage(&command(
        &profile,
        "package",
        true,
        0,
        SH.into(),
        r#"cat wabbajack.txt > "$MODDE_PATCHER_DATA_DIR/generated.txt""#,
    ))
    .await
    .unwrap();
    assert_success(
        &mcp.deploy(&profile, &install, &prefix, "deploy", false)
            .await,
    );
    assert_eq!(fs::read(mods.join("generated.txt")).unwrap(), b"package");
}

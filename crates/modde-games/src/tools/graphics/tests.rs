use super::{Transaction, apply_tool, destination, revert_tool, storage};
use crate::tools::{GameTool, ToolConfig, reshade::ReShade};
use modde_core::db::ModdeDb;
use modde_core::resolver::GameId;
use std::fs;
use std::path::Path;

fn source(dir: &Path) -> ToolConfig {
    fs::write(dir.join("dxgi.dll"), b"new proxy").unwrap();
    fs::write(dir.join("ReShade.ini"), b"new settings").unwrap();
    let mut config = ReShade.default_config();
    config.set("source_dir", serde_json::json!(dir));
    config
}

#[tokio::test]
async fn validation_failure_restores_originals_and_does_not_claim_files() {
    let game = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let mut config = source(src.path());
    let db = ModdeDb::open_memory().await.unwrap();
    let id = GameId::from("cyberpunk2077");
    let root = game.path();
    let ini = root.join("ReShade.ini");
    fs::write(&ini, b"my settings").unwrap();
    let result = apply_tool(&db, &id, root, None, &mut config, "apply", |_, _| {
        assert_eq!(fs::read(&ini).unwrap(), b"new settings");
        anyhow::bail!("validation failed")
    })
    .await;
    assert_eq!(result.unwrap_err().to_string(), "validation failed");
    assert_eq!(fs::read(&ini).unwrap(), b"my settings");
    assert!(!root.join("dxgi.dll").exists());
    assert_eq!(db.load_all_applied_files(&id).await.unwrap().len(), 0);
    assert!(db.load_tool_config(&id, "reshade").await.unwrap().is_none());
    fs::remove_dir_all(storage(root).unwrap()).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn graphics_lock_ends_with_the_writer_even_if_a_child_inherits_the_descriptor() {
    let dir = tempfile::tempdir().unwrap();
    let writer = super::graphics_lock(dir.path()).unwrap();
    // A duplicate shares the open file description, just like a fork before exec.
    let inherited = writer.0.try_clone().unwrap();
    assert!(super::graphics_lock(dir.path()).is_err());
    drop(writer);

    let next = super::graphics_lock(dir.path()).unwrap();
    drop(inherited);
    assert!(super::graphics_lock(dir.path()).is_err());
    drop(next);
}

#[tokio::test]
async fn update_keeps_first_backup_and_revert_refuses_user_edits() {
    let game = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let mut config = source(src.path());
    let db = ModdeDb::open_memory().await.unwrap();
    let id = GameId::from("cyberpunk2077");
    let root = game.path();
    let ini = root.join("ReShade.ini");
    let dll = root.join("dxgi.dll");
    fs::write(&ini, b"original").unwrap();
    for value in ["version one", "version two"] {
        fs::write(src.path().join("ReShade.ini"), value).unwrap();
        apply_tool(&db, &id, root, None, &mut config, "apply", |_, _| Ok(()))
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&ini).unwrap(), value);
    }
    fs::write(&dll, b"another tool").unwrap();
    let error = revert_tool(&db, &id, root, "reshade", false)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("modified outside modde"),
        "{error:#}"
    );
    assert_eq!(fs::read(&dll).unwrap(), b"another tool");
    assert_eq!(fs::read(&ini).unwrap(), b"version two");
    fs::write(&dll, b"new proxy").unwrap();
    revert_tool(&db, &id, root, "reshade", false).await.unwrap();
    assert_eq!(fs::read(&ini).unwrap(), b"original");
    assert!(!dll.exists());
    fs::remove_dir_all(storage(root).unwrap()).unwrap();
}

#[cfg(all(unix, feature = "witcher3"))]
#[tokio::test]
async fn witcher_overlay_cannot_replace_a_managed_proxy_before_launch() {
    use super::maintenance::verify_after_deploy;
    use crate::traits::GamePlugin;
    use crate::witcher3::WITCHER3;

    let game = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    let root = game.path();
    let bin = root.join("bin/x64");
    fs::create_dir_all(&bin).unwrap();
    let db = ModdeDb::open_memory().await.unwrap();
    let id = GameId::from("witcher3");
    let mut context =
        super::ToolGameContext::from_parts("witcher3", "Witcher", Some(root.into()), None);
    context.executable_dir = Some(bin.clone());
    let mut config = source(src.path());
    apply_tool(
        &db,
        &id,
        root,
        Some(&context),
        &mut config,
        "apply",
        |_, _| Ok(()),
    )
    .await
    .unwrap();

    let proxy = bin.join("dxgi.dll");
    let staged = staging.path().join("bin/x64");
    fs::create_dir_all(&staged).unwrap();
    fs::write(staged.join("extra.dll"), b"unrelated").unwrap();
    for name in ["dxgi.dll", "DXGI.DLL"] {
        fs::write(staged.join(name), b"profile").unwrap();
        let error = WITCHER3
            .deploy_to_install(staging.path(), root)
            .unwrap_err();
        assert!(error.to_string().contains("bin/x64/dxgi.dll"), "{error}");
        assert!(!bin.join("extra.dll").exists());
        assert!(!proxy.is_symlink());
        assert_eq!(fs::read(&proxy).unwrap(), b"new proxy");
        fs::remove_file(staged.join(name)).unwrap();
    }
    WITCHER3.deploy_to_install(staging.path(), root).unwrap();
    assert_eq!(fs::read(bin.join("extra.dll")).unwrap(), b"unrelated");
    verify_after_deploy(root).unwrap();

    // A later hook can still change a file outside the staged overlay.
    fs::write(&proxy, b"changed").unwrap();
    assert!(verify_after_deploy(root).is_err());
    fs::remove_file(&proxy).unwrap();
    assert!(verify_after_deploy(root).is_err());
    std::os::unix::fs::symlink(src.path().join("dxgi.dll"), &proxy).unwrap();
    assert!(verify_after_deploy(root).is_err());
    fs::remove_dir_all(storage(root).unwrap()).unwrap();
}

#[tokio::test]
async fn adoption_keeps_originals_and_cannot_claim_a_reshade_proxy() {
    let game = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let mut config = source(src.path());
    let db = ModdeDb::open_memory().await.unwrap();
    let id = GameId::from("unknown");
    let root = game.path();
    apply_tool(&db, &id, root, None, &mut config, "apply", |_, _| Ok(()))
        .await
        .unwrap();
    fs::write(root.join("OptiScaler.ini"), "settings").unwrap();
    let mut opti = ToolConfig::new("optiscaler");
    assert!(
        super::adopt_optiscaler(&db, &id, root, &mut opti)
            .await
            .is_err()
    );
    fs::write(root.join("winmm.dll"), "other OptiScaler proxy").unwrap();
    super::adopt_optiscaler(&db, &id, root, &mut opti)
        .await
        .unwrap();
    let backup = [(src.path().join("dxgi.dll"), "winmm.dll".into())];
    assert!(super::restore_backup(root, &backup).is_err());
    revert_tool(&db, &id, root, "optiscaler", false)
        .await
        .unwrap();
    assert_eq!(
        fs::read(root.join("winmm.dll")).unwrap(),
        b"other OptiScaler proxy"
    );
    let row = db
        .load_tool_config(&id, "optiscaler")
        .await
        .unwrap()
        .unwrap();
    let settings: serde_json::Value = serde_json::from_str(&row.settings_json).unwrap();
    assert!(settings.get("managed_manifest").is_none());
    assert!(row.enabled);
    super::restore_backup(root, &backup).unwrap();
    assert_eq!(fs::read(root.join("winmm.dll")).unwrap(), b"new proxy");
    assert_eq!(
        super::reserved_paths(root, root)
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        ["dxgi.dll", "reshade.ini"]
    );
    fs::remove_dir_all(storage(root).unwrap()).unwrap();
}

#[cfg(any(
    all(target_os = "linux", feature = "linux-integrations"),
    all(target_os = "windows", feature = "windows-integrations")
))]
#[tokio::test]
async fn active_preset_verifies_the_live_proxy_without_repairing_or_upgrading_it() {
    use super::maintenance::{Mode, maintain};

    let game = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let root = game.path();
    let db = ModdeDb::open_memory().await.unwrap();
    let context = super::ToolGameContext::from_parts("unknown", "Fixture", Some(root.into()), None);
    super::apply_preset(&db, root, &context, vec![source(src.path())], false)
        .await
        .unwrap();
    let check = |mode| maintain(&db, "unknown", root, mode);
    let proxy = root.join("dxgi.dll");
    let intact = check(Mode::Launch).await.unwrap();
    assert!(!intact.launch_blocked);
    assert!(intact.versions.contains_key("reshade"));
    assert!(intact.rollback.is_empty());

    fs::write(&proxy, b"external").unwrap();
    for mode in [Mode::Inspect, Mode::Preview, Mode::Apply, Mode::Launch] {
        let report = check(mode).await.unwrap();
        assert!(report.launch_blocked);
        assert!(report.warnings.iter().any(|w| w.contains("dxgi.dll")));
        assert!(report.rollback.is_empty());
        if mode == Mode::Launch {
            assert!(report.versions.is_empty());
        }
        assert_eq!(fs::read(&proxy).unwrap(), b"external");
    }
    fs::remove_file(&proxy).unwrap();
    assert!(check(Mode::Launch).await.unwrap().launch_blocked);
    assert!(!proxy.exists());
    fs::write(&proxy, b"new proxy").unwrap();
    assert!(!check(Mode::Launch).await.unwrap().launch_blocked);
    fs::remove_dir_all(storage(root).unwrap()).unwrap();
}

#[cfg(any(
    all(target_os = "linux", feature = "linux-integrations"),
    all(target_os = "windows", feature = "windows-integrations")
))]
#[tokio::test]
async fn preset_reserves_the_previous_proxy_until_undo() {
    let game = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let root = game.path();
    let db = ModdeDb::open_memory().await.unwrap();
    let id = GameId::from("unknown");
    let context = super::ToolGameContext::from_parts("unknown", "Fixture", Some(root.into()), None);
    let mut config = source(src.path());
    apply_tool(&db, &id, root, None, &mut config, "apply", |_, _| Ok(()))
        .await
        .unwrap();
    fs::write(src.path().join("d3d11.dll"), "alternate").unwrap();
    config.set("dll_name", serde_json::json!("d3d11.dll"));
    super::apply_preset(&db, root, &context, vec![config], false)
        .await
        .unwrap();
    let previous = root.join("dxgi.dll");
    assert!(!previous.exists());
    assert!(
        super::reserved_paths(root, root)
            .unwrap()
            .contains("dxgi.dll")
    );
    fs::write(&previous, "external").unwrap();
    for dry_run in [true, false] {
        let error = super::revert_preset(&db, root, &id, dry_run)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("modified outside modde"));
        assert_eq!(fs::read(&previous).unwrap(), b"external");
        assert_eq!(fs::read(root.join("d3d11.dll")).unwrap(), b"alternate");
        assert!(!storage(root).unwrap().join("pending.json").exists());
    }
    fs::remove_file(&previous).unwrap();
    super::revert_preset(&db, root, &id, false).await.unwrap();
    assert_eq!(fs::read(&previous).unwrap(), b"new proxy");
    assert!(!root.join("d3d11.dll").exists());
    fs::remove_dir_all(storage(root).unwrap()).unwrap();
}

#[tokio::test]
async fn interrupted_publish_recovers_using_database_commit_decision() {
    let game = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let config = source(src.path());
    let root = game.path();
    let db = ModdeDb::open_memory().await.unwrap();
    for committed in [false, true] {
        let mut tx = Transaction::managed(root, &db).await.unwrap();
        let files = tx.stage("reshade", None, &config).unwrap();
        tx.publish().unwrap();
        assert_eq!(fs::read(root.join("dxgi.dll")).unwrap(), b"new proxy");
        if committed {
            db.commit_tool_changes(
                &GameId::from("cyberpunk2077"),
                &[],
                "apply",
                tx.installation(),
                tx.next.receipt.as_deref().unwrap(),
            )
            .await
            .unwrap();
        }
        // Simulate an interrupted process: release the OS lock without running undo.
        tx.pending = false;
        drop(tx);
        let recovered = Transaction::managed(root, &db).await.unwrap();
        assert_eq!(
            recovered.before.files.len(),
            if committed { files.files.len() } else { 0 }
        );
        assert_eq!(root.join("dxgi.dll").exists(), committed);
        assert!(!recovered.dir.join("pending.json").exists());
    }
    fs::remove_dir_all(storage(root).unwrap()).unwrap();
}

#[test]
fn destination_rejects_escape_and_foreign_links() {
    let game = tempfile::tempdir().unwrap();
    for bad in ["../outside", "/outside", "bin/../../outside", "C:\\outside"] {
        assert!(destination(game.path(), Path::new(bad)).is_err());
    }
    #[cfg(unix)]
    {
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), game.path().join("bin")).unwrap();
        assert!(destination(game.path(), Path::new("bin/dxgi.dll")).is_err());
    }
}

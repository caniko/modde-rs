use super::*;

fn local_options(source: &Path) -> OptiScalerConfigureOptions {
    std::fs::write(source.join("OptiScaler.dll"), b"OptiScaler.dll test proxy").unwrap();
    std::fs::write(
        source.join("OptiScaler.ini"),
        "[Plugins]\nLoadAsiPlugins=auto\n",
    )
    .unwrap();
    let mut options = OptiScalerConfigureOptions::default();
    options
        .overrides
        .insert("source_mode".into(), json!("local_dir"));
    options
        .overrides
        .insert("local_source_dir".into(), json!(source));
    options
}

#[tokio::test]
async fn dry_run_apply_remove_and_restore_keep_manifest_in_sync() {
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = ModdeDb::open_memory().await.unwrap();
    let id = "control-ultimate-edition";
    let typed = GameId::from(id);
    let mut options = local_options(source.path());
    std::fs::write(root.path().join("winmm.dll"), b"unrelated ASI loader").unwrap();
    assert_eq!(
        audit(&db, id, root.path(), OptiScalerHardware::RDNA3)
            .await
            .unwrap()
            .status,
        OptiScalerAuditStatus::Missing
    );

    let preview = configure(&db, id, root.path(), &options, OptiScalerHardware::RDNA3)
        .await
        .unwrap();
    assert!(preview.blockers.is_empty());
    assert_eq!(preview.wine_dll_overrides.as_deref(), Some("dxgi=n,b"));
    assert!(preview.write_files.contains(&PathBuf::from("dxgi.dll")));
    assert!(!root.path().join("dxgi.dll").exists());
    assert!(db.load_tool_config(&typed, TOOL).await.unwrap().is_none());

    options.dry_run = false;
    configure(&db, id, root.path(), &options, OptiScalerHardware::RDNA3)
        .await
        .unwrap();
    assert_eq!(
        audit(&db, id, root.path(), OptiScalerHardware::RDNA3)
            .await
            .unwrap()
            .status,
        OptiScalerAuditStatus::UpToDate
    );
    let ini = root.path().join("OptiScaler.ini");
    let original = std::fs::read_to_string(&ini).unwrap();
    assert!(original.contains("Fsr4Update=auto"));
    assert!(original.contains("Dxgi=false"));
    std::fs::write(&ini, original.replace("Dxgi=false", "Dxgi=true")).unwrap();
    assert_eq!(
        audit(&db, id, root.path(), OptiScalerHardware::RDNA3)
            .await
            .unwrap()
            .status,
        OptiScalerAuditStatus::Drifted
    );

    options.action = OptiScalerConfigureAction::Remove;
    let removed = configure_game_optiscaler(&db, id, root.path(), &options)
        .await
        .unwrap();
    assert!(removed.backup_dir.is_some());
    assert!(removed.wine_dll_overrides.is_none());
    assert!(!root.path().join("dxgi.dll").exists());
    assert!(
        db.load_applied_files(&typed, TOOL)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        std::fs::read(root.path().join("winmm.dll")).unwrap(),
        b"unrelated ASI loader"
    );

    options.action = OptiScalerConfigureAction::Restore;
    options.dry_run = true;
    let preview = configure_game_optiscaler(&db, id, root.path(), &options)
        .await
        .unwrap();
    assert_eq!(preview.restored_from, removed.backup_dir);
    assert!(!ini.exists());
    options.dry_run = false;
    let restored = configure_game_optiscaler(&db, id, root.path(), &options)
        .await
        .unwrap();
    assert!(std::fs::read_to_string(&ini).unwrap().contains("Dxgi=true"));
    let files = db.load_applied_files(&typed, TOOL).await.unwrap();
    assert_eq!(
        files.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from(["dxgi.dll".into(), "OptiScaler.ini".into()])
    );
    assert!(restored.config.enabled);
    std::fs::remove_dir_all(removed.backup_dir.unwrap()).unwrap();
}

#[tokio::test]
async fn foreign_proxy_is_neither_detected_nor_overwritten() {
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = ModdeDb::open_memory().await.unwrap();
    let mut options = local_options(source.path());
    options.adopt_unmanaged = true;
    options.dry_run = false;
    let path = root.path().join("dxgi.dll");
    std::fs::write(&path, b"ReShade proxy").unwrap();
    let id = "control-ultimate-edition";
    assert!(
        audit_game_optiscaler(&db, id, root.path())
            .await
            .unwrap()
            .detected
            .proxy_dlls
            .is_empty()
    );
    let error = configure_game_optiscaler(&db, id, root.path(), &options)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Refusing to overwrite an unowned file: dxgi.dll")
    );
    assert_eq!(std::fs::read(path).unwrap(), b"ReShade proxy");
}

#[tokio::test]
async fn adopt_unmanaged_backs_up_and_replaces_existing_companion_dlls() {
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = ModdeDb::open_memory().await.unwrap();
    let mut options = local_options(source.path());
    std::fs::write(root.path().join("ds.exe"), b"exe").unwrap();
    std::fs::write(source.path().join("libxess.dll"), b"optiscaler-xess").unwrap();
    let stock_xess = root.path().join("libxess.dll");
    std::fs::write(&stock_xess, b"stock-game-xess").unwrap();

    options.adopt_unmanaged = false;
    options.dry_run = false;
    let err = configure_game_optiscaler(&db, "death-stranding-dc", root.path(), &options)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("Refusing to overwrite an unowned file: libxess.dll")
    );
    assert_eq!(std::fs::read(&stock_xess).unwrap(), b"stock-game-xess");

    options.adopt_unmanaged = true;
    let applied = configure_game_optiscaler(&db, "death-stranding-dc", root.path(), &options)
        .await
        .unwrap();
    assert!(applied.backup_dir.is_some());
    assert_eq!(std::fs::read(&stock_xess).unwrap(), b"optiscaler-xess");

    options.action = OptiScalerConfigureAction::Restore;
    configure_game_optiscaler(&db, "death-stranding-dc", root.path(), &options)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&stock_xess).unwrap(), b"stock-game-xess");
}

#[tokio::test]
async fn witcher_preview_targets_dx12_and_honors_hardware_override() {
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = ModdeDb::open_memory().await.unwrap();
    let mut options = local_options(source.path());
    let dx12 = root.path().join("bin/x64_dx12");
    std::fs::create_dir_all(&dx12).unwrap();
    options
        .overrides
        .insert("fsr4_variant".into(), json!("latest_fp8"));
    let preview = configure(
        &db,
        "witcher3",
        root.path(),
        &options,
        OptiScalerHardware::RDNA3,
    )
    .await
    .unwrap();
    assert!(preview.blockers.is_empty());
    assert_eq!(preview.executable_dir, dx12.canonicalize().unwrap());
    assert_eq!(preview.config.get_str("fsr4_variant"), Some("latest_fp8"));
    assert!(
        preview
            .write_files
            .contains(&PathBuf::from("bin/x64_dx12/dxgi.dll"))
    );
}

#[tokio::test]
async fn prerequisites_require_opt_in_and_the_actual_dependency() {
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = ModdeDb::open_memory().await.unwrap();
    let mut options = local_options(source.path());
    let entry = wiki::lookup_by_game_id("prey-2017").unwrap();
    let dir = root.path().join(entry.exe_subdir_hint);
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(
        audit_game_optiscaler(&db, entry.id, root.path())
            .await
            .unwrap()
            .status,
        OptiScalerAuditStatus::PrerequisiteRequired
    );
    assert!(policy_block(Some(entry), &options).is_some());
    options.allow_prerequisite_mod = true;
    assert!(
        configure_game_optiscaler(&db, entry.id, root.path(), &options)
            .await
            .unwrap()
            .blockers
            .iter()
            .any(|issue| issue.contains("Missing prerequisite"))
    );
    std::fs::write(dir.join("ReShade64.dll"), b"prerequisite").unwrap();
    assert!(
        configure_game_optiscaler(&db, entry.id, root.path(), &options)
            .await
            .unwrap()
            .blockers
            .is_empty()
    );
    let online = wiki::lookup_by_game_id("deep-rock-galactic");
    assert!(policy_block(online, &options).is_some());
    options.allow_online = true;
    assert!(policy_block(online, &options).is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn apply_refuses_symlinked_plugin_destination() {
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let db = ModdeDb::open_memory().await.unwrap();
    let options = local_options(source.path());
    std::fs::create_dir_all(source.path().join("plugins")).unwrap();
    std::fs::write(source.path().join("plugins/OptiPatcher.asi"), b"patcher").unwrap();
    let executable = root.path().join("ReadyOrNot/Binaries/Win64");
    std::fs::create_dir_all(&executable).unwrap();
    std::os::unix::fs::symlink(outside.path(), executable.join("plugins")).unwrap();
    let error = configure_game_optiscaler(&db, "ready-or-not", root.path(), &options)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("refusing symlink"));
    assert!(!outside.path().join("OptiPatcher.asi").exists());
}

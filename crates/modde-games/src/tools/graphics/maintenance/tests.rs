use super::*;
use crate::tools::graphics::Owned;

#[test]
fn check_tracks_display_updates_game_updates_and_expiration() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let exe = dir.join("Game.EXE");
    let path = dir.join("last.json");
    fs::write(&exe, b"v1").unwrap();
    let state = State::default();
    let capture = |display| Check::capture(dir, display, &state).unwrap();
    let first = capture("SDR");
    let mut report = Dashboard::default();
    assert!(first.due(&path, &mut report));
    atomic_json(&path, &first).unwrap();
    assert!(!capture("SDR").due(&path, &mut report));
    assert!(capture("HDR").due(&path, &mut report));
    assert!(
        report
            .recommendations
            .iter()
            .any(|m| m.contains("SDR to HDR"))
    );
    fs::write(&exe, b"v2 update").unwrap();
    assert!(capture("SDR").due(&path, &mut report));
    assert!(
        report
            .recommendations
            .iter()
            .any(|m| m.contains("executable changed"))
    );
    fs::File::open(&path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_hours(25))
        .unwrap();
    assert!(first.due(&path, &mut report));
}

#[test]
fn repair_requires_verified_objects_and_never_replaces_external_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let objects = dir.join("objects");
    fs::create_dir(&objects).unwrap();
    let digest = modde_core::hash::sha256_hex(b"installed");
    let object = objects.join(&digest);
    let mut state = State::default();
    for (name, tool) in [("ReShade64.dll", "reshade"), ("dxgi.dll", "optiscaler")] {
        state.files.insert(
            name.into(),
            Owned {
                tool: tool.into(),
                installed: digest.clone(),
                original: None,
            },
        );
    }
    let shade = dir.join("ReShade64.dll");
    let proxy = dir.join("dxgi.dll");
    let run = |apply| {
        drift(
            dir,
            dir,
            &state,
            |tool| apply && tool == "reshade",
            &mut Dashboard::default(),
        )
    };
    fs::write(&object, b"corrupt").unwrap();
    assert!(run(true).is_err());
    assert!(!shade.exists());
    fs::write(&object, b"installed").unwrap();
    run(false).unwrap();
    assert!(!shade.exists());
    run(true).unwrap();
    assert_eq!(fs::read(&shade).unwrap(), b"installed");
    assert!(!proxy.exists());
    fs::write(&shade, b"mine").unwrap();
    assert!(run(true).is_err());
    assert_eq!(fs::read(&shade).unwrap(), b"mine");
}

#[test]
fn release_enrollment_does_not_follow_pins_local_sources_or_other_copies() {
    let mut config = ToolConfig {
        tool_id: "reshade".into(),
        enabled: true,
        settings: json!({
            "managed_install_root": "first", "_auto_release": "6.8", "release_tag": "6.8",
            "_auto_proxy": "dxgi.dll", "dll_name": "dxgi.dll", "source_dir": "official", "_managed_source": "official"
        }),
    };
    let root = Path::new("first");
    assert!(automatic(&config, root));
    assert!(!automatic(&config, Path::new("second")));
    config.set("release_tag", json!("6.7"));
    assert!(!automatic(&config, root));
    config.set("release_tag", json!("6.8"));
    config.set("source_dir", json!("mine"));
    assert!(!automatic(&config, root));
}

#[test]
fn manual_tuning_survives_release_updates_and_does_not_trigger_one() {
    let mut stored = optiscaler::OPTISCALER.default_config();
    stored.set("hardware_tuning", json!("manual"));
    stored.set("fsr4_variant", json!("latest_fp8"));
    stored.set("emulate_fp8", json!(true));
    stored.set("proxy_dll", json!("dinput8.dll"));
    let mut recommended = optiscaler::OPTISCALER.default_config();
    recommended.set("fsr4_variant", json!("int8_402"));
    assert!(optiscaler_update(Some(stored.clone()), recommended.clone()).is_none());

    recommended.set("release_tag", json!("official:v0.9.5"));
    let mut next = optiscaler_update(Some(stored), recommended.clone()).unwrap();
    assert_eq!(version(&next), "official:v0.9.5");
    assert_eq!(next.get_str("hardware_tuning"), Some("manual"));
    assert_eq!(next.get_str("fsr4_variant"), Some("latest_fp8"));
    assert!(next.get_bool("emulate_fp8"));
    assert_eq!(next.get_str("proxy_dll"), Some("dinput8.dll"));

    next.set("hardware_tuning", json!("auto"));
    let tuned = optiscaler_update(Some(next), recommended).unwrap();
    assert_eq!(tuned.get_str("fsr4_variant"), Some("int8_402"));
    assert!(!tuned.get_bool("emulate_fp8"));
}

#[tokio::test]
async fn launch_never_restores_a_pre_pin_optiscaler_proxy_from_its_own_receipt() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let id = "cyberpunk2077";
    let key = GameId::from(id);
    let db = ModdeDb::open_memory().await.unwrap();
    let dir = root.join("bin/x64");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("game.exe"), pe(0x8664, false)).unwrap();
    let source = tempfile::tempdir().unwrap();
    fs::write(source.path().join("OptiScaler.dll"), b"untrusted proxy").unwrap();
    let mut config = optiscaler::OPTISCALER.default_config();
    config.enabled = true;
    config.set("source_mode", json!("local_dir"));
    config.set("local_source_dir", json!(source.path()));
    config.set("exe_subdir", json!("bin/x64"));
    config.set("proxy_dll", json!("dxgi.dll"));
    config.set("enable_optipatcher", json!(false));
    apply_tool(&db, &key, &root, None, &mut config, "setup", |_, _| Ok(()))
        .await
        .unwrap();
    let proxy = dir.join("dxgi.dll");
    fs::remove_file(&proxy).unwrap();
    config.set("source_mode", json!(optiscaler::OPTISCALER_SOURCE_OFFICIAL));
    config.set("managed_install_root", json!(root));
    for key in ["release_tag", "_auto_release"] {
        config.set(key, json!("official:v0.9.5"));
    }
    db.save_tool_config(&key, "optiscaler", true, &config.settings.to_string())
        .await
        .unwrap();
    let data = storage(&root).unwrap();
    let report = maintain_installation(&db, id, root, data, Mode::Launch, HdrOutput::Sdr)
        .await
        .unwrap();
    assert!(report.launch_blocked);
    assert!(report.versions.is_empty());
    assert!(
        report
            .warnings
            .iter()
            .any(|s| s.contains("OptiScaler SHA-256 mismatch"))
    );
    assert!(!proxy.exists());
}

fn pe(machine: u16, dll: bool) -> [u8; 128] {
    let mut bytes = [0; 128];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[60] = 64;
    bytes[64..66].copy_from_slice(b"PE");
    bytes[68..70].copy_from_slice(&machine.to_le_bytes());
    bytes[86] = 2;
    if dll {
        bytes[87] = 0x20;
    }
    bytes
}

#[cfg(feature = "cyberpunk")]
#[test]
fn staged_automatic_renodx_must_match_the_pin_even_with_valid_dll_headers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let bin = root.join("bin/x64");
    fs::create_dir_all(&bin).unwrap();
    let source = tempfile::tempdir().unwrap();
    let addon = source.path().join("renodx-cp2077.addon64");
    fs::write(&addon, pe(0x8664, true)).unwrap();
    fs::write(source.path().join("dxgi.dll"), pe(0x8664, true)).unwrap();
    let mut config = RESHADE.default_config();
    config.set("source_dir", json!(source.path()));
    config.set("addon_support", json!(true));
    config.set("renodx_addon", json!(addon));
    config.set("_auto_renodx", json!(addon));
    let mut context =
        ToolGameContext::from_parts("cyberpunk2077", "Cyberpunk", Some(root.clone()), None);
    context.executable_dir = Some(bin.clone());
    let error = RESHADE
        .apply_for(&root, Some(&context), &config)
        .unwrap_err();
    assert!(error.to_string().contains("RenoDX SHA-256 mismatch"));
    assert!(!bin.join("dxgi.dll").exists());
    assert!(!bin.join("renodx-cp2077.addon64").exists());
    config
        .settings
        .as_object_mut()
        .unwrap()
        .remove("_auto_renodx");
    RESHADE.apply_for(&root, Some(&context), &config).unwrap();
    assert_eq!(
        fs::read(bin.join("renodx-cp2077.addon64")).unwrap(),
        pe(0x8664, true)
    );
}

#[tokio::test]
async fn launch_rejects_untrusted_legacy_proxy_without_masking_ini_drift_or_undoing_rollback() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let dir = root.join("bin/x64_dx12");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("game.exe"), pe(0x8664, false)).unwrap();
    let dll = pe(0x8664, true);
    fs::write(root.join("ReShade64.dll"), dll).unwrap();
    let db = ModdeDb::open_memory().await.unwrap();
    let id = "witcher3";
    let key = GameId::from(id);
    let mut context = ToolGameContext::from_parts(id, id, Some(root.clone()), None);
    context.executable_dir = Some(root.join("bin/x64"));
    let source = tempfile::tempdir().unwrap();
    fs::write(
        source.path().join("OptiScaler.dll"),
        b"OptiScaler.dll test proxy",
    )
    .unwrap();
    fs::write(
        source.path().join("OptiScaler.ini"),
        "[Plugins]\nLoadReshade=auto\n",
    )
    .unwrap();
    let mut options = workflow::OptiScalerConfigureOptions {
        dry_run: false,
        ..Default::default()
    };
    options
        .overrides
        .insert("source_mode".into(), json!("local_dir"));
    options
        .overrides
        .insert("local_source_dir".into(), json!(source.path()));
    workflow::configure_game_optiscaler(&db, id, &root, &options)
        .await
        .unwrap();
    let ini = dir.join("OptiScaler.ini");
    let original = fs::read(&ini).unwrap();
    let mut config = RESHADE.default_config();
    configure_reshade(&db, &root, &context, &mut config)
        .await
        .unwrap();
    config.set("source_dir", json!(root));
    apply_tool(
        &db,
        &key,
        &root,
        Some(&context),
        &mut config,
        "setup",
        |_, _| Ok(()),
    )
    .await
    .unwrap();
    let data = storage(&root).unwrap();
    let state = read_state(&data.join("state.json")).unwrap();
    atomic_json(
        &data.join("maintenance.json"),
        &Check::capture(&dir, "SDR", &state).unwrap(),
    )
    .unwrap();
    let proxy = dir.join("ReShade64.dll");
    let preview = RESHADE
        .preview_apply_for(&root, Some(&context), &config)
        .unwrap();
    assert_eq!(preview.missing_inputs.len(), 0);
    assert!(
        preview
            .unchanged_files
            .contains(&PathBuf::from("bin/x64_dx12/ReShade64.dll"))
    );
    // Simulate an existing pre-pin managed installation of this local fixture.
    config.set("_managed_source", json!(root));
    config.set("managed_install_root", json!(root));
    config.set("release_asset", json!("ReShade_Setup_6.8.0.exe"));
    for key in ["release_tag", "_auto_release"] {
        config.set(key, json!("6.8.0"));
    }
    db.save_tool_config(&key, "reshade", true, &config.settings.to_string())
        .await
        .unwrap();
    let error = apply_tool(
        &db,
        &key,
        &root,
        Some(&context),
        &mut config,
        "graphics:auto",
        |_, _| Ok(()),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("SHA-256 mismatch"));
    fs::remove_file(&proxy).unwrap();
    let launch = || {
        maintain_installation(
            &db,
            id,
            root.clone(),
            data.clone(),
            Mode::Launch,
            HdrOutput::Sdr,
        )
    };
    let report = launch().await.unwrap();
    assert!(report.launch_blocked);
    assert!(report.versions.is_empty());
    assert!(!report.rollback.contains("reshade"));
    assert!(
        report
            .warnings
            .iter()
            .any(|s| s.contains("Untrusted ReShade"))
    );
    assert!(!proxy.exists());
    fs::write(&proxy, dll).unwrap();
    let blocked = launch().await.unwrap();
    assert!(blocked.launch_blocked);
    assert!(blocked.versions.is_empty());
    assert!(blocked.rollback.contains("reshade"));
    let overlay = fs::read(&ini).unwrap();
    assert_ne!(overlay, original);
    let changed = || async {
        workflow::audit_game_optiscaler(&db, id, &root)
            .await
            .unwrap()
            .recommendations
            .iter()
            .any(|note| {
                note.contains("Managed file missing or changed") && note.contains("OptiScaler.ini")
            })
    };
    assert!(!changed().await);
    fs::write(&ini, b"user edit").unwrap();
    assert!(changed().await);
    fs::write(&ini, overlay).unwrap();
    crate::tools::graphics::revert_tool(&db, &key, &root, "reshade", true)
        .await
        .unwrap();
    assert!(!launch().await.unwrap().versions.contains_key("reshade"));
    assert_eq!(fs::read(&ini).unwrap(), original);
    assert!(!proxy.exists());
}

#[tokio::test]
async fn exact_id_required_and_mixed_architecture_is_review_only() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let game = |id: &str| {
        LibraryGame::new(
            Store::Steam,
            id.into(),
            "Cyberpunk 2077".into(),
            Some(root.into()),
        )
    };
    assert!(library_id(&game("unknown")).is_none());
    assert_eq!(library_id(&game("1091500")), Some("cyberpunk2077"));
    let dir = root.join("bin/x64");
    fs::create_dir_all(&dir).unwrap();
    for (file, machine) in [("game.exe", 0x8664_u16), ("setup.exe", 0x14c)] {
        fs::write(dir.join(file), pe(machine, false)).unwrap();
    }
    let db = ModdeDb::open_memory().await.unwrap();
    let report = maintain(&db, "cyberpunk2077", root, Mode::Apply)
        .await
        .unwrap();
    assert!(report.warnings.iter().any(|m| m.contains("mixed 32/64")));
    assert!(!dir.join("dxgi.dll").exists());
}

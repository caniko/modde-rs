use super::*;
use crate::wabbajack::staging::{StagingCompressionPolicy, StagingStore, compressed_path};

#[tokio::test]
async fn deploy_decodes_compressed_files_and_links_plain_files() {
    let temp = tempfile::tempdir().unwrap();
    let staging = temp.path().join("staging");
    let game = temp.path().join("game");
    let store = StagingStore::with_policy(
        &staging,
        StagingCompressionPolicy {
            min_bytes: 1,
            level: 1,
            suffix: ".modde-zst".to_string(),
        },
    );
    store.prepare_fresh().await.unwrap();

    let compressed_rel = "mods/TextureMod/textures/landscape/snow.dds";
    let plain_rel = "mods/PluginMod/plugin.esp";
    let compressed_path_plain = staging.join(compressed_rel);
    let plain_path = staging.join(plain_rel);
    tokio::fs::create_dir_all(compressed_path_plain.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::create_dir_all(plain_path.parent().unwrap())
        .await
        .unwrap();
    let compressed_bytes = vec![3_u8; 128 * 1024];
    tokio::fs::write(&compressed_path_plain, &compressed_bytes)
        .await
        .unwrap();
    tokio::fs::write(&plain_path, b"plugin").await.unwrap();
    store.compress_eligible_files(1).await.unwrap();

    assert!(compressed_path(&compressed_path_plain).exists());
    assert!(!compressed_path_plain.exists());

    deploy_mo2_to_game(&staging, &game, false).await.unwrap();

    assert_eq!(
        tokio::fs::read(game.join("textures/landscape/snow.dds"))
            .await
            .unwrap(),
        compressed_bytes
    );
    assert_eq!(
        tokio::fs::read(game.join("plugin.esp")).await.unwrap(),
        b"plugin"
    );
}

#[tokio::test]
async fn deploy_honours_mo2_priority_and_enabled_flags() {
    let temp = tempfile::tempdir().unwrap();
    let staging = temp.path().join("staging");
    let game = temp.path().join("game");
    for (name, body) in [
        ("Base", "base"),
        ("Expansion", "expansion"),
        ("Disabled", "disabled"),
    ] {
        let dir = staging.join("mods").join(name).join("r6/scripts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Shared.reds"), body).unwrap();
    }
    std::fs::write(staging.join("mods/Disabled/r6/scripts/only.reds"), "x").unwrap();
    let profile = staging.join("profiles/List");
    std::fs::create_dir_all(&profile).unwrap();
    // MO2 writes the highest-priority mod first, with CRLF line endings.
    std::fs::write(
        profile.join("modlist.txt"),
        "# generated\r\n+Expansion\r\n-Disabled\r\n+Base\r\n-Deps_separator\r\n",
    )
    .unwrap();
    let shared = game.join("r6/scripts/Shared.reds");

    deploy_mo2_to_game(&staging, &game, false).await.unwrap();
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), "expansion");
    assert!(!game.join("r6/scripts/only.reds").exists());

    // A loser left behind by an older deploy is replaced by the winner.
    modde_core::link::link_or_copy(&staging.join("mods/Base/r6/scripts/Shared.reds"), &shared)
        .await
        .unwrap();
    deploy_mo2_to_game(&staging, &game, false).await.unwrap();
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), "expansion");
}

fn test_package(key: char) -> modde_core::manifest::wabbajack::WabbajackPackageDigests {
    modde_core::manifest::wabbajack::WabbajackPackageDigests {
        package_sha256: key.to_string().repeat(64),
        package_xxhash64_b64: String::new(),
        modlist_json_sha256: String::new(),
        package_size: 0,
        manifest_id: "legacy-id".into(),
    }
}

#[tokio::test]
async fn tracked_update_prunes_only_unchanged_owned_files() {
    let temp = tempfile::tempdir().unwrap();
    let old = temp.path().join("old");
    let new = temp.path().join("new");
    let game = temp.path().join("game");
    std::fs::create_dir(&game).unwrap();
    let inventory_path = deployment_inventory_path(temp.path(), &game.canonicalize().unwrap());
    for (staging, files) in [
        (
            &old,
            &[
                ("obsolete.dll", "old"),
                ("edited.ini", "original"),
                ("Kept.dll", "v1"),
            ][..],
        ),
        (&new, &[("kept.dll", "v2"), ("new.dll", "new")][..]),
    ] {
        let files_root = staging.join("mods/Example");
        std::fs::create_dir_all(&files_root).unwrap();
        for (name, body) in files {
            std::fs::write(files_root.join(name), body).unwrap();
        }
    }
    let old_package = test_package('a');
    let new_package = test_package('b');
    let old_inventory = deploy_mo2_to_game_tracked(&old, &game, &old_package, &inventory_path)
        .await
        .unwrap();
    assert_eq!(
        old_inventory.files[Path::new("Kept.dll")],
        modde_core::hash::sha256_hex(b"v1")
    );
    std::fs::write(game.join("edited.ini"), b"user settings").unwrap();
    std::fs::write(game.join("dxgi.dll"), b"OptiScaler").unwrap();
    std::fs::create_dir_all(game.join("saves")).unwrap();
    std::fs::write(game.join("saves/slot.dat"), b"user save").unwrap();
    assert_eq!(
        std::fs::read(old.join("mods/Example/edited.ini")).unwrap(),
        b"original"
    );

    // A conflicting new staged file must not overwrite an unowned DLL or
    // trigger cleanup of any previous files.
    let collision = new.join("mods/Example/DXGI.DLL");
    std::fs::write(&collision, b"collision").unwrap();
    let err = deploy_mo2_to_game_tracked(&new, &game, &new_package, &inventory_path)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("unowned game file dxgi.dll"));
    assert!(game.join("obsolete.dll").exists());
    std::fs::remove_file(collision).unwrap();

    let inventory = deploy_mo2_to_game_tracked(&new, &game, &new_package, &inventory_path)
        .await
        .unwrap();
    assert!(!game.join("obsolete.dll").exists());
    for (name, expected) in [
        ("edited.ini", "user settings"),
        ("dxgi.dll", "OptiScaler"),
        ("saves/slot.dat", "user save"),
        ("Kept.dll", "v2"),
        ("new.dll", "new"),
    ] {
        assert_eq!(std::fs::read_to_string(game.join(name)).unwrap(), expected);
    }
    assert!(!inventory.files.contains_key(Path::new("edited.ini")));
    assert_eq!(inventory.package, new_package);
    assert_eq!(
        serde_json::from_slice::<modde_core::manifest::wabbajack::WabbajackDeploymentInventory>(
            &std::fs::read(&inventory_path).unwrap()
        )
        .unwrap(),
        inventory
    );
    std::fs::write(game.join("Kept.dll"), b"modified").unwrap();
    std::fs::remove_file(game.join("new.dll")).unwrap();
    let game_id = GameId::from("cyberpunk2077");
    for (profile, package) in [("selected", &new_package), ("another", &old_package)] {
        modde_core::library::atomic_json(
            &profile_package_receipt(temp.path(), &game_id, profile),
            package,
        )
        .unwrap();
    }
    let mismatch = verify_wabbajack_deployment(
        temp.path(),
        &game,
        &game_id,
        "another",
        &old_package.manifest_id,
    )
    .await
    .unwrap_err();
    assert!(
        mismatch
            .to_string()
            .contains("does not match the selected profile")
    );
    let drift = verify_wabbajack_deployment(
        temp.path(),
        &game,
        &game_id,
        "selected",
        &new_package.manifest_id,
    )
    .await
    .unwrap();
    assert!(drift.tracked);
    assert_eq!((drift.modified, drift.missing, drift.unowned), (1, 1, 3));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn tracked_deployment_reuses_live_casing_and_rejects_ambiguous_names() {
    let temp = tempfile::tempdir().unwrap();
    let staging = temp.path().join("staging");
    let game = temp.path().join("game");
    let mod_root = staging.join("mods/Example");
    for path in [
        "data/textures/patch.dds",
        "Data/Fresh/a.txt",
        "data/fresh/b.txt",
    ] {
        let source = mod_root.join(path);
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(source, path).unwrap();
    }
    let textures = game.join("Data/Textures");
    std::fs::create_dir_all(&textures).unwrap();
    std::fs::write(textures.join("base.dds"), b"vanilla").unwrap();
    let inventory_path = deployment_inventory_path(temp.path(), &game.canonicalize().unwrap());
    let package = test_package('a');
    let inventory = deploy_mo2_to_game_tracked(&staging, &game, &package, &inventory_path)
        .await
        .unwrap();
    for path in [
        "Data/Textures/patch.dds",
        "Data/Fresh/a.txt",
        "Data/Fresh/b.txt",
    ] {
        assert!(game.join(path).is_file(), "{path}");
        assert!(inventory.files.contains_key(Path::new(path)), "{path}");
    }
    assert!(!game.join("data").exists());
    assert!(!game.join("Data/fresh").exists());
    assert_eq!(
        std::fs::read(textures.join("base.dds")).unwrap(),
        b"vanilla"
    );

    for ambiguous in [textures.join("PATCH.DDS"), game.join("data")] {
        if ambiguous.ends_with("data") {
            std::fs::create_dir(&ambiguous).unwrap();
        } else {
            std::fs::write(&ambiguous, b"foreign").unwrap();
        }
        let error = deploy_mo2_to_game_tracked(&staging, &game, &package, &inventory_path)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("ambiguous casing"), "{error}");
        assert_eq!(
            std::fs::read(textures.join("patch.dds")).unwrap(),
            b"data/textures/patch.dds"
        );
        if ambiguous.is_dir() {
            std::fs::remove_dir(&ambiguous).unwrap();
        } else {
            assert_eq!(std::fs::read(&ambiguous).unwrap(), b"foreign");
            std::fs::remove_file(&ambiguous).unwrap();
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn tracked_cleanup_does_not_follow_replaced_parent_symlinks() {
    let temp = tempfile::tempdir().unwrap();
    let old = temp.path().join("old");
    let new = temp.path().join("new");
    let game = temp.path().join("game");
    let outside = temp.path().join("outside");
    let inventory = temp.path().join("deployment.json");
    std::fs::create_dir_all(old.join("mods/A/owned")).unwrap();
    std::fs::create_dir_all(new.join("mods/A")).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(old.join("mods/A/owned/file"), b"same bytes").unwrap();
    std::fs::write(outside.join("file"), b"same bytes").unwrap();
    deploy_mo2_to_game_tracked(&old, &game, &test_package('a'), &inventory)
        .await
        .unwrap();
    std::fs::remove_dir_all(game.join("owned")).unwrap();
    std::os::unix::fs::symlink(&outside, game.join("owned")).unwrap();
    deploy_mo2_to_game_tracked(&new, &game, &test_package('b'), &inventory)
        .await
        .unwrap();
    assert_eq!(std::fs::read(outside.join("file")).unwrap(), b"same bytes");
}

#[tokio::test]
async fn profile_redeploy_resolves_active_candidate_instead_of_legacy_staging() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("staging");
    let game = temp.path().join("game");
    let profile = "A Modlist";
    let legacy = root.join(profile);
    let game_id = GameId::from("cyberpunk2077");
    std::fs::create_dir_all(legacy.join("mods/A")).unwrap();
    std::fs::write(legacy.join("mods/A/legacy.txt"), b"legacy").unwrap();
    std::fs::create_dir(&game).unwrap();
    for (key, file) in [('a', "old.txt"), ('b', "current.txt")] {
        let package = test_package(key);
        let candidate = candidate_staging_path(&root, &game_id, profile, &package).unwrap();
        std::fs::create_dir_all(candidate.join("mods/A")).unwrap();
        std::fs::write(candidate.join("mods/A").join(file), [key as u8]).unwrap();
        deployment::set_active_candidate(&legacy, game_id.clone(), Some(&game), package).unwrap();
        let deployed = deploy_mo2_to_game(&legacy, &game, false).await.unwrap();
        assert_eq!(deployed, candidate);
    }
    assert_eq!(std::fs::read(game.join("current.txt")).unwrap(), b"b");
    assert!(!game.join("old.txt").exists());
    assert!(!game.join("legacy.txt").exists());
    assert_eq!(
        std::fs::read(legacy.join("mods/A/legacy.txt")).unwrap(),
        b"legacy"
    );
}

#[tokio::test]
async fn first_deploy_refuses_unowned_collision_and_never_adopts_identical_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let staging = temp.path().join("staging");
    let mods = staging.join("mods/A");
    let game = temp.path().join("game");
    let inventory = temp.path().join("inventory.json");
    std::fs::create_dir_all(&mods).unwrap();
    std::fs::create_dir(&game).unwrap();
    std::fs::write(mods.join("game.ini"), b"staged").unwrap();
    std::fs::write(mods.join("new.txt"), b"new").unwrap();
    std::fs::write(game.join("game.ini"), b"foreign").unwrap();
    let error = deploy_mo2_to_game_tracked(&staging, &game, &test_package('a'), &inventory)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unowned game file game.ini"));
    assert_eq!(std::fs::read(game.join("game.ini")).unwrap(), b"foreign");
    assert!(!game.join("new.txt").exists());
    assert!(!inventory.exists());

    std::fs::write(game.join("game.ini"), b"staged").unwrap();
    for byte in ['a', 'b'] {
        let tracked = deploy_mo2_to_game_tracked(&staging, &game, &test_package(byte), &inventory)
            .await
            .unwrap();
        assert!(!tracked.files.contains_key(Path::new("game.ini")));
        assert!(tracked.files.contains_key(Path::new("new.txt")));
    }
    std::fs::remove_file(mods.join("game.ini")).unwrap();
    deploy_mo2_to_game_tracked(&staging, &game, &test_package('c'), &inventory)
        .await
        .unwrap();
    assert_eq!(std::fs::read(game.join("game.ini")).unwrap(), b"staged");
}

#[tokio::test]
async fn incomplete_enabled_mods_leave_previous_deployment_intact() {
    let tmp = tempfile::tempdir().unwrap();
    let game = tmp.path().join("game");
    let old = tmp.path().join("old");
    let new = tmp.path().join("new");
    let inventory = tmp.path().join("inventory.json");
    std::fs::create_dir_all(old.join("mods/A")).unwrap();
    std::fs::write(old.join("mods/A/old.txt"), b"old").unwrap();
    deploy_mo2_to_game_tracked(&old, &game, &test_package('a'), &inventory)
        .await
        .unwrap();
    let previous = std::fs::read(&inventory).unwrap();
    std::fs::create_dir_all(new.join("mods/Present")).unwrap();
    std::fs::write(new.join("mods/Present/new.txt"), b"new").unwrap();
    std::fs::create_dir_all(new.join("profiles/Default")).unwrap();
    std::fs::write(
        new.join("profiles/Default/modlist.txt"),
        b"+Present\n+Missing\n",
    )
    .unwrap();

    for invalid in [false, true] {
        if invalid {
            std::fs::write(new.join("mods/Missing"), b"not a directory").unwrap();
        }
        let error = deploy_mo2_to_game_tracked(&new, &game, &test_package('b'), &inventory)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("enabled MO2 mod"));
        assert_eq!(std::fs::read(game.join("old.txt")).unwrap(), b"old");
        assert!(!game.join("new.txt").exists());
        assert_eq!(std::fs::read(&inventory).unwrap(), previous);
    }
}

#[tokio::test]
async fn preflight_accepts_active_candidate_without_legacy_mods() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("staging");
    let game = temp.path().join("game");
    let profile = "A Modlist";
    let legacy = root.join(profile);
    let game_id = GameId::from("cyberpunk2077");
    std::fs::create_dir_all(&game).unwrap();
    let package = test_package('a');
    let candidate = candidate_staging_path(&root, &game_id, profile, &package).unwrap();
    std::fs::create_dir_all(candidate.join("mods/A")).unwrap();
    assert!(!has_deployable_wabbajack_staging(&legacy, &game).unwrap());
    deployment::set_active_candidate(&legacy, game_id, Some(&game), package).unwrap();
    assert!(has_deployable_wabbajack_staging(&legacy, &game).unwrap());
}

#[tokio::test]
async fn redeploy_without_candidate_or_legacy_mods_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let staging = tmp.path().join("never-installed");
    let game = tmp.path().join("game");
    let error = deploy_mo2_to_game(&staging, &game, false)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("no Wabbajack candidate or legacy mods directory")
    );
    assert!(!game.exists());
}

use std::io::Write as _;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use xxhash_rust::xxh64::xxh64;

use super::*;

fn write_package(path: &Path, name: &str, author: &str, archives: &[Value]) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    zip.start_file("modlist", zip::write::SimpleFileOptions::default())
        .unwrap();
    serde_json::to_writer(&mut zip, &json!({
        "Name": name, "GameType": "Cyberpunk2077", "Version": "0.96", "Author": author,
        "Description": "An example list", "Readme": "https://example.test/guide",
        "GameVersion": "2.3", "Website": "https://www.nexusmods.com/cyberpunk2077/collections/abc",
        "Archives": archives,
    })).unwrap();
    zip.flush().unwrap();
    zip.finish().unwrap();
}

fn profile(path: &Path) -> WabbajackInstalledProfile {
    let pkg = modde_core::manifest::wabbajack::compute_package_digests(path).unwrap();
    WabbajackInstalledProfile {
        profile_name: "Modded Night City".into(),
        game_id: GameId::from(normalized_game_key("Cyberpunk2077")),
        manifest_hash: pkg.manifest_id,
        cached_package: Some(path.to_owned()),
        staging_path: None,
        installed_game_version: Some("2.2".into()),
        machine_id: None,
        download_url: None,
    }
}

fn gallery_list_fixture(machine: &str, title: &str, hash: Option<u64>) -> GalleryEntry {
    let hash = hash.map(|hash| STANDARD.encode(hash.to_le_bytes()));
    let fixture = json!([{
        "title": title, "author": "Maker", "game": "cyberpunk2077", "version": "0.96",
        "links": {
            "machineURL": machine, "readme": "https://example.test/updated-guide",
            "download": format!("https://example.test/{machine}.wabbajack"),
        },
        "download_metadata": {"Size": 42, "SizeOfArchives": 900, "SizeOfInstalledFiles": 1200, "Hash": hash},
    }]);
    super::super::catalog::parse_gallery_repository(Some("repo"), &fixture.to_string())
        .unwrap()
        .remove(0)
}

#[tokio::test]
async fn retired_list_reports_alternatives_without_crossing_lineage() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("3077_v2.wabbajack");
    write_package(&path, "3077 v2", "Maker", &[]);
    let mut profile = profile(&path);
    profile.machine_id = Some("3077_v2".into());
    let mut unlisted = gallery_list_fixture("3077_v2", "3077 v2", None);
    unlisted.listed = false;
    let mut down = gallery_list_fixture("down", "Offline", None);
    down.entry.force_down = true;
    let active = gallery_list_fixture("project", "PROJECT 2077", Some(10));
    let report = compare_gallery(
        &profile,
        installed_package(&profile).await.unwrap(),
        &[unlisted, down, active],
    );
    assert_eq!(report.status, WabbajackUpdateStatus::NotInGallery);
    assert!(report.same_lineage.is_none());
    let [alternative] = &report.alternatives[..] else {
        panic!("expected one active alternative");
    };
    assert_eq!(alternative.machine_id.as_deref(), Some("project"));
    assert_eq!(alternative.download_size, Some(900));
    assert_eq!(alternative.install_size, Some(1200));
    let installed = report.installed.unwrap();
    assert_eq!(installed.version, "0.96");
    assert_eq!(
        installed.readme.as_deref(),
        Some("https://example.test/guide")
    );
    assert_eq!(
        installed.nexus_collection_url.as_deref(),
        Some("https://www.nexusmods.com/cyberpunk2077/collections/abc")
    );
}

#[tokio::test]
async fn detects_same_version_republish_with_exact_lineage() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("installed.wabbajack");
    write_package(&path, "Local-List", "MAKER", &[]);
    let mut profile = profile(&path);
    let reference = gallery_list_fixture(
        "local",
        "local list",
        Some(xxh64(&std::fs::read(&path).unwrap(), 0)),
    );
    let legacy = compare_gallery(
        &profile,
        installed_package(&profile).await.unwrap(),
        &[reference],
    );
    assert_eq!(legacy.status, WabbajackUpdateStatus::Unknown);
    assert!(legacy.warnings.iter().any(|message| {
        message.contains("legacy manifest IDs cannot distinguish same-version republishes")
    }));

    profile.staging_path = Some(temp.path().join("stage"));
    let receipt = temp.path().join("stage/_state/wabbajack-package.json");
    let digests = modde_core::manifest::wabbajack::compute_package_digests(&path).unwrap();
    modde_core::library::atomic_json(&receipt, &digests).unwrap();
    let hash = xxh64(&std::fs::read(&path).unwrap(), 0);
    let mut row = gallery_list_fixture("local", "local list", Some(hash ^ 1));
    for (expected, expected_hash) in [
        (WabbajackUpdateStatus::UpdateAvailable, hash ^ 1),
        (WabbajackUpdateStatus::UpToDate, hash),
    ] {
        row.package_hash = Some(expected_hash);
        let report = compare_gallery(
            &profile,
            installed_package(&profile).await.unwrap(),
            std::slice::from_ref(&row),
        );
        assert_eq!(report.status, expected);
        assert_eq!(report.same_lineage.unwrap().title, "local list");
    }
    profile.machine_id = Some("repo/local".into());
    profile.download_url = Some("https://example.test/old.wabbajack".into());
    row.entry.title = "Renamed list".into();
    let report = compare_gallery(&profile, installed_package(&profile).await.unwrap(), &[row]);
    assert_eq!(report.status, WabbajackUpdateStatus::UpdateAvailable);
}

fn archive(name: &str, data: &[u8]) -> Value {
    json!({
        "Name": name, "Size": data.len(), "Hash": STANDARD.encode(xxh64(data, 0).to_le_bytes()),
        "State": {"$type": "ManualDownloader, Wabbajack.Lib", "Url": "https://example.test/file", "Prompt": "Download this"},
    })
}

#[tokio::test]
async fn plans_isolated_candidate_with_verified_reuse_and_omission_impact() {
    let temp = tempfile::tempdir().unwrap();
    let old = temp.path().join("old.wabbajack");
    let new = temp.path().join("new.wabbajack");
    write_package(
        &old,
        "List",
        "Maker",
        &[
            archive("same.zip", b"reused"),
            archive("old.zip", b"remove"),
        ],
    );
    write_package(
        &new,
        "List",
        "New author",
        &[
            archive("renamed.zip", b"reused"),
            archive("new.zip", b"wanted"),
        ],
    );
    let mut options = WabbajackUpdatePlanOptions::new(WabbajackUpdateTarget::Local(new));
    options.staging_root = temp.path().join("staging");
    options.store_dir = temp.path().join("store");
    options.nexus_credentials_available = Some(false);
    let game_dir = temp.path().join("game");
    options.game_dir = Some(game_dir.clone());
    std::fs::create_dir(&game_dir).unwrap();
    std::fs::write(game_dir.join("OptiScaler.dll"), b"not owned").unwrap();
    std::fs::create_dir(&options.store_dir).unwrap();
    std::fs::write(
        archive_path(&options.store_dir, &xxh64(b"reused", 0)),
        b"reused",
    )
    .unwrap();
    std::fs::write(
        archive_path(&options.store_dir, &xxh64(b"wanted", 0)),
        b"broken",
    )
    .unwrap();
    let mut profile = profile(&old);
    let old_digests = modde_core::manifest::wabbajack::compute_package_digests(&old).unwrap();
    let old_stage = candidate_staging_path(
        &options.staging_root,
        &profile.game_id,
        &profile.profile_name,
        &old_digests,
    )
    .unwrap();
    let sentinels = old_stage.join("_state/archive-batches");
    std::fs::create_dir_all(&sentinels).unwrap();
    std::fs::write(sentinels.join("old.json"), b"{}").unwrap();
    profile.staging_path = Some(old_stage.clone());

    let plan = plan_wabbajack_update(&reqwest::Client::new(), &profile, options)
        .await
        .unwrap();
    assert_eq!(plan.package.manifest_id, old_digests.manifest_id);
    assert_ne!(plan.candidate_staging, old_stage);
    assert_eq!(plan.readiness.staging.archive_batch_sentinels, 0);
    assert!(sentinels.join("old.json").is_file());
    assert_eq!(plan.reused_archives, 1);
    assert_eq!(plan.readiness.store_present, 1);
    assert_eq!(plan.readiness.manual_downloads[0].name, "new.zip");
    assert_eq!(plan.omission_impact.missing_archives[0].name, "new.zip");
    let changes = plan.archive_changes.unwrap();
    assert_eq!(changes.added[0].name, "new.zip");
    assert_eq!(changes.removed[0].name, "old.zip");
    assert_eq!(changes.unchanged[0].name, "renamed.zip");
    for warning in [
        "lineage changed",
        "installed game version is 2.2",
        "1 unowned",
        "hash mismatch",
    ] {
        assert!(
            plan.warnings
                .iter()
                .any(|message| message.contains(warning)),
            "missing warning: {warning}"
        );
    }
}

#[tokio::test]
async fn install_rejects_local_file_replaced_after_plan() {
    use super::super::runner::{WabbajackInstallOptions, install_wabbajack};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("candidate.wabbajack");
    write_package(&path, "List", "Maker", &[]);
    let mut profile = profile(&path);
    profile.manifest_hash.clear();
    profile.cached_package = None;
    let client = reqwest::Client::new();
    let plan = plan_wabbajack_update(
        &client,
        &profile,
        WabbajackUpdatePlanOptions {
            target: WabbajackUpdateTarget::Local(path.clone()),
            game_dir: None,
            store_dir: temp.path().join("store"),
            staging_root: temp.path().join("staging"),
            nexus_credentials_available: Some(false),
        },
    )
    .await
    .unwrap();
    write_package(&path, "List", "Different author", &[]);
    let error = install_wabbajack(
        WabbajackInstallOptions {
            db: None,
            path: plan.package_path,
            expected_package_sha256: Some(plan.package.package_sha256),
            profile_name: Some(profile.profile_name),
            game_dir: None,
            force: false,
            no_deploy: true,
            safety: Default::default(),
            diagnostics: None,
            archive_retention: Default::default(),
            missing_archive_policy: Default::default(),
        },
        None,
    )
    .await
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("SHA-256 does not match the approved plan")
    );
}

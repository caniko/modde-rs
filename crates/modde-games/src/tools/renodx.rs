//! The snapshot index supplies compatibility data. Only pins in modde can
//! authorize a game-specific `RenoDX` snapshot.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::Client;
use serde::Deserialize;

use super::ToolReleaseAsset;

const SNAPSHOT: &str = "https://api.github.com/repos/clshortfuse/renodx/releases/tags/snapshot";
const ASSETS: &str = "https://github.com/clshortfuse/renodx/releases/download/snapshot/";
const MAX_ADDON: u64 = 128 * 1024 * 1024;

#[derive(Deserialize)]
struct Release {
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Asset {
    fn sha256(&self) -> Result<&str> {
        self.digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .filter(|s| is_sha256(s))
            .context("RenoDX release asset has no SHA-256 digest")
    }

    fn trusted_digest(&self, app: &str) -> Result<&'static str> {
        verify_pin(app, &self.name, self.sha256()?)
    }

    async fn fetch(&self, client: &Client, limit: u64, expected: &str) -> Result<Vec<u8>> {
        ensure!(
            self.size > 0 && self.size <= limit,
            "invalid RenoDX asset size"
        );
        let mut response = client
            .get(format!("{ASSETS}{}", self.name))
            .send()
            .await?
            .error_for_status()?;
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                (data.len() + chunk.len()) as u64 <= self.size,
                "oversized RenoDX response"
            );
            data.extend_from_slice(&chunk);
        }
        ensure!(
            data.len() as u64 == self.size && modde_core::hash::sha256_hex(&data) == expected,
            "RenoDX snapshot changed or checksum mismatch: {}",
            self.name
        );
        Ok(data)
    }
}

fn architecture(name: &str) -> Option<&'static str> {
    if !name.starts_with("renodx-")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_+.".contains(&b))
    {
        return None;
    }
    if name.ends_with(".addon64") {
        Some("64")
    } else if name.ends_with(".addon32") {
        Some("32")
    } else {
        None
    }
}

/// Both selection and deployment must check the actual managed build variant.
pub fn check_support(config: &super::ToolConfig) -> Result<()> {
    ensure!(
        super::reshade::supports_renodx(config),
        "RenoDX requires ReShade 6.8.0 or later with full add-on support"
    );
    Ok(())
}

/// Refuse mislabeled add-ons before they enter the managed file set.
pub fn validate(path: &Path, arch: &str) -> Result<()> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("invalid RenoDX filename")?;
    ensure!(
        architecture(name) == Some(arch),
        "expected renodx-*.addon{arch}"
    );
    check_machine(path, arch)
}

pub(super) fn check_machine(path: &Path, arch: &str) -> Result<()> {
    let mut file = File::open(path)?;
    ensure!(
        file.metadata()?.len() <= MAX_ADDON,
        "oversized RenoDX add-on"
    );
    let (machine, dll) = pe_machine(&mut file)?;
    ensure!(
        dll && matches!((arch, machine), ("64", 0x8664) | ("32", 0x14c)),
        "invalid or mismatched {arch}-bit DLL: {}",
        path.display()
    );
    Ok(())
}

pub(super) fn pe_machine(file: &mut File) -> Result<(u16, bool)> {
    let mut dos = [0; 64];
    file.read_exact(&mut dos)?;
    ensure!(dos.starts_with(b"MZ"), "not a Windows binary");
    let offset = u32::from_le_bytes(dos[60..].try_into()?);
    file.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut header = [0; 24];
    file.read_exact(&mut header)?;
    ensure!(header.starts_with(b"PE\0\0"), "invalid PE signature");
    Ok((
        u16::from_le_bytes([header[4], header[5]]),
        header[23] & 0x20 != 0,
    ))
}

fn matching_names(index: &[u8], app: &str, automatic: bool) -> Result<BTreeSet<String>> {
    let index: serde_json::Value = serde_json::from_slice(index)?;
    let games = index["games"]
        .as_array()
        .context("missing RenoDX games index")?;
    let mut names = BTreeSet::new();
    let numeric_app = app.parse::<u64>().ok();
    for game in games {
        let id = &game["steam_appid"];
        if id.as_str() != Some(app) && numeric_app.is_none_or(|app| id.as_u64() != Some(app)) {
            continue;
        }
        for entry in game["mods"].as_array().context("missing RenoDX mods")? {
            if entry["compatibility"] == "unsupported" {
                continue;
            }
            if automatic
                && (entry["category"] != "game"
                    || entry["status"] != "stable"
                    || !matches!(entry["compatibility"].as_str(), Some("working" | "unknown")))
            {
                continue;
            }
            for artifact in entry["artifacts"].as_array().into_iter().flatten() {
                if let Some(name) = artifact["name"]
                    .as_str()
                    .filter(|n| architecture(n).is_some())
                {
                    names.insert(name.to_owned());
                }
            }
        }
    }
    Ok(names)
}

async fn catalog(app: &str, automatic: bool) -> Result<(Client, Vec<Asset>)> {
    let client = Client::builder()
        .user_agent("modde")
        .https_only(true)
        .timeout(Duration::from_secs(60))
        .build()?;
    let release: Release = super::release::github_json(&client, SNAPSHOT).await?;
    let index = release
        .assets
        .iter()
        .find(|a| a.name == "games-index.json")
        .context("RenoDX snapshot has no games index")?;
    let names = matching_names(
        &index
            .fetch(&client, 8 * 1024 * 1024, index.sha256()?)
            .await?,
        app,
        automatic,
    )?;
    let assets = release
        .assets
        .into_iter()
        .filter(|a| names.contains(&a.name))
        .collect();
    Ok((client, assets))
}

/// Return only pinned snapshot artifacts associated with this game.
pub async fn list(app: &str) -> Result<Vec<ToolReleaseAsset>> {
    let (_, assets) = catalog(app, false).await?;
    Ok(assets
        .into_iter()
        .filter(|asset| asset.trusted_digest(app).is_ok())
        .map(|a| ToolReleaseAsset {
            download_url: format!("{ASSETS}{}", a.name),
            name: a.name,
            size: a.size,
        })
        .collect())
}

/// Forget a prior automatic selection without clearing a manually chosen path.
pub fn clear_automatic(settings: &mut serde_json::Value) {
    if let Some(map) = settings.as_object_mut()
        && let Some(previous) = map.remove("_auto_renodx")
        && map.get("renodx_addon") == Some(&previous)
    {
        map.remove("renodx_addon");
    }
}

/// One verified catalog selection, shared by preview and download.
pub struct Selection {
    client: Client,
    asset: Asset,
    digest: &'static str,
}

impl Selection {
    fn new(client: Client, app: &str, asset: Asset) -> Result<Self> {
        let digest = asset.trusted_digest(app)?;
        Ok(Self {
            client,
            asset,
            digest,
        })
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.asset.name
    }

    pub async fn download(self, arch: &str) -> Result<PathBuf> {
        ensure!(
            architecture(&self.asset.name) == Some(arch),
            "RenoDX architecture mismatch"
        );
        let dir = modde_core::paths::modde_data_dir()
            .join(CACHE)
            .join(self.digest);
        let dest = dir.join(&self.asset.name);
        if dest.is_file() && super::graphics::hash(&dest)? == self.digest {
            validate(&dest, arch)?;
            return Ok(dest);
        }
        let content = self
            .asset
            .fetch(&self.client, MAX_ADDON, self.digest)
            .await?;
        fs::create_dir_all(&dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        tmp.write_all(&content)?;
        check_machine(tmp.path(), arch)?;
        tmp.persist(&dest)?;
        Ok(dest)
    }
}

// The registry includes multiplayer and user-defined games. A Steam ID alone
// does not establish that it is safe to deploy the full add-on build.
pub(super) fn single_player_app(game: &str) -> Option<&'static str> {
    match game {
        "cyberpunk2077"
        | "witcher3"
        | "starfield"
        | "fallout4"
        | "skyrim-se"
        | "fallout-new-vegas"
        | "oblivion"
        | "oblivion-remastered"
        | "stellar-blade" => crate::registry::resolve_game(game)?.launcher.steam_app_id,
        _ => None,
    }
}

fn unique_asset(assets: Vec<Asset>, arch: &str) -> Option<Asset> {
    let mut matched = assets
        .into_iter()
        .filter(|a| architecture(&a.name) == Some(arch));
    let first = matched.next()?;
    matched.next().is_none().then_some(first)
}

// Stable, unique single-player matches from the 2026-11-12 snapshot. Review
// the actual binaries before updating these pins in a signed source change.
fn pinned_digest(app: &str, name: &str) -> Result<&'static str> {
    Ok(match (app, name) {
        ("1091500", "renodx-cp2077.addon64") => {
            "09083ee4f4f5e5b1320c04a04acd4f277be409ac403c76dbfd527b38d38cde5c"
        }
        ("292030", "renodx-thewitcher3.addon64") => {
            "8d5f869814fe279c25e899d5d2c49933c265e9828393ecf1e9fa1569410b7a61"
        }
        ("377160", "renodx-fallout4.addon64") => {
            "18ab4c2b8fc987c5b47fe83a852b24c41f66577e81d922bae208034c04d954ce"
        }
        ("1716740", "renodx-starfield.addon64") => {
            "2c92fb38cc583295def8c2deba58b235e1650a32085ee4a0e99cf1b4312c4281"
        }
        _ => anyhow::bail!("No trusted RenoDX build for Steam app {app}: {name}"),
    })
}

fn verify_pin(app: &str, name: &str, digest: &str) -> Result<&'static str> {
    let expected = pinned_digest(app, name)?;
    ensure!(
        digest == expected,
        "RenoDX SHA-256 mismatch for {name}; update modde before upgrading"
    );
    Ok(expected)
}

const CACHE: &str = "tools/renodx";

pub(super) fn snapshot_path(config: &super::ToolConfig) -> Option<&Path> {
    let selected = config.get_str("renodx_addon").filter(|p| !p.is_empty())?;
    let path = Path::new(selected);
    // Explicit downloads clear the automatic flag. Recognize their cache layout
    // even for selections saved before a change of data directory.
    if config.get_str("_auto_renodx") == Some(selected) {
        return Some(path);
    }
    let dir = path.parent()?;
    (dir.parent()?.ends_with(CACHE) && is_sha256(dir.file_name()?.to_str()?)).then_some(path)
}

pub(super) fn verify_snapshot_file(
    game: Option<&str>,
    config: &super::ToolConfig,
    path: &Path,
    digest: &str,
) -> Result<()> {
    let Some(snapshot) = snapshot_path(config) else {
        return Ok(());
    };
    if path.file_name() != snapshot.file_name() {
        return Ok(());
    }
    let app = game
        .and_then(single_player_app)
        .context("No verified game for RenoDX snapshot")?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("invalid RenoDX filename")?;
    verify_pin(app, name, digest)?;
    Ok(())
}

/// Only automatically select a unique, stable, game-specific single-player add-on.
pub async fn automatic(game: &str, arch: &str) -> Result<Option<Selection>> {
    let Some(app) = single_player_app(game) else {
        return Ok(None);
    };
    let (client, assets) = catalog(app, true).await?;
    let Some(asset) = unique_asset(assets, arch) else {
        return Ok(None);
    };
    Selection::new(client, app, asset).map(Some)
}

/// Cache one explicitly selected, verified snapshot. Never run the downloaded code.
pub async fn download(app: &str, name: &str, arch: &str) -> Result<PathBuf> {
    ensure!(
        architecture(name) == Some(arch),
        "expected renodx-*.addon{arch}"
    );
    pinned_digest(app, name)?;
    let (client, assets) = catalog(app, false).await?;
    let asset = assets
        .into_iter()
        .find(|a| a.name == name)
        .context("no matching RenoDX snapshot for this game")?;
    Selection::new(client, app, asset)?.download(arch).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_excludes_other_games_unsupported_and_non_addons() {
        let data = br#"{"games":[{"steam_appid":1091500,"mods":[{"artifacts":[{"name":"renodx-cp2077.addon64"},{"name":"renodx-../test.addon64"}]},{"compatibility":"unsupported","artifacts":[{"name":"renodx-old.addon64"}]}]},{"steam_appid":377160,"mods":[{"artifacts":[{"name":"renodx-fallout4.addon64"}]}]}]}"#;
        assert_eq!(
            super::matching_names(data, "1091500", false)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            ["renodx-cp2077.addon64"]
        );
    }

    #[test]
    fn switching_to_sdr_preserves_manual_addons() {
        for path in ["auto", "manual"] {
            let mut settings = serde_json::json!({"_auto_renodx":"auto", "renodx_addon":path});
            super::clear_automatic(&mut settings);
            assert_eq!(
                settings.get("renodx_addon").and_then(|v| v.as_str()),
                (path == "manual").then_some(path)
            );
            assert!(settings.get("_auto_renodx").is_none());
        }
    }

    #[test]
    fn snapshot_cannot_authorize_a_replacement_or_cross_game_addon() {
        let name = "renodx-cp2077.addon64";
        let replacement = modde_core::hash::sha256_hex(b"new snapshot bytes");
        let asset = super::Asset {
            name: name.into(),
            size: 18,
            digest: Some(format!("sha256:{replacement}")),
        };
        assert!(asset.trusted_digest("1091500").is_err());
        let trusted = super::pinned_digest("1091500", name).unwrap();
        assert!(super::verify_pin("292030", name, trusted).is_err());
        assert!(super::verify_pin("1091500", "renodx-cp2077.addon32", trusted).is_err());
    }

    #[test]
    fn automatic_selection_requires_a_unique_stable_single_player_match() {
        let data = br#"{"games":[{"steam_appid":1091500,"mods":[
            {"category":"game","status":"stable","compatibility":"unknown","artifacts":[{"name":"renodx-cp2077.addon64"}]},
            {"category":"game","status":"beta","compatibility":"working","artifacts":[{"name":"renodx-beta.addon64"}]},
            {"category":"game","status":"stable","compatibility":"in-progress","artifacts":[{"name":"renodx-wip.addon64"}]}
        ]}]}"#;
        let names = super::matching_names(data, "1091500", true).unwrap();
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            ["renodx-cp2077.addon64"]
        );
        assert!(super::single_player_app("fallout76").is_none());
        let asset = |name: &str| super::Asset {
            name: name.into(),
            size: 1,
            digest: None,
        };
        assert!(super::unique_asset(vec![asset("renodx-x.addon32")], "64").is_none());
        assert!(
            super::unique_asset(
                vec![asset("renodx-x.addon64"), asset("renodx-y.addon64")],
                "64"
            )
            .is_none()
        );
        let selected = super::unique_asset(
            vec![asset("renodx-x.addon32"), asset("renodx-y.addon64")],
            "64",
        )
        .unwrap();
        assert_eq!(selected.name, "renodx-y.addon64");
    }
}

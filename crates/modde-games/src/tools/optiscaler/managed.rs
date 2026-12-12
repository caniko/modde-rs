//! Automatic maintenance trusts pins shipped with modde, never GitHub release metadata.
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::json;

use super::{
    OPTIPATCHER_ASSET, OPTISCALER_SOURCE_OFFICIAL, ToolConfig, cached_optipatcher_dir,
    cached_release_dir, extract_optiscaler_archive_flat, proxy_name, releases, resolve_source_dir,
};
use crate::tools::graphics::hash;

// https://github.com/optiscaler/OptiScaler/releases/tag/v0.9.5
// Verify the SignPath-signed proxy and derive the payload pins from the same archive.
const TAG: &str = "official:v0.9.5";
const ARCHIVE: &str = "Optiscaler_0.9.5-final.20261116.7z";
const ARCHIVE_HASH: &str = "77e3ed76bed04e1fb32bacb5a72799ff172f3da22ed5231c0cf3e84fe6761662";
const PROXY: &str = "e2300905b2b7e6e14c8c4b02c0c555c4582fafc92a2e36e117ce027b7e259d59";
const TEMPLATE: &str = "4f3314dc1fc4ecad800b2ce99c2adf972eda3954504dc3a273487ddaab75924d";
// OptiPatcher's rolling asset is separate and can change without a tag change.
const PATCHER: &str = "8b0898b3bf9df26e2267d8ce32f8a6191271124944247c51013cdc0fe531bf00";

fn selection(config: &ToolConfig) -> Result<()> {
    ensure!(
        config.get_str("source_mode") == Some(OPTISCALER_SOURCE_OFFICIAL)
            && config.get_str("release_tag") == Some(TAG)
            && matches!(config.get_str("release_asset"), None | Some("" | ARCHIVE)),
        "No trusted OptiScaler hashes for this selection; update modde or choose a manual build"
    );
    Ok(())
}

fn verify(path: &Path, expected: &str) -> Result<()> {
    ensure!(
        hash(path)? == expected,
        "SHA-256 mismatch for {}",
        path.display()
    );
    Ok(())
}

pub(super) fn patcher_path() -> PathBuf {
    cached_optipatcher_dir()
        .join(PATCHER)
        .join(OPTIPATCHER_ASSET)
}

fn publish(stage: tempfile::TempDir, dest: &Path) -> Result<()> {
    let archive = stage.path().join(ARCHIVE);
    verify(&archive, ARCHIVE_HASH)?;
    extract_optiscaler_archive_flat(&archive, stage.path())?;
    fs::rename(stage.path(), dest)?;
    Ok(())
}

pub(in crate::tools) async fn prepare(config: &mut ToolConfig) -> Result<()> {
    selection(config)?;
    if resolve_source_dir(config).is_none() {
        let dest = cached_release_dir(TAG);
        let parent = dest.parent().context("missing OptiScaler cache parent")?;
        fs::create_dir_all(parent)?;
        let stage = tempfile::tempdir_in(parent)?;
        let archive = stage.path().join(ARCHIVE);
        let url =
            format!("https://github.com/optiscaler/OptiScaler/releases/download/v0.9.5/{ARCHIVE}");
        releases::download(&url, &archive, 70_418_897).await?;
        tokio::task::spawn_blocking(move || publish(stage, &dest)).await??;
    }
    if config.get_bool("enable_optipatcher") {
        let dest = patcher_path();
        if dest.try_exists()? {
            verify(&dest, PATCHER)?;
        } else {
            let parent = dest.parent().context("missing OptiPatcher cache parent")?;
            fs::create_dir_all(parent)?;
            let file = tempfile::NamedTempFile::new_in(parent)?;
            let url = "https://github.com/optiscaler/OptiPatcher/releases/download/rolling/OptiPatcher.asi";
            releases::download(url, file.path(), 123_904).await?;
            verify(file.path(), PATCHER)?;
            file.persist(&dest)?;
        }
    }
    config.set("release_asset", json!(ARCHIVE));
    config.set("_auto_release", json!(TAG));
    Ok(())
}

pub(super) fn verify_source(config: &ToolConfig, source: &Path) -> Result<()> {
    selection(config)?;
    verify(&source.join("OptiScaler.dll"), PROXY)?;
    verify(&source.join("OptiScaler.ini"), TEMPLATE)
}

// The transaction hashes the exact staged bytes. Apply the same allowlist to
// earlier receipts before launch can restore a missing file from backup.
pub(in crate::tools) fn verify_file(config: &ToolConfig, path: &Path, digest: &str) -> Result<()> {
    selection(config)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid OptiScaler filename")?;
    let expected = match name {
        name if name.eq_ignore_ascii_case(proxy_name(config)?) => PROXY,
        // Generated from the authenticated template and installation settings.
        "OptiScaler.ini" => return Ok(()),
        OPTIPATCHER_ASSET if config.get_bool("enable_optipatcher") => PATCHER,
        "D3D12Core.dll" => "07d286c306f8117321422affd9e6388c12d0fb4be1c7fc689d9e899324feeb24",
        "amd_fidelityfx_dx12.dll" => {
            "e2191d3c0828be45eb8affd4e3ec0378f2293adc345b772a7170edcf3b021ecb"
        }
        "amd_fidelityfx_framegeneration_dx12.dll" => {
            "e6843252f58b0341a0d80f6a20bc0d840643ee95bc48c22cac08745344577bb6"
        }
        "amd_fidelityfx_framegeneration_vk.dll" => {
            "d002dabff8c5e71eaa715fc99438cd4dc81230262a7897b16bc402efec3498b4"
        }
        "amd_fidelityfx_upscaler_dx12.dll" => {
            "aad4fccccb29084a655f9a4f9f613bd22c8c03fb4a0f8840148cc6543b4ccace"
        }
        "amd_fidelityfx_upscaler_vk.dll" => {
            "4a7e895af6e0b615d40a84d59eb8c2b1054ad91cdd0c739567940270d51bdab7"
        }
        "amd_fidelityfx_vk.dll" => {
            "38a56a01fb3565c0757d9f5c1e4e69de4b65e5f2e5769b323b200dc1f142bab9"
        }
        "dlssg_to_fsr3_amd_is_better.dll" => {
            "806020c0444f7841a3a9f661295c16fc482e981e0666d0b9624bf6ccd19c4b5e"
        }
        "fakenvapi.dll" => "373e73dc06e2d66e90083fde3bc99ef5c1ed0bef98d1f7eda56c8b073269c3f1",
        "libxell.dll" => "d2030dcd694fda8f2ec7e044b13e6db8f0b56d4ba9113a5efad334e3f3ded8c7",
        "libxess.dll" => "251659dd84a3e84de67c886a4186e01f3eca49b00641906fe38bb6b807e5d5b7",
        "libxess_dx11.dll" => "c7cfe86f0c9d94e4fb3696d3cd5035e2bbb6a8b1b0572f8b7395a4cdfd0c625e",
        "libxess_fg.dll" => "ec5e0c65e075570c6ede72618bb666d0be0c2e10b2ea9762c0fe8cb8e375ab27",
        _ => anyhow::bail!("unrecognized OptiScaler payload: {name}"),
    };
    ensure!(digest == expected, "OptiScaler SHA-256 mismatch for {name}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn altered_archive_is_rejected_before_extraction_or_cache_publication() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("release");
        let stage = tempfile::tempdir_in(root.path()).unwrap();
        fs::write(stage.path().join(ARCHIVE), b"replacement").unwrap();
        let error = publish(stage, &dest).unwrap_err();
        assert!(error.to_string().contains("SHA-256 mismatch"));
        assert!(!dest.exists());
    }

    #[test]
    fn managed_payloads_are_bound_to_selection_and_role() {
        let mut config = ToolConfig::new("optiscaler");
        config.set("source_mode", json!(OPTISCALER_SOURCE_OFFICIAL));
        config.set("release_tag", json!(TAG));
        config.set("enable_optipatcher", json!(true));
        let proxy = Path::new("bin/x64/DXGI.dll");
        verify_file(&config, proxy, PROXY).unwrap();
        assert!(verify_file(&config, proxy, PATCHER).is_err());
        for path in ["plugins/OptiPatcher.asi", "fakenvapi.dll", "extra.dll"] {
            assert!(verify_file(&config, Path::new(path), PROXY).is_err());
        }
        config.set("release_asset", json!("other.7z"));
        assert!(verify_file(&config, proxy, PROXY).is_err());
        config.set("release_asset", json!(ARCHIVE));
        config.set("release_tag", json!("official:latest"));
        assert!(verify_file(&config, proxy, PROXY).is_err());
    }
}

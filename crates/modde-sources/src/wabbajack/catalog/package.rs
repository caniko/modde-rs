use std::io::{BufReader, Read as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use reqwest::{Client, Response, StatusCode, Url};
use tokio::io::AsyncWriteExt as _;

use super::authored::{
    authored_files_download_target, download_authored_wabbajack_file, sanitize_file_name,
};

pub async fn download_wabbajack_file(
    client: &Client,
    url: &str,
    output_dir: &Path,
) -> Result<PathBuf> {
    download_wabbajack_file_verified(client, url, output_dir, None).await
}

/// Download a ZIP package. Never publish an incomplete or hash-mismatched file.
pub async fn download_wabbajack_file_verified(
    client: &Client,
    url: &str,
    output_dir: &Path,
    expected_hash: Option<u64>,
) -> Result<PathBuf> {
    let url = Url::parse(url).context("invalid Wabbajack download URL")?;
    tokio::fs::create_dir_all(output_dir).await?;
    let authored = authored_files_download_target(url.as_str());
    let cdn = url.host_str() == Some("authored-files.wabbajack.org");
    download_package(client, url, output_dir, expected_hash, cdn, authored).await
}

pub(super) async fn download_package(
    client: &Client,
    url: Url,
    output_dir: &Path,
    expected_hash: Option<u64>,
    cdn: bool,
    authored: Option<(String, String)>,
) -> Result<PathBuf> {
    // The metadata-page downloader has its own resumable writes. Keep those
    // private here until the resulting package has also passed ZIP validation.
    let scratch = tempfile::tempdir_in(output_dir)?;
    let mut path = scratch.path().join("package");
    let mut name = authored.as_ref().map_or_else(
        || {
            url.path_segments()
                .and_then(Iterator::last)
                .unwrap_or_default()
        },
        |(_, name)| name,
    );
    if authored.is_none() || cdn {
        let response = client.get(url.clone()).send().await?;
        let mut file = tokio::fs::File::create(&path).await?;
        let direct = if cdn && response.status() == StatusCode::NOT_FOUND {
            false
        } else {
            copy_zip_response(response.error_for_status()?, &mut file).await?
        };
        let written = direct
            || (cdn && copy_cdn_parts(client, url.clone(), &mut file, expected_hash).await?);
        file.flush().await?;
        drop(file);
        if !written {
            ensure!(authored.is_some(), "Wabbajack download is not a ZIP: {url}");
            path =
                download_metadata_package(client, authored.as_ref(), scratch.path(), expected_hash)
                    .await?;
            name = package_filename(&path)?;
        }
    } else {
        path = download_metadata_package(client, authored.as_ref(), scratch.path(), expected_hash)
            .await?;
        name = package_filename(&path)?;
    }

    let file = std::fs::File::open(&path)?;
    let mut reader = BufReader::new(file);
    let mut magic = [0; 4];
    reader
        .read_exact(&mut magic)
        .context("truncated Wabbajack package")?;
    ensure!(
        &magic == b"PK\x03\x04",
        "Wabbajack download is not a ZIP: {url}"
    );
    zip::ZipArchive::new(reader).context("invalid or incomplete Wabbajack ZIP")?;
    if let Some(expected) = expected_hash {
        modde_core::hash::verify_xxh64(&path, expected).await?;
    }

    let name = sanitize_file_name(name);
    let name = if name.is_empty() || name == "." || name == ".." {
        "modlist.wabbajack"
    } else {
        &name
    };
    let dest = output_dir.join(name);
    tokio::fs::rename(&path, &dest).await?;
    Ok(dest)
}

fn package_filename(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .context("invalid Wabbajack package filename")
}

async fn download_metadata_package(
    client: &Client,
    authored: Option<&(String, String)>,
    output_dir: &Path,
    expected_hash: Option<u64>,
) -> Result<PathBuf> {
    let (base, name) = authored.context("missing Wabbajack authored-files metadata URL")?;
    let hash =
        expected_hash.context("multipart Wabbajack downloads require an expected XXH64 hash")?;
    download_authored_wabbajack_file(client, name, base, output_dir, hash).await
}

async fn copy_zip_response(mut response: Response, file: &mut tokio::fs::File) -> Result<bool> {
    let mut prefix = [0; 4];
    let mut len = 0;
    while let Some(chunk) = response.chunk().await? {
        let take = (prefix.len() - len).min(chunk.len());
        prefix[len..len + take].copy_from_slice(&chunk[..take]);
        len += take;
        if len == prefix.len() {
            if &prefix != b"PK\x03\x04" {
                return Ok(false);
            }
            file.write_all(&prefix).await?;
            file.write_all(&chunk[take..]).await?;
            copy_body(response, file).await?;
            return Ok(true);
        }
    }
    Ok(false)
}

async fn copy_cdn_parts(
    client: &Client,
    url: Url,
    file: &mut tokio::fs::File,
    expected_hash: Option<u64>,
) -> Result<bool> {
    let mut parts = url;
    parts.set_fragment(None);
    parts
        .path_segments_mut()
        .map_err(|()| anyhow::anyhow!("invalid Wabbajack CDN URL"))?
        .pop_if_empty()
        .extend(["parts", "0"]);
    for index in 0_u64.. {
        parts
            .path_segments_mut()
            .map_err(|()| anyhow::anyhow!("invalid Wabbajack CDN URL"))?
            .pop()
            .push(&index.to_string());
        let response = client.get(parts.clone()).send().await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(index != 0);
        }
        ensure!(
            expected_hash.is_some(),
            "multipart Wabbajack downloads require an expected XXH64 hash"
        );
        copy_body(response.error_for_status()?, file).await?;
    }
    unreachable!("u64 parts index space exhausted")
}

async fn copy_body(mut response: Response, file: &mut tokio::fs::File) -> Result<()> {
    while let Some(chunk) = response.chunk().await? {
        file.write_all(&chunk).await?;
    }
    Ok(())
}

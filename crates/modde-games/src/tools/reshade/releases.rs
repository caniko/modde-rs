use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::json;
use zip::ZipArchive;

use crate::tools::{ToolConfig, ToolReleaseAsset, ToolReleaseSummary};

const ORIGIN: &str = "https://reshade.me";
const DOWNLOADS: &str = "/downloads/";
const PREFIX: &str = "ReShade_Setup_";
const MAX_SETUP: usize = 32 * 1024 * 1024;
const MAX_DLL: usize = 16 * 1024 * 1024;
const DLLS: [(&str, u16, u16); 2] = [
    ("ReShade32.dll", 0x014c, 0x010b),
    ("ReShade64.dll", 0x8664, 0x020b),
];

// Newest first. Update these pins in a signed commit, independently of the
// download origin. Cross-check both installers before deriving the DLL hashes:
// https://github.com/ScoopInstaller/Extras/blob/76d3238a0216b7080b9c7006ada1e2a0ef941e59/bucket/reshade.json
// https://github.com/ScoopInstaller/Versions/blob/8d67b409c01e61768f258f345de85a1e05bf9789/bucket/reshade-addons.json
struct Build<'a> {
    setup: &'a str,
    dll32: &'a str,
    dll64: &'a str,
}

struct Release {
    tag: &'static str,
    standard: Build<'static>,
    addon: Build<'static>,
}

const RELEASES: &[Release] = &[Release {
    tag: "6.8.0",
    standard: Build {
        setup: "207aea16205fbf952bc8fe1879966672454cf04002e7ad34237c7990a5b3c0b4",
        dll32: "538998f66c0197adcdeadfe8e5ea19dd6ca3253e40399476d291f385ce518b88",
        dll64: "b2945c29e7095491a901746b400e58db9b1592ab092bacf2a888ce37f02d08da",
    },
    addon: Build {
        setup: "afe4c8f13048306307983b8b3d41d5bf00a86820440b0e57dea10950e1176445",
        dll32: "da430e0a9c6eecefa0d1b27d05e16c426fb5d04e808b194d914eaac4b31bc0f8",
        dll64: "0cee63f9c9f13f3ac909c5b4903f4dbb4b719a7ab3b4f13b0deaf83c814b94f7",
    },
}];

impl<'a> Build<'a> {
    fn dll(&self, arch: &str) -> Result<&'a str> {
        match arch {
            "32" => Ok(self.dll32),
            "64" => Ok(self.dll64),
            _ => anyhow::bail!("unknown ReShade architecture: {arch}"),
        }
    }
}

fn asset_name(tag: &str, addon: bool) -> String {
    let suffix = if addon { "_Addon" } else { "" };
    format!("{PREFIX}{tag}{suffix}.exe")
}

fn asset_url(asset: &str) -> String {
    format!("{ORIGIN}{DOWNLOADS}{asset}")
}

pub(super) fn list() -> Vec<ToolReleaseSummary> {
    RELEASES
        .iter()
        .map(|release| {
            let tag = release.tag;
            ToolReleaseSummary {
                tag: tag.to_owned(),
                name: Some(format!("ReShade {tag}")),
                published_at: None,
                assets: [false, true]
                    .into_iter()
                    .map(|addon| {
                        let name = asset_name(tag, addon);
                        ToolReleaseAsset {
                            download_url: asset_url(&name),
                            name,
                            size: 0,
                        }
                    })
                    .collect(),
            }
        })
        .collect()
}

fn validate_selection(tag: &str, asset: &str) -> Result<&'static Build<'static>> {
    let release = RELEASES.iter().find(|r| r.tag == tag).with_context(|| {
        format!(
            "No trusted ReShade hashes for {tag}; update modde or explicitly select a local build"
        )
    })?;
    let addon = asset == asset_name(tag, true);
    ensure!(
        addon || asset == asset_name(tag, false),
        "invalid ReShade setup asset for version {tag}: {asset}"
    );
    Ok(if addon {
        &release.addon
    } else {
        &release.standard
    })
}

pub(super) fn managed(config: &ToolConfig) -> bool {
    config
        .get_str("_managed_source")
        .is_some_and(|path| Some(path) == config.get_str("source_dir"))
}

pub(super) fn supports_renodx(config: &ToolConfig) -> bool {
    config.get_str("release_tag").is_some_and(|tag| {
        RELEASES.iter().any(|r| r.tag == tag)
            && config.get_str("release_asset") == Some(asset_name(tag, true).as_str())
    })
}

pub(in crate::tools) fn proxy_digest(
    config: &ToolConfig,
    path: &Path,
) -> Result<Option<&'static str>> {
    if !managed(config)
        || !path.file_name().is_some_and(|name| {
            name.eq_ignore_ascii_case(config.get_str("dll_name").unwrap_or("dxgi.dll"))
        })
    {
        return Ok(None);
    }
    let tag = config
        .get_str("release_tag")
        .context("missing ReShade release tag")?;
    let asset = config
        .get_str("release_asset")
        .context("missing ReShade release asset")?;
    let build = validate_selection(tag, asset)?;
    Ok(Some(
        build.dll(config.get_str("architecture").unwrap_or("64"))?,
    ))
}

pub(super) async fn install(
    mut config: ToolConfig,
    tag: &str,
    asset: &str,
    path: Option<PathBuf>,
) -> Result<ToolConfig> {
    let build = validate_selection(tag, asset)?;
    let root = modde_core::paths::modde_data_dir()
        .join("tools")
        .join("reshade");
    let source = if let Some(path) = path {
        // Never allow an imported installer to seed the official download cache.
        let parent = root.join("local").join(asset);
        tokio::task::spawn_blocking(move || {
            let bytes = read_bounded_file(&path, MAX_SETUP)?;
            let dest = parent.join(build.setup);
            cache_setup(&dest, &bytes, build)?;
            Ok::<_, anyhow::Error>(dest)
        })
        .await??
    } else {
        let dest = root.join("official").join(asset);
        let cached = dest.clone();
        if !tokio::task::spawn_blocking(move || cached_setup(&cached, build)).await?? {
            let bytes = fetch(&asset_url(asset), MAX_SETUP).await?;
            let target = dest.clone();
            tokio::task::spawn_blocking(move || cache_setup(&target, &bytes, build)).await??;
        }
        dest
    };
    if !managed(&config)
        && config.get_str("settings_source_dir").is_none()
        && let Some(local) = config.get_str("source_dir").filter(|s| !s.is_empty())
    {
        config.set("settings_source_dir", json!(local));
    }
    config.set("_managed_source", json!(source));
    config.set(
        "source_dir",
        json!(source.to_str().context("ReShade cache path is not UTF-8")?),
    );
    config.set("release_tag", json!(tag));
    config.set("release_asset", json!(asset));
    // Managed build metadata must not attest to a later user-supplied DLL.
    if let Some(settings) = config.settings.as_object_mut() {
        settings.remove("addon_support");
        settings.remove("_auto_release");
    }
    Ok(config)
}

async fn fetch(url: &str, limit: usize) -> Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()?;
    let mut response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("fetch {url}"))?;
    ensure!(
        response.status().is_success(),
        "fetch {url}: HTTP {}",
        response.status()
    );
    ensure!(
        response
            .content_length()
            .is_none_or(|len| len <= limit as u64),
        "ReShade download is too large: {url}"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= limit - bytes.len(),
            "ReShade download is too large: {url}"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn read_bounded_file(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let metadata =
        std::fs::metadata(path).with_context(|| format!("inspect {}", path.display()))?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit as u64,
        "not a regular file within the ReShade size limit: {}",
        path.display()
    );
    read_bounded(std::fs::File::open(path)?, limit)
        .with_context(|| format!("read {}", path.display()))
}

fn read_bounded(input: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit,
        "ReShade payload exceeds its size limit"
    );
    Ok(bytes)
}

fn cached_setup(dest: &Path, build: &Build<'_>) -> Result<bool> {
    if !dest.try_exists()? {
        return Ok(false);
    }
    for ((name, machine, magic), expected) in DLLS.into_iter().zip([build.dll32, build.dll64]) {
        let path = dest.join(name);
        let bytes = read_bounded_file(&path, MAX_DLL)?;
        ensure!(
            modde_core::hash::sha256_hex(&bytes) == expected,
            "ReShade SHA-256 mismatch for cached {name}"
        );
        validate_dll(&bytes, machine, magic)
            .with_context(|| format!("invalid cached {}", path.display()))?;
    }
    Ok(true)
}

fn cache_setup(dest: &Path, bytes: &[u8], build: &Build<'_>) -> Result<()> {
    ensure!(
        modde_core::hash::sha256_hex(bytes) == build.setup,
        "ReShade installer SHA-256 mismatch"
    );
    if cached_setup(dest, build)? {
        return Ok(());
    }
    let parent = dest.parent().context("ReShade cache path has no parent")?;
    std::fs::create_dir_all(parent)?;
    let stage = tempfile::tempdir_in(parent)?;
    extract_setup(bytes, stage.path(), build)?;
    match std::fs::rename(stage.path(), dest) {
        Ok(()) => Ok(()),
        // A concurrent install can publish the same fully validated pair first.
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::DirectoryNotEmpty
            ) && cached_setup(dest, build)? =>
        {
            Ok(())
        }
        Err(error) => {
            Err(error).with_context(|| format!("publish ReShade cache {}", dest.display()))
        }
    }
}

fn extract_setup(bytes: &[u8], dest: &Path, build: &Build<'_>) -> Result<()> {
    let (payload, entries) = zip_payload(bytes).context("unsupported ReShade setup archive")?;
    let mut zip = ZipArchive::new(Cursor::new(payload)).context("read ReShade setup ZIP")?;
    ensure!(
        zip.len() == entries,
        "ReShade archive has duplicate entries"
    );
    for ((name, machine, magic), expected) in DLLS.into_iter().zip([build.dll32, build.dll64]) {
        let entry = zip
            .by_name(name)
            .with_context(|| format!("ReShade setup is missing {name}"))?;
        ensure!(
            entry.is_file() && entry.size() <= MAX_DLL as u64,
            "invalid ReShade archive entry {name}"
        );
        let declared_size = entry.size();
        let dll = read_bounded(entry, MAX_DLL).with_context(|| format!("extract {name}"))?;
        ensure!(
            dll.len() as u64 == declared_size,
            "ReShade archive entry has incorrect size: {name}"
        );
        ensure!(
            modde_core::hash::sha256_hex(&dll) == expected,
            "ReShade SHA-256 mismatch for extracted {name}"
        );
        validate_dll(&dll, machine, magic)
            .with_context(|| format!("invalid {name} in ReShade setup"))?;
        std::fs::write(dest.join(name), dll)?;
    }
    Ok(())
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn pe_headers(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    if !bytes.starts_with(b"MZ") {
        return None;
    }
    let pe = bytes.get(u32_at(bytes, 0x3c)? as usize..)?;
    if !pe.starts_with(b"PE\0\0") {
        return None;
    }
    let optional = pe.get(24..24 + usize::from(u16_at(pe, 20)?))?;
    Some((pe, optional))
}

fn validate_dll(bytes: &[u8], machine: u16, magic: u16) -> Result<()> {
    let (pe, optional) = pe_headers(bytes).context("expected a Windows PE DLL")?;
    ensure!(
        u16_at(pe, 22).is_some_and(|flags| flags & 0x2002 == 0x2002),
        "PE image is not an executable DLL"
    );
    ensure!(
        u16_at(pe, 4) == Some(machine) && u16_at(optional, 0) == Some(magic),
        "PE DLL architecture does not match its ReShade filename"
    );
    Ok(())
}

fn zip_payload(bytes: &[u8]) -> Option<(&[u8], usize)> {
    // Upstream appends a ZIP to the setup PE:
    // https://github.com/crosire/reshade/blob/v6.8.0/setup/MainWindow.xaml.cs#L976-L1011
    // Authenticode may append a certificate table and up to 7 alignment bytes
    // after that ZIP. Use the PE security directory (a file offset, not an RVA).
    let (_, optional) = pe_headers(bytes)?;
    let security = match u16_at(optional, 0)? {
        0x010b => 128,
        0x020b => 144,
        _ => return None,
    };
    let end = match u32_at(optional, security).unwrap_or(0) {
        0 => bytes.len(),
        offset => {
            let start = offset as usize;
            let size = u32_at(optional, security + 4)? as usize;
            if size == 0 || start.checked_add(size)? != bytes.len() {
                return None;
            }
            start
        }
    };
    // The setup ZIP is comment-free, single-disk ZIP32. Bound the number of
    // records before passing the archive to the central-directory parser.
    for padding in 0..8 {
        let eocd = end.checked_sub(22 + padding)?;
        let footer = bytes.get(eocd..eocd + 22)?;
        if !footer.starts_with(b"PK\x05\x06") || bytes[eocd + 22..end].iter().any(|b| *b != 0) {
            continue;
        }
        let entries = u16_at(footer, 10)? as usize;
        if u32_at(footer, 4)? != 0
            || u16_at(footer, 8)? as usize != entries
            || !(2..=32).contains(&entries)
            || u16_at(footer, 20)? != 0
        {
            return None;
        }
        let directory = eocd.checked_sub(u32_at(footer, 12)? as usize)?;
        let start = directory.checked_sub(u32_at(footer, 16)? as usize)?;
        if start == 0 || !bytes.get(directory..)?.starts_with(b"PK\x01\x02") {
            return None;
        }
        let payload = bytes.get(start..eocd + 22)?;
        return payload
            .starts_with(b"PK\x03\x04")
            .then_some((payload, entries));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn pe(machine: u16, magic: u16, flags: u16) -> Vec<u8> {
        let mut bytes = vec![0; 512];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60] = 128;
        bytes[128..132].copy_from_slice(b"PE\0\0");
        bytes[132..134].copy_from_slice(&machine.to_le_bytes());
        bytes[148] = 224;
        bytes[150..152].copy_from_slice(&flags.to_le_bytes());
        bytes[152..154].copy_from_slice(&magic.to_le_bytes());
        bytes
    }

    fn setup(swap: bool) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("../ReShade.ini", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"do not extract this").unwrap();
        for (i, (name, _, _)) in DLLS.into_iter().enumerate() {
            let (_, machine, magic) = DLLS[if swap { 1 - i } else { i }];
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(&pe(machine, magic, 0x2002)).unwrap();
        }
        let mut bytes = pe(0x014c, 0x010b, 0x0002);
        bytes.extend(zip.finish().unwrap().into_inner());
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        let certificate_offset = u32::try_from(bytes.len()).unwrap();
        bytes[280..284].copy_from_slice(&certificate_offset.to_le_bytes());
        bytes[284..288].copy_from_slice(&16_u32.to_le_bytes());
        bytes.extend([0; 16]);
        bytes
    }

    #[test]
    fn valid_pe_headers_and_a_certificate_table_do_not_authenticate_a_setup() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("cache");
        let bytes = setup(false);
        for variant in [&RELEASES[0].standard, &RELEASES[0].addon] {
            let error = cache_setup(&dest, &bytes, variant).unwrap_err();
            assert!(error.to_string().contains("installer SHA-256 mismatch"));
            assert!(!dest.exists());
        }
    }

    #[test]
    fn rejects_unpinned_versions_and_mismatched_asset_names() {
        assert!(validate_selection("latest", "ReShade_Setup_6.8.0.exe").is_err());
        assert!(validate_selection("6.8.0", "../ReShade_Setup_6.8.0.exe").is_err());
        assert!(validate_selection("6.8.0", "ReShade_Setup_6.8.1.exe").is_err());
        assert!(validate_selection("99.0.0", "ReShade_Setup_99.0.0.exe").is_err());
    }

    #[test]
    fn authenticates_extraction_and_rechecks_cached_dlls_even_when_the_pe_is_valid() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("cache");
        let bytes = setup(false);
        let [dll32, dll64] = DLLS
            .map(|(_, machine, magic)| modde_core::hash::sha256_hex(&pe(machine, magic, 0x2002)));
        let setup_hash = modde_core::hash::sha256_hex(&bytes);
        let fixture = Build {
            setup: &setup_hash,
            dll32: &dll32,
            dll64: &dll64,
        };
        let bad = Build {
            dll64: &dll32,
            ..fixture
        };
        assert!(cache_setup(&dest, &bytes, &bad).is_err());
        assert!(!dest.exists());
        let swapped = setup(true);
        let swapped_hash = modde_core::hash::sha256_hex(&swapped);
        assert!(
            cache_setup(
                &dest,
                &swapped,
                &Build {
                    setup: &swapped_hash,
                    ..fixture
                }
            )
            .is_err()
        );
        assert!(!dest.exists());
        cache_setup(&dest, &bytes, &fixture).unwrap();
        for (name, machine, magic) in DLLS {
            assert_eq!(
                std::fs::read(dest.join(name)).unwrap(),
                pe(machine, magic, 0x2002)
            );
        }
        assert!(!root.path().join("ReShade.ini").exists());
        let mut modified = pe(0x8664, 0x020b, 0x2002);
        modified.push(1);
        std::fs::write(dest.join("ReShade64.dll"), modified).unwrap();
        assert!(
            cached_setup(&dest, &fixture)
                .unwrap_err()
                .to_string()
                .contains("SHA-256 mismatch")
        );
        assert!(cache_setup(&dest, &bytes, &fixture).is_err());
    }

    #[test]
    fn bounds_reads_without_trusting_file_or_archive_metadata() {
        assert_eq!(read_bounded(&b"1234"[..], 4).unwrap(), b"1234");
        assert!(read_bounded(&b"12345"[..], 4).is_err());
    }
}

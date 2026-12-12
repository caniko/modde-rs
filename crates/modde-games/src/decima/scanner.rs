use std::path::Path;

use anyhow::Result;
use modde_core::scanner::ModFootprint;

use crate::traits::{DiscoveredFile, DiscoveredMod, ModScanner, ModSource, ScanContext};

pub(crate) struct DecimaScanner;
pub(crate) static SCANNER: DecimaScanner = DecimaScanner;

pub(super) fn is_plugin(path: &Path) -> bool {
    has_extension(path, &["dll", "asi"])
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            extensions
                .iter()
                .any(|candidate| ext.eq_ignore_ascii_case(candidate))
        })
}

fn is_stock_pack(path: &Path) -> bool {
    // The base game and its patch slot ship as hex-named packs directly in data/.
    has_extension(path, &["bin"])
        && path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| {
                stem.len() == 32 && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
}

fn is_stock_runtime(path: &Path) -> bool {
    has_extension(path, &["dll"])
        && path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| {
                let stem = stem.to_ascii_lowercase();
                [
                    "bink2",
                    "eossdk",
                    "libxess",
                    "nvngx_dlss",
                    "oo2core",
                    "steam_api",
                    "amd_ags",
                ]
                .iter()
                .any(|prefix| stem.starts_with(prefix))
            })
}

impl ModScanner for DecimaScanner {
    fn scan_directories(&self) -> &[&str] {
        &["data", "."]
    }

    fn scan_filesystem(&self, ctx: &ScanContext<'_>) -> Result<Vec<DiscoveredMod>> {
        let data = modde_core::fs::case_match_path(ctx.install_dir, Path::new("data"))?;
        let mut mods = Vec::new();
        scan_files(ctx.install_dir, ctx.install_dir, None, &mut mods)?;
        if data
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir())
        {
            scan_files(ctx.install_dir, &data, Some(&data), &mut mods)?;
        }
        mods.sort_unstable_by(|a, b| a.mod_id.cmp(&b.mod_id));
        Ok(mods)
    }

    fn mod_id_footprint(&self, mod_id: &str) -> Option<ModFootprint> {
        Some(ModFootprint::File(mod_id.to_ascii_lowercase()))
    }
}

fn scan_files(
    root: &Path,
    dir: &Path,
    data: Option<&Path>,
    mods: &mut Vec<DiscoveredMod>,
) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let path = entry.path();
        if data.is_some() && file_type.is_dir() {
            scan_files(root, &path, data, mods)?;
            continue;
        }
        if !file_type.is_file()
            || if let Some(base) = data {
                !has_extension(&path, &["bin", "core", "stream"])
                    || (dir == base && is_stock_pack(&path))
            } else {
                !is_plugin(&path) || is_stock_runtime(&path)
            }
        {
            continue;
        }
        let rel = path
            .strip_prefix(root)?
            .to_string_lossy()
            .replace('\\', "/");
        mods.push(DiscoveredMod {
            mod_id: rel.clone(),
            display_name: entry.file_name().to_string_lossy().into_owned(),
            version: None,
            files: vec![DiscoveredFile {
                rel_path: rel,
                size: entry.metadata()?.len(),
            }],
            source: ModSource::Filesystem {
                location: if data.is_some() { "data" } else { "." }.into(),
            },
            // File extensions alone cannot distinguish a mod from original game files.
            confidence: 0.4,
        });
    }
    Ok(())
}

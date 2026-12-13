//! Stage files from a temporary extraction directory into a mod's store
//! directory, according to an [`InstallPlan`].
//!
//! Execution is deliberately dumb: it copies files, records their paths,
//! and returns the manifest. It does not touch the database — the caller
//! wires the returned `Vec<StagedFile>` into `ModdeDb::record_install`.
//!
//! Variants that need user input (`Fomod` with no config, `Bain` with no
//! selection) return [`InstallerError::RequiresUserInput`] so the UI can
//! route to its wizard.

use std::borrow::Cow;
use std::fs;
use std::path::{Component, Path, PathBuf};

use super::fs::walk_files;
use super::types::{InstallMethod, InstallPlan, InstallerError, InstallerResult, StagedFile};

/// Execute `plan`, staging files from `extracted_dir` into
/// `store_mod_dir`. On success, mutates `plan.staged_files` with the
/// final manifest and returns it by value for the caller to persist.
///
/// `extracted_dir` is the temp directory the archive was unzipped into.
/// `store_mod_dir` is the canonical per-mod directory in the store (the
/// caller decides the naming, typically `{domain}_{mod_id}_{file_id}`).
pub fn execute(
    plan: &mut InstallPlan,
    extracted_dir: &Path,
    store_mod_dir: &Path,
) -> InstallerResult<Vec<StagedFile>> {
    let fomod = matches!(plan.method, InstallMethod::Fomod { .. });
    let strip = plan
        .strip_prefix
        .as_deref()
        .unwrap_or_else(|| Path::new(""));
    let source_root = if fomod {
        confined_fomod_path(extracted_dir, strip)?
    } else {
        extracted_dir.join(strip)
    };
    if !fomod && !matches!(plan.method, InstallMethod::DirectoryModFromXml { .. }) {
        fs::create_dir_all(store_mod_dir)?;
    }
    let stage = |src: &Path, dest: &Path| stage_tree(src, dest, extracted_dir, store_mod_dir);

    let files = match &plan.method {
        InstallMethod::BareExtract => stage(&source_root, store_mod_dir)?,

        InstallMethod::StripContentRoot { root } => {
            let content_root = source_root.join(root);
            if !content_root.is_dir() {
                return Err(InstallerError::MissingFile(root.clone()));
            }
            stage(&content_root, store_mod_dir)?
        }

        InstallMethod::DirectoryMod { directory_name } => {
            let dir_name = directory_name
                .clone()
                .unwrap_or_else(|| store_dir_name(store_mod_dir));
            let nested = store_mod_dir.join(&dir_name);
            fs::create_dir_all(&nested)?;
            stage(&source_root, &nested)?
        }

        InstallMethod::DirectoryModFromXml {
            marker,
            id_attr,
            fallback_name,
        } => {
            let marker_path = source_root.join(marker);
            if !marker_path.is_file() {
                return Err(InstallerError::MissingFile(
                    marker.to_string_lossy().to_string(),
                ));
            }
            let dir_name = read_xml_attr(&marker_path, id_attr)
                .or_else(|| fallback_name.clone())
                .unwrap_or_else(|| store_dir_name(store_mod_dir));
            let nested = store_mod_dir.join(module_directory_name(&dir_name)?);
            fs::create_dir_all(&nested)?;
            stage(&source_root, &nested)?
        }

        InstallMethod::MultiRootOverlay { roots } => {
            let mut out = Vec::new();
            for root in roots {
                let root_src = source_root.join(root);
                if root_src.exists() {
                    out.extend(stage(&root_src, &store_mod_dir.join(root))?);
                }
            }
            out
        }

        InstallMethod::SingleFileSet => {
            let mut out = Vec::new();
            for entry in fs::read_dir(&source_root)? {
                let entry = entry?;
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let dest = store_mod_dir.join(entry.file_name());
                if fs::rename(&path, &dest).is_err() {
                    fs::copy(&path, &dest)?;
                    let _ = fs::remove_file(&path);
                }
                let size = fs::metadata(&dest).map_or(0, |m| m.len());
                out.push(StagedFile {
                    rel_path: manifest_path(store_mod_dir, &dest),
                    origin_rel_path: manifest_path(extracted_dir, &path),
                    size,
                    merge_group: None,
                });
            }
            out
        }

        InstallMethod::REDmod { manifest: _ } => {
            // REDmod layout already ships under a top-level dir the game
            // expects; we stage everything under `mods/<mod-name>/`. The
            // store dir name is used as the mod name so the caller can
            // pick a stable identifier.
            let mod_name = store_mod_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("redmod");
            let nested = store_mod_dir.join("mods").join(mod_name);
            fs::create_dir_all(&nested)?;
            stage(&source_root, &nested)?
        }

        InstallMethod::DllOverlay { .. } => {
            // Stage under a flagged subdir; deploy decides the final
            // destination using the game plugin's `executable_dir`.
            let overlay_dir = store_mod_dir.join("__dll_overlay__");
            fs::create_dir_all(&overlay_dir)?;
            stage(&source_root, &overlay_dir)?
        }

        InstallMethod::Fomod {
            module_config,
            config_toml,
        } => {
            let config_str = match config_toml {
                Some(s) => s,
                None => return Err(InstallerError::RequiresUserInput { method: "fomod" }),
            };

            // Parse the declarative config (TOML-serialized).
            let decl: fomod_oxide::DeclarativeConfig = toml::from_str(config_str)
                .map_err(|e| InstallerError::FomodError(format!("invalid config TOML: {e}")))?;

            // Read and parse the ModuleConfig.xml.
            let xml_path = confined_fomod_path(&source_root, module_config)?;
            let xml = fs::read_to_string(&xml_path).map_err(|e| {
                InstallerError::FomodError(format!("cannot read {}: {e}", xml_path.display()))
            })?;
            let module_cfg = fomod_oxide::ModuleConfig::parse(&xml)
                .map_err(|e| InstallerError::FomodError(format!("FOMOD parse error: {e}")))?;

            // Create installer, apply selections, resolve file operations.
            let mut installer = fomod_oxide::Installer::new(module_cfg);
            decl.apply(&xml, &mut installer)
                .map_err(|e| InstallerError::FomodError(format!("FOMOD apply error: {e}")))?;
            let fomod_plan = installer.resolve();

            // Validate the entire resolved plan before creating any staged files.
            let mut copies = Vec::new();
            for op in &fomod_plan.operations {
                let source = fomod_separators(&op.source);
                let dest = if op.destination.is_empty() {
                    Cow::Borrowed(source.as_ref())
                } else {
                    fomod_separators(&op.destination)
                };
                let dest = Path::new(dest.as_ref());
                let src_path = confined_fomod_path(&source_root, Path::new(source.as_ref()))?;
                let dest_path = confined_fomod_path(store_mod_dir, dest)?;
                if op.is_folder {
                    if src_path.is_dir() {
                        for (src, rel) in walk_files(&src_path)? {
                            let output = confined_fomod_path(store_mod_dir, &dest.join(rel))?;
                            copies.push((src, output));
                        }
                    }
                } else if src_path.is_file() {
                    copies.push((src_path, dest_path));
                }
            }

            fs::create_dir_all(store_mod_dir)?;
            let mut out = Vec::with_capacity(copies.len());
            for (src, dest) in copies {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                // Replace a preexisting file instead of writing through a hard link.
                match fs::remove_file(&dest) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
                // FOMODs can install the same archive member more than once.
                let size = fs::copy(&src, &dest)?;
                out.push(StagedFile {
                    rel_path: manifest_path(store_mod_dir, &dest),
                    origin_rel_path: manifest_path(extracted_dir, &src),
                    size,
                    merge_group: None,
                });
            }
            keep_last_staged_file(out)
        }

        InstallMethod::Bain { selected_subdirs } => {
            if selected_subdirs.is_empty() {
                return Err(InstallerError::RequiresUserInput { method: "bain" });
            }
            let mut out = Vec::new();
            for subdir in selected_subdirs {
                let sub_src = source_root.join(subdir);
                if !sub_src.exists() {
                    return Err(InstallerError::MissingFile(subdir.clone()));
                }
                out.extend(stage(&sub_src, store_mod_dir)?);
            }
            keep_last_staged_file(out)
        }

        InstallMethod::ScriptMerge { merge_group, base } => {
            // Execute the base method, then tag every staged file with
            // the merge group. Actual merging is deferred until the
            // script-merge feature lands.
            let mut inner_plan = InstallPlan {
                method: (**base).clone(),
                strip_prefix: plan.strip_prefix.clone(),
                source_archive_hash: plan.source_archive_hash.clone(),
                staged_files: Vec::new(),
            };
            let mut files = execute(&mut inner_plan, extracted_dir, store_mod_dir)?;
            for f in &mut files {
                f.merge_group = Some(merge_group.clone());
            }
            files
        }

        InstallMethod::UserConfigOverlay { .. } => {
            // Stage like `BareExtract`: the alternate routing only
            // matters at deploy time, where the deploy command reads
            // back the install method and resolves the target id.
            stage(&source_root, store_mod_dir)?
        }

        InstallMethod::Unknown { reason } => {
            return Err(InstallerError::UnknownMethod {
                reason: reason.clone(),
            });
        }
    };

    plan.staged_files = files.clone();
    Ok(files)
}

fn fomod_separators(path: &str) -> Cow<'_, str> {
    if path.contains('\\') {
        Cow::Owned(path.replace('\\', "/"))
    } else {
        Cow::Borrowed(path)
    }
}

fn confined_fomod_path(root: &Path, relative: &Path) -> InstallerResult<PathBuf> {
    let invalid =
        || InstallerError::FomodError(format!("unsafe FOMOD path: {}", relative.display()));
    let mut path = root.to_path_buf();
    let mut exists = check_fomod_link(&path)?;
    for component in relative.components() {
        match component {
            Component::CurDir => continue,
            Component::Normal(name) => {
                let text = name.to_string_lossy();
                // Reject drive-relative paths, NTFS streams and disguised dot components.
                if text.contains([':', '\0']) || text.trim_end_matches(['.', ' ']).is_empty() {
                    return Err(invalid());
                }
                path.push(name);
            }
            _ => return Err(invalid()),
        }
        if exists {
            exists = check_fomod_link(&path)?;
        }
    }
    Ok(path)
}

fn check_fomod_link(path: &Path) -> InstallerResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(InstallerError::FomodError(
            format!("FOMOD path contains a symlink: {}", path.display()),
        )),
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

// Overlays may write the same destination more than once. Only the last
// write is present in the store and can be recorded in the manifest.
fn keep_last_staged_file(mut files: Vec<StagedFile>) -> Vec<StagedFile> {
    files.reverse();
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    files.dedup_by(|a, b| a.rel_path == b.rel_path);
    files
}

/// Stage a tree, recording archive-relative origins and store-relative outputs.
fn stage_tree(
    src: &Path,
    dest: &Path,
    archive_root: &Path,
    store_root: &Path,
) -> InstallerResult<Vec<StagedFile>> {
    let mut out = Vec::new();
    let files = walk_files(src)?;
    for (abs, rel) in files {
        let dest_path = dest.join(&rel);
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent)?;
        }
        // Prefer rename when src/dest are on the same filesystem; fall
        // back to copy+remove otherwise.
        if fs::rename(&abs, &dest_path).is_err() {
            fs::copy(&abs, &dest_path)?;
            let _ = fs::remove_file(&abs);
        }
        let size = fs::metadata(&dest_path).map_or(0, |m| m.len());
        let origin_rel_path = manifest_path(archive_root, &abs);
        out.push(StagedFile {
            rel_path: manifest_path(store_root, &dest_path),
            origin_rel_path,
            size,
            merge_group: None,
        });
    }
    Ok(out)
}

fn manifest_path(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
    #[cfg(windows)]
    return relative.replace('\\', "/");
    #[cfg(not(windows))]
    relative.into_owned()
}

fn store_dir_name(store_mod_dir: &Path) -> String {
    store_mod_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("mod")
        .to_string()
}

fn module_directory_name(name: &str) -> InstallerResult<&Path> {
    let path = Path::new(name);
    // Apply the same rules on Linux when staging for Wine as on Windows.
    if name.contains(['/', '\\', ':', '\0'])
        || name.ends_with(['.', ' '])
        || !matches!(path.components().next(), Some(Component::Normal(_)))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "XML module directory name must be a single relative path component",
        )
        .into());
    }
    Ok(path)
}

fn read_xml_attr(path: &Path, attr: &str) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    if let Some((element, attr)) = attr.split_once('.') {
        let marker = format!("<{element}");
        let start = content.find(&marker)?;
        let rest = &content[start..];
        return read_attr_from_str(rest, attr);
    }
    read_attr_from_str(&content, attr)
}

fn read_attr_from_str(content: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = content.find(&needle)? + needle.len();
    let rest = &content[start..];
    let end = rest.find('"')?;
    let value = rest[..end].trim();
    (!value.is_empty()).then(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn touch(p: &Path, body: &[u8]) {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = fs::File::create(p).unwrap();
        f.write_all(body).unwrap();
    }

    #[test]
    fn module_directory_name_requires_one_relative_path_component() {
        for name in [
            "",
            ".",
            "..",
            "Module/Submodule",
            r"Module\Submodule",
            "C:Module",
            "Module.",
        ] {
            assert!(module_directory_name(name).is_err(), "{name:?}");
        }
        assert_eq!(
            module_directory_name("Shared_Module-1.0").unwrap(),
            Path::new("Shared_Module-1.0")
        );
    }

    #[test]
    fn fomod_path_requires_relative_components() {
        let root = tempfile::tempdir().unwrap();
        for path in [Path::new(".."), root.path(), Path::new("C:drive-relative")] {
            let error = confined_fomod_path(root.path(), path).unwrap_err();
            assert!(matches!(error, InstallerError::FomodError(_)));
        }
        let path = fomod_separators(r"textures\wood.dds");
        assert_eq!(
            confined_fomod_path(root.path(), Path::new(path.as_ref())).unwrap(),
            root.path().join("textures/wood.dds")
        );
    }

    #[cfg(unix)]
    #[test]
    fn fomod_path_rejects_symlink_components() {
        let root = tempfile::tempdir().unwrap();
        let link = root.path().join("linked");
        std::os::unix::fs::symlink(root.path().join("absent"), &link).unwrap();
        for path in [&link, &link.join("file.dds")] {
            let relative = path.strip_prefix(root.path()).unwrap();
            let error = confined_fomod_path(root.path(), relative).unwrap_err();
            assert!(matches!(error, InstallerError::FomodError(_)));
        }
    }

    #[test]
    fn bare_extract_moves_files_into_store() {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        let store = tmp.path().join("store");
        touch(&staging.join("Data").join("foo.esp"), b"hello");
        touch(&staging.join("readme.md"), b"hi");

        let mut plan = InstallPlan {
            method: InstallMethod::BareExtract,
            strip_prefix: None,
            source_archive_hash: "h".into(),
            staged_files: vec![],
        };
        let files = execute(&mut plan, &staging, &store).unwrap();
        assert_eq!(files.len(), 2);
        assert!(store.join("Data/foo.esp").exists());
        assert!(store.join("readme.md").exists());
        assert_eq!(plan.staged_files.len(), 2);
    }

    #[test]
    fn strip_prefix_is_applied() {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        let store = tmp.path().join("store");
        touch(&staging.join("ModName-1.0/Data/foo.esp"), b"hello");

        let mut plan = InstallPlan {
            method: InstallMethod::BareExtract,
            strip_prefix: Some(PathBuf::from("ModName-1.0")),
            source_archive_hash: "h".into(),
            staged_files: vec![],
        };
        let files = execute(&mut plan, &staging, &store).unwrap();
        assert_eq!(files.len(), 1);
        assert!(store.join("Data/foo.esp").exists());
        assert_eq!(files[0].rel_path, "Data/foo.esp");
        assert_eq!(files[0].origin_rel_path, "ModName-1.0/Data/foo.esp");
    }

    #[test]
    fn fomod_without_config_requires_user_input() {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        let store = tmp.path().join("store");
        touch(&staging.join("fomod/ModuleConfig.xml"), b"<config/>");
        touch(&staging.join("Data/foo.esp"), b"hello");

        let mut plan = InstallPlan {
            method: InstallMethod::Fomod {
                module_config: PathBuf::from("fomod/ModuleConfig.xml"),
                config_toml: None,
            },
            strip_prefix: None,
            source_archive_hash: "h".into(),
            staged_files: vec![],
        };
        let err = execute(&mut plan, &staging, &store).unwrap_err();
        assert!(matches!(err, InstallerError::RequiresUserInput { .. }));
    }

    #[test]
    fn unknown_returns_unknown_method() {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        let store = tmp.path().join("store");
        touch(&staging.join("blob.bin"), b"x");

        let mut plan = InstallPlan {
            method: InstallMethod::Unknown {
                reason: "test".into(),
            },
            strip_prefix: None,
            source_archive_hash: "h".into(),
            staged_files: vec![],
        };
        let err = execute(&mut plan, &staging, &store).unwrap_err();
        assert!(matches!(err, InstallerError::UnknownMethod { .. }));
    }

    #[test]
    fn script_merge_tags_files() {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        let store = tmp.path().join("store");
        touch(&staging.join("Data/foo.esp"), b"hello");

        let mut plan = InstallPlan {
            method: InstallMethod::ScriptMerge {
                merge_group: "quest-scripts".into(),
                base: Box::new(InstallMethod::BareExtract),
            },
            strip_prefix: None,
            source_archive_hash: "h".into(),
            staged_files: vec![],
        };
        let files = execute(&mut plan, &staging, &store).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].merge_group.as_deref(), Some("quest-scripts"));
    }
}

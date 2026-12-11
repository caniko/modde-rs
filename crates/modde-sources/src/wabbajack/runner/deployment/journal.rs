//! Write-ahead log for a tracked deployment. Prepared payloads and displaced
//! files are on the live filesystem; only the journal and inventory are in staging.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::{
    WabbajackDeploymentInventory, WabbajackPackageDigests, atomic_json, hash_file_sha256,
    is_safe_relative,
};

#[derive(Serialize, Deserialize)]
pub(super) struct Pending {
    pub game_dir: PathBuf,
    pub scratch: PathBuf,
    pub package: WabbajackPackageDigests,
    pub changes: Vec<Change>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Change {
    pub relative: PathBuf,
    pub old: Option<String>,
    pub new: Option<String>,
}

pub(super) fn path(inventory: &Path) -> PathBuf {
    inventory.with_extension("pending.json")
}

pub(super) fn prepared(scratch: &Path, index: usize) -> PathBuf {
    scratch.join(format!("new-{index}"))
}

pub(super) fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

impl Pending {
    pub(super) async fn finish(
        self,
        game_dir: &Path,
        inventory_path: &Path,
    ) -> Result<WabbajackDeploymentInventory> {
        ensure!(
            self.game_dir == game_dir,
            "Wabbajack journal belongs to another game directory"
        );
        ensure!(
            self.scratch.file_name() == Some(self.scratch.as_os_str())
                && self
                    .scratch
                    .to_str()
                    .is_some_and(|name| name.starts_with(".modde-deploy-"))
                && self
                    .changes
                    .iter()
                    .all(|change| is_safe_relative(&change.relative)),
            "invalid Wabbajack deployment journal paths"
        );
        let root = Dir::open(game_dir)?;
        let scratch = game_dir.join(self.scratch);
        let work = root.child(
            scratch
                .file_name()
                .context("missing journal directory name")?,
            false,
        )?;
        let mut files = BTreeMap::new();
        for (index, change) in self.changes.into_iter().enumerate() {
            apply_change(&root, &work, &scratch, index, &change)
                .await
                .with_context(|| {
                    format!("apply Wabbajack change to {}", change.relative.display())
                })?;
            if let Some(hash) = change.new {
                files.insert(change.relative, hash);
            }
        }
        let inventory = WabbajackDeploymentInventory {
            game_dir: self.game_dir,
            package: self.package,
            files,
        };
        atomic_json(inventory_path, &inventory)?;
        fs::remove_file(path(inventory_path))?;
        sync_dir(
            inventory_path
                .parent()
                .context("missing inventory parent")?,
        )?;
        if let Err(error) = fs::remove_dir_all(&scratch) {
            tracing::warn!(%error, path = %scratch.display(), "could not clean up completed Wabbajack deployment");
        }
        Ok(inventory)
    }
}

async fn apply_change(
    root: &Dir,
    work: &Dir,
    scratch: &Path,
    index: usize,
    change: &Change,
) -> Result<()> {
    let backup = scratch.join(format!("old-{index}"));
    let old_name = backup.file_name().context("missing quarantine file name")?;
    let source = prepared(scratch, index);
    let new_name = source.file_name().context("missing prepared file name")?;
    let target = change
        .relative
        .file_name()
        .context("missing live file name")?;
    let backed_up = match fs::symlink_metadata(&backup) {
        Ok(_) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    let mut parent = root.duplicate()?;
    for component in change
        .relative
        .parent()
        .context("missing live file parent")?
        .components()
    {
        parent = match parent.child(component.as_os_str(), change.new.is_some()) {
            // Obsolete paths that now run through a missing or foreign directory
            // are no longer ours. Never traverse the replacement.
            Err(error)
                if change.new.is_none() && !backed_up && missing_or_not_directory(&error) =>
            {
                return Ok(());
            }
            result => result?,
        };
    }
    if let Some(new_hash) = &change.new {
        ensure!(
            hash_file_sha256(&source).await? == *new_hash,
            "prepared payload has changed: {}",
            source.display()
        );
        if parent.same_file(target, work, new_name)? {
            // Publication already happened before an interruption.
            parent.sync()?;
            return Ok(());
        }
    }
    if let Some(old_hash) = &change.old {
        if !backed_up {
            if !parent.is_file(target)? {
                if change.new.is_none() {
                    return Ok(());
                }
                ensure!(
                    !parent.exists(target)?,
                    "live path is no longer a regular file"
                );
            }
            // Move first, then inspect the exact displaced entry; never unlink a
            // live pathname based on a prior read of that pathname.
            match parent.quarantine(target, work, old_name) {
                Ok(()) => {
                    work.sync()?;
                    parent.sync()?;
                }
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        match fs::symlink_metadata(&backup) {
            Ok(meta) if !meta.is_file() || hash_file_sha256(&backup).await? != *old_hash => {
                // Restore without clobbering anything created in the gap. If a
                // second writer occupied the name, leave both entries intact.
                parent.restore(target, work, old_name).with_context(|| {
                    format!(
                        "could not restore displaced foreign entry; preserved at {}",
                        backup.display()
                    )
                })?;
                ensure!(
                    change.new.is_none(),
                    "would overwrite modified game file {}",
                    change.relative.display()
                );
                return Ok(());
            }
            Ok(_) => (),
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    if change.new.is_some() {
        parent
            .publish(target, work, new_name)
            .context("cannot publish Wabbajack file without replacing an unowned entry")?;
        parent.sync()?;
    }
    Ok(())
}

fn missing_or_not_directory(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
        || cfg!(unix) && error.raw_os_error() == Some(symlink_loop_error())
}

#[cfg(unix)]
const fn symlink_loop_error() -> i32 {
    libc::ELOOP
}
#[cfg(not(unix))]
const fn symlink_loop_error() -> i32 {
    0
}

#[cfg(unix)]
mod platform {
    use super::{OsStr, Path, fs, io};
    use rustix::fs::{
        AtFlags, FileType, Mode, OFlags, Stat, linkat, mkdirat, open, openat, renameat, statat,
    };

    const DIR_FLAGS: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);

    pub(super) struct Dir(fs::File);

    impl Dir {
        pub(super) fn open(path: &Path) -> io::Result<Self> {
            Ok(Self(open(path, DIR_FLAGS, Mode::empty())?.into()))
        }

        pub(super) fn duplicate(&self) -> io::Result<Self> {
            self.0.try_clone().map(Self)
        }

        pub(super) fn child(&self, name: &OsStr, create: bool) -> io::Result<Self> {
            let fd = match openat(&self.0, name, DIR_FLAGS, Mode::empty()) {
                Err(rustix::io::Errno::NOENT) if create => {
                    match mkdirat(&self.0, name, Mode::from_bits_truncate(0o777)) {
                        Ok(()) => self.sync()?,
                        Err(rustix::io::Errno::EXIST) => (),
                        Err(error) => return Err(error.into()),
                    }
                    openat(&self.0, name, DIR_FLAGS, Mode::empty())?
                }
                result => result?,
            };
            Ok(Self(fd.into()))
        }

        pub(super) fn sync(&self) -> io::Result<()> {
            self.0.sync_all()
        }

        pub(super) fn quarantine(
            &self,
            target: &OsStr,
            work: &Self,
            backup: &OsStr,
        ) -> io::Result<()> {
            renameat(&self.0, target, &work.0, backup)?;
            Ok(())
        }

        pub(super) fn publish(
            &self,
            target: &OsStr,
            work: &Self,
            source: &OsStr,
        ) -> io::Result<()> {
            linkat(&work.0, source, &self.0, target, AtFlags::empty())?;
            Ok(())
        }

        fn stat(&self, name: &OsStr) -> io::Result<Option<Stat>> {
            match statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => Ok(Some(stat)),
                Err(rustix::io::Errno::NOENT) => Ok(None),
                Err(error) => Err(error.into()),
            }
        }

        pub(super) fn is_file(&self, name: &OsStr) -> io::Result<bool> {
            Ok(self
                .stat(name)?
                .is_some_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile))
        }

        pub(super) fn exists(&self, name: &OsStr) -> io::Result<bool> {
            Ok(self.stat(name)?.is_some())
        }

        pub(super) fn restore(
            &self,
            target: &OsStr,
            work: &Self,
            backup: &OsStr,
        ) -> io::Result<()> {
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{RenameFlags, renameat_with};
                renameat_with(&work.0, backup, &self.0, target, RenameFlags::NOREPLACE)?;
                self.sync()?;
            }
            #[cfg(not(target_os = "linux"))]
            {
                if !self.same_file(target, work, backup)? {
                    self.publish(target, work, backup)?;
                }
                self.sync()?;
                rustix::fs::unlinkat(&work.0, backup, AtFlags::empty())?;
            }
            work.sync()
        }

        pub(super) fn same_file(
            &self,
            target: &OsStr,
            work: &Self,
            source: &OsStr,
        ) -> io::Result<bool> {
            let Some(a) = self.stat(target)? else {
                return Ok(false);
            };
            let Some(b) = work.stat(source)? else {
                return Ok(false);
            };
            Ok((a.st_dev, a.st_ino) == (b.st_dev, b.st_ino))
        }
    }
}

#[cfg(not(unix))]
mod platform {
    use super::{ErrorKind, OsStr, Path, fs, io};
    use std::path::PathBuf;

    pub(super) struct Dir(PathBuf);

    impl Dir {
        pub(super) fn open(path: &Path) -> io::Result<Self> {
            if !fs::symlink_metadata(path)?.is_dir() {
                return Err(ErrorKind::NotADirectory.into());
            }
            Ok(Self(path.to_owned()))
        }

        pub(super) fn duplicate(&self) -> io::Result<Self> {
            Self::open(&self.0)
        }

        pub(super) fn child(&self, name: &OsStr, create: bool) -> io::Result<Self> {
            let path = self.0.join(name);
            if create {
                match fs::create_dir(&path) {
                    Ok(()) => (),
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
                    Err(error) => return Err(error),
                }
            }
            Self::open(&path)
        }

        pub(super) fn sync(&self) -> io::Result<()> {
            super::sync_dir(&self.0)
        }

        pub(super) fn quarantine(
            &self,
            target: &OsStr,
            work: &Self,
            backup: &OsStr,
        ) -> io::Result<()> {
            Self::open(&self.0)?;
            fs::rename(self.0.join(target), work.0.join(backup))
        }

        pub(super) fn publish(
            &self,
            target: &OsStr,
            work: &Self,
            source: &OsStr,
        ) -> io::Result<()> {
            Self::open(&self.0)?;
            fs::hard_link(work.0.join(source), self.0.join(target))
        }

        fn metadata(&self, name: &OsStr) -> io::Result<Option<fs::Metadata>> {
            match fs::symlink_metadata(self.0.join(name)) {
                Ok(meta) => Ok(Some(meta)),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        }

        pub(super) fn is_file(&self, name: &OsStr) -> io::Result<bool> {
            Ok(self.metadata(name)?.is_some_and(|meta| meta.is_file()))
        }

        pub(super) fn exists(&self, name: &OsStr) -> io::Result<bool> {
            Ok(self.metadata(name)?.is_some())
        }

        pub(super) fn restore(
            &self,
            target: &OsStr,
            work: &Self,
            backup: &OsStr,
        ) -> io::Result<()> {
            if !self.same_file(target, work, backup)? {
                self.publish(target, work, backup)?;
            }
            fs::remove_file(work.0.join(backup))
        }

        pub(super) fn same_file(
            &self,
            target: &OsStr,
            work: &Self,
            source: &OsStr,
        ) -> io::Result<bool> {
            let target = self.0.join(target);
            match fs::symlink_metadata(&target) {
                Ok(meta) if meta.is_file() => same_file::is_same_file(target, work.0.join(source)),
                Ok(_) => Ok(false),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error),
            }
        }
    }
}

use platform::Dir;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wabbajack::runner::deploy_mo2_to_game_tracked;
    use modde_core::hash::sha256_hex;

    #[tokio::test]
    async fn retry_recovers_published_files_and_preserves_a_displaced_foreign_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().canonicalize().unwrap();
        let scratch = game.join(".modde-deploy-test");
        let inventory = game.join("state/inventory.json");
        fs::create_dir(&scratch).unwrap();
        let package = WabbajackPackageDigests {
            package_sha256: "a".repeat(64),
            package_xxhash64_b64: String::new(),
            modlist_json_sha256: String::new(),
            package_size: 0,
            manifest_id: String::new(),
        };
        let pending = Pending {
            game_dir: game.clone(),
            scratch: ".modde-deploy-test".into(),
            package: package.clone(),
            changes: vec![
                Change {
                    relative: "published.dll".into(),
                    old: Some(sha256_hex(b"old")),
                    new: Some(sha256_hex(b"new")),
                },
                Change {
                    relative: "obsolete.dll".into(),
                    old: Some(sha256_hex(b"owned")),
                    new: None,
                },
            ],
        };
        fs::write(game.join("published.dll"), b"old").unwrap();
        fs::write(prepared(&scratch, 0), b"new").unwrap();
        atomic_json(&path(&inventory), &pending).unwrap();
        apply_change(
            &Dir::open(&game).unwrap(),
            &Dir::open(&scratch).unwrap(),
            &scratch,
            0,
            &pending.changes[0],
        )
        .await
        .unwrap();

        // A writer swapped the obsolete file before its quarantine. Another
        // writer occupied the name before we could put the first file back.
        fs::write(scratch.join("old-1"), b"displaced user file").unwrap();
        fs::write(game.join("obsolete.dll"), b"concurrent replacement").unwrap();
        assert!(pending.finish(&game, &inventory).await.is_err());
        assert_eq!(fs::read(game.join("published.dll")).unwrap(), b"new");
        assert_eq!(
            fs::read(scratch.join("old-1")).unwrap(),
            b"displaced user file"
        );
        assert_eq!(
            fs::read(game.join("obsolete.dll")).unwrap(),
            b"concurrent replacement"
        );
        assert!(!inventory.exists());

        fs::rename(game.join("obsolete.dll"), game.join("saved-by-user")).unwrap();
        let staging = game.join("staging");
        fs::create_dir_all(staging.join("mods/A")).unwrap();
        fs::write(staging.join("mods/A/published.dll"), b"new").unwrap();
        let inventory_state = deploy_mo2_to_game_tracked(&staging, &game, &package, &inventory)
            .await
            .unwrap();
        assert_eq!(
            inventory_state.files[Path::new("published.dll")],
            sha256_hex(b"new")
        );
        assert!(
            !inventory_state
                .files
                .contains_key(Path::new("obsolete.dll"))
        );
        assert_eq!(
            fs::read(game.join("obsolete.dll")).unwrap(),
            b"displaced user file"
        );
        assert_eq!(
            fs::read(game.join("saved-by-user")).unwrap(),
            b"concurrent replacement"
        );
        assert!(!path(&inventory).exists());
        assert!(!scratch.exists());
    }
}

//! Core data types for the mod installer pipeline.
//!
//! An install is a three-stage process:
//!
//! 1. **Analyze** — inspect an extracted archive and decide how to stage it.
//!    Produces an [`InstallPlan`].
//! 2. **Execute** — move files from the staging dir into the mod's store dir
//!    per the plan, producing the concrete [`StagedFile`] list.
//! 3. **Record** — persist the method + file manifest into the database so
//!    uninstalls can be precise.
//!
//! The [`InstallMethod`] enum is the extensibility point: when detection
//! cannot classify a mod, callers dump a dossier and a Claude Code skill
//! extends this enum with a new variant + detection rule.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// How a mod's files should be laid out in the store.
///
/// Variants are ordered by detection specificity — game-specific layouts
/// (`REDmod`) take precedence over generic ones (`BareExtract`) so that e.g.
/// a Cyberpunk mod containing both `info.json` and a `Data/` folder is
/// identified as `REDmod` rather than a Bethesda bare-extract.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstallMethod {
    /// Archive contents map 1:1 to the game's mod dir (e.g. loose files
    /// that drop straight into Skyrim's `Data/`).
    BareExtract,

    /// Archive contains a content root directory that should be stripped
    /// before staging. Example: `Data/Foo.esp` stages as `Foo.esp` for games
    /// whose deploy root is already `Data/`.
    StripContentRoot { root: String },

    /// Archive root is one directory-style mod. Files are staged under a
    /// stable mod directory, usually the store directory name.
    DirectoryMod { directory_name: Option<String> },

    /// Archive root is one directory-style mod whose stable directory name
    /// is read from an XML marker such as Bannerlord's `SubModule.xml`.
    DirectoryModFromXml {
        marker: PathBuf,
        id_attr: String,
        fallback_name: Option<String>,
    },

    /// Archive contains multiple game-root overlay directories such as
    /// `mods/`, `dlc/`, and `bin/`.
    MultiRootOverlay { roots: Vec<String> },

    /// Archive contains one or more loose files that should stage directly
    /// into the game's resolved mod root.
    SingleFileSet,

    /// FOMOD installer. `module_config` points at the archive-relative
    /// `fomod/ModuleConfig.xml`. `config_toml` is a TOML-serialized
    /// `fomod_oxide::DeclarativeConfig` describing the chosen options —
    /// `None` means the UI wizard still has to run before execution.
    Fomod {
        module_config: PathBuf,
        config_toml: Option<String>,
    },

    /// `REDmod` package (Cyberpunk 2077). `manifest` is the archive-relative
    /// `info.json` that `REDmod` ships with.
    REDmod { manifest: PathBuf },

    /// BAIN (Wrye Bash) layout: numbered option subdirs like `00 Core`,
    /// `01 Option`. `selected_subdirs` lists which options to stage —
    /// `Vec::new()` means the UI wizard still has to run.
    Bain { selected_subdirs: Vec<String> },

    /// Proxy DLL / overlay (e.g. dxvk, ENB). Files go into the game's
    /// `executable_dir`. `target_dir_hint` is a human-readable hint like
    /// `"game root"` used by the UI.
    DllOverlay { target_dir_hint: String },

    /// Placeholder for future script-merge support. `merge_group` is an
    /// identifier shared by every mod that participates in the same merge;
    /// `base` is the install method that would apply without the merge.
    /// Execution today just stages files per `base` and tags them with
    /// the merge group — actual merging will be wired in later.
    ScriptMerge {
        merge_group: String,
        base: Box<InstallMethod>,
    },

    /// Mod ships files that belong in a plugin-supplied alternate root
    /// rather than the game install dir. The canonical case is
    /// per-user config tweak packs (UE4/UE5 `Saved/Config`, Bethesda
    /// `Documents/My Games/<Game>` INIs), but the variant is generic:
    /// `target_id` is whatever id the game plugin advertised via
    /// `GamePlugin::deploy_targets`, and the deploy step resolves it
    /// to a real path through `GamePlugin::resolve_deploy_target`.
    ///
    /// Files are staged unchanged into the mod's store dir (same as
    /// `BareExtract`); the routing only differs at *deploy* time.
    UserConfigOverlay { target_id: String },

    /// Detection failed. `reason` is a short human-readable string and a
    /// dossier has been (or should be) written so a skill can extend the
    /// installer to handle this layout.
    Unknown { reason: String },
}

impl InstallMethod {
    /// Short label used in logs and the UI.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            InstallMethod::BareExtract => "bare",
            InstallMethod::StripContentRoot { .. } => "strip-content-root",
            InstallMethod::DirectoryMod { .. } => "directory-mod",
            InstallMethod::DirectoryModFromXml { .. } => "directory-mod-xml",
            InstallMethod::MultiRootOverlay { .. } => "multi-root-overlay",
            InstallMethod::SingleFileSet => "single-file-set",
            InstallMethod::Fomod { .. } => "fomod",
            InstallMethod::REDmod { .. } => "redmod",
            InstallMethod::Bain { .. } => "bain",
            InstallMethod::DllOverlay { .. } => "dll-overlay",
            InstallMethod::ScriptMerge { .. } => "script-merge",
            InstallMethod::UserConfigOverlay { .. } => "user-config-overlay",
            InstallMethod::Unknown { .. } => "unknown",
        }
    }

    /// `true` if `execute` can proceed without any further user input.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        match self {
            InstallMethod::BareExtract
            | InstallMethod::StripContentRoot { .. }
            | InstallMethod::DirectoryMod { .. }
            | InstallMethod::DirectoryModFromXml { .. }
            | InstallMethod::MultiRootOverlay { .. }
            | InstallMethod::SingleFileSet
            | InstallMethod::REDmod { .. }
            | InstallMethod::DllOverlay { .. }
            | InstallMethod::UserConfigOverlay { .. } => true,
            InstallMethod::Fomod { config_toml, .. } => config_toml.is_some(),
            InstallMethod::Bain {
                selected_subdirs, ..
            } => !selected_subdirs.is_empty(),
            InstallMethod::ScriptMerge { base, .. } => base.is_ready(),
            InstallMethod::Unknown { .. } => false,
        }
    }
}

/// A complete install description produced by [`super::analyze::analyze`] and
/// consumed by [`super::execute::execute`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallPlan {
    pub method: InstallMethod,

    /// Archive wrapper directory (e.g. `ModName-1.0/`). Method paths are
    /// relative to this directory; staged file origins still include it.
    #[serde(default)]
    pub strip_prefix: Option<PathBuf>,

    /// xxh64 of the original downloaded archive. Used by the dossier dump
    /// and for future dedup / verification.
    pub source_archive_hash: String,

    /// The concrete file manifest for this mod, populated by `execute`.
    /// Empty until execution completes.
    #[serde(default)]
    pub staged_files: Vec<StagedFile>,
}

/// A single file staged into a mod's store directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StagedFile {
    /// Path relative to the mod's store directory — the canonical key
    /// used by uninstall.
    pub rel_path: String,

    /// Path inside the original archive (before any `strip_prefix` or
    /// FOMOD selection). Useful for reproducing the install, and for the
    /// dossier dump when something goes wrong later.
    pub origin_rel_path: String,

    pub size: u64,

    /// Reserved for future script-merge work. When `Some`, this file
    /// participated in a named merge group; uninstall still removes it
    /// normally but a future re-merge command can replay the group.
    #[serde(default)]
    pub merge_group: Option<String>,
}

/// Persistent install state for a mod row.
///
/// Stored in `profile_mods.install_status` as a lowercase string. Used by
/// the UI to show the correct action button (install / retry / resume).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallStatus {
    /// Files are staged and tracked in `installed_mod_files`.
    Installed,
    /// Detection failed; dossier written. User/skill must extend the
    /// installer before retry is possible.
    Unknown,
    /// Detection succeeded but execution needs user input (FOMOD wizard,
    /// BAIN option picker). The archive is extracted to a staging dir.
    PendingUserInput,
    /// Execution started but failed partway. Store dir may hold partial
    /// files; uninstall should clean them up before retry.
    Failed,
}

impl InstallStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            InstallStatus::Installed => "installed",
            InstallStatus::Unknown => "unknown",
            InstallStatus::PendingUserInput => "pending_user_input",
            InstallStatus::Failed => "failed",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "installed" => Some(Self::Installed),
            "unknown" => Some(Self::Unknown),
            "pending_user_input" => Some(Self::PendingUserInput),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Errors raised by [`super::analyze::analyze`] and
/// [`super::execute::execute`].
#[derive(Debug, thiserror::Error)]
pub enum InstallerError {
    #[error("I/O error during install: {0}")]
    Io(#[from] std::io::Error),

    #[error("archive extraction failed: {0}")]
    Extract(String),

    #[error("installer requires user input ({method}) — run the wizard first")]
    RequiresUserInput { method: &'static str },

    #[error("unknown install method: {reason}")]
    UnknownMethod { reason: String },

    #[error("plan references a file that is not present in the staging dir: {0}")]
    MissingFile(String),

    #[error("FOMOD installer error: {0}")]
    FomodError(String),
}

pub type InstallerResult<T> = std::result::Result<T, InstallerError>;

//! Managed patcher execution shared by CLI and MCP.

mod fs_ops;
mod pipeline;
mod process;

#[cfg(test)]
mod tests;

pub use fs_ops::{require_profile_id, stage_generated_dir};
pub use pipeline::{
    PatcherRun, StageOutcome, load_stage_manifests, other_profile_output_links, owned_output_links,
    reset_managed_outputs, run_enabled_pipeline, run_stage, validate_stage_definition,
    validate_stage_runtime, validate_synthesis_game, validated_enabled_stages,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileFingerprint {
    sha256: String,
}

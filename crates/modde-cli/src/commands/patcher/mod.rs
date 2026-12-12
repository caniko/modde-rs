//! Patcher command entrypoint and shared types.

mod handlers;

pub use handlers::{
    handle_add_command, handle_add_synthesis, handle_list, handle_remove, handle_reorder,
    handle_run, handle_run_stage, handle_set_enabled, handle_validate, run_enabled_for_deploy_at,
};

pub(crate) async fn validate_for_deploy(
    pm: &modde_core::profile::ProfileManager,
    profile: &modde_core::Profile,
    plugin: &dyn modde_games::GamePlugin,
) -> anyhow::Result<()> {
    modde_games::patcher::validated_enabled_stages(pm, profile, plugin).await?;
    Ok(())
}

use anyhow::{Context, Result};
use serde_json::json;

use super::HdrOutput;
use crate::tools::{GameTool, ToolConfig, renodx, reshade::RESHADE};

/// The exact release and optional verified add-on selected during planning.
pub struct Upgrade {
    pub tag: String,
    pub asset: String,
    pub addon: Option<renodx::Selection>,
    pub manual: bool,
}

impl Upgrade {
    pub async fn select(game: &str, config: &ToolConfig, output: HdrOutput) -> Result<Self> {
        let arch = config
            .get_str("architecture")
            .context("missing game architecture")?;
        let manual = config
            .get_str("renodx_addon")
            .is_some_and(|s| !s.is_empty() && Some(s) != config.get_str("_auto_renodx"));
        let addon = if !manual && output == HdrOutput::Active {
            renodx::automatic(game, arch).await?
        } else {
            None
        };
        let full = manual || addon.is_some();
        let latest = RESHADE
            .list_releases()
            .await?
            .into_iter()
            .next()
            .context("no ReShade release")?;
        let asset = latest
            .assets
            .into_iter()
            .find(|a| a.name.ends_with("_Addon.exe") == full)
            .context("no matching ReShade build")?
            .name;
        Ok(Self {
            tag: latest.tag,
            asset,
            addon,
            manual,
        })
    }

    pub async fn install(self, game: &str, mut config: ToolConfig) -> Result<ToolConfig> {
        renodx::clear_automatic(&mut config.settings);
        let arch = config
            .get_str("architecture")
            .context("missing game architecture")?;
        let path = match self.addon {
            Some(selection) => Some(selection.download(arch).await?),
            None => None,
        };
        config = RESHADE
            .install_release(game, config, &self.tag, &self.asset)
            .await?;
        config.set("_auto_release", json!(self.tag));
        if let Some(path) = path {
            config.set("renodx_addon", json!(path));
            config.set("_auto_renodx", json!(path));
        }
        Ok(config)
    }
}

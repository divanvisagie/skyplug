#![doc = include_str!("../README.md")]

use std::path::PathBuf;

use anyhow::Result;

pub mod armour;
pub mod assets;
pub mod bsa;
pub mod conditions;
pub mod dds;
pub mod dialogue;
pub mod face;
pub mod hair;
pub mod nif;
pub mod npc;
pub mod npcstats;
pub mod outfit;
pub mod paint;
pub mod paintpacks;
pub mod plugins;
pub mod racemenu;
pub mod records;
pub mod render;
pub mod saves;
pub mod steam;
pub mod tri;
pub mod voice;
pub mod world;

pub use steam::{DEFAULT_APPID, Edition, GameInstall};

/// Every on-disk location the rest of the crate needs, resolved once from
/// a [`GameInstall`].
#[derive(Debug, Clone)]
pub struct GamePaths {
    pub data_dir: PathBuf,
    pub plugins_txt: PathBuf,
    pub ccc_path: PathBuf,
    pub saves_dir: PathBuf,
    pub edition: Edition,
    /// The Wine prefix the user files are in; `None` on Windows, where
    /// they're in the user's own folders.
    pub prefix: Option<PathBuf>,
}

impl GamePaths {
    pub fn new(install: &GameInstall, appid: &str) -> Self {
        GamePaths {
            data_dir: install.data_dir(),
            plugins_txt: install.plugins_txt_path(appid),
            ccc_path: install.ccc_path(),
            saves_dir: install.saves_dir(appid),
            edition: install.edition,
            prefix: install.wine_prefix(appid),
        }
    }

    /// Auto-detect the install owning `appid` and resolve its paths.
    pub fn detect(appid: &str) -> Result<Self> {
        Ok(Self::new(&steam::find_game_install(appid)?, appid))
    }

    /// A resolver that finds assets (meshes, textures) the way the game does:
    /// see [`assets::AssetResolver::for_game`].
    pub fn asset_resolver(&self) -> Result<assets::AssetResolver> {
        assets::AssetResolver::for_game(self)
    }

    /// Scan Data, read Plugins.txt and Skyrim.ccc, and merge them into the
    /// per-plugin status view (see [`plugins::build_status`]).
    pub fn plugin_status(&self) -> Result<Vec<plugins::PluginStatus>> {
        let data_plugins = plugins::scan_data_plugins(&self.data_dir)?;
        let plugins_txt = plugins::parse_plugins_txt(&self.plugins_txt)?;
        let ccc = plugins::parse_ccc(&self.ccc_path)?;
        Ok(plugins::build_status(&data_plugins, &plugins_txt, &ccc))
    }
}

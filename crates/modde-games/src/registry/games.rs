#![allow(clippy::wildcard_imports)]
#[cfg(any(
    feature = "bethesda",
    feature = "cyberpunk",
    feature = "gamebryo",
    feature = "decima",
    feature = "bg3",
    feature = "oblivion-remastered",
    feature = "ue4",
    feature = "witcher3"
))]
use super::classifiers::*;
use super::*;

#[cfg(any(
    feature = "bethesda",
    feature = "cyberpunk",
    feature = "decima",
    feature = "ue4",
    feature = "witcher3"
))]
use crate::tools::optiscaler::wiki;

pub const SUPPORTED_GAME_IDS: &[&str] = &[
    #[cfg(feature = "bethesda")]
    "skyrim-se",
    #[cfg(feature = "bethesda")]
    "skyrim-ae",
    #[cfg(feature = "bethesda")]
    "fallout4",
    #[cfg(feature = "bethesda")]
    "fallout76",
    #[cfg(feature = "bethesda")]
    "starfield",
    #[cfg(feature = "cyberpunk")]
    "cyberpunk2077",
    #[cfg(feature = "ue4")]
    "stellar-blade",
    #[cfg(feature = "bg3")]
    "baldurs-gate3",
    #[cfg(feature = "stardew")]
    "stardew-valley",
    #[cfg(feature = "gamebryo")]
    "fallout-new-vegas",
    #[cfg(feature = "gamebryo")]
    "oblivion",
    #[cfg(feature = "oblivion-remastered")]
    "oblivion-remastered",
    #[cfg(feature = "bannerlord")]
    "bannerlord",
    #[cfg(feature = "witcher3")]
    "witcher3",
    #[cfg(feature = "ue4")]
    "subnautica2",
    #[cfg(feature = "ue4")]
    "duneawakening",
    #[cfg(feature = "decima")]
    crate::decima::ID,
];

pub static GAME_REGISTRY: &[GameRegistration] = &[
    #[cfg(feature = "bethesda")]
    GameRegistration {
        game_id: "skyrim-se",
        display_name: "The Elder Scrolls V: Skyrim Special Edition",
        engine: EngineFamily::Bethesda,
        launcher: LauncherIds {
            steam_app_id: Some("489830"),
            steam_dir: Some("Skyrim Special Edition"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &["SkyrimSpecialEdition", "SkyrimSE"],
        nexus_domain: Some("skyrimspecialedition"),
        nexus_game_id: Some(1704),
        supports_save_profiles: true,
        plugin: &crate::bethesda::SKYRIM_SE,
        scanner: Some(&crate::bethesda::scanner::SKYRIM_SCANNER),
        save_tracker: Some(&crate::bethesda::saves::SKYRIM_SAVE_TRACKER),
        save_dependency_analyzer: Some(&crate::bethesda::save_analysis::SKYRIM_SAVE_ANALYZER),
        collision_classifier: Some(bethesda_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[wiki::SKYRIM_SE.profile()],
    },
    #[cfg(feature = "bethesda")]
    GameRegistration {
        game_id: "skyrim-ae",
        display_name: "The Elder Scrolls V: Skyrim Anniversary Edition",
        engine: EngineFamily::Bethesda,
        launcher: LauncherIds {
            // AE shares the SE app and install dir. Launcher detection reports
            // skyrim-se by default; users can still select skyrim-ae explicitly.
            steam_app_id: None,
            steam_dir: None,
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &["SkyrimAnniversaryEdition", "SkyrimAE"],
        nexus_domain: Some("skyrimspecialedition"),
        nexus_game_id: Some(1704),
        supports_save_profiles: true,
        plugin: &crate::bethesda::SKYRIM_AE,
        scanner: Some(&crate::bethesda::scanner::SKYRIM_SCANNER),
        save_tracker: Some(&crate::bethesda::saves::SKYRIM_SAVE_TRACKER),
        save_dependency_analyzer: Some(&crate::bethesda::save_analysis::SKYRIM_SAVE_ANALYZER),
        collision_classifier: Some(bethesda_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[],
    },
    #[cfg(feature = "bethesda")]
    GameRegistration {
        game_id: "fallout4",
        display_name: "Fallout 4",
        engine: EngineFamily::Bethesda,
        launcher: LauncherIds {
            steam_app_id: Some("377160"),
            steam_dir: Some("Fallout 4"),
            heroic_gog_app_id: Some("1998527297"),
            heroic_epic_app_id: None,
        },
        wabbajack_names: &["Fallout4"],
        nexus_domain: Some("fallout4"),
        nexus_game_id: Some(1151),
        supports_save_profiles: true,
        plugin: &crate::bethesda::FALLOUT4,
        scanner: Some(&crate::bethesda::scanner::FALLOUT4_SCANNER),
        save_tracker: Some(&crate::bethesda::saves::FALLOUT4_SAVE_TRACKER),
        save_dependency_analyzer: Some(&crate::bethesda::save_analysis::FALLOUT4_SAVE_ANALYZER),
        collision_classifier: Some(bethesda_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[],
    },
    #[cfg(feature = "bethesda")]
    GameRegistration {
        game_id: "fallout76",
        display_name: "Fallout 76",
        engine: EngineFamily::Bethesda,
        launcher: LauncherIds {
            steam_app_id: Some("1151340"),
            steam_dir: Some("Fallout76"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &["Fallout76"],
        nexus_domain: Some("fallout76"),
        nexus_game_id: Some(2590),
        supports_save_profiles: true,
        plugin: &crate::bethesda::FALLOUT76,
        scanner: Some(&crate::bethesda::scanner::FALLOUT76_SCANNER),
        save_tracker: Some(&crate::bethesda::saves::FALLOUT76_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(bethesda_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[],
    },
    #[cfg(feature = "bethesda")]
    GameRegistration {
        game_id: "starfield",
        display_name: "Starfield",
        engine: EngineFamily::Bethesda,
        launcher: LauncherIds {
            steam_app_id: Some("1716740"),
            steam_dir: Some("Starfield"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &["Starfield"],
        nexus_domain: Some("starfield"),
        nexus_game_id: Some(4187),
        supports_save_profiles: true,
        plugin: &crate::bethesda::STARFIELD,
        scanner: Some(&crate::bethesda::scanner::STARFIELD_SCANNER),
        save_tracker: Some(&crate::bethesda::saves::STARFIELD_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(bethesda_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[],
    },
    #[cfg(feature = "cyberpunk")]
    GameRegistration {
        game_id: "cyberpunk2077",
        display_name: "Cyberpunk 2077",
        engine: EngineFamily::CyberpunkRedEngine,
        launcher: LauncherIds {
            steam_app_id: Some("1091500"),
            steam_dir: Some("Cyberpunk 2077"),
            heroic_gog_app_id: Some("1423049311"),
            heroic_epic_app_id: Some("Ginger"),
        },
        wabbajack_names: &["Cyberpunk2077"],
        nexus_domain: Some("cyberpunk2077"),
        nexus_game_id: Some(3333),
        supports_save_profiles: true,
        plugin: &crate::cyberpunk::CYBERPUNK2077,
        scanner: Some(&crate::cyberpunk::scanner::CYBERPUNK_SCANNER),
        save_tracker: Some(&crate::cyberpunk::saves::CYBERPUNK_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(cyberpunk_collision_classifier),
        hot_deploy: HotDeploySupport::Experimental,
        optiscaler_profiles: &[wiki::CYBERPUNK.profile()],
    },
    #[cfg(feature = "ue4")]
    GameRegistration {
        game_id: "stellar-blade",
        display_name: "Stellar Blade",
        engine: EngineFamily::Unreal4,
        launcher: LauncherIds {
            steam_app_id: Some("3489700"),
            steam_dir: Some("Stellar Blade"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &["StellarBlade"],
        nexus_domain: Some("stellarblade"),
        // nexus_game_id intentionally None: the numeric Nexus game id is
        // not exposed publicly. The domain alone is enough for URL-based
        // installs and update-tracking; only the UI's "Browse Nexus"
        // picker requires the numeric id, so Stellar Blade will be
        // hidden from that picker until we can confirm the value.
        nexus_game_id: None,
        supports_save_profiles: true,
        plugin: &crate::ue4::STELLAR_BLADE,
        scanner: Some(&crate::ue4::scanner::STELLAR_BLADE_SCANNER),
        save_tracker: Some(&crate::ue4::saves::STELLAR_BLADE_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(ue4_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[wiki::STELLAR_BLADE.profile()],
    },
    #[cfg(feature = "bg3")]
    GameRegistration {
        game_id: "baldurs-gate3",
        display_name: "Baldur's Gate 3",
        engine: EngineFamily::Larian,
        launcher: LauncherIds {
            steam_app_id: Some("1086940"),
            steam_dir: Some("Baldurs Gate 3"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &[],
        nexus_domain: Some("baldursgate3"),
        nexus_game_id: None,
        supports_save_profiles: true,
        plugin: &crate::bg3::BALDURS_GATE3,
        scanner: Some(&crate::bg3::scanner::BG3_SCANNER),
        save_tracker: Some(&crate::bg3::saves::BG3_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(pak_collision_classifier),
        hot_deploy: HotDeploySupport::Experimental,
        optiscaler_profiles: &[],
    },
    #[cfg(feature = "stardew")]
    GameRegistration {
        game_id: "stardew-valley",
        display_name: "Stardew Valley",
        engine: EngineFamily::Smapi,
        launcher: LauncherIds {
            steam_app_id: Some("413150"),
            steam_dir: Some("Stardew Valley"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &[],
        nexus_domain: Some("stardewvalley"),
        nexus_game_id: None,
        supports_save_profiles: true,
        plugin: &crate::stardew::STARDEW_VALLEY,
        scanner: Some(&crate::stardew::scanner::STARDEW_SCANNER),
        save_tracker: Some(&crate::stardew::saves::STARDEW_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(generic_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[],
    },
    #[cfg(feature = "gamebryo")]
    GameRegistration {
        game_id: "fallout-new-vegas",
        display_name: "Fallout: New Vegas",
        engine: EngineFamily::Gamebryo,
        launcher: LauncherIds {
            steam_app_id: Some("22380"),
            steam_dir: Some("Fallout New Vegas"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &["FalloutNewVegas", "FalloutNV"],
        nexus_domain: Some("newvegas"),
        nexus_game_id: None,
        supports_save_profiles: true,
        plugin: &crate::gamebryo::FALLOUT_NEW_VEGAS,
        scanner: Some(&crate::gamebryo::scanner::FALLOUT_NEW_VEGAS_SCANNER),
        save_tracker: Some(&crate::gamebryo::saves::GAMEBRYO_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(gamebryo_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[],
    },
    #[cfg(feature = "gamebryo")]
    GameRegistration {
        game_id: "oblivion",
        display_name: "The Elder Scrolls IV: Oblivion",
        engine: EngineFamily::Gamebryo,
        launcher: LauncherIds {
            steam_app_id: Some("22330"),
            steam_dir: Some("Oblivion"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &["Oblivion"],
        nexus_domain: Some("oblivion"),
        nexus_game_id: None,
        supports_save_profiles: true,
        plugin: &crate::gamebryo::OBLIVION,
        scanner: Some(&crate::gamebryo::scanner::OBLIVION_SCANNER),
        save_tracker: Some(&crate::gamebryo::saves::GAMEBRYO_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(gamebryo_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[],
    },
    #[cfg(feature = "oblivion-remastered")]
    GameRegistration {
        game_id: "oblivion-remastered",
        display_name: "The Elder Scrolls IV: Oblivion Remastered",
        engine: EngineFamily::Unreal4,
        launcher: LauncherIds {
            steam_app_id: Some("2623190"),
            steam_dir: Some("Oblivion Remastered"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &["OblivionRemastered"],
        nexus_domain: Some("oblivionremastered"),
        nexus_game_id: None,
        supports_save_profiles: true,
        plugin: &crate::oblivion_remastered::OBLIVION_REMASTERED,
        scanner: Some(&crate::oblivion_remastered::scanner::OBLIVION_REMASTERED_SCANNER),
        save_tracker: Some(&crate::oblivion_remastered::saves::OBLIVION_REMASTERED_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(pak_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[],
    },
    #[cfg(feature = "bannerlord")]
    GameRegistration {
        game_id: "bannerlord",
        display_name: "Mount & Blade II: Bannerlord",
        engine: EngineFamily::Bannerlord,
        launcher: LauncherIds {
            steam_app_id: Some("261550"),
            steam_dir: Some("Mount & Blade II Bannerlord"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &[],
        nexus_domain: Some("mountandblade2bannerlord"),
        nexus_game_id: None,
        supports_save_profiles: true,
        plugin: &crate::bannerlord::BANNERLORD,
        scanner: Some(&crate::bannerlord::scanner::BANNERLORD_SCANNER),
        save_tracker: Some(&crate::bannerlord::saves::BANNERLORD_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(generic_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[],
    },
    #[cfg(feature = "witcher3")]
    GameRegistration {
        game_id: "witcher3",
        display_name: "The Witcher 3: Wild Hunt",
        engine: EngineFamily::Witcher,
        launcher: LauncherIds {
            steam_app_id: Some("292030"),
            steam_dir: Some("The Witcher 3"),
            heroic_gog_app_id: Some("1495134320"),
            heroic_epic_app_id: None,
        },
        wabbajack_names: &[],
        nexus_domain: Some("witcher3"),
        nexus_game_id: None,
        supports_save_profiles: true,
        plugin: &crate::witcher3::WITCHER3,
        scanner: Some(&crate::witcher3::scanner::WITCHER3_SCANNER),
        save_tracker: Some(&crate::witcher3::saves::WITCHER3_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(witcher_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[wiki::WITCHER3.profile()],
    },
    #[cfg(feature = "ue4")]
    GameRegistration {
        game_id: "subnautica2",
        display_name: "Subnautica 2",
        engine: EngineFamily::Unreal4,
        launcher: LauncherIds {
            steam_app_id: Some("1962700"),
            steam_dir: Some("Subnautica2"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &[],
        nexus_domain: Some("subnautica2"),
        nexus_game_id: None,
        supports_save_profiles: true,
        plugin: &crate::ue4::SUBNAUTICA2,
        scanner: Some(&crate::ue4::scanner::SUBNAUTICA2_SCANNER),
        save_tracker: Some(&crate::ue4::saves::SUBNAUTICA2_SAVE_TRACKER),
        save_dependency_analyzer: None,
        collision_classifier: Some(ue4_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[wiki::SUBNAUTICA2.profile()],
    },
    #[cfg(feature = "ue4")]
    GameRegistration {
        game_id: "duneawakening",
        display_name: "Dune: Awakening",
        engine: EngineFamily::Unreal4,
        launcher: LauncherIds {
            steam_app_id: Some("1172710"),
            steam_dir: Some("DuneAwakening"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &[],
        nexus_domain: Some("duneawakening"),
        nexus_game_id: Some(7828),
        supports_save_profiles: false,
        plugin: &crate::ue4::DUNE_AWAKENING,
        scanner: Some(&crate::ue4::scanner::DUNE_AWAKENING_SCANNER),
        save_tracker: None,
        save_dependency_analyzer: None,
        collision_classifier: Some(ue4_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[],
    },
    #[cfg(feature = "decima")]
    GameRegistration {
        game_id: crate::decima::ID,
        display_name: crate::decima::TITLE,
        engine: EngineFamily::Generic,
        launcher: LauncherIds {
            steam_app_id: Some(crate::decima::STEAM_ID),
            steam_dir: Some("DEATH STRANDING DIRECTORS CUT"),
            heroic_gog_app_id: None,
            heroic_epic_app_id: None,
        },
        wabbajack_names: &[],
        nexus_domain: Some("deathstranding"),
        nexus_game_id: Some(3392),
        supports_save_profiles: true,
        plugin: &crate::decima::DEATH_STRANDING_DC,
        scanner: Some(&crate::decima::SCANNER),
        save_tracker: Some(&crate::decima::SAVES),
        save_dependency_analyzer: None,
        collision_classifier: Some(generic_collision_classifier),
        hot_deploy: HotDeploySupport::Unsupported,
        optiscaler_profiles: &[wiki::DEATH_STRANDING_DC.profile()],
    },
];

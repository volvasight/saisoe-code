pub mod agy_native;
pub mod claude_native;
pub mod codex_native;
pub mod engines;
pub mod muse_native;
pub mod pkg;
pub mod prefix;

pub use agy_native::{
    detect_agy_platform, inspect_native_agy_status, install_official_agy_native,
    write_agy_native_wrapper, NativeAgyInstallResult, NativeAgyStatus, AGY_UPDATER_BASE,
};
pub use claude_native::{
    detect_claude_platform, inspect_native_claude_status, install_official_claude_native,
    refresh_claude_native_wrapper, write_claude_native_wrapper, NativeClaudeInstallResult,
    NativeClaudeStatus, CLAUDE_RELEASES_BASE,
};
pub use codex_native::{
    detect_codex_target, inspect_native_codex_status, install_official_codex_native,
    refresh_codex_native_wrapper, write_codex_native_wrapper, NativeCodexInstallResult, NativeCodexStatus, CODEX_RELEASES_BASE,
};
pub use muse_native::{
    inspect_native_muse_status, install_official_muse_native, refresh_muse_native_wrapper,
    write_muse_native_wrapper, NativeMuseInstallResult, NativeMuseStatus, MUSE_CHANNEL_URL,
};
pub use engines::{
    detect_kilo_asset, inspect_all_native_engines, install_kilo_native,
    install_native_engine_by_id, is_known_engine_id, refresh_all_engine_wrappers, refresh_kilo_wrapper, write_hermes_wrapper,
    write_kilo_wrapper,
    write_npm_engine_wrapper, write_zcode_wrapper, NativeEngineInstallResult, NativeEngineStatus,
    KILO_RELEASES_BASE,
};
pub use pkg::{
    bootstrap_prefix, ensure_dns_files, InstalledPackage, PackageRecord, PkgManager,
    DEFAULT_GLIBC_REPO, DEFAULT_TERMUX_REPO, PRESETS,
};
pub use prefix::{
    bash_shim_status, ensure_bash_shim, ensure_shell_startup_readable, fix_tree_paths, parse_target_pkg, write_saisoe_shell_launcher, rewrite_bytes_in_place, rewrite_file_bytes, DEFAULT_SAISOE_PKG, TERMUX_PKG,
};

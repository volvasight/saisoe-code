pub mod agy_native;
pub mod claude_native;
pub mod codex_native;
pub mod engines;
pub mod hermes_native;
pub mod pkg;
pub mod prefix;
pub mod wrangler;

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
    refresh_codex_native_wrapper, write_codex_native_wrapper, NativeCodexInstallResult,
    NativeCodexStatus, CODEX_RELEASES_BASE,
};
pub use engines::{
    cleanup_removed_muse, inspect_all_native_engines, install_native_engine_by_id,
    is_known_engine_id,
    uninstall_engine_by_id,
    refresh_all_engine_wrappers, NativeEngineInstallResult, NativeEngineStatus,
};
pub use hermes_native::{
    inspect_native_hermes_status, install_hermes_native, refresh_hermes_wrappers,
    write_hermes_wrappers, NativeHermesInstallResult, NativeHermesStatus, HERMES_PINNED_COMMIT,
    HERMES_PINNED_VERSION,
};
pub use pkg::{
    bootstrap_prefix, ensure_dns_files, package_payload_ok, verified_installed_set,
    InstalledPackage, PackageRecord, PkgManager, DEFAULT_GLIBC_REPO, DEFAULT_TERMUX_REPO, PRESETS,
};
pub use prefix::{
    bash_shim_status, ensure_bash_shim, ensure_openssl_config, ensure_shell_startup_readable,
    fix_tree_paths, git_env, openssl_env, parse_target_pkg, rewrite_bytes_in_place, rewrite_file_bytes,
    write_saisoe_shell_launcher, DEFAULT_SAISOE_PKG, GIT_ENV_SNIPPET, OPENSSL_ENV_SNIPPET, TERMUX_PKG,
};
pub use wrangler::{
    install_wrangler, installed_wrangler_version, native_binary_npm_commands, native_binary_versions,
    uninstall_wrangler, wrangler_ready, write_wrangler_wrappers,
    WranglerInfo,
    WRANGLER_DESCRIPTION,
};

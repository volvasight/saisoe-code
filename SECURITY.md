# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `1.0.x` | Yes |
| `< 1.0.0` | No (please update to the latest release) |

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues.**

Instead, report them privately using GitHub's **Private Vulnerability Reporting** feature on this repository (**Security → Report a vulnerability**). Include:

- Affected component (`saisoe-daemon`, `saisoe-box`, `android/`, `web/`, OTA updater, etc.)
- Steps to reproduce or a minimal proof of concept
- Potential impact and any suggested remediation

We will acknowledge reports within **72 hours** and coordinate disclosure once a fix is released.

## Security Model Overview

- **Loopback-Only Local Daemon**: `saisoe-daemon` binds exclusively to `127.0.0.1:45207`. All `/api/*` and `/ws/*` routes require a per-install 256-bit random token and enforce `Host` / `Origin` checks against DNS rebinding and CSRF.
- **Limited Agent Tokens**: Agents and terminals receive a per-session token that only opens the routes behind the `saisoe_*` tools and `saisoe-open-url`, never the daemon's master token. This limits accidental leaks and misuse, but it is not a sandbox: every process runs under the app's single Android UID and can read the app's private files, including the master token.
- **API Keys per Engine**: Engines tied to one provider receive only that provider's saved key. Engines that support many providers, and terminals opened by the user, receive all saved keys.
- **Capability-Gated WebView Bridge**: Every `@JavascriptInterface` method on `SaisoeHost` requires a per-launch random capability token injected only on the loopback origin.
- **Encrypted Secret Storage**: User API keys are encrypted at rest via `AndroidKeyStore` (`AES-256-GCM`) and are never logged or written to project files.
- **Verified OTA Updates**:
  - Web Hot-OTA `.tar.gz` bundles require an exact 64-char SHA-256 match and reject path traversal (`..`, absolute paths), symlinks, hardlinks, and special files before staging.
  - Downloaded APKs require an exact SHA-256 match and are shared strictly read-only from `files/data/updates/` via `ApkFileProvider`.
  - Android enforces identical signing-key verification for every in-place APK update.
- **Unmodified Official CLI Binaries**: Third-party agent CLIs are downloaded from official upstream endpoints with checksum verification and are never patched or bundled.

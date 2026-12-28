# Contributing to SaIsoE Code

Thank you for helping improve SaIsoE Code! All bug reports, documentation improvements, and pull requests are welcome.

## Development Workflow

1. **Fork** the repository on GitHub.
2. **Create a branch** from `main`:
   ```bash
   git checkout -b feat/your-feature-name
   ```
3. **Make your changes** and keep commits focused and descriptive (Conventional Commits style preferred, e.g. `feat:`, `fix:`, `docs:`, `refactor:`, `chore:`).
4. **Verify locally** before opening a PR:
   ```bash
   # Rust workspace tests
   cargo test --workspace

   # Web UI typecheck & production build
   cd web && npm ci && npm run build
   ```
   If you changed Android Java/manifest files, also verify compilation:
   ```bash
   bash scripts/build-apk.sh --dev
   ```
5. **Open a Pull Request** targeting `main` and fill out the PR checklist.

## Project Conventions

- **100% Native Android (Zero PRoot)**: Do not introduce PRoot or Linux VM emulation layers.
- **No Bundled Proprietary Binaries**: Official third-party CLIs (`claude`, `opencode`, `agy`, `codex`) must be downloaded at runtime from official upstream sources with checksum verification.
- **Vanilla CSS Only**: Style the web workbench in `web/src/styles.css` using CSS custom properties for both `dark` and `light` themes — do not add TailwindCSS.
- **Pure Platform Android Java**: Keep `android/src/` free of AndroidX/Gradle dependencies so the Gradle-free `aapt2` + `javac --release 11` + `d8` pipeline stays fast and reproducible.
- **Mobile-First Ergonomics**: Maintain comfortable touch targets (`>= 36–44px`), single-row headers, bottom sheets on `< 960px`, and support for `window.__saisoeHandleBack()`.
- **Never Commit Secrets or Artifacts**: Never commit `keys/`, `*.jks`, `*.apk`, `dist/`, `build/`, or API tokens.

## Reporting Bugs & Requesting Features

Use the GitHub Issue templates so we can reproduce and prioritize quickly. For security issues, follow [`SECURITY.md`](SECURITY.md) instead of opening a public issue.

## License

By contributing, you agree that your contributions will be dual-licensed under `MIT OR Apache-2.0`.

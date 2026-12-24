# hangar-zero-modules

Official modular plugins and registry index for [Hangar Zero](https://github.com/NyaNyaMan/hangar-zero).

- Protocol contract: [`docs/PLUGIN_SPEC.md`](docs/PLUGIN_SPEC.md)
- npm scope: `@nyanyaman`
  - Registry index package: `@nyanyaman/hz-registry`
  - Modules:
    - `@nyanyaman/hz-text-encoding` (`offline`, zero runtime deps)
    - `@nyanyaman/hz-twitter-media` (`global`, requires `yt-dlp`, `ffmpeg`)

## Local Build & Packaging

```powershell
# Run workspace unit tests
cargo test --workspace

# Build release binaries and pack npm-layout .tgz bundles into dist/
node scripts/pack-and-update.mjs --module all --scope @nyanyaman --repo NyaNyaMan/hangar-zero-modules
```

Local test bundles are written to:
- `dist/hz-text-encoding-0.1.0.tgz`
- `dist/hz-twitter-media-0.1.0.tgz`

Import them directly in Hangar Zero via **模块仓库 → 导入本地包**.

## Automated Cloud Release

Configure `NPM_TOKEN` in **GitHub Repository Settings → Secrets and variables → Actions**, then either:
1. Manually run **Actions → Release Modules → Run workflow** (`module: all`, `publish_npm: true`), or
2. Push a tag matching `<module-id>-v<version>` (e.g. `text-encoding-v0.1.0`).

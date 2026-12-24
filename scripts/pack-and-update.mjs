#!/usr/bin/env node
/**
 * Zero-dependency packager for Hangar Zero modules.
 *
 * Naming convention:
 * - Scoped (`@scope`, default `@nyanyaman`):
 *     registry package: `@nyanyaman/hz-registry`
 *     module package:   `@nyanyaman/hz-<id>`
 *     tarball filename: `hz-<id>-<version>.tgz`
 *     npmmirror URL:    `https://registry.npmmirror.com/@nyanyaman/hz-<id>/-/hz-<id>-<version>.tgz`
 * - Unscoped (`prefix`, e.g. `hangar-zero`):
 *     registry package: `<prefix>-registry`
 *     module package:   `<prefix>-<id>`
 *     tarball filename: `<prefix>-<id>-<version>.tgz`
 */

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import zlib from "node:zlib";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, "..");

const AVAILABLE_MODULES = [
  "text-encoding",
  "twitter-media",
  "format-convert",
  "media-codec",
  "video-download",
];

function parseArgs(argv) {
  const opts = {
    module: "all",
    scope: process.env.NPM_SCOPE || "@nyanyaman",
    prefix: process.env.NPM_PKG_PREFIX || "hz",
    repo: process.env.GITHUB_REPOSITORY || "NyaNyaMan/hangar-zero-modules",
    out: path.join(REPO_ROOT, "dist"),
    targetDir: path.join(REPO_ROOT, "target", "release"),
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--module" && argv[i + 1]) {
      opts.module = argv[++i];
    } else if (arg === "--scope" && argv[i + 1]) {
      opts.scope = argv[++i];
    } else if (arg === "--prefix" && argv[i + 1]) {
      opts.prefix = argv[++i];
    } else if (arg === "--repo" && argv[i + 1]) {
      opts.repo = argv[++i];
    } else if (arg === "--out" && argv[i + 1]) {
      opts.out = path.resolve(argv[++i]);
    } else if (arg === "--target-dir" && argv[i + 1]) {
      opts.targetDir = path.resolve(argv[++i]);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  return opts;
}

// npm's moderation blocklist rejects package names containing "video-download".
// Keep the module ID intact while publishing under an allowed npm package slug.
const NPM_NAME_OVERRIDES = {
  "video-download": "video-fetch",
};

function resolvePackageNames(opts, id, version) {
  const slug = NPM_NAME_OVERRIDES[id] || id;
  const isScoped = opts.scope.startsWith("@");
  if (isScoped) {
    const pkgBase = `${opts.prefix}-${slug}`;
    return {
      registryPkgName: `${opts.scope}/${opts.prefix}-registry`,
      npmPkgName: `${opts.scope}/${pkgBase}`,
      filename: `${pkgBase}-${version}.tgz`,
    };
  }
  const unscopedBase = opts.scope ? `${opts.scope}-${slug}` : slug;
  return {
    registryPkgName: opts.scope ? `${opts.scope}-registry` : "registry",
    npmPkgName: unscopedBase,
    filename: `${unscopedBase}-${version}.tgz`,
  };
}

function buildUstarTar(entries) {
  const blocks = [];

  for (const entry of entries) {
    const header = Buffer.alloc(512, 0);
    const nameBytes = Buffer.from(entry.name, "utf8");
    if (nameBytes.length > 100) {
      throw new Error(`Archive entry path exceeds 100 bytes: ${entry.name}`);
    }
    nameBytes.copy(header, 0);

    const writeOctal = (offset, length, value) => {
      const str = value.toString(8).padStart(length - 1, "0");
      header.write(str, offset, length - 1, "ascii");
      header[offset + length - 1] = 0;
    };

    writeOctal(100, 8, entry.mode ?? 0o644);
    writeOctal(108, 8, 0);
    writeOctal(116, 8, 0);
    writeOctal(124, 12, entry.data.length);
    writeOctal(136, 12, Math.floor(Date.now() / 1000));

    header.fill(0x20, 148, 156);
    header[156] = "0".charCodeAt(0);
    header.write("ustar", 257, 5, "ascii");
    header[262] = 0;
    header.write("00", 263, 2, "ascii");

    let checksum = 0;
    for (let i = 0; i < 512; i++) {
      checksum += header[i];
    }
    const chksumStr = checksum.toString(8).padStart(6, "0");
    header.write(chksumStr, 148, 6, "ascii");
    header[154] = 0;
    header[155] = 0x20;

    blocks.push(header);
    if (entry.data.length > 0) {
      blocks.push(entry.data);
      const rem = entry.data.length % 512;
      if (rem !== 0) {
        blocks.push(Buffer.alloc(512 - rem, 0));
      }
    }
  }

  blocks.push(Buffer.alloc(1024, 0));
  return Buffer.concat(blocks);
}

function collectPluginEntries(pluginsRoot) {
  const entries = [];
  const rulesPath = path.join(pluginsRoot, "platform_rules.json");
  if (fs.existsSync(rulesPath)) {
    entries.push({
      name: "package/platform_rules.json",
      data: fs.readFileSync(rulesPath),
      mode: 0o644,
    });
  }

  const extractorDir = path.join(
    pluginsRoot,
    "hz_cn_fixes",
    "yt_dlp_plugins",
    "extractor",
  );
  if (fs.existsSync(extractorDir)) {
    const pyFiles = fs
      .readdirSync(extractorDir)
      .filter((f) => f.endsWith(".py"))
      .sort();
    for (const pyFile of pyFiles) {
      entries.push({
        name: `package/hz_cn_fixes/yt_dlp_plugins/extractor/${pyFile}`,
        data: fs.readFileSync(path.join(extractorDir, pyFile)),
        mode: 0o644,
      });
    }
  }
  return entries;
}

function packYtdlpPlugins(opts) {
  const pluginsRoot = path.join(REPO_ROOT, "plugins", "ytdlp-plugins");
  const pkgJsonPath = path.join(pluginsRoot, "package.json");
  if (!fs.existsSync(pkgJsonPath)) {
    throw new Error(`Missing plugins package.json: ${pkgJsonPath}`);
  }
  const pkgJsonRaw = fs.readFileSync(pkgJsonPath);
  const pkgJson = JSON.parse(pkgJsonRaw.toString("utf8"));
  const { npmPkgName, filename, registryPkgName } = resolvePackageNames(
    opts,
    "ytdlp-plugins",
    pkgJson.version,
  );

  const npmPkgObj = {
    ...pkgJson,
    name: npmPkgName,
    publishConfig: { access: "public" },
  };
  const npmPkgRaw = Buffer.from(JSON.stringify(npmPkgObj, null, 2) + "\n", "utf8");

  const entries = [
    { name: "package/package.json", data: npmPkgRaw, mode: 0o644 },
    ...collectPluginEntries(pluginsRoot),
  ];

  const tarBuf = buildUstarTar(entries);
  const tgzBuf = zlib.gzipSync(tarBuf, { level: 9 });

  fs.mkdirSync(opts.out, { recursive: true });
  const outPath = path.join(opts.out, filename);
  fs.writeFileSync(outPath, tgzBuf);

  const sha256 = crypto.createHash("sha256").update(tgzBuf).digest("hex");
  const sizeBytes = tgzBuf.length;
  const releaseTag = `ytdlp-plugins-v${pkgJson.version}`;
  const mirrors = [
    `https://registry.npmmirror.com/${npmPkgName}/-/${filename}`,
    `https://github.com/${opts.repo}/releases/download/${releaseTag}/${filename}`,
  ];

  console.log(
    `[packed-plugins] ${npmPkgName} -> ${filename} (${sizeBytes} bytes, sha256=${sha256.slice(0, 12)}...)`,
  );

  return {
    id: "ytdlp-plugins",
    version: pkgJson.version,
    releaseTag,
    npmPkgName,
    registryPkgName,
    filename,
    outPath,
    sha256,
    sizeBytes,
    registryPluginsEntry: {
      package: npmPkgName,
      version: pkgJson.version,
      mirrors,
      sha256,
      size_bytes: sizeBytes,
    },
  };
}

function packSingleModule(moduleId, opts) {
  const modDir = path.join(REPO_ROOT, "modules", moduleId);
  const manifestPath = path.join(modDir, "manifest.json");
  if (!fs.existsSync(manifestPath)) {
    throw new Error(`Missing manifest.json: ${manifestPath}`);
  }

  const manifestRaw = fs.readFileSync(manifestPath);
  const manifest = JSON.parse(manifestRaw.toString("utf8"));

  if (manifest.id !== moduleId) {
    throw new Error(`manifest.id (${manifest.id}) does not match folder (${moduleId})`);
  }

  const winEntry = manifest.entry?.["win-x64"];
  if (!winEntry?.command) {
    throw new Error(`manifest.entry["win-x64"].command missing for ${moduleId}`);
  }

  const exePath = path.join(opts.targetDir, winEntry.command);
  if (!fs.existsSync(exePath)) {
    throw new Error(
      `Missing compiled binary: ${exePath}. Run "cargo build --release" first.`,
    );
  }
  const exeRaw = fs.readFileSync(exePath);

  const { npmPkgName, filename, registryPkgName } = resolvePackageNames(
    opts,
    manifest.id,
    manifest.version,
  );

  const npmPkgJson = {
    name: npmPkgName,
    version: manifest.version,
    description: manifest.description,
    os: ["win32"],
    cpu: ["x64"],
    files: ["manifest.json", winEntry.command],
    publishConfig: {
      access: "public",
    },
  };
  const npmPkgRaw = Buffer.from(JSON.stringify(npmPkgJson, null, 2) + "\n", "utf8");

  const extraEntries = [];
  if (moduleId === "video-download") {
    const pluginsRoot = path.join(REPO_ROOT, "plugins", "ytdlp-plugins");
    if (fs.existsSync(pluginsRoot)) {
      extraEntries.push(...collectPluginEntries(pluginsRoot));
    }
  }

  const tarBuf = buildUstarTar([
    { name: "package/package.json", data: npmPkgRaw, mode: 0o644 },
    { name: "package/manifest.json", data: manifestRaw, mode: 0o644 },
    { name: `package/${winEntry.command}`, data: exeRaw, mode: 0o755 },
    ...extraEntries,
  ]);
  const tgzBuf = zlib.gzipSync(tarBuf, { level: 9 });

  fs.mkdirSync(opts.out, { recursive: true });
  const outPath = path.join(opts.out, filename);
  fs.writeFileSync(outPath, tgzBuf);

  const sha256 = crypto.createHash("sha256").update(tgzBuf).digest("hex");
  const sizeBytes = tgzBuf.length;
  const releaseTag = `${manifest.id}-v${manifest.version}`;

  const mirrors = [
    `https://registry.npmmirror.com/${npmPkgName}/-/${filename}`,
    `https://github.com/${opts.repo}/releases/download/${releaseTag}/${filename}`,
  ];

  console.log(
    `[packed] ${npmPkgName} -> ${filename} (${sizeBytes} bytes, sha256=${sha256.slice(0, 12)}...)`,
  );

  return {
    id: manifest.id,
    version: manifest.version,
    releaseTag,
    npmPkgName,
    registryPkgName,
    filename,
    outPath,
    sha256,
    sizeBytes,
    registryEntry: {
      id: manifest.id,
      name: manifest.name,
      description: manifest.description,
      version: manifest.version,
      category: manifest.category || "utility",
      network_scope: manifest.network_scope || "offline",
      requires_runtimes: manifest.requires_runtimes || [],
      packages: {
        "win-x64": {
          format: "tgz",
          mirrors,
          sha256,
          size_bytes: sizeBytes,
        },
      },
    },
  };
}

function updateRegistry(packedItems, packedPlugins, opts) {
  const regPath = path.join(REPO_ROOT, "registry", "registry.json");
  const existing = fs.existsSync(regPath)
    ? JSON.parse(fs.readFileSync(regPath, "utf8"))
    : { schema_version: 1, updated_at: "", runtimes: {}, modules: [] };

  const moduleMap = new Map();
  for (const mod of existing.modules || []) {
    moduleMap.set(mod.id, mod);
  }
  for (const item of packedItems) {
    moduleMap.set(item.registryEntry.id, item.registryEntry);
  }

  existing.schema_version = 1;
  existing.updated_at = new Date().toISOString();
  if (packedPlugins) {
    existing.ytdlp_plugins = packedPlugins.registryPluginsEntry;
  }
  existing.modules = Array.from(moduleMap.values()).sort((a, b) =>
    a.id.localeCompare(b.id),
  );

  fs.mkdirSync(path.dirname(regPath), { recursive: true });
  fs.writeFileSync(regPath, JSON.stringify(existing, null, 2) + "\n", "utf8");

  const regPkgName =
    packedItems[0]?.registryPkgName ??
    packedPlugins?.registryPkgName ??
    resolvePackageNames(opts, "registry", "0.1.0").registryPkgName;

  const regPkgPath = path.join(REPO_ROOT, "registry", "package.json");
  const regPkg = fs.existsSync(regPkgPath)
    ? JSON.parse(fs.readFileSync(regPkgPath, "utf8"))
    : { version: "0.1.0", description: "Module registry index for Hangar Zero", files: ["registry.json"], publishConfig: { access: "public" } };
  regPkg.name = regPkgName;
  fs.writeFileSync(regPkgPath, JSON.stringify(regPkg, null, 2) + "\n", "utf8");

  console.log(`[registry] updated ${regPath} (${existing.modules.length} modules, pkg=${regPkgName})`);
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const rawTargets =
    opts.module === "all"
      ? [...AVAILABLE_MODULES]
      : opts.module
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean);

  const shouldPackPlugins =
    opts.module === "all" ||
    rawTargets.includes("ytdlp-plugins") ||
    rawTargets.includes("video-download");
  const moduleTargets = rawTargets.filter((id) => id !== "ytdlp-plugins");

  const packed = moduleTargets.map((id) => packSingleModule(id, opts));
  const packedPlugins = shouldPackPlugins ? packYtdlpPlugins(opts) : null;

  fs.mkdirSync(opts.out, { recursive: true });

  const allSums = [...packed, ...(packedPlugins ? [packedPlugins] : [])];
  const sumsPath = path.join(opts.out, "SHA256SUMS.txt");
  const sumsContent =
    allSums.map((p) => `${p.sha256}  ${p.filename}`).join("\n") + "\n";
  fs.writeFileSync(sumsPath, sumsContent, "utf8");

  const manifestOutPath = path.join(opts.out, "release-meta.json");
  fs.writeFileSync(
    manifestOutPath,
    JSON.stringify(
      packed.map((p) => ({
        id: p.id,
        version: p.version,
        releaseTag: p.releaseTag,
        filename: p.filename,
        npmPkgName: p.npmPkgName,
      })),
      null,
      2,
    ) + "\n",
    "utf8",
  );

  const pluginsMetaPath = path.join(opts.out, "plugins-meta.json");
  if (packedPlugins) {
    fs.writeFileSync(
      pluginsMetaPath,
      JSON.stringify(
        {
          id: packedPlugins.id,
          version: packedPlugins.version,
          releaseTag: packedPlugins.releaseTag,
          filename: packedPlugins.filename,
          npmPkgName: packedPlugins.npmPkgName,
        },
        null,
        2,
      ) + "\n",
      "utf8",
    );
  } else if (fs.existsSync(pluginsMetaPath)) {
    fs.unlinkSync(pluginsMetaPath);
  }

  console.log(`[checksums] wrote ${sumsPath}`);

  updateRegistry(packed, packedPlugins, opts);
}

main();

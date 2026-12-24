#!/usr/bin/env node
/**
 * Syncs real upstream Windows x64 portable runtime releases (`ffmpeg`, `yt-dlp`, `deno`)
 * into `registry/registry.json`.
 *
 * - Queries GitHub Releases API (uses `GITHUB_TOKEN` when available).
 * - Downloads each release artifact to a temp file, validates magic header (`MZ` or `PK`),
 *   computes lowercase 64-hex SHA-256 and exact byte length, verifies target binary paths
 *   inside zip archives, then deletes the temp file.
 * - Preserves any custom non-GitHub domestic mirror URLs already listed in `registry.json`
 *   and optionally prepends `RUNTIME_MIRROR_BASE/<runtime>/<filename>` when configured.
 */

import { execFileSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, "..");
const REGISTRY_PATH = path.join(REPO_ROOT, "registry", "registry.json");

const CANDIDATE_GITHUB_MIRROR_PREFIXES = [
  "https://ghfast.top/",
  "https://gh-proxy.com/",
  "https://hk.gh-proxy.com/",
  "https://ghproxy.net/",
  "https://cdn.gh-proxy.com/",
];

const FALLBACK_GITHUB_MIRROR_PREFIXES = CANDIDATE_GITHUB_MIRROR_PREFIXES.slice(0, 3);

function normalizePrefix(prefix) {
  const clean = String(prefix || "").trim();
  if (!clean) return "";
  return clean.endsWith("/") ? clean : `${clean}/`;
}

async function probeSinglePrefix(prefix, sampleGithubUrl) {
  const normalized = normalizePrefix(prefix);
  const testUrl = `${normalized}${sampleGithubUrl}`;
  const start = Date.now();
  const headers = { "User-Agent": "HangarZero-RuntimeSync/1.0" };

  const attempt = async (method, extraHeaders = {}) => {
    const res = await fetch(testUrl, {
      method,
      headers: { ...headers, ...extraHeaders },
      redirect: "follow",
      signal: AbortSignal.timeout(6_000),
    });
    const contentType = (res.headers.get("content-type") || "").toLowerCase();
    // Cancel body immediately for GET probes so large binaries aren't downloaded.
    if (res.body) {
      await res.body.cancel().catch(() => {});
    }
    return { status: res.status, ok: res.ok, contentType };
  };

  try {
    let result = await attempt("HEAD");
    if (result.status === 405 || result.status === 501) {
      result = await attempt("GET", { Range: "bytes=0-0" });
    }
    const latency = Date.now() - start;
    if (!result.ok) {
      return { prefix: normalized, ok: false, reason: `HTTP ${result.status} (${latency} ms)` };
    }
    if (result.contentType.includes("text/html")) {
      return {
        prefix: normalized,
        ok: false,
        reason: `unexpected Content-Type: ${result.contentType} (${latency} ms)`,
      };
    }
    return {
      prefix: normalized,
      ok: true,
      reason: `HTTP ${result.status} ${result.contentType || "(no content-type)"} (${latency} ms)`,
    };
  } catch (err) {
    const latency = Date.now() - start;
    return { prefix: normalized, ok: false, reason: `${err.message} (${latency} ms)` };
  }
}

async function probeGithubMirrorPrefixes(sampleGithubUrl) {
  console.log(`\n[mirrors] Probing ${CANDIDATE_GITHUB_MIRROR_PREFIXES.length} GitHub mirror prefix(es) against ${sampleGithubUrl} ...`);
  const results = await Promise.all(
    CANDIDATE_GITHUB_MIRROR_PREFIXES.map((prefix) => probeSinglePrefix(prefix, sampleGithubUrl)),
  );
  const verified = [];
  for (const r of results) {
    if (r.ok) {
      console.log(`[mirrors] PASS ${r.prefix} -> ${r.reason}`);
      verified.push(r.prefix);
    } else {
      console.warn(`[mirrors] FAIL ${r.prefix} -> ${r.reason}`);
    }
  }
  if (verified.length === 0) {
    console.warn(
      `[mirrors] No candidate prefix passed probe from runner; keeping top ${FALLBACK_GITHUB_MIRROR_PREFIXES.length} defaults.`,
    );
    return [...FALLBACK_GITHUB_MIRROR_PREFIXES];
  }
  return verified;
}

function githubHeaders() {
  const headers = {
    "User-Agent": "HangarZero-RuntimeSync/1.0",
    Accept: "application/vnd.github+json",
  };
  if (process.env.GITHUB_TOKEN) {
    headers.Authorization = `Bearer ${process.env.GITHUB_TOKEN}`;
  }
  return headers;
}

async function fetchJson(url) {
  const res = await fetch(url, {
    headers: githubHeaders(),
    signal: AbortSignal.timeout(30_000),
  });
  if (!res.ok) {
    throw new Error(`HTTP ${res.status} fetching ${url}`);
  }
  return res.json();
}

async function downloadAndHash(url, destPath, expectedMagic) {
  const res = await fetch(url, {
    headers: { "User-Agent": "HangarZero-RuntimeSync/1.0" },
    redirect: "follow",
    signal: AbortSignal.timeout(300_000),
  });
  if (!res.ok || !res.body) {
    throw new Error(`HTTP ${res.status} downloading ${url}`);
  }

  const hash = crypto.createHash("sha256");
  let sizeBytes = 0;
  let magicChecked = false;

  const out = fs.createWriteStream(destPath);
  const readable = Readable.fromWeb(res.body);
  readable.on("data", (chunk) => {
    if (!magicChecked && chunk.length >= 2) {
      magicChecked = true;
      if (expectedMagic === "exe" && (chunk[0] !== 0x4d || chunk[1] !== 0x5a)) {
        readable.destroy(new Error(`Invalid PE header (expected MZ) for ${url}`));
        return;
      }
      if (expectedMagic === "zip" && (chunk[0] !== 0x50 || chunk[1] !== 0x4b)) {
        readable.destroy(new Error(`Invalid ZIP header (expected PK) for ${url}`));
        return;
      }
    }
    hash.update(chunk);
    sizeBytes += chunk.length;
  });

  await pipeline(readable, out);
  if (!magicChecked || sizeBytes === 0) {
    throw new Error(`Downloaded empty file from ${url}`);
  }

  return { sha256: hash.digest("hex"), sizeBytes };
}

function listZipEntries(zipPath) {
  // Pass zip path via env var so PowerShell `-Command` always receives it verbatim
  // regardless of quoting/space rules.
  const psScript =
    "Add-Type -AssemblyName System.IO.Compression.FileSystem; " +
    "$z = [System.IO.Compression.ZipFile]::OpenRead($env:HZ_ZIP_PATH); " +
    "try { $z.Entries | ForEach-Object { $_.FullName } } finally { $z.Dispose() }";
  const env = { ...process.env, HZ_ZIP_PATH: zipPath };

  if (process.platform === "win32") {
    for (const exe of ["pwsh", "powershell"]) {
      try {
        const out = execFileSync(exe, ["-NoProfile", "-Command", psScript], {
          env,
          encoding: "utf8",
          maxBuffer: 20 * 1024 * 1024,
        });
        return out
          .split(/\r?\n/)
          .map((s) => s.trim().replaceAll("\\", "/"))
          .filter(Boolean);
      } catch {
        // Try next fallback below.
      }
    }
  }

  const out = execFileSync("tar", ["-tf", zipPath], {
    encoding: "utf8",
    maxBuffer: 20 * 1024 * 1024,
  });
  return out
    .split(/\r?\n/)
    .map((s) => s.trim().replaceAll("\\", "/"))
    .filter(Boolean);
}

function stripLeadingV(tag) {
  return String(tag || "").trim().replace(/^v/i, "");
}

function buildMirrors(runtimeId, assetName, officialUrl, existingMirrors) {
  const result = [];
  const pushUnique = (u) => {
    const clean = String(u || "").trim();
    if (clean && !result.includes(clean)) {
      result.push(clean);
    }
  };

  // Optional configured domestic mirror base (e.g. https://mirror.example.cn/hz-runtimes)
  const mirrorBase = (process.env.RUNTIME_MIRROR_BASE || "").trim().replace(/\/+$/, "");
  if (mirrorBase) {
    pushUnique(`${mirrorBase}/${runtimeId}/${assetName}`);
  }

  // Preserve any existing non-GitHub domestic mirror URLs.
  for (const m of existingMirrors || []) {
    const lower = String(m).toLowerCase();
    const isGitHub =
      lower.startsWith("https://github.com/") ||
      lower.startsWith("https://objects.githubusercontent.com/");
    if (!isGitHub) {
      pushUnique(m);
    }
  }

  // Always keep official GitHub direct URL as the authoritative fallback.
  pushUnique(officialUrl);
  return result;
}

async function resolveFfmpegRelease() {
  // Primary: GyanD essentials build (smallest official Windows FFmpeg with ffprobe).
  try {
    const rel = await fetchJson(
      "https://api.github.com/repos/GyanD/codexffmpeg/releases/latest",
    );
    const asset = (rel.assets || []).find(
      (a) =>
        /^ffmpeg-.*-essentials_build\.zip$/i.test(a.name) &&
        a.browser_download_url,
    );
    if (asset) {
      return {
        version: stripLeadingV(rel.tag_name),
        assetName: asset.name,
        downloadUrl: asset.browser_download_url,
        sourceName: "GyanD/codexffmpeg",
      };
    }
  } catch (err) {
    console.warn(`[ffmpeg] GyanD lookup failed, trying BtbN: ${err.message}`);
  }

  // Fallback: BtbN win64 GPL build.
  const rel = await fetchJson(
    "https://api.github.com/repos/BtbN/FFmpeg-Builds/releases/latest",
  );
  const asset = (rel.assets || []).find(
    (a) =>
      /win64-gpl\.zip$/i.test(a.name) &&
      !/shared/i.test(a.name) &&
      a.browser_download_url,
  );
  if (!asset) {
    throw new Error("Could not locate a Windows x64 FFmpeg zip asset upstream");
  }
  return {
    version: stripLeadingV(rel.tag_name),
    assetName: asset.name,
    downloadUrl: asset.browser_download_url,
    sourceName: "BtbN/FFmpeg-Builds",
  };
}

async function resolveYtDlpRelease() {
  const rel = await fetchJson(
    "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest",
  );
  const asset = (rel.assets || []).find(
    (a) => a.name === "yt-dlp.exe" && a.browser_download_url,
  );
  if (!asset) {
    throw new Error("Could not locate yt-dlp.exe in yt-dlp/yt-dlp latest release");
  }
  return {
    version: stripLeadingV(rel.tag_name),
    assetName: asset.name,
    downloadUrl: asset.browser_download_url,
    sourceName: "yt-dlp/yt-dlp",
  };
}

async function resolveDenoRelease() {
  const rel = await fetchJson(
    "https://api.github.com/repos/denoland/deno/releases/latest",
  );
  const asset = (rel.assets || []).find(
    (a) =>
      a.name === "deno-x86_64-pc-windows-msvc.zip" && a.browser_download_url,
  );
  if (!asset) {
    throw new Error(
      "Could not locate deno-x86_64-pc-windows-msvc.zip in denoland/deno latest release",
    );
  }
  return {
    version: stripLeadingV(rel.tag_name),
    assetName: asset.name,
    downloadUrl: asset.browser_download_url,
    sourceName: "denoland/deno",
  };
}

async function syncOneRuntime(spec, existingEntry, tmpDir) {
  console.log(`\n[sync] Resolving ${spec.id} ...`);
  const upstream = await spec.resolve();
  console.log(
    `[sync] ${spec.id}: latest=${upstream.version} (${upstream.sourceName}) -> ${upstream.assetName}`,
  );

  const tmpFile = path.join(tmpDir, `${spec.id}-${upstream.assetName}`);
  try {
    const { sha256, sizeBytes } = await downloadAndHash(
      upstream.downloadUrl,
      tmpFile,
      spec.archiveType,
    );

    let binaryPath = spec.primaryBinary;
    const confirmedExtras = [];

    if (spec.archiveType === "zip") {
      const entries = listZipEntries(tmpFile);
      const foundPrimary = entries.find(
        (e) =>
          path.posix.basename(e).toLowerCase() ===
          spec.primaryBinary.toLowerCase(),
      );
      if (!foundPrimary) {
        throw new Error(
          `Archive for ${spec.id} does not contain ${spec.primaryBinary}`,
        );
      }
      binaryPath = foundPrimary;

      for (const extra of spec.extraBinaries || []) {
        const foundExtra = entries.find(
          (e) => path.posix.basename(e).toLowerCase() === extra.toLowerCase(),
        );
        if (foundExtra) {
          confirmedExtras.push(extra);
        }
      }
    }

    const existingMirrors = existingEntry?.["win-x64"]?.mirrors || [];
    const mirrors = buildMirrors(
      spec.id,
      upstream.assetName,
      upstream.downloadUrl,
      existingMirrors,
    );

    console.log(
      `[verified] ${spec.id} v${upstream.version} | size=${sizeBytes} | sha256=${sha256} | binary_path=${binaryPath} | extras=${confirmedExtras.join(",") || "none"}`,
    );

    const winPkg = {
      archive_type: spec.archiveType,
      binary_path: binaryPath,
      ...(confirmedExtras.length > 0 ? { extra_binaries: confirmedExtras } : {}),
      mirrors,
      sha256,
      size_bytes: sizeBytes,
    };

    return {
      version: upstream.version,
      optional: spec.optional,
      ...(spec.supportsSelfUpdate ? { supports_self_update: true } : {}),
      "win-x64": winPkg,
    };
  } finally {
    if (fs.existsSync(tmpFile)) {
      fs.unlinkSync(tmpFile);
    }
  }
}

async function main() {
  const regObj = JSON.parse(fs.readFileSync(REGISTRY_PATH, "utf8"));
  const beforeRuntimes = JSON.stringify(regObj.runtimes || {});
  const beforePrefixes = JSON.stringify(regObj.github_mirror_prefixes || []);
  const nextRuntimes = { ...(regObj.runtimes || {}) };

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "hz-sync-rt-"));
  try {
    const specs = [
      {
        id: "ffmpeg",
        archiveType: "zip",
        primaryBinary: "ffmpeg.exe",
        extraBinaries: ["ffprobe.exe"],
        optional: false,
        supportsSelfUpdate: false,
        resolve: resolveFfmpegRelease,
      },
      {
        id: "yt-dlp",
        archiveType: "exe",
        primaryBinary: "yt-dlp.exe",
        extraBinaries: [],
        optional: false,
        supportsSelfUpdate: true,
        resolve: resolveYtDlpRelease,
      },
      {
        id: "deno",
        archiveType: "zip",
        primaryBinary: "deno.exe",
        extraBinaries: [],
        optional: true,
        supportsSelfUpdate: false,
        resolve: resolveDenoRelease,
      },
    ];

    for (const spec of specs) {
      nextRuntimes[spec.id] = await syncOneRuntime(
        spec,
        regObj.runtimes?.[spec.id],
        tmpDir,
      );
    }
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }

  const sampleGithubUrl =
    nextRuntimes["yt-dlp"]?.["win-x64"]?.mirrors?.find((u) =>
      String(u).toLowerCase().startsWith("https://github.com/"),
    ) ||
    nextRuntimes["deno"]?.["win-x64"]?.mirrors?.find((u) =>
      String(u).toLowerCase().startsWith("https://github.com/"),
    ) ||
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";

  const nextPrefixes = await probeGithubMirrorPrefixes(sampleGithubUrl);

  const afterRuntimes = JSON.stringify(nextRuntimes);
  const afterPrefixes = JSON.stringify(nextPrefixes);
  const changed = beforeRuntimes !== afterRuntimes || beforePrefixes !== afterPrefixes;

  if (changed) {
    const nextRegObj = {
      schema_version: regObj.schema_version ?? 1,
      updated_at: new Date().toISOString(),
      github_mirror_prefixes: nextPrefixes,
      runtimes: nextRuntimes,
      modules: regObj.modules || [],
    };
    fs.writeFileSync(REGISTRY_PATH, JSON.stringify(nextRegObj, null, 2) + "\n", "utf8");
    console.log(
      `\n[registry] Updated ${REGISTRY_PATH} (runtimesChanged=${beforeRuntimes !== afterRuntimes}, prefixesChanged=${beforePrefixes !== afterPrefixes})`,
    );
  } else {
    console.log("\n[registry] All runtimes and mirror prefixes are already up to date; no changes.");
  }
}

main().catch((err) => {
  console.error(`[error] ${err.stack || err.message}`);
  process.exit(1);
});

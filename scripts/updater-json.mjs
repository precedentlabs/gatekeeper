#!/usr/bin/env node
// Assemble the in-app updater feed (`latest.json`) for one release from the
// `.sig` files uploaded alongside each signed desktop installer.
//
// Usage:
//   node scripts/updater-json.mjs --sigdir <dir> --repo <owner/name> --tag <vX.Y.Z> \
//        --app-version <X.Y.Z> [--changelog <CHANGELOG.md>] > latest.json

import { readFileSync, readdirSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";

/** Platform keys every release must cover — see tauri-plugin-updater's
 *  `{os}-{arch}-{installer}` and `{os}-{arch}` fallback lookup. */
export const REQUIRED = [
  "linux-x86_64", "linux-x86_64-deb", "linux-x86_64-rpm",
  "windows-x86_64", "windows-x86_64-nsis",
  "darwin-x86_64", "darwin-x86_64-app", "darwin-aarch64", "darwin-aarch64-app",
];

const ARCH = { amd64: "x86_64", x64: "x86_64", x86_64: "x86_64", aarch64: "aarch64", arm64: "aarch64" };

/** Updater platform keys an artifact serves. GateKeeper ships no AppImage and
 *  uses NSIS only on Windows, so `.deb` owns the bare Linux fallback key (for
 *  notify-only installs) and `-setup.exe` owns the bare Windows fallback key. */
export function keysFor(name) {
  const m = name.match(/[_.-](amd64|x64|x86_64|aarch64|arm64)(\.deb|\.rpm|-setup\.exe|\.app\.tar\.gz)$/);
  if (!m) return [];
  const arch = ARCH[m[1]];
  switch (m[2]) {
    case ".deb": return [`linux-${arch}`, `linux-${arch}-deb`];
    case ".rpm": return [`linux-${arch}-rpm`];
    case "-setup.exe": return [`windows-${arch}`, `windows-${arch}-nsis`];
    case ".app.tar.gz": return [`darwin-${arch}`, `darwin-${arch}-app`];
  }
}

/** `{ platforms, missing }` from `[{ name, signature }]` artifact entries. */
export function buildPlatforms(artifacts, repo, tag) {
  const platforms = {};
  for (const { name, signature } of artifacts) {
    const url = `https://github.com/${repo}/releases/download/${tag}/${encodeURIComponent(name)}`;
    for (const key of keysFor(name)) {
      if (platforms[key]) throw new Error(`two artifacts claim ${key}: ${platforms[key].url} and ${url}`);
      platforms[key] = { signature, url };
    }
  }
  const missing = REQUIRED.filter((k) => !platforms[k]);
  return { platforms, missing };
}

/** Body of the `## [version]` section of a Keep-a-Changelog file, or "". */
export function changelogSection(text, version) {
  const lines = text.split(/\r?\n/);
  const start = lines.findIndex((l) => l.startsWith(`## [${version}]`));
  if (start < 0) return "";
  const end = lines.findIndex((l, i) => i > start && l.startsWith("## "));
  return lines.slice(start + 1, end < 0 ? undefined : end).join("\n").trim();
}

/** Release notes for `appVersion`, falling back to `Unreleased` for prerelease tags. */
export function notesFor(text, tag, appVersion) {
  const section = changelogSection(text, appVersion);
  if (section || !tag.includes("-")) return section;
  return changelogSection(text, "Unreleased");
}

/** Error text when a stable `tag` disagrees with `appVersion`, else null. */
export function versionMismatch(tag, appVersion) {
  const tagVersion = tag.replace(/^v/, "");
  if (tagVersion === appVersion || tagVersion.includes("-")) return null;
  return `tag ${tag} does not match the app version ${appVersion} in Cargo.toml`;
}

function main() {
  const { values: a } = parseArgs({
    options: {
      sigdir: { type: "string" },
      repo: { type: "string" },
      tag: { type: "string" },
      "app-version": { type: "string" },
      changelog: { type: "string" },
    },
  });
  for (const k of ["sigdir", "repo", "tag", "app-version"]) if (!a[k]) throw new Error(`--${k} is required`);
  if (a.changelog === "") throw new Error("--changelog must not be empty");
  const mismatch = versionMismatch(a.tag, a["app-version"]);
  if (mismatch) throw new Error(mismatch);
  const decoder = new TextDecoder("utf-8", { fatal: true });
  const artifacts = readdirSync(a.sigdir)
    .filter((f) => f.endsWith(".sig"))
    .sort()
    .map((f) => {
      const signature = decoder.decode(readFileSync(join(a.sigdir, f))).trim();
      if (!signature) throw new Error(`empty signature file: ${f}`);
      const compact = signature.replace(/\r?\n/g, "");
      if (compact.length % 4 !== 0 || !/^[A-Za-z0-9+/]+={0,2}$/.test(compact)) {
        throw new Error(`malformed signature file: ${f}`);
      }
      return { name: f.slice(0, -4), signature };
    });
  const { platforms, missing } = buildPlatforms(artifacts, a.repo, a.tag);
  if (missing.length) {
    throw new Error(`no signed artifact for: ${missing.join(", ")} ` +
      `(signatures found: ${artifacts.map((x) => x.name).join(", ") || "none"})`);
  }
  const feed = {
    version: a["app-version"],
    notes: a.changelog !== undefined ? notesFor(readFileSync(a.changelog, "utf8"), a.tag, a["app-version"]) : "",
    pub_date: new Date().toISOString(),
    platforms,
  };
  process.stdout.write(JSON.stringify(feed, null, 2) + "\n");
}

const entry = process.argv[1] ? pathToFileURL(realpathSync(process.argv[1])).href : null;
if (import.meta.url === entry) {
  try {
    main();
  } catch (err) {
    console.error(err.message);
    process.exit(1);
  }
}

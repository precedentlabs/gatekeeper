import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import {
  REQUIRED, buildPlatforms, changelogSection, keysFor, notesFor, versionMismatch,
} from "./updater-json.mjs";

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), "updater-json.mjs");

const ASSETS = [
  "GateKeeper_0.3.6_amd64.deb",
  "GateKeeper-0.3.6-1.x86_64.rpm",
  "GateKeeper_0.3.6_x64-setup.exe",
  "GateKeeper_0.3.6_aarch64.app.tar.gz",
  "GateKeeper_0.3.6_x64.app.tar.gz",
];
const artifacts = (names) => names.map((name) => ({ name, signature: `sig:${name}` }));
const assetOf = (platforms, key) => decodeURIComponent(platforms[key].url.split("/").pop());

test("maps every GateKeeper asset to the expected platform keys", () => {
  const { platforms, missing } = buildPlatforms(artifacts(ASSETS), "precedentlabs/gatekeeper", "v0.3.6");
  assert.deepEqual(missing, []);
  const got = Object.fromEntries(Object.keys(platforms).sort().map((k) => [k, assetOf(platforms, k)]));
  assert.deepEqual(got, {
    "darwin-aarch64": "GateKeeper_0.3.6_aarch64.app.tar.gz",
    "darwin-aarch64-app": "GateKeeper_0.3.6_aarch64.app.tar.gz",
    "darwin-x86_64": "GateKeeper_0.3.6_x64.app.tar.gz",
    "darwin-x86_64-app": "GateKeeper_0.3.6_x64.app.tar.gz",
    "linux-x86_64": "GateKeeper_0.3.6_amd64.deb",
    "linux-x86_64-deb": "GateKeeper_0.3.6_amd64.deb",
    "linux-x86_64-rpm": "GateKeeper-0.3.6-1.x86_64.rpm",
    "windows-x86_64": "GateKeeper_0.3.6_x64-setup.exe",
    "windows-x86_64-nsis": "GateKeeper_0.3.6_x64-setup.exe",
  });
  assert.deepEqual(Object.keys(got), [...REQUIRED].sort());
  assert.equal(platforms["linux-x86_64"].signature, "sig:GateKeeper_0.3.6_amd64.deb");
});

test("encodes download URLs and detects missing or duplicate keys", () => {
  const { platforms } = buildPlatforms(artifacts(["Gate Keeper_0.3.6_amd64.deb"]), "o/r", "v0.3.6");
  assert.equal(
    platforms["linux-x86_64"].url,
    "https://github.com/o/r/releases/download/v0.3.6/Gate%20Keeper_0.3.6_amd64.deb",
  );
  const { missing } = buildPlatforms(artifacts(ASSETS.filter((n) => !n.includes("aarch64"))), "o/r", "v0.3.6");
  assert.deepEqual(missing, ["darwin-aarch64", "darwin-aarch64-app"]);
  assert.throws(
    () => buildPlatforms(artifacts(["A_0.3.6_amd64.deb", "B_0.3.6_amd64.deb"]), "o/r", "v0.3.6"),
    /two artifacts claim linux-x86_64/,
  );
});

test("ignores unknown artifacts and names without an arch, and anchors arch to the installer suffix", () => {
  assert.deepEqual(keysFor("GateKeeper_0.3.6_arm64.app.tar.gz"), ["darwin-aarch64", "darwin-aarch64-app"]);
  assert.deepEqual(keysFor("GateKeeper_0.3.6-arm64.1_x64-setup.exe"), ["windows-x86_64", "windows-x86_64-nsis"]);
  assert.deepEqual(keysFor("GateKeeper_0.3.6-x64.1_aarch64.app.tar.gz"), ["darwin-aarch64", "darwin-aarch64-app"]);
  assert.deepEqual(keysFor("GateKeeper-0.3.6-arm64.1-1.x86_64.rpm"), ["linux-x86_64-rpm"]);
  assert.deepEqual(keysFor("GateKeeper_0.3.6-arm64_amd64.deb"), ["linux-x86_64", "linux-x86_64-deb"]);
  for (const name of [
    "GateKeeper_0.3.6_x64_extra.deb",
    "GateKeeper_0.3.6_x64.dmg",
    "gatekeeper-0.3.6-x86_64-unknown-linux-gnu.tar.gz",
    "GateKeeper_0.3.6_x64.zip",
    "GateKeeper.app.tar.gz",
  ]) {
    assert.deepEqual(keysFor(name), [], name);
  }
});

test("changelogSection and notesFor handle exact boundaries, CRLF, and prereleases", () => {
  const text = [
    "# Changelog", "", "## [Unreleased]", "", "- next", "",
    "## [0.3.60] - 2026-10-01", "", "- sixty", "",
    "## [0.3.6] - 2026-09-25", "", "### Added", "", "- six", "",
    "## [0.3.5] - 2026-09-24", "", "- five",
  ].join("\r\n");
  assert.equal(changelogSection(text, "0.3.6"), "### Added\n\n- six");
  assert.equal(changelogSection(text, "0.3.5"), "- five");
  assert.equal(changelogSection(text, "0.4.0"), "");
  assert.equal(notesFor(text, "v0.3.6", "0.3.6"), "### Added\n\n- six");
  assert.equal(notesFor(text, "v0.4.0", "0.4.0"), "");
  assert.equal(notesFor(text, "v0.4.0-rc.1", "0.4.0"), "- next");
  assert.equal(notesFor(text, "v0.3.6-rc.2", "0.3.6"), "### Added\n\n- six");
});

test("versionMismatch rejects mismatched stable tags and allows prereleases", () => {
  assert.equal(versionMismatch("v0.3.6", "0.3.6"), null);
  assert.match(versionMismatch("v0.3.7", "0.3.6"), /does not match.*Cargo\.toml/);
  assert.equal(versionMismatch("v0.3.7-rc.1", "0.3.6"), null);
});

test("CLI runs via a symlink with spaces, validates inputs, and rejects bad signatures", () => {
  const dir = mkdtempSync(join(tmpdir(), "updater-json-"));
  const b64 = (s) => Buffer.from(s).toString("base64");
  try {
    for (const n of ASSETS) writeFileSync(join(dir, `${n}.sig`), `${b64(`sig:${n}`)}\n`);
    const changelog = join(dir, "CHANGELOG.md");
    writeFileSync(changelog, "## [Unreleased]\n\n- rc note\n");
    const link = join(dir, "a b.mjs");
    symlinkSync(realpathSync(SCRIPT), link);
    const run = (...extra) => execFileSync(
      process.execPath,
      [link, "--sigdir", dir, "--repo", "o/r", "--tag", "v0.3.6-rc.1", "--app-version", "0.3.6", ...extra],
      { encoding: "utf8", stdio: "pipe" },
    );
    const feed = JSON.parse(run("--changelog", changelog));
    assert.equal(feed.version, "0.3.6");
    assert.equal(feed.notes, "- rc note");
    assert.ok(!Number.isNaN(Date.parse(feed.pub_date)), "pub_date must be a parseable timestamp");
    assert.equal(feed.platforms["linux-x86_64"].signature, b64("sig:GateKeeper_0.3.6_amd64.deb"));
    assert.equal(JSON.parse(run()).notes, "");

    assert.throws(() => run("--change-log", changelog), /Unknown option/);
    assert.throws(() => run("--changelog", ""), /--changelog must not be empty/);
    assert.throws(
      () => execFileSync(process.execPath, [link, "--sigdir", dir], { encoding: "utf8", stdio: "pipe" }),
      /--repo is required/,
    );
    assert.throws(
      () => execFileSync(process.execPath, [link, "--sigdir", dir, "--repo", "o/r", "--tag", "v0.3.7", "--app-version", "0.3.6"], { encoding: "utf8", stdio: "pipe" }),
      /Cargo\.toml/,
    );

    writeFileSync(join(dir, `${ASSETS[0]}.sig`), Buffer.from([0xff, 0xfe, 0xfd]));
    assert.throws(() => run(), /not valid for encoding utf-8/);
    writeFileSync(join(dir, `${ASSETS[0]}.sig`), "not valid base64!\n");
    assert.throws(() => run(), /malformed signature file/);
    writeFileSync(join(dir, `${ASSETS[0]}.sig`), "   \n");
    assert.throws(() => run(), /empty signature file/);
    rmSync(join(dir, `${ASSETS[0]}.sig`));
    assert.throws(() => run(), /no signed artifact for: linux-x86_64, linux-x86_64-deb/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

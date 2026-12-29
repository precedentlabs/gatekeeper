// Writes THIRD-PARTY-LICENSES.md: every Rust crate linked into the server or the desktop app on a
// released platform (cargo-about) and every npm package in the web and desktop bundles (Vite's
// licence report), each licence text once. It fails on a licence that deny.toml does not allow.
//
//   cargo install --locked cargo-about --features cli
//   npm ci --ignore-scripts --prefix ui
//   node scripts/third-party-licenses.mjs
import { execFileSync } from "node:child_process";
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const temporary = mkdtempSync(join(tmpdir(), "licences-"));
process.on("exit", () => rmSync(temporary, { recursive: true, force: true }));

/** The targets of .github/workflows/release.yml. */
const targets = [
  "x86_64-unknown-linux-gnu",
  "aarch64-unknown-linux-gnu",
  "x86_64-pc-windows-msvc",
  "aarch64-apple-darwin",
  "x86_64-apple-darwin",
];
/** Packages whose code the build writes into the bundles without importing a module of theirs. */
const emitted = ["tailwindcss", "vite", "rolldown"];
/**
 * Crates that bring code or data of others, with terms below their own root; of a C file, the
 * comment at its top. A crate's own licence files at its root are read for every crate.
 */
const vendored = {
  "aws-lc-sys": [
    "aws-lc/third_party/fiat/LICENSE",
    "aws-lc/third_party/jitterentropy/jitterentropy-library/jitterentropy-base-user.h",
    "aws-lc/third_party/jitterentropy/jitterentropy-library/src/jitterentropy-health.c",
  ],
  "regex-syntax": ["src/unicode_tables/LICENSE-UNICODE"],
  "tracing-core": ["src/spin/LICENSE"],
  "wayland-protocols": ["protocols/COPYING"],
};
/**
 * What is distributed and comes in no crate or package that names it. The versions are those of
 * webview2-com-sys (the same loader library as that Microsoft.Web.WebView2 package) and of what the
 * Tauri CLI downloads to build the Windows installer (zlib compression, see tauri.conf.json): check
 * them when either changes.
 */
const outside = [
  {
    licence: "BSD-3-Clause",
    file: "scripts/licences/webview2-loader.txt",
    user: "Microsoft WebView2 loader, from Microsoft.Web.WebView2 1.0.3800.47 (Windows desktop app)",
  },
  {
    licence: "Zlib",
    file: "scripts/licences/nsis.txt",
    user: "NSIS 3.13 (Windows installer: stub, zlib module, System, nsDialogs, NSISdl and StartMenu plug-ins)",
  },
  {
    licence: "MIT",
    file: "scripts/licences/nsis-tauri-utils.txt",
    user: "nsis_tauri_utils 0.6.1 (Windows installer; built with the crates nsis-plugin, semver and windows-sys, MIT or Apache-2.0)",
  },
  {
    // Tauri's bundler puts it into every Linux package.
    licence: "MIT",
    file: "scripts/licences/tauri-gstreamer-plugin.txt",
    user: "gst-plugin-tauri 0.0.2 (Linux packages of the desktop app; built with the crates gstreamer, gstreamer-base, glib, futures and percent-encoding, MIT or Apache-2.0)",
  },
  {
    licence: "MIT",
    file: "scripts/licences/shadcn-ui.txt",
    user: "shadcn/ui (components copied into ui/shared/src/components)",
  },
  {
    // The licence file that ui.reactflow.dev links to is this package's.
    licence: "MIT",
    file: "ui/node_modules/@xyflow/react/LICENSE",
    user: "React Flow UI (components adapted in ui/web/src/policy/blocks)",
  },
];
/** npm packages published without the licence file of their repository, and a sibling that has it. */
const siblings = { "react-compiler-runtime": "react" };

const read = (path) => readFileSync(path, "utf8").replaceAll("\r\n", "\n").trim();
const files = (folder, pattern) =>
  readdirSync(folder, { withFileTypes: true })
    .filter((entry) => entry.isFile() && pattern.test(entry.name))
    .map((entry) => join(folder, entry.name))
    .sort();

// The allowed licences have one list, the one `cargo deny` checks.
const [, list] = /^allow = \[([^\]]*)\]/m.exec(read(join(root, "deny.toml")));
const allowed = [...list.matchAll(/"([^"]+)"/g)].map(([, id]) => id);

/** One entry per distinct text, with everything that is under it. */
const texts = new Map();
const notices = new Map();
function add(map, licence, text, user) {
  const key = text.replace(/\s+/g, " ");
  const entry = map.get(key) ?? { licence, text, users: new Set() };
  entry.users.add(user);
  map.set(key, entry);
}

function rust() {
  const config = join(temporary, "about.toml");
  const output = join(temporary, "about.json");
  writeFileSync(
    config,
    [
      `accepted = ${JSON.stringify(allowed)}`,
      `targets = ${JSON.stringify(targets)}`,
      "ignore-build-dependencies = true",
      "ignore-dev-dependencies = true",
      "private = { ignore = true }",
    ].join("\n"),
  );
  execFileSync(
    "cargo",
    ["about", "generate", "--format", "json", "--fail", "--locked", "--workspace", "-c", config, "-o", output],
    { cwd: root, stdio: "inherit" },
  );
  const { licenses, crates } = JSON.parse(readFileSync(output, "utf8"));
  const name = (crate) => `${crate.name} ${crate.version}`;
  for (const { id, text, source_path, used_by } of licenses) {
    for (const { crate } of used_by) {
      // Without a file that cargo-about recognised, the standard text names no copyright holder:
      // take the crate's own files. Apache-2.0 names none anyway.
      const folder = dirname(crate.manifest_path);
      const own = source_path === null && id !== "Apache-2.0" ? files(folder, /^(licen[cs]e|copying)/i) : [];
      for (const file of own) add(texts, id, read(file), name(crate));
      if (own.length > 0) continue;
      // A standard text for a crate without any file: its authors stand where the text has a blank.
      const authors = crate.authors.map((author) => author.replace(/\s*<.*>/, "")).join(", ");
      const holders = authors || `the authors of ${crate.name} (${crate.repository})`;
      const filled = text.replace(/<year> <(copyright holders|owner)>/, holders);
      add(texts, id, filled.replaceAll("\r\n", "\n").trim(), name(crate));
    }
  }
  for (const { package: crate } of crates) {
    const folder = dirname(crate.manifest_path);
    for (const file of files(folder, /^notice/i)) add(notices, "NOTICE", read(file), name(crate));
    for (const file of vendored[crate.name] ?? []) {
      const whole = read(join(folder, file));
      const text = /\.[ch]$/.test(file)
        ? whole.split("*/")[0].replace(/^\/\*[ \t]*/, "").replace(/^ \* ?/gm, "").trim()
        : whole;
      add(notices, "Vendored code", text, name(crate));
    }
  }
  return crates.length;
}

/** Whether an SPDX expression without nested parentheses can be met with the allowed licences. */
function isAllowed(expression) {
  const flat = expression.replace(/^\((.*)\)$/, "$1");
  if (/[()]/.test(flat)) return false;
  return flat.split(" OR ").some((choice) => choice.split(" AND ").every((id) => allowed.includes(id)));
}

async function npm() {
  const require = createRequire(join(root, "ui", "package.json"));
  const { build } = await import(pathToFileURL(require.resolve("vite")));
  const packages = new Map();
  for (const app of ["web", "desktop"]) {
    const outDir = join(temporary, app);
    await build({
      root: join(root, "ui", app),
      logLevel: "error",
      build: { outDir, license: { fileName: "licenses.json" } },
    });
    for (const found of JSON.parse(readFileSync(join(outDir, "licenses.json"), "utf8"))) {
      packages.set(found.name, found);
    }
  }
  const modules = join(root, "ui", "node_modules");
  for (const [name, sibling] of Object.entries(siblings)) {
    const found = packages.get(name);
    if (found) found.text = read(join(modules, sibling, "LICENSE"));
  }
  for (const name of emitted) {
    const folder = join(modules, name);
    const { version, license } = JSON.parse(read(join(folder, "package.json")));
    const [file] = files(folder, /^licen[cs]e/i);
    // Vite's file goes on with the licences of what only the tool itself contains.
    const [text] = read(file).split("# Licenses of bundled dependencies");
    packages.set(name, { name, version, identifier: license, text: text.trim() });
  }
  for (const { name, version, identifier, text } of packages.values()) {
    if (!identifier || !isAllowed(identifier)) {
      throw new Error(`${name} ${version}: the licence ${identifier} is not allowed (deny.toml)`);
    }
    if (!text) throw new Error(`${name} ${version}: the package has no licence file`);
    add(texts, identifier, text.replaceAll("\r\n", "\n").trim(), `${name} ${version} (npm)`);
    const folder = join(modules, name);
    for (const file of files(folder, /^notice/i)) add(notices, "NOTICE", read(file), `${name} ${version} (npm)`);
  }
  return packages.size;
}

const crates = rust();
const packages = await npm();
for (const { licence, file, user } of outside) add(texts, licence, read(join(root, file)), user);

const sorted = (map) =>
  [...map.values()]
    .map(({ licence, text, users }) => ({ licence, text, users: [...users].sort() }))
    .sort((a, b) => a.licence.localeCompare(b.licence, "en") || a.users[0].localeCompare(b.users[0], "en"));
const section = ({ licence, text, users }) =>
  `### ${licence}\n\nUsed by: ${users.join(", ")}\n\n\`\`\`\`text\n${text}\n\`\`\`\`\n`;
const licences = sorted(texts);
const count = new Map();
for (const { licence, users } of licences) {
  const under = count.get(licence) ?? new Set();
  for (const user of users) under.add(user);
  count.set(licence, under);
}

const out = `# Third-party licences

The programs GateKeeper distributes contain the software below. This file is generated; do not edit
it. To repeat it, from the root of the repository:

\`\`\`sh
cargo install --locked cargo-about --features cli
npm ci --ignore-scripts --prefix ui
node scripts/third-party-licenses.mjs
\`\`\`

It covers ${crates} Rust crates, linked into the server or the desktop app on at least one of the
released platforms, ${packages} npm packages in the web UI and the desktop app, and ${outside.length} components that come in
neither. A crate that offers a choice of licences is listed under the one taken; an npm package under
the expression it states. The source of every crate and package, those under MPL-2.0 included, is the
published one of the named version on <https://crates.io> or <https://www.npmjs.com>.

| Licence | Components |
|---|---|
${[...count].map(([licence, under]) => `| ${licence} | ${under.size} |`).join("\n")}

The programs also contain:

- the Rust standard library, under MIT or Apache-2.0
  (<https://github.com/rust-lang/rust/blob/main/COPYRIGHT>);
- SQLite, compiled in through \`libsqlite3-sys\`, which is in the public domain
  (<https://sqlite.org/copyright.html>);
- the IANA time zone database, compiled in through \`jiff-tzdb\`, which is in the public domain;
- in the Windows installer, the installer script of the Tauri bundler, under MIT or Apache-2.0 like
  Tauri itself.

The web UI and the desktop app bundle no fonts. Their icons are from \`lucide-react\`, listed below; the
application icon is GateKeeper's own.

## Licence texts

${licences.map(section).join("\n")}
## Notices and licences of code inside components

${sorted(notices).map(section).join("\n")}`;

writeFileSync(join(root, "THIRD-PARTY-LICENSES.md"), out);
console.log(`THIRD-PARTY-LICENSES.md: ${crates} crates, ${packages} npm packages, ${licences.length} texts`);

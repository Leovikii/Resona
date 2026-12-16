// SPDX-License-Identifier: GPL-3.0-only

import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const projectRoot = resolve(fileURLToPath(new URL("..", import.meta.url)));
const iconRoot = resolve(projectRoot, "src-tauri", "icons");
const iconSets = [
  [
    "assets/resona-icon.svg",
    [
      ["32x32.png", "32x32.png"],
      ["64x64.png", "64x64.png"],
      ["128x128.png", "128x128.png"],
      ["128x128@2x.png", "128x128@2x.png"],
      ["icon.png", "icon.png"],
      ["icon.ico", "icon.ico"],
    ],
  ],
  [
    "assets/resona-default-artwork.svg",
    [["icon.png", "default-artwork.png"]],
  ],
  ["assets/resona-file-mp3.svg", [["icon.ico", "file-mp3.ico"]]],
  ["assets/resona-file-wav.svg", [["icon.ico", "file-wav.ico"]]],
  ["assets/resona-file-flac.svg", [["icon.ico", "file-flac.ico"]]],
  [
    "src-tauri/icons/taskbar-previous.svg",
    [["icon.ico", "taskbar-previous.ico"]],
  ],
  ["src-tauri/icons/taskbar-play.svg", [["icon.ico", "taskbar-play.ico"]]],
  ["src-tauri/icons/taskbar-pause.svg", [["icon.ico", "taskbar-pause.ico"]]],
  ["src-tauri/icons/taskbar-next.svg", [["icon.ico", "taskbar-next.ico"]]],
];
const checkOnly = process.argv.includes("--check");

const tauriCli = resolve(projectRoot, "node_modules", "@tauri-apps", "cli", "tauri.js");
const sourceGenerator = resolve(
  projectRoot,
  "scripts",
  "generate-file-icon-sources.mjs",
);
const sourceGeneration = spawnSync(
  process.execPath,
  [sourceGenerator, ...(checkOnly ? ["--check"] : [])],
  { cwd: projectRoot, stdio: "inherit" },
);
if (sourceGeneration.error) throw sourceGeneration.error;
if (sourceGeneration.status !== 0) {
  throw new Error("File icon SVG generation failed");
}

// Tauri emits ICNS entries in hash-map order. Stabilize their order without
// changing the header, image data or masks.
function canonicalIcns(bytes) {
  if (bytes.toString("ascii", 0, 4) !== "icns" || bytes.readUInt32BE(4) !== bytes.length) {
    throw new Error("Invalid ICNS header");
  }
  const entries = [];
  for (let offset = 8; offset < bytes.length;) {
    const size = bytes.readUInt32BE(offset + 4);
    if (size < 8 || offset + size > bytes.length) throw new Error("Invalid ICNS entry");
    entries.push(bytes.subarray(offset, offset + size));
    offset += size;
  }
  return Buffer.concat([bytes.subarray(0, 8), ...entries.sort(Buffer.compare)]);
}

const generatedOutputs = [];
for (const [sourcePath, outputs] of iconSets) {
  const staging = mkdtempSync(join(tmpdir(), "resona-icon-"));
  try {
    let source = resolve(projectRoot, sourcePath);
    const fileIcon = sourcePath.startsWith("assets/resona-file-");
    const appIcon = sourcePath === "assets/resona-icon.svg";
    if (fileIcon || appIcon || sourcePath.includes("/taskbar-")) {
      const svg = readFileSync(source, "utf8");
      let framed;
      if (fileIcon || appIcon) {
        // Fit the full height (y=3.406..46, or 46.5 with the badge stroke).
        // Square viewports preserve the original proportions and horizontal space.
        const viewBox = fileIcon ? "2.45 3.4 43.1 43.1" : "2.7 3.4 42.6 42.6";
        framed = svg.replace('viewBox="0 0 48 48"', `viewBox="${viewBox}"`);
      } else {
        // Keep the transport glyphs proportional, including their rounded stroke.
        framed = svg.replace('viewBox="0 0 32 32"', 'viewBox="2.4 2.4 27.2 27.2"');
      }
      if (framed === svg) throw new Error(`Review the icon bounds for ${sourcePath}`);
      source = join(staging, basename(sourcePath));
      writeFileSync(source, framed);
    }
    const result = spawnSync(
      process.execPath,
      [tauriCli, "icon", source, "--output", staging],
      { cwd: projectRoot, stdio: "inherit" },
    );
    if (result.error) throw result.error;
    if (result.status !== 0) {
      throw new Error(`Tauri icon generation failed for ${sourcePath}`);
    }
    if (sourcePath === "assets/resona-icon.svg") {
      // Keep the other Tauri targets in sync with the same proportional R1 export.
      for (const name of readdirSync(staging, { recursive: true })) {
        if (/^(?:Square\d+x\d+Logo\.png|StoreLogo\.png|icon\.icns)$/.test(name)
          || (/^(android|ios)[\\/]/.test(name) && name.endsWith(".png"))) {
          outputs.push([name, name]);
        }
      }
    }
    for (const [generatedName, outputName] of outputs) {
      const generated = join(staging, generatedName);
      const output = join(iconRoot, outputName);
      if (generatedName === "icon.icns") writeFileSync(generated, canonicalIcns(readFileSync(generated)));
      if (checkOnly) {
        if (!readFileSync(generated).equals(readFileSync(output))) {
          throw new Error(`${outputName} is not reproducible from ${sourcePath}`);
        }
      } else {
        mkdirSync(dirname(output), { recursive: true });
        copyFileSync(generated, output);
      }
      generatedOutputs.push(outputName);
    }
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}

for (const outputName of generatedOutputs) {
  const output = join(iconRoot, outputName);
  process.stdout.write(`${basename(output)} ${statSync(output).size} bytes\n`);
}
if (checkOnly) process.stdout.write("Windows shell icons are reproducible.\n");

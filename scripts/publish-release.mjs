// SPDX-License-Identifier: GPL-3.0-only
import { copyFileSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { buildIdentity, readProjectVersion } from "./release-channel.mjs";
import { archVersion } from "./package-arch.mjs";

const repository = "Leovikii/Resona";
function packageNames(version) {
  return [`Resona_${version}_windows_x86_64-setup.exe`, `resona-${archVersion(version)}-1-x86_64.pkg.tar.zst`];
}

export function releaseBody(version, tag, output, notes) {
  const repo = `https://github.com/${repository}`;
  const packages = packageNames(version);
  const [windows, arch] = packages.map(name => `${repo}/releases/download/${tag}/${name}`);
  const hashes = packages.map(name => {
    const hash = createHash("sha256").update(readFileSync(resolve(output, name))).digest("hex");
    return `${hash}  ${name}`;
  });
  return [
    `[Windows x64 (.exe)](${windows}) · [Arch Linux x86_64 (.pkg.tar.zst)](${arch})`,
    "", notes, "",
    "<details><summary>SHA-256</summary>", "", "```text", ...hashes, "```", "", "</details>", "",
    `[Source code](${repo}/archive/refs/tags/${tag}.tar.gz) · [License](${repo}/blob/${tag}/LICENSE) · [Third-party licenses](${repo}/blob/${tag}/docs/THIRD_PARTY_LICENSES.md)`,
    "",
  ].join("\n");
}

export function updateManifest(version, identity, installer, signature, archPackage, archSignature) {
  const [windows, expected] = packageNames(version);
  if (installer !== windows || !signature.trim()) throw new Error("Invalid signed installer");
  if (archPackage !== expected || !archSignature.trim()) throw new Error("Invalid signed Arch package");
  return {
    schema: 1, version, tag: identity.tag, channel: version.includes("-") ? "preview" : "stable",
    build: { runNumber: identity.runNumber, runAttempt: identity.runAttempt, sha: identity.sha },
    notes: `Resona ${version}`,
    pub_date: new Date().toISOString(),
    platforms: { "windows-x86_64": { signature: signature.trim(), url: `https://github.com/${repository}/releases/download/${identity.tag}/${installer}` }, "linux-x86_64": { signature: archSignature.trim(), url: `https://github.com/${repository}/releases/download/${identity.tag}/${archPackage}` } },
  };
}

export function collectArtifacts(input, output, version, identity) {
  const windows = resolve(input, "windows-delivery");
  const linux = resolve(input, "arch-delivery");
  for (const platform of [windows, linux]) {
    const actual = JSON.parse(readFileSync(resolve(platform, "build.json"), "utf8"));
    if (JSON.stringify(actual) !== JSON.stringify({ version, ...identity })) throw new Error("Platform build identity mismatch");
  }
  const [installer, expectedPackage] = packageNames(version);
  const packages = readdirSync(linux).filter((name) => name.endsWith(".pkg.tar.zst"));
  if (packages.length !== 1) throw new Error("Exactly one Arch package is required");
  if (packages[0] !== expectedPackage) throw new Error('Unexpected Arch package name');
  mkdirSync(output, { recursive: true });
  for (const name of [installer, `${installer}.sig`]) copyFileSync(resolve(windows, name), resolve(output, name));
  for (const name of [packages[0]]) copyFileSync(resolve(linux, name), resolve(output, name));
  return { installer, archPackage: packages[0], manifest: updateManifest(version, identity, installer, readFileSync(resolve(output, installer + '.sig'), 'utf8'), packages[0], 'pending') };
}

export function verifyDraftAssets(uploaded, expected) {
  const actual = uploaded.assets.map((asset) => asset.name).sort();
  if (!uploaded.isDraft || JSON.stringify(actual) !== JSON.stringify([...expected].sort())) {
    throw new Error(`Draft release asset list is incomplete (isDraft=${uploaded.isDraft}); expected: ${JSON.stringify([...expected].sort())}; actual: ${JSON.stringify(actual)}`);
  }
}

function verifyFile(file, encodedSignature, encodedPublicKey, scratch) {
  const key = resolve(scratch, "public-key");
  const sig = resolve(scratch, "signature");
  writeFileSync(key, Buffer.from(encodedPublicKey.trim(), "base64"));
  writeFileSync(sig, Buffer.from(encodedSignature.trim(), "base64"));
  execFileSync("minisign", ["-Vm", file, "-p", key, "-x", sig, "-Q"], { stdio: "pipe" });
}

export function publishDraft(gh, identity, version, prerelease, output, notes) {
  const existing = JSON.parse(gh(["api", `repos/${repository}/releases?per_page=100`]))
    .find((release) => release.tag_name === identity.tag);
  if (existing) {
    if (!existing.draft) throw new Error(`Release already published: ${identity.tag}`);
    gh(["release", "delete", identity.tag, "--yes"]);
  }
  // Package signatures stay local and are embedded in the signed manifest.
  const expected = [...packageNames(version), "latest.json", "latest.json.sig"];
  gh(["release", "create", identity.tag, "--target", identity.sha, "--title", `Resona ${version}`, "--draft", "--latest=false", ...(prerelease ? ["--prerelease"] : []), "--notes-file", notes]);
  try {
    gh(["release", "upload", identity.tag, ...expected.map((name) => resolve(output, name))]);
    verifyDraftAssets(JSON.parse(gh(["release", "view", identity.tag, "--json", "assets,isDraft"])), expected);
  } catch (error) {
    try {
      const release = JSON.parse(gh(["release", "view", identity.tag, "--json", "isDraft"]));
      if (release.isDraft) gh(["release", "delete", identity.tag, "--yes"]);
    } catch (cleanupError) {
      throw new AggregateError([error, cleanupError], `Release failed and draft cleanup failed: ${identity.tag}`);
    }
    throw error;
  }
  gh(["release", "edit", identity.tag, "--draft=false", `--latest=${prerelease ? "false" : "true"}`]);
}

function publish() {
  const { version, prerelease } = readProjectVersion();
  const identity = buildIdentity(version, process.env.RESONA_BUILD_NUMBER, process.env.RESONA_BUILD_ATTEMPT, process.env.RESONA_BUILD_SHA);
  const base = resolve("src-tauri/target");
  const output = resolve(base, "release-assets");
  const scratch = resolve(base, "release-verification");
  mkdirSync(scratch, { recursive: true });
  const { installer, archPackage, manifest } = collectArtifacts(resolve(base, "artifacts"), output, version, identity);
  const notes = resolve("docs/releases", `${version}.md`);
  manifest.notes = readFileSync(notes, "utf8").trim();
  if (!manifest.notes) throw new Error(`Release notes are empty: ${notes}`);
  const publicKey = process.env.RESONA_UPDATER_PUBLIC_KEY;
  if (!publicKey) throw new Error("RESONA_UPDATER_PUBLIC_KEY is required");
  verifyFile(resolve(output, installer), readFileSync(resolve(output, `${installer}.sig`), "utf8"), publicKey, scratch);
  execFileSync(process.execPath, ["node_modules/@tauri-apps/cli/tauri.js", "signer", "sign", resolve(output, archPackage)], { stdio: "pipe" });
  const archSignature = readFileSync(resolve(output, archPackage + '.sig'), 'utf8');
  verifyFile(resolve(output, archPackage), archSignature, publicKey, scratch);
  manifest.platforms['linux-x86_64'].signature = archSignature.trim();
  const manifestPath = resolve(output, "latest.json");
  writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  execFileSync(process.execPath, ["node_modules/@tauri-apps/cli/tauri.js", "signer", "sign", manifestPath], { stdio: "pipe" });
  verifyFile(manifestPath, readFileSync(`${manifestPath}.sig`, "utf8"), publicKey, scratch);
  const body = resolve(scratch, "release.md");
  writeFileSync(body, releaseBody(version, identity.tag, output, manifest.notes));
  const gh = (args) => execFileSync("gh", args[0] === "api" ? args : [...args, "--repo", repository], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
  publishDraft(gh, identity, version, prerelease, output, body);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) publish();

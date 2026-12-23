#!/usr/bin/env node
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

const TARGETS = [
  {
    pkg: "darwin-arm64",
    os: ["darwin"],
    cpu: ["arm64"],
    binary: "tsuka",
    description: "macOS arm64 binary for @pfaulabs/tsuka",
  },
  {
    pkg: "darwin-x64",
    os: ["darwin"],
    cpu: ["x64"],
    binary: "tsuka",
    description: "macOS x64 binary for @pfaulabs/tsuka",
  },
  {
    pkg: "linux-x64-gnu",
    os: ["linux"],
    cpu: ["x64"],
    libc: ["glibc"],
    binary: "tsuka",
    description: "Linux x64 (glibc) binary for @pfaulabs/tsuka",
  },
  {
    pkg: "linux-arm64-gnu",
    os: ["linux"],
    cpu: ["arm64"],
    libc: ["glibc"],
    binary: "tsuka",
    description: "Linux arm64 (glibc) binary for @pfaulabs/tsuka",
  },
  {
    pkg: "win32-x64",
    os: ["win32"],
    cpu: ["x64"],
    binary: "tsuka.exe",
    description: "Windows x64 binary for @pfaulabs/tsuka",
  },
];

function readArgs() {
  const { values } = parseArgs({
    options: {
      version: { type: "string" },
      artifacts: { type: "string" },
      out: { type: "string" },
    },
  });
  if (!values.version || !values.artifacts || !values.out) {
    throw new Error(
      "Usage: node scripts/prepare-npm.mjs --version <X.Y.Z> --artifacts <dir> --out <dir>"
    );
  }
  return values;
}

function writeJson(filePath, data) {
  fs.writeFileSync(filePath, `${JSON.stringify(data, null, 2)}\n`, "utf8");
}

function main() {
  const { version, artifacts, out } = readArgs();
  const artifactsDir = path.resolve(artifacts);
  const outDir = path.resolve(out);

  fs.rmSync(outDir, { recursive: true, force: true });
  fs.mkdirSync(outDir, { recursive: true });

  const licensePath = path.join(REPO_ROOT, "LICENSE");
  const mainSrcDir = path.join(REPO_ROOT, "npm", "tsuka");
  const mainPkg = JSON.parse(
    fs.readFileSync(path.join(mainSrcDir, "package.json"), "utf8")
  );
  const sharedRepository = {
    type: mainPkg.repository.type,
    url: mainPkg.repository.url,
  };

  for (const target of TARGETS) {
    const srcBinary = path.join(artifactsDir, `bin-${target.pkg}`, target.binary);
    if (!fs.existsSync(srcBinary)) {
      throw new Error(`Missing built binary for ${target.pkg}: ${srcBinary}`);
    }

    const pkgDir = path.join(outDir, target.pkg);
    const binDir = path.join(pkgDir, "bin");
    fs.mkdirSync(binDir, { recursive: true });

    const destBinary = path.join(binDir, target.binary);
    fs.copyFileSync(srcBinary, destBinary);
    if (!target.binary.endsWith(".exe")) {
      fs.chmodSync(destBinary, 0o755);
    }

    fs.copyFileSync(licensePath, path.join(pkgDir, "LICENSE"));

    const pkgJson = {
      name: `@pfaulabs/tsuka-${target.pkg}`,
      version,
      description: target.description,
      license: mainPkg.license,
      repository: sharedRepository,
      homepage: mainPkg.homepage,
      bugs: mainPkg.bugs,
      os: target.os,
      cpu: target.cpu,
      ...(target.libc ? { libc: target.libc } : {}),
      preferUnplugged: true,
      files: ["bin/", "LICENSE"],
      publishConfig: mainPkg.publishConfig,
    };
    writeJson(path.join(pkgDir, "package.json"), pkgJson);
  }

  const mainOutDir = path.join(outDir, "tsuka");
  const mainBinDir = path.join(mainOutDir, "bin");
  fs.mkdirSync(mainBinDir, { recursive: true });

  mainPkg.version = version;
  mainPkg.optionalDependencies = Object.fromEntries(
    TARGETS.map((t) => [`@pfaulabs/tsuka-${t.pkg}`, version])
  );
  writeJson(path.join(mainOutDir, "package.json"), mainPkg);

  const destJs = path.join(mainBinDir, "tsuka.js");
  fs.copyFileSync(path.join(mainSrcDir, "bin", "tsuka.js"), destJs);
  fs.chmodSync(destJs, 0o755);

  fs.copyFileSync(licensePath, path.join(mainOutDir, "LICENSE"));

  // Rewrite relative GitHub links in README.md so npmjs.com renders images and links cleanly.
  const readme = fs
    .readFileSync(path.join(REPO_ROOT, "README.md"), "utf8")
    .replace(
      /(src|srcset)="(assets\/[^"]+)"/g,
      `$1="https://raw.githubusercontent.com/PfauLabs/tsuka/v${version}/$2"`
    )
    .replace(
      /\((docs\/rules\/[^)]+|AGENTS\.md|LICENSE)\)/g,
      `(https://github.com/PfauLabs/tsuka/blob/v${version}/$1)`
    );
  fs.writeFileSync(path.join(mainOutDir, "README.md"), readme, "utf8");

  console.log(
    `Prepared @pfaulabs/tsuka@${version} and ${TARGETS.length} platform packages in ${outDir}`
  );
}

main();

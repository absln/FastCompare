#!/usr/bin/env node
// 生成自动更新用的静态清单（schema 1），三款应用（FastCompare / DbGlass / MarkDocs）共用这一份。
//
//   node tools/release/make-manifest.mjs --dir dist --tag v0.1.3 --version 0.1.3 \
//     --base-url https://github.com/absln/FastCompare/releases/download/v0.1.3/ \
//     --out dist/latest.json
//
// 产物：
//   { "schema": 1, "releases": [{ "version", "date", "assets": [{ "name", "url", "digest" }] }] }
// 客户端按资产名里的平台串（windows-x64 / win64 / linux-arm64 …）挑自己那一份，装前核对
// `sha256:<hex>`。换成镜像地址（Gitee / CNB）再跑一次就得到镜像清单，不用另写脚本。
//
// 该文件在三仓库逐字节相同：差异只靠命令行参数表达，改一处就三处一起同步。
// 契约见 docs/RELEASE.md。

import { createHash } from "node:crypto";
import { createReadStream, readdirSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

// 认 `<App>-<ver>-<platform>.zip|.tar.gz`；`--asset-prefix FastCompare-` 可再收窄
const ASSET = /^[A-Za-z][A-Za-z0-9._]*-.*\.(zip|tar\.gz)$/i;

function parseArgs(argv) {
  const args = { dir: "", tag: "", version: "", baseUrl: "", out: "", date: "", prefix: "" };
  for (let index = 0; index < argv.length; index++) {
    const arg = argv[index];
    if (arg === "--dir") args.dir = argv[++index];
    else if (arg === "--tag") args.tag = argv[++index];
    else if (arg === "--version") args.version = argv[++index];
    else if (arg === "--base-url") args.baseUrl = argv[++index];
    else if (arg === "--out") args.out = argv[++index];
    else if (arg === "--date") args.date = argv[++index];
    else if (arg === "--asset-prefix") args.prefix = argv[++index];
    else throw new Error(`Unknown argument: ${arg}`);
  }
  for (const key of ["dir", "tag", "version", "baseUrl", "out"]) {
    if (!args[key]) throw new Error(`Missing --${key.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`)}`);
  }
  if (!args.baseUrl.endsWith("/")) args.baseUrl += "/";
  return args;
}

function sha256(path) {
  return new Promise((resolve, reject) => {
    const hash = createHash("sha256");
    createReadStream(path)
      .on("error", reject)
      .on("data", (chunk) => hash.update(chunk))
      .on("end", () => resolve(hash.digest("hex")));
  });
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const version = args.version.trim().replace(/^v/, "");
  if (version !== args.tag.trim().replace(/^v/, "")) {
    throw new Error(`--version ${args.version} does not match tag ${args.tag}`);
  }
  // 只收本次版本的包：dist 里留着的历史 zip 不该混进清单
  const names = readdirSync(args.dir)
    .filter((name) => ASSET.test(name) && statSync(join(args.dir, name)).isFile())
    .filter((name) => name.includes(`-${version}-`) || name.includes(`_${version}_`))
    .filter((name) => !args.prefix || name.startsWith(args.prefix))
    .sort((left, right) => left.localeCompare(right));
  if (names.length === 0) throw new Error(`No ${version} archives in ${args.dir}`);

  const assets = [];
  for (const name of names) {
    const path = join(args.dir, name);
    assets.push({
      name,
      url: `${args.baseUrl}${name}`,
      digest: `sha256:${await sha256(path)}`,
    });
  }

  const manifest = {
    schema: 1,
    releases: [
      {
        version,
        date: args.date || new Date().toISOString().replace(/\.\d{3}Z$/, "Z"),
        assets,
      },
    ],
  };
  writeFileSync(args.out, `${JSON.stringify(manifest, null, 2)}\n`);
  console.log(`Wrote ${args.out} (${assets.length} assets for ${version})`);
  for (const asset of assets) console.log(`  ${asset.name}  ${asset.digest.slice(7, 19)}…`);
}

main().catch((error) => {
  console.error(error.message || error);
  process.exitCode = 1;
});

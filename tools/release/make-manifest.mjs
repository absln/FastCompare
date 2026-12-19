#!/usr/bin/env node
// 生成自动更新用的静态清单 latest.json。
//
//   应用侧走 `self_update::backends::manifest`（schema 1），不查 GitHub 的 REST API：
//   release 里放一个文件，任何 CDN 都能直接发，也不吃匿名接口 60 次/小时的限额
//   （见 crates/fc-app/src/update.rs）。
//
//   本地或 CI 都能跑：
//     node tools/release/make-manifest.mjs --dir dist --tag v0.1.1 --version 0.1.1 \
//       --base-url https://github.com/absln/FastCompare/releases/download/v0.1.1/ \
//       --out dist/latest.json
//
// 清单里每个资产都带 `sha256:` 摘要：客户端边下边校验，包被截断或被换掉都装不上去。
// 应用按资产名里的 `PLATFORM`（windows-x64）挑自己那一份，所以资产名必须带着它。

import { createHash } from "node:crypto";
import { createReadStream, readdirSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

// 只认发布包的命名：资产名必须带平台后缀，客户端才认领得到自己那一份
// （`update.rs` 按 `windows-x64` 这个子串挑）。本地产的临时 zip 不在清单里。
const ASSET = /^FastCompare-.*-(windows-x64|windows-arm64)\.zip$/i;

function parseArgs(argv) {
  const args = { dir: "", tag: "", version: "", baseUrl: "", out: "", date: "" };
  for (let index = 0; index < argv.length; index++) {
    const arg = argv[index];
    if (arg === "--dir") args.dir = argv[++index];
    else if (arg === "--tag") args.tag = argv[++index];
    else if (arg === "--version") args.version = argv[++index];
    else if (arg === "--base-url") args.baseUrl = argv[++index];
    else if (arg === "--out") args.out = argv[++index];
    else if (arg === "--date") args.date = argv[++index];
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
  const names = readdirSync(args.dir)
    .filter((name) => ASSET.test(name) && statSync(join(args.dir, name)).isFile())
    .sort((left, right) => left.localeCompare(right));
  if (names.length === 0) throw new Error(`No FastCompare archives in ${args.dir}`);

  const version = args.version.trim().replace(/^v/, "");
  if (version !== args.tag.trim().replace(/^v/, "")) {
    throw new Error(`--version ${args.version} does not match tag ${args.tag}`);
  }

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

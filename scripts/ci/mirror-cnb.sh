#!/usr/bin/env bash
# 把已发布的 GitHub Release（连同分支/tag）镜像到 CNB，含 CNB 侧 latest.json。
# 镜像只做兜底：失败不影响 GitHub 权威发布，客户端回落到 GitHub 清单。
#
# 环境输入：TAG, CNB_TOKEN, GITHUB_REPOSITORY, CNB_REPOSITORY（默认 absln/fastcompare）。
set -euo pipefail

tag="${TAG:?TAG is required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
cnb_repository="${CNB_REPOSITORY:-absln/fastcompare}"

if [ -z "${CNB_TOKEN:-}" ]; then
  echo "::warning::CNB_TOKEN 未配置，跳过 CNB 镜像。"
  exit 0
fi

cnb_remote="https://cnb:${CNB_TOKEN}@cnb.cool/${cnb_repository}.git"
echo "Mirroring ${GITHUB_REPOSITORY}@${tag} to ${cnb_repository}."

# 私有 ref 命名空间先取远端分支，避免在 detached tag 检出上 --all 推空。
git fetch --no-tags origin '+refs/heads/*:refs/mirror/branches/*'
git push "$cnb_remote" 'refs/mirror/branches/*:refs/heads/*' --force
git push "$cnb_remote" --tags --force

# 下载 GitHub 已发布的原始资产，保证镜像字节一致。gh 需要 GH_TOKEN，否则 release download 退出 4。
mkdir -p dist
GH_TOKEN="${GH_TOKEN:-}" gh release download "$tag" --repo "$GITHUB_REPOSITORY" --dir dist --clobber
gh release view "$tag" --repo "$GITHUB_REPOSITORY" --json name --jq '.name // ""' > release-name.txt
gh release view "$tag" --repo "$GITHUB_REPOSITORY" --json body --jq '.body // ""' > release-body.md

# 清单资产地址从 GitHub 改写到 CNB；文件就是刚下载的同一份，摘要不变。
node tools/release/make-manifest.mjs \
  --dir dist \
  --tag "$tag" \
  --version "${tag#v}" \
  --base-url "https://cnb.cool/${cnb_repository}/-/releases/download/${tag}/" \
  --out dist/latest.json

if [ -f CHANGELOG_zh.md ]; then cp CHANGELOG_zh.md dist/; fi

node .github/scripts/sync-cnb-release.mjs \
  --tag "$tag" \
  --name "$(cat release-name.txt)" \
  --body-file release-body.md \
  --assets-dir dist

# CNB CDN 缓存新资产需要一点时间，重试两分钟，仍不可用只告警，不判失败。
url="https://cnb.cool/${cnb_repository}/-/releases/download/${tag}/latest.json"
for attempt in $(seq 1 12); do
  # -L 必须：资产 URL 会 302 到对象存储，不加会写到跳转页正文。
  if curl -fsSL "$url" -o mirrored.json; then
    node -e "const m=require('./mirrored.json'); console.log('CNB manifest', m.releases[0].version, m.releases[0].assets.length + ' assets');"
    exit 0
  fi
  echo "CNB 清单暂未就绪（第 ${attempt}/12 次），10 秒后重试。"
  sleep 10
done
echo "::warning::CNB 两分钟内未提供 ${url}，GitHub Release 保持权威。"

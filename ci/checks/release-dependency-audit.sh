#!/usr/bin/env bash
# 用最新 RustSec 公告审计最近一个发布 tag（v<semver>）锁定的依赖。
# 部署只使用发布 tag 产出的 Release 资产；默认分支 Cargo.lock 已修复的公告不代表线上程序
# 安全。检查读取 tag 中的 Cargo.lock 到临时目录，不修改 tag、依赖或工作树，也不自动发布。

set -euo pipefail
cd "$(dirname "$0")/../.."

# 浅克隆没有历史 tag：不能把“无发布 tag”误判成可跳过审计。
if [[ "$(git rev-parse --is-shallow-repository)" != "false" ]]; then
	printf '%s\n' '需要完整 Git 历史与 tag；浅克隆下发布版本依赖审计不能跳过。' >&2
	exit 1
fi

# 与 auction-release 的 tag 守卫同一口径；其他 tag（如临时标记）不代表已发布版本。
# 与发布工作流采用相同的 tag 语法；有效的预发布版本也作为实际发布候选参与排序。
release_pattern='^v[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$'
# tag 枚举本身失败（非仓库、refs 不可读）必须拒绝；只有 grep 的“无匹配”才允许空列表。
tag_list=$(git -c versionsort.suffix=- tag --list 'v[0-9]*' --sort=-v:refname) || {
	printf '%s\n' '无法枚举 Git tag；发布版本依赖审计不能跳过。' >&2
	exit 1
}
mapfile -t release_tags < <(printf '%s\n' "$tag_list" | grep -E "$release_pattern" || true)
if [[ ${#release_tags[@]} -eq 0 ]]; then
	# 完整克隆也可能用 --no-tags 或未抓取 tag。远端有发布 tag 而本地为空时必须失败，
	# 否则每周审计会在“没有 tag”的假象里长期空转，漏掉线上程序的公告。
	remote_status=0
	remote_tags=$(git ls-remote --tags --exit-code origin 'v[0-9]*' 2>/dev/null) || remote_status=$?
	if ((remote_status == 0)); then
		printf '%s\n' '本地没有发布 tag，但远端存在；请先 git fetch --tags 后再审计。' >&2
		exit 1
	fi
	if ((remote_status != 2)); then
		printf '%s\n' '无法确认远端是否有发布 tag；发布版本依赖审计不能跳过。' >&2
		exit 1
	fi
	printf '%s\n' '没有发布 tag（v<版本>）；跳过发布版本依赖审计。'
	exit 0
fi

tag=${release_tags[0]}
if ! commit=$(git rev-parse --verify --quiet "$tag^{commit}"); then
	printf '发布 tag 无法解析为提交：%s\n' "$tag" >&2
	exit 1
fi
if ! git cat-file -e "$commit:Cargo.lock" 2>/dev/null; then
	printf '发布 tag %s 中没有可读取的 Cargo.lock；CI 须抓取该 tag 的提交对象。\n' "$tag" >&2
	exit 1
fi

workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT
git show "$commit:Cargo.lock" >"$workdir/Cargo.lock"
printf '审计发布 tag %s（%s）的 Cargo.lock\n' "$tag" "${commit:0:12}"
bash ci/checks/dependency-audit.sh "$workdir/Cargo.lock"

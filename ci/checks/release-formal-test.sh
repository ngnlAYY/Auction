#!/usr/bin/env bash
# shellcheck disable=SC1091,SC2030,SC2031,SC2034
# 验证正式发行身份：四类调用身份（正式 tag push、tag 手工候选、分支候选、只读查询）、
# 正式身份断言的反例、已移除的 AUCTION_WEB_STACK 守卫，以及 docs/WEB-STACK.v1 与页面导出树的装包、核对与拒绝。
# 除只读的 source-fingerprint 外，全部在临时目录与环境变量夹具中运行：不联网、不构建、
# 不连接任何账号；source-fingerprint 需要本机已运行 mise install 准备工具链。

set -euo pipefail
# 夹具按清单声明 644/755 生成文件；正式装包以 install -m 显式设权限，这里固定 umask，
# 避免调用者的 umask（如 0002）产出 664 文件，被部署校验的权限核对误判。
umask 022
cd "$(dirname "$0")/../.."
repository_root=$PWD
unset AUCTION_WEB_STACK GITHUB_ACTIONS GITHUB_EVENT_NAME GITHUB_REF_TYPE GITHUB_REF_NAME \
	GITHUB_REPOSITORY GITHUB_WORKFLOW_REF

SELFTEST_LABEL='正式发行身份回归失败'
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh

selftest_fixture
# 夹具仓库里的 commit/tag 不得受调用者的签名与钩子配置影响。
export GIT_CONFIG_COUNT=3 GIT_CONFIG_KEY_0=commit.gpgsign GIT_CONFIG_VALUE_0=false \
	GIT_CONFIG_KEY_1=tag.gpgSign GIT_CONFIG_VALUE_1=false \
	GIT_CONFIG_KEY_2=core.hooksPath GIT_CONFIG_VALUE_2=/dev/null
version=$(bash -c 'source ci/release/build-identity.sh; workspace_version')
[[ -n $version ]] || fail '无法读取工作区版本'

# 正式环境：release.yml 的 tag push；各反例只改一项。
formal_env=(GITHUB_ACTIONS=true GITHUB_EVENT_NAME=push GITHUB_REF_TYPE=tag "GITHUB_REF_NAME=v$version"
	GITHUB_REPOSITORY=fixture/repo
	"GITHUB_WORKFLOW_REF=fixture/repo/.github/workflows/release.yml@refs/tags/v$version")

identity() {
	env "$@" bash -c 'source ci/release/build-identity.sh && assert_formal_release_identity' 2>&1
}

# 一、四类调用身份。
identity "${formal_env[@]}" >/dev/null || fail '正式 tag push 应通过身份断言'
identity "${formal_env[@]}" AUCTION_WEB_STACK=solid >/dev/null || fail '正式 tag push 显式 solid 应通过身份断言'
suffix=$(env "${formal_env[@]}" bash -c 'source ci/release/build-identity.sh; release_candidate_suffix')
[[ -z $suffix ]] || fail "正式发行包不应带候选后缀：$suffix"

# AUCTION_WEB_STACK 守卫：Dioxus 版页面已移除，被设置且不是 solid 的取值（含空串与大小写变体）
# 在加载身份脚本时就以中文错误拒绝；未设置或为 solid 照常加载。
for invalid in dioxus '' Solid other; do
	must_fail output "AUCTION_WEB_STACK=$invalid 应在加载身份脚本时被拒绝" env "AUCTION_WEB_STACK=$invalid" bash -c 'source ci/release/build-identity.sh && echo loaded'
	[[ $output == *'Dioxus 版页面已移除'* && $output != *loaded* ]] ||
		fail "AUCTION_WEB_STACK=$invalid 拒绝缺少诊断或仍继续加载：$output"
done
output=$(env AUCTION_WEB_STACK=solid bash -c 'source ci/release/build-identity.sh && echo loaded' 2>&1) &&
	[[ $output == loaded ]] || fail "AUCTION_WEB_STACK=solid 应照常加载：$output"
output=$(bash -c 'source ci/release/build-identity.sh && echo loaded' 2>&1) &&
	[[ $output == loaded ]] || fail "未设置 AUCTION_WEB_STACK 应照常加载：$output"

# 调用来源与 tag：只有 release.yml 的 tag push、且 tag 等于工作区版本才是正式发行。
output=$(identity "${formal_env[@]}" AUCTION_WEB_STACK=solid \
	"GITHUB_WORKFLOW_REF=fixture/repo/.github/workflows/other.yml@refs/tags/v$version") &&
	fail '调用来源不是 release.yml 应被拒绝'
[[ $output == *'必须由 release.yml 的 tag push 调用'* ]] || fail "来源拒绝缺少诊断：$output"
identity "${formal_env[@]}" AUCTION_WEB_STACK=solid \
	GITHUB_WORKFLOW_REF=fixture/repo/.github/workflows/release.yml@refs/heads/main >/dev/null &&
	fail '分支引用的 release.yml 应被拒绝'
output=$(identity "${formal_env[@]}" AUCTION_WEB_STACK=solid GITHUB_REF_NAME=v0.0.0-other) &&
	fail 'tag 与工作区版本不一致应被拒绝'
[[ $output == *'tag 必须等于工作区版本'* ]] || fail "tag 拒绝缺少诊断：$output"

# tag 手工候选：无正式身份，带 -candidate。
candidate_env=(GITHUB_ACTIONS=true GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF_TYPE=tag
	"GITHUB_REF_NAME=v$version")
identity "${candidate_env[@]}" >/dev/null || fail 'tag 手工候选不应受正式断言约束'
suffix=$(env "${candidate_env[@]}" bash -c 'source ci/release/build-identity.sh; release_candidate_suffix')
[[ $suffix == -candidate ]] || fail "tag 手工候选必须带 -candidate：$suffix"
# 分支候选：同样不是正式身份。
branch_suffix=$(GITHUB_ACTIONS=true GITHUB_EVENT_NAME=push GITHUB_REF_TYPE=branch \
	bash -c 'source ci/release/build-identity.sh; release_candidate_suffix')
[[ $branch_suffix == -candidate ]] || fail "分支候选必须带 -candidate：$branch_suffix"

# GITHUB_ACTIONS 不是 true 时，即使事件、引用与工作流形状都像正式发行，也不构成正式身份。
non_actions_env=(GITHUB_EVENT_NAME=push GITHUB_REF_TYPE=tag "GITHUB_REF_NAME=v$version"
	GITHUB_REPOSITORY=fixture/repo
	"GITHUB_WORKFLOW_REF=fixture/repo/.github/workflows/release.yml@refs/tags/v$version")
identity "${non_actions_env[@]}" >/dev/null ||
	fail 'GITHUB_ACTIONS 缺失时不应套用正式发行断言'
non_actions_suffix=$(env "${non_actions_env[@]}" bash -c \
	'source ci/release/build-identity.sh; release_candidate_suffix')
[[ $non_actions_suffix == -candidate ]] ||
	fail "GITHUB_ACTIONS 缺失时必须带 -candidate：$non_actions_suffix"

# 调用方声明的 release_kind 必须与调用身份一致（release-build.yml 在安装工具前执行同一函数）。
release_kind() {
	env "$@" bash -c 'source ci/release/build-identity.sh && assert_release_kind "$RELEASE_KIND"' 2>&1
}
release_kind "${formal_env[@]}" RELEASE_KIND=formal >/dev/null || fail '正式 tag push 声明 formal 应通过'
output=$(release_kind "${formal_env[@]}" RELEASE_KIND=candidate) && fail '正式 tag push 声明 candidate 应被拒绝'
[[ $output == *'正式发行必须声明 release_kind=formal'* ]] || fail "正式声明 candidate 拒绝缺少诊断：$output"
release_kind GITHUB_ACTIONS=true GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF_TYPE=tag RELEASE_KIND=candidate \
	>/dev/null || fail 'tag 手工候选声明 candidate 应通过'
output=$(release_kind GITHUB_ACTIONS=true GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF_TYPE=tag RELEASE_KIND=formal) &&
	fail '非正式调用声明 formal 应被拒绝'
[[ $output == *'只允许 release.yml 的 tag push 使用'* ]] || fail "非正式声明 formal 拒绝缺少诊断：$output"
for invalid in '' Formal other; do
	output=$(release_kind "${formal_env[@]}" "RELEASE_KIND=$invalid") && fail "release_kind=$invalid 应被拒绝"
	[[ $output == *'release_kind 只允许 formal 或 candidate'* ]] || fail "release_kind=$invalid 拒绝缺少诊断：$output"
done
# 非正式调用同样只能声明 candidate：白名单校验不能只在正式身份下执行。
candidate_kind_env=(GITHUB_ACTIONS=true GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF_TYPE=tag
	"GITHUB_REF_NAME=v$version" AUCTION_WEB_STACK=solid)
for invalid in '' Formal other; do
	output=$(release_kind "${candidate_kind_env[@]}" "RELEASE_KIND=$invalid") &&
		fail "候选 release_kind=$invalid 应被拒绝"
	[[ $output == *'release_kind 只允许 formal 或 candidate'* ]] ||
		fail "候选 release_kind=$invalid 拒绝缺少诊断：$output"
done

# 二、release.sh：正式身份不合格时，在任何工具与目录副作用之前拒绝；只读入口照常运行。
release_fixture=$fixture/release
mkdir -p "$release_fixture/ci/release" "$release_fixture/bin" "$release_fixture/target/dist/artifacts/embedded" \
	"$release_fixture/target/web/public"
cp ci/release/release.sh ci/release/build-identity.sh ci/release/web-stack.sh "$release_fixture/ci/release/"
printf '[workspace.package]\nversion = "9.9.9"\n' >"$release_fixture/Cargo.toml"
printf 'lock\n' >"$release_fixture/Cargo.lock"
printf 'schema=auction-web-build/1\nsurface=public\nbuild_id=0123456789abcdef0123456789abcdef\n' \
	>"$release_fixture/target/web/public/WEB-BUILD-INFO"
printf 'artifact sentinel\n' >"$release_fixture/target/dist/artifacts/embedded/SENTINEL"
for tool in cargo mktemp bun; do
	printf '#!/usr/bin/env bash\nprintf "%%s\\n" "${0##*/}" >>"${TOOL_SENTINEL_LOG:?}"\nexit 1\n' >"$release_fixture/bin/$tool"
	chmod +x "$release_fixture/bin/$tool"
done
(
	cd "$release_fixture"
	git init -q
	git config user.email fixture@example.invalid
	git config user.name fixture
	git add -A
	git commit -qm fixture
	git tag v9.9.9
)
release_env=(GITHUB_ACTIONS=true GITHUB_EVENT_NAME=push GITHUB_REF_TYPE=tag GITHUB_REF_NAME=v9.9.9
	GITHUB_REPOSITORY=fixture/repo
	GITHUB_WORKFLOW_REF=fixture/repo/.github/workflows/release.yml@refs/tags/v9.9.9
	"TOOL_SENTINEL_LOG=$release_fixture/tools.log" "PATH=$release_fixture/bin:$PATH")
run_release() { (cd "$release_fixture" && env "$@" 2>&1); }
assert_no_side_effects() {
	[[ ! -e $release_fixture/tools.log ]] || fail "$1：拒绝前已调用 cargo、mktemp 或 bun"
	[[ ! -e $release_fixture/target/dist/tmp && ! -e $release_fixture/target/dist/.locks ]] ||
		fail "$1：拒绝前已创建临时或锁目录"
	[[ $(cat "$release_fixture/target/dist/artifacts/embedded/SENTINEL") == 'artifact sentinel' ]] ||
		fail "$1：拒绝前改动了制品目录"
}
# 被设置且不是 solid 的 AUCTION_WEB_STACK 在加载身份脚本时拒绝，发布入口因此先于任何工具与目录副作用退出。
output=$(run_release "${release_env[@]}" AUCTION_WEB_STACK=dioxus bash ci/release/release.sh package --allow-dirty) &&
	fail 'AUCTION_WEB_STACK=dioxus 下装包应被拒绝'
[[ $output == *'Dioxus 版页面已移除'* ]] || fail "装包拒绝缺少诊断：$output"
assert_no_side_effects 'dioxus package'
output=$(run_release "${release_env[@]}" AUCTION_WEB_STACK=solid \
	GITHUB_WORKFLOW_REF=fixture/repo/.github/workflows/release-build.yml@refs/heads/main \
	bash ci/release/release.sh package --allow-dirty) && fail '来源不是 release.yml 时装包应被拒绝'
[[ $output == *'必须由 release.yml 的 tag push 调用'* ]] || fail "来源拒绝缺少诊断：$output"
assert_no_side_effects '来源不是 release.yml'
# 正式发行通过身份守卫，随后才在后续步骤（工具与制品核对）失败，失败原因不是身份。
output=$(run_release "${release_env[@]}" bash ci/release/release.sh package --allow-dirty) &&
	fail '夹具没有工具与构建制品，装包本应在身份守卫之后失败'
# 只断言“不含身份短语”会被任何紧随其后的无关中止满足；这里要求工具解析阶段的诊断。该阶段的
# 具体消息取决于本机工具链与夹具替身（工具未安装，或替身 mktemp 让身份清单无法创建），
# 两者都以“发布工具”标明阶段。
[[ $output == *'发布工具'* && $output != *'正式发行必须'* && $output != *'必须由 release.yml'* ]] ||
	fail "正式发行应在工具解析阶段失败，而不是身份守卫：$output"

# 只读入口在正式环境下照常运行，且不写制品。
# 夹具里的 mktemp 等替身会让指纹计算失败，这里换回真实工具。source-fingerprint 只读，但会
# 走真实的 configure_build_tools，需要本机已运行 mise install；缺失时给出明确前置条件。
rm -rf "$release_fixture/target/dist/tmp" "$release_fixture/target/dist/.locks" "$release_fixture/tools.log"
real_path=$PATH
# 指纹需要仓库自己的 mise 工具选择，直接在本仓库（只读）运行；未 mise install 时
# 明确说明前置条件，避免把“工具链缺失”误报成产品回归。
if ! env "${formal_env[@]}" bash ci/release/release.sh source-fingerprint \
	>/dev/null 2>"$fixture/source-fingerprint.err"; then
	cat "$fixture/source-fingerprint.err" >&2
	fail "只读入口 source-fingerprint 在正式环境下应可运行；若本机尚未运行 mise install，请先准备固定工具链"
fi
output=$(run_release "${release_env[@]}" "PATH=$real_path" bash ci/release/release.sh web-build-id public) ||
	fail 'web-build-id 在正式环境下应可运行'
[[ $output == 0123456789abcdef0123456789abcdef ]] || fail "web-build-id 输出不符：$output"
[[ ! -e $release_fixture/target/dist/tmp && ! -e $release_fixture/tools.log ]] || fail '只读入口不应写制品或调用工具'

# 三、包格式：docs/WEB-STACK.v1、页面导出树与部署校验脚本。
source ci/release/build-identity.sh
source ci/release/web-stack.sh
make_payload() {
	local surface=$1 root=$2
	mkdir -p "$root/$surface/public/assets"
	printf '<title>%s</title>\n' "$surface" >"$root/$surface/public/index.html"
	printf 'js-%s\n' "$surface" >"$root/$surface/public/assets/app-abc.js"
	printf 'br-%s\n' "$surface" >"$root/$surface/public/assets/app-abc.js.br"
	printf 'schema=auction-web-assets/1\n' >"$root/$surface/public/auction-web-manifest.v1"
	(cd "$root/$surface/public" && find . -type f ! -name auction-web-manifest.v1 -print0 |
		LC_ALL=C sort -z | xargs -0 sha256sum) >"$root/$surface/PAYLOAD-SHA256"
	printf 'schema=auction-web-build/1\nsurface=%s\nbuild_id=%s\n' "$surface" "${3:-0123456789abcdef0123456789abcdef}" \
		>"$root/$surface/WEB-BUILD-INFO"
}
install_artifact_root() {
	local stable=$1 artifact=$2 surface upper
	mkdir -p "$artifact"
	for surface in public admin; do
		upper=${surface^^}
		cp "$stable/$surface/PAYLOAD-SHA256" "$artifact/WEB-$upper-SHA256"
		printf 'schema=auction-web-assets/1\nsurface=%s\nprofile=solid-release\npayload_sha256=%s\n' \
			"$surface" "$(web_stack_sha256_file "$artifact/WEB-$upper-SHA256")" >"$artifact/WEB-$upper-MANIFEST.v1"
	done
}
extract_function() {
	# 切片假设 release.sh 只用 `name() {` 且函数体以首列 `}` 结束。上游一旦改名，sed 会
	# 静默输出空串，`eval ""` 也让正例以“command not found”这种无关诊断失败；这里显式校验。
	local name=$1 body
	body=$(sed -n "/^$name() {/,/^}/p" ci/release/release.sh) || return 1
	if [[ -z $body ]]; then
		printf '无法从 release.sh 提取函数 %s\n' "$name" >&2
		return 1
	fi
	if [[ $body != "$name() {"$'\n'* || $body != *$'\n}' ]]; then
		printf 'release.sh 中 %s 的函数体格式与提取假设不符\n' "$name" >&2
		return 1
	fi
	printf '%s\n' "$body"
}
setup_stable() {
	local base=$1
	mkdir -p "$base/repo/target/web"
	make_payload public "$base/repo/target/web" "${2:-}"
	make_payload admin "$base/repo/target/web" "${3:-}"
	install_artifact_root "$base/repo/target/web" "$base/artifact"
}

# 装包函数：导出树与凭据按摘要清单生成，登记为 0644；稳定目录陈旧或两端构建号不一致时失败。
run_package_web_stack() {
	local stable=$1 package=$2 scratch=$3
	(
		source ci/release/build-identity.sh
		repository_root=$stable/repo
		embedded_artifact_root=$stable/artifact
		release_sources=() release_targets=() release_modes=()
		install_function=$(extract_function install_release_file) || exit 1
		package_function=$(extract_function package_web_stack) || exit 1
		eval "$install_function"
		eval "$package_function"
		if ! declare -F install_release_file >/dev/null || ! declare -F package_web_stack >/dev/null; then
			printf '装包函数提取后未定义：install_release_file 或 package_web_stack\n' >&2
			exit 1
		fi
		mkdir -p "$package/docs"
		cp "$embedded_artifact_root"/WEB-* "$package/docs/"
		package_web_stack "$package" "$scratch" "$(printf 'a%.0s' {1..40})" "$(printf 'b%.0s' {1..64})" || exit 1
		printf '%s\n' "${release_modes[@]}" | sort -u >"$scratch/modes"
		printf '%s\n' "${release_targets[@]}" >"$scratch/targets"
	)
}
good=$fixture/stack-good
setup_stable "$good"
mkdir -p "$good/scratch" "$good/package"
run_package_web_stack "$good" "$good/package" "$good/scratch" >/dev/null || fail '装包函数应成功'
[[ $(<"$good/scratch/modes") == 644 ]] || fail '导出树与凭据必须以 0644 登记'
for expected in docs/WEB-STACK.v1 web-assets/public/index.html web-assets/admin/assets/app-abc.js.br; do
	grep -qx "$expected" "$good/scratch/targets" || fail "装包未登记 $expected"
done
if grep -q 'auction-web-manifest.v1' "$good/scratch/targets"; then fail '导出树不得含 payload 清单文件'; fi

stale=$fixture/stack-stale
setup_stable "$stale"
printf 'tampered\n' >"$stale/repo/target/web/public/public/index.html"
mkdir -p "$stale/scratch" "$stale/package"
if run_package_web_stack "$stale" "$stale/package" "$stale/scratch" >/dev/null 2>&1; then
	fail '稳定目录与摘要清单不一致（陈旧页面）应使装包失败'
fi
mismatch=$fixture/stack-build-id
setup_stable "$mismatch" '' fedcba9876543210fedcba9876543210
mkdir -p "$mismatch/scratch" "$mismatch/package"
if run_package_web_stack "$mismatch" "$mismatch/package" "$mismatch/scratch" >/dev/null 2>&1; then
	fail '两端构建号不一致应使装包失败'
fi

# 部署校验脚本：用夹具包与本地 origin，离线核对（不读取任何凭据，不联网）。
origin=$fixture/origin.git
work=$fixture/work
git init -q --bare "$origin"
git init -q "$work"
(
	cd "$work"
	git config user.email fixture@example.invalid
	git config user.name fixture
	printf 'x\n' >file
	git add file
	git commit -qm fixture
	git tag v0.1.9
	git tag v0.1.8
	git remote add origin "$origin"
	git push -q origin --tags HEAD:refs/heads/main
)
commit=$(git -C "$work" rev-parse HEAD)
fingerprint=$(printf 'c%.0s' {1..64})
packages=$fixture/packages
mkdir -p "$packages"
backtick=$'\x60'

# make_package <目录名> <版本> [变异函数]：在写校验清单之前调用变异函数，使篡改后的包仍自洽。
# 包内 SHA256SUMS 与 release.sh 的产物同一口径：覆盖除自身外的全部文件，含 RELEASE-MANIFEST.v1。
make_package() {
	local name=$1 package_version=$2 mutate=${3:-:} directory root surface manifest_extra= checksum_skip=
	directory=$packages/$name
	root=$directory/auction-rust-$package_version-${commit:0:12}
	mkdir -p "$root/docs"
	setup_stable "$directory/stable"
	printf -- '- Source commit：%s%s%s\n- Source worktree：%sclean%s\n' \
		"$backtick" "$commit" "$backtick" "$backtick" "$backtick" >"$root/docs/DEPENDENCIES.md"
	cp "$directory/stable/artifact"/WEB-* "$root/docs/"
	for surface in public admin; do
		mkdir -p "$root/web-assets/$surface"
		(cd "$directory/stable/repo/target/web/$surface/public" && find . -type f ! -name auction-web-manifest.v1 -print0 |
			xargs -0 -I{} install -D -m 0644 {} "$root/web-assets/$surface/{}")
	done
	web_stack_render "$commit" "$fingerprint" solid solid \
		"$(web_stack_sha256_file "$root/docs/WEB-PUBLIC-SHA256")" \
		"$(web_stack_sha256_file "$root/docs/WEB-ADMIN-SHA256")" 0123456789abcdef0123456789abcdef >"$root/docs/WEB-STACK.v1"
	chmod 0644 "$root/docs/WEB-STACK.v1"
	"$mutate" "$root"
	{
		printf 'schema=auction-release-manifest/1\npackage=%s\nsource_commit=%s\nsource_fingerprint=%s\n%sfiles=\n' \
			"${root##*/}" "$commit" "$fingerprint" "$manifest_extra"
		(cd "$root" && find . -type f ! -name RELEASE-MANIFEST.v1 ! -name SHA256SUMS -printf '644 %P\n')
		printf '644 RELEASE-MANIFEST.v1\n644 SHA256SUMS\n'
	} >"$root/RELEASE-MANIFEST.v1"
	(cd "$root" && find . -type f ! -name SHA256SUMS ! -name "${checksum_skip:-SHA256SUMS}" -printf '%P\0' |
		LC_ALL=C sort -z | xargs -0 sha256sum >SHA256SUMS)
	tar --create --gzip --file "$directory/${root##*/}.tar.gz" --directory "$directory" "${root##*/}"
	cp "$root/docs/DEPENDENCIES.md" "$directory/DEPENDENCIES.md"
	(cd "$directory" && sha256sum DEPENDENCIES.md "${root##*/}.tar.gz" >SHA256SUMS)
	printf '%s\n' "$directory/${root##*/}.tar.gz"
}
verify_package() {
	bash ci/release/verify-deployment-package.sh "$1" --offline --repo "$work" --tag "$2" "${@:3}" 2>&1
}
expect_reject() {
	local label=$1 archive output
	shift
	archive=$(make_package "$@")
	if output=$(verify_package "$archive" v0.1.9); then fail "$label 应被部署校验拒绝"; fi
	[[ $output == *'部署制品校验失败'* ]] || fail "$label 拒绝缺少诊断：$output"
}
mutate_digest() { sed -i "s/^public_payload_sha256=.*/public_payload_sha256=$(printf '0%.0s' {1..64})/" "$1/docs/WEB-STACK.v1"; }
mutate_missing() { rm -f "$1/docs/WEB-STACK.v1"; }
mutate_extra() { printf 'extra\n' >"$1/web-assets/public/unlisted.js"; }
mutate_changed() { printf 'tampered\n' >"$1/web-assets/public/index.html"; }
mutate_foreign() { cp "$1/web-assets/admin/index.html" "$1/web-assets/public/admin-index.html"; }
mutate_stray_tree() { mkdir -p "$1/web-assets/other" && printf 'x\n' >"$1/web-assets/other/x.js"; }
mutate_dioxus() { sed -i 's/^admin_stack=solid/admin_stack=dioxus/' "$1/docs/WEB-STACK.v1"; }
mutate_missing_file() { rm -f "$1/web-assets/admin/assets/app-abc.js.br"; }
mutate_header() { manifest_extra=$'web_stack=solid\n'; }
mutate_legacy() { rm -rf "$1/docs/WEB-STACK.v1" "$1/web-assets"; }
# auction-cli deploy 要求摘要清单覆盖 RELEASE-MANIFEST.v1；漏掉它的包部署端也必须拒绝。
mutate_checksum_gap() { checksum_skip=RELEASE-MANIFEST.v1; }
# 栈凭据的来源必须与清单头一致：把别的提交或指纹的凭据拼进正式包必须被拒。
mutate_source_commit() { sed -i "s/^source_commit=.*/source_commit=$(printf 'f%.0s' {1..40})/" "$1/docs/WEB-STACK.v1"; }
mutate_source_fingerprint() { sed -i "s/^source_fingerprint=.*/source_fingerprint=$(printf 'e%.0s' {1..64})/" "$1/docs/WEB-STACK.v1"; }

archive=$(make_package good 0.1.9)
receipt=$fixture/receipt.v1
output=$(verify_package "$archive" v0.1.9 --receipt "$receipt") || fail "双 Solid 夹具包应通过部署校验：$output"
[[ $(stat -c %a "$receipt") == 600 ]] || fail '验证回执必须是 0600'
package_name=${archive##*/}
[[ $(sed -n '1,3p' "$receipt") == "schema=auction-package-verification/2
archive_sha256=$(sha256sum "$archive" | cut -d' ' -f1)
package=${package_name%.tar.gz}" ]] || fail "验证回执前三行不符：$(<"$receipt")"
grep -qx "source_commit=$commit" "$receipt" && grep -qx 'tag=v0.1.9' "$receipt" &&
	grep -qx 'provenance=skipped' "$receipt" && grep -qx 'web_stack_id=public-solid_admin-solid' "$receipt" &&
	grep -Eq '^verified_at=[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:]{8}Z$' "$receipt" || fail "验证回执字段不符：$(<"$receipt")"
# 回执里的清单摘要必须是归档内 SHA256SUMS 的摘要：deploy 靠它绑定解压目录。
grep -qx "package_checksums_sha256=$(sha256sum "${archive%.tar.gz}/SHA256SUMS" | cut -d' ' -f1)" "$receipt" ||
	fail "验证回执的包内清单摘要不符：$(<"$receipt")"
before=$(<"$receipt")
if verify_package "$archive" v0.1.9 --receipt "$receipt" >/dev/null; then fail '验证回执不得覆盖既有文件'; fi
[[ $(<"$receipt") == "$before" ]] || fail '覆盖被拒绝后回执内容被改动'
# 部署校验不得受调用者 umask 影响：严格 umask 下解包仍须还原归档记录的 644/755，合法包不被误拒。
output=$(umask 077; verify_package "$archive" v0.1.9 --receipt "$fixture/receipt-umask077.v1") ||
	fail "umask 077 下合法包应通过部署校验：$output"

# 旧版本（小于硬边界）的 Rust 包按旧格式通过：无 WEB-STACK.v1、无导出树。
legacy=$(make_package legacy 0.1.8 mutate_legacy)
output=$(verify_package "$legacy" v0.1.8 --receipt "$fixture/legacy-receipt.v1") || fail "旧版本旧格式包应通过：$output"
grep -qx 'web_stack_id=none' "$fixture/legacy-receipt.v1" || fail '旧格式包回执应为 web_stack_id=none'

# 旧版本仍自带 WEB-STACK.v1 时也必须核对页面凭据，旧格式豁免不能跳过它。
legacy_stack=$(make_package legacy-stack 0.1.8)
output=$(verify_package "$legacy_stack" v0.1.8 --receipt "$fixture/legacy-stack-receipt.v1") ||
	fail "旧版本自带页面凭据的包应通过：$output"
grep -qx 'web_stack_id=public-solid_admin-solid' "$fixture/legacy-stack-receipt.v1" ||
	fail '旧版本自带页面凭据时回执应为 web_stack_id=public-solid_admin-solid'

expect_reject '摘要被改一字节' bad-digest 0.1.9 mutate_digest
expect_reject '新版本缺 WEB-STACK.v1' no-stack 0.1.9 mutate_missing
expect_reject '多一个未登记导出文件' extra 0.1.9 mutate_extra
expect_reject '导出文件字节被改' changed 0.1.9 mutate_changed
expect_reject 'Public 混入 Admin 文件' foreign 0.1.9 mutate_foreign
expect_reject 'web-assets 多出第三棵树' stray-tree 0.1.9 mutate_stray_tree
expect_reject '凭据声明 dioxus' dioxus 0.1.9 mutate_dioxus
expect_reject '导出树缺文件' missing-file 0.1.9 mutate_missing_file
expect_reject '清单头白名单被放宽' header 0.1.9 mutate_header
expect_reject '摘要清单漏掉 RELEASE-MANIFEST.v1' checksum-gap 0.1.9 mutate_checksum_gap
expect_reject '凭据来源提交与清单头不符' source-commit 0.1.9 mutate_source_commit
expect_reject '凭据来源指纹与清单头不符' source-fingerprint 0.1.9 mutate_source_fingerprint

# 候选制品不可部署。
candidate_dir=$packages/candidate
mkdir -p "$candidate_dir"
candidate_archive=$candidate_dir/auction-rust-0.1.9-${commit:0:12}-candidate.tar.gz
cp "$archive" "$candidate_archive"
cp "$(dirname "$archive")/DEPENDENCIES.md" "$(dirname "$archive")/SHA256SUMS" "$candidate_dir/"
if output=$(verify_package "$candidate_archive" v0.1.9); then fail '候选制品应不可部署'; fi
[[ $output == *'拒绝部署候选制品'* ]] || fail "候选拒绝缺少诊断：$output"

# 省略 --tag 自动推导唯一 tag 时：--offline 跳过远端比对，非 --offline 同样校验 origin tag。
single_origin=$fixture/single-origin.git
single_work=$fixture/single-work
git init -q --bare "$single_origin"
git clone --branch main -q "$origin" "$single_work"
git -C "$single_work" tag -d v0.1.8 >/dev/null
git -C "$single_work" remote set-url origin "$single_origin"
git -C "$single_work" push -q origin refs/tags/v0.1.9 HEAD:refs/heads/main

output=$(bash ci/release/verify-deployment-package.sh "$archive" --offline --repo "$single_work" \
	--receipt "$fixture/auto-tag-offline.v1" 2>&1) ||
	fail "省略 --tag 的离线校验应自动推导唯一 tag：$output"
grep -qx 'tag=v0.1.9' "$fixture/auto-tag-offline.v1" || fail '离线自动推导 tag 回执不符'
grep -qx 'provenance=skipped' "$fixture/auto-tag-offline.v1" || fail '离线自动推导 provenance 不符'

stub_bin=$fixture/stub-bin
mkdir -p "$stub_bin"
cat >"$stub_bin/gh" <<'EOF'
#!/usr/bin/env bash
[[ ${1:-} == attestation && ${2:-} == verify ]] || exit 1
exit 0
EOF
chmod 0755 "$stub_bin/gh"

output=$(PATH="$stub_bin:$PATH" bash ci/release/verify-deployment-package.sh "$archive" \
	--repo "$single_work" --release-repo fixture/repo --receipt "$fixture/auto-tag-online.v1" 2>&1) ||
	fail "省略 --tag 的在线校验在远端 tag 一致时应通过：$output"
grep -qx 'tag=v0.1.9' "$fixture/auto-tag-online.v1" || fail '在线自动推导 tag 回执不符'
grep -qx 'provenance=verified' "$fixture/auto-tag-online.v1" || fail '在线自动推导 provenance 不符'

# 远端 tag 指向不同提交时，即使省略 --tag 也必须在在线模式被拒绝。
(
	cd "$single_work"
	git config user.email fixture@example.invalid
	git config user.name fixture
	printf 'y\n' >other
	git add other
	git commit -qm other
	git tag -f v0.1.9
	git push -qf origin refs/tags/v0.1.9
	git reset -q --hard "$commit"
	git tag -f v0.1.9 "$commit"
)
if output=$(PATH="$stub_bin:$PATH" bash ci/release/verify-deployment-package.sh "$archive" \
	--repo "$single_work" --release-repo fixture/repo 2>&1); then
	fail '省略 --tag 时远端 tag 与本地不一致应拒绝'
fi
[[ $output == *'本地发布 tag 与远程不一致：v0.1.9'* ]] ||
	fail "省略 --tag 远端不一致缺少诊断：$output"

printf '正式发行双 Solid 自测通过\n'

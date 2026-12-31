#!/usr/bin/env bash
# 在临时工作区验证 Web 构建输入指纹、共享构建号与复用回执：web/ 下的样式、资源、译文与页面源码进入指纹，
# node_modules 与临时目录排除，对端页面只改变共享构建号，构建期间输入变化使回执复核失败。

set -euo pipefail
cd "$(dirname "$0")/../.."
real_root=$PWD
unset AUCTION_WEB_STACK
source ci/release/build-identity.sh
source ci/release/web-bundle.sh

# 指纹测试使用真实函数，但把工具身份与 Cargo 配置固定成同一个替身。
fixture_build_tools_identity() { printf '%s\n' 'fixture-tools'; }
fixture_cargo_config_fingerprint() { printf '%s\n' 'fixture-cargo'; }
build_tools_identity() { fixture_build_tools_identity; }
cargo_config_fingerprint() { fixture_cargo_config_fingerprint; }

SELFTEST_LABEL='Web 构建输入回归失败'
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh

# 命令替换失败会得到空串，直接写进 [[ ]] 会让断言在测量失败时也通过；先确认命令成功再比较。
assert_output_same() {
	local label=$1 expected=$2
	shift 2
	local actual
	actual=$("$@") || fail "$label：测量命令失败"
	[[ "$actual" == "$expected" ]] || fail "$label"
}
assert_output_differs() {
	local label=$1 expected=$2
	shift 2
	local actual
	actual=$("$@") || fail "$label：测量命令失败"
	[[ "$actual" != "$expected" ]] || fail "$label"
}

selftest_fixture
mkdir -p "$fixture/crates/auction-jobs/src" "$fixture/web/src" "$fixture/web/node_modules/pkg" "$fixture/web/.tmp"
mkdir -p "$fixture/web/public/node_modules/.vite/cache" "$fixture/web/tooling/.tmp" "$fixture/web/public/.tmp"
mkdir -p "$fixture/web/public/deep/node_modules/pkg" "$fixture/web/public/deep/.tmp"
mkdir -p "$fixture/web/shared/style" "$fixture/web/shared/assets"
for surface in public admin; do
	mkdir -p "$fixture/web/$surface/assets" "$fixture/web/$surface/i18n"
	printf 'surface\n' >"$fixture/web/$surface/assets/asset.txt"
	printf 'surface\n' >"$fixture/web/$surface/i18n/en.ftl"
	printf '%s page\n' "$surface" >"$fixture/web/$surface/page.tsx"
done
printf '[workspace]\nmembers = ["crates/*"]\nresolver = "3"\n' >"$fixture/Cargo.toml"
printf '[package]\nname = "auction-jobs"\nversion = "0.0.0"\n' >"$fixture/crates/auction-jobs/Cargo.toml"
touch "$fixture/crates/auction-jobs/src/lib.rs"
printf 'package\n' >"$fixture/web/package.json"
printf 'app\n' >"$fixture/web/src/app.ts"
printf 'module\n' >"$fixture/web/node_modules/pkg/index.js"
printf 'scratch\n' >"$fixture/web/.tmp/scratch.js"
printf 'nested module\n' >"$fixture/web/public/node_modules/.vite/cache/index.js"
printf 'nested scratch\n' >"$fixture/web/tooling/.tmp/scratch.js"
printf 'surface scratch\n' >"$fixture/web/public/.tmp/scratch.js"
printf 'deep nested module\n' >"$fixture/web/public/deep/node_modules/pkg/index.js"
printf 'deep nested scratch\n' >"$fixture/web/public/deep/.tmp/scratch.js"
printf 'style\n' >"$fixture/web/shared/style/base.css"
printf 'asset\n' >"$fixture/web/shared/assets/shared.txt"
printf 'lock\n' >"$fixture/mise.lock"
mkdir -p "$fixture/ci/release" "$fixture/ci/tools" "$fixture/.cargo"
printf 'bundle\n' >"$fixture/ci/release/web-bundle.sh"
printf 'identity\n' >"$fixture/ci/release/build-identity.sh"
# 这些也在指纹闭包里；创建成真实文件，避免它们只以“缺失”标记参与比对。
printf 'tree\n' >"$fixture/ci/release/web-dependency-tree.sh"
printf 'rustup\n' >"$fixture/ci/tools/rustup.sh"
printf 'cargo lock\n' >"$fixture/Cargo.lock"
printf '[toolchain]\n' >"$fixture/rust-toolchain.toml"
printf '[build]\n' >"$fixture/.cargo/config.toml"

# 各指纹函数都在夹具工作区内重新加载身份脚本并计算。
in_fixture() (
	cd "$fixture"
	source "$real_root/ci/release/build-identity.sh"
	# source 会重新定义这两个函数，须在其后换回替身。
	build_tools_identity() { fixture_build_tools_identity; }
	cargo_config_fingerprint() { fixture_cargo_config_fingerprint; }
	"$@"
)
public_inputs() { in_fixture web_inputs_fingerprint public; }
admin_inputs() { in_fixture web_inputs_fingerprint admin; }
native_inputs() { in_fixture build_inputs_fingerprint; }
shared_build_id() { in_fixture web_build_identity; }
fixture_path_fingerprint() { in_fixture path_fingerprint "$@"; }

# path_fingerprint 的缺省口径不能变化；排除项必须同时从 scope 标记和目录遍历中消失。
printf 'one\n' >>"$fixture/web/node_modules/pkg/index.js"
default_node=$(fixture_path_fingerprint web)
printf 'two\n' >>"$fixture/web/node_modules/pkg/index.js"
assert_output_differs '缺省 path_fingerprint 应包含 node_modules' "$default_node" \
	fixture_path_fingerprint web
excluded_node=$(fixture_path_fingerprint --exclude web/node_modules web)
printf 'three\n' >>"$fixture/web/node_modules/pkg/index.js"
assert_output_same '--exclude 应跳过 node_modules 子树' "$excluded_node" \
	fixture_path_fingerprint --exclude web/node_modules web
default_tmp=$(fixture_path_fingerprint --exclude web/node_modules web)
printf 'scratch\n' >>"$fixture/web/.tmp/scratch.js"
assert_output_differs '缺省 path_fingerprint 应包含临时目录' "$default_tmp" \
	fixture_path_fingerprint --exclude web/node_modules web
excluded_tmp=$(fixture_path_fingerprint --exclude web/node_modules --exclude web/.tmp web)
printf 'scratch again\n' >>"$fixture/web/.tmp/scratch.js"
assert_output_same '--exclude 应跳过临时目录' "$excluded_tmp" \
	fixture_path_fingerprint --exclude web/node_modules --exclude web/.tmp web

# 目录名级排除必须覆盖任意层级；默认调用仍要把这些文件算进去。
default_nested=$(fixture_path_fingerprint web)
printf 'nested module changed\n' >>"$fixture/web/public/node_modules/.vite/cache/index.js"
assert_output_differs '缺省 path_fingerprint 应包含嵌套 node_modules' "$default_nested" \
	fixture_path_fingerprint web
excluded_nested=$(fixture_path_fingerprint "${web_input_excludes[@]}" web)
printf 'nested module changed again\n' >>"$fixture/web/public/node_modules/.vite/cache/index.js"
printf 'nested scratch changed\n' >>"$fixture/web/tooling/.tmp/scratch.js"
printf 'surface scratch changed\n' >>"$fixture/web/public/.tmp/scratch.js"
printf 'deep nested module changed\n' >>"$fixture/web/public/deep/node_modules/pkg/index.js"
printf 'deep nested scratch changed\n' >>"$fixture/web/public/deep/.tmp/scratch.js"
assert_output_same '--exclude-dir 应跳过任意层级的 node_modules 与 .tmp' "$excluded_nested" \
	fixture_path_fingerprint "${web_input_excludes[@]}" web

public_fingerprint=$(public_inputs)
admin_fingerprint=$(admin_inputs)
native_fingerprint=$(native_inputs)
build_id=$(shared_build_id)
[[ "$build_id" =~ ^[0-9a-f]{32}$ ]] || fail "共享构建号应为 32 位十六进制：$build_id"

# 每组输入变化后重新取基线，让后续断言只衡量自己的那一次变化。
refresh() {
	public_fingerprint=$(public_inputs)
	admin_fingerprint=$(admin_inputs)
	native_fingerprint=$(native_inputs)
	build_id=$(shared_build_id)
}

# 两端共同的输入：web/ 源码、共享样式与资源、锁与发布脚本都进入两端指纹、原生输入与共享构建号。
assert_shared_input() {
	local label=$1 target=$2 text=$3
	printf '%s\n' "$text" >>"$fixture/$target"
	assert_output_differs "$label 应进入 public 指纹" "$public_fingerprint" public_inputs
	assert_output_differs "$label 应进入 admin 指纹" "$admin_fingerprint" admin_inputs
	assert_output_differs "$label 应进入原生构建输入" "$native_fingerprint" native_inputs
	assert_output_differs "$label 应进入共享构建号" "$build_id" shared_build_id
	refresh
}
assert_shared_input 'web/ 源码' web/src/app.ts 'web source'
assert_shared_input '共享样式' web/shared/style/base.css 'shared style'
assert_shared_input '共享资源' web/shared/assets/shared.txt 'shared asset'
assert_shared_input 'mise.lock' mise.lock lock
assert_shared_input 'Cargo.toml' Cargo.toml cargo
assert_shared_input '发布脚本 web-bundle.sh' ci/release/web-bundle.sh bundle
assert_shared_input '身份脚本 build-identity.sh' ci/release/build-identity.sh identity
assert_shared_input '依赖树脚本' ci/release/web-dependency-tree.sh tree

# 单端输入：本 surface 的页面、资源与译文进入本端指纹与共享构建号，不进入对端指纹。
for surface in public admin; do
	case "$surface" in
	public) own=public_inputs other_inputs=admin_inputs ;;
	admin) own=admin_inputs other_inputs=public_inputs ;;
	esac
	own_before=$($own)
	other_before=$($other_inputs)
	for target in page.tsx assets/asset.txt i18n/en.ftl; do
		printf '%s change\n' "$target" >>"$fixture/web/$surface/$target"
		assert_output_differs "$surface 的 $target 应进入 $surface 指纹" "$own_before" "$own"
		assert_output_same "$surface 的 $target 不应进入对端指纹" "$other_before" "$other_inputs"
		assert_output_differs "$surface 的 $target 应改变共享构建号" "$build_id" shared_build_id
		own_before=$($own)
		build_id=$(shared_build_id)
	done
	refresh
done

# 与 Web 无关的 crate 只进入原生输入，不进入 Web 指纹与共享构建号。
printf 'unrelated\n' >>"$fixture/crates/auction-jobs/src/lib.rs"
assert_output_same '无关 crate 不应进入 public 指纹' "$public_fingerprint" public_inputs
assert_output_same '无关 crate 不应进入 admin 指纹' "$admin_fingerprint" admin_inputs
assert_output_same '无关 crate 不应改变共享构建号' "$build_id" shared_build_id
assert_output_differs '无关 crate 仍应进入原生构建输入' "$native_fingerprint" native_inputs
refresh

# node_modules 与临时目录不属于发布输入。
printf 'node_modules\n' >>"$fixture/web/node_modules/pkg/index.js"
printf 'temp\n' >>"$fixture/web/.tmp/scratch.js"
printf 'nested node_modules\n' >>"$fixture/web/public/node_modules/.vite/cache/index.js"
printf 'nested temp\n' >>"$fixture/web/tooling/.tmp/scratch.js"
printf 'nested surface temp\n' >>"$fixture/web/public/.tmp/scratch.js"
printf 'deep nested module\n' >>"$fixture/web/public/deep/node_modules/pkg/index.js"
printf 'deep nested temp\n' >>"$fixture/web/public/deep/.tmp/scratch.js"
assert_output_same '指纹应排除 node_modules 与临时目录' "$public_fingerprint" public_inputs
assert_output_same '原生输入指纹应排除 node_modules 与临时目录' "$native_fingerprint" native_inputs
assert_output_same '共享构建号应排除 node_modules 与临时目录' "$build_id" shared_build_id

# 工具配方只影响原生构建：Solid 页面由 bun/vite 产出，Web 指纹的闭包不含 ci/tools/rustup.sh，
# 因此共享构建号保持原值；要求它变化会让改 rustup 引导脚本也强制重建页面 payload。
printf 'rustup\n' >>"$fixture/ci/tools/rustup.sh"
assert_output_differs '工具配方变化应进入原生构建输入' "$native_fingerprint" native_inputs
assert_output_same '工具配方变化不应改变共享构建号' "$build_id" shared_build_id
refresh

# 复用回执：固定工具环境和 payload 完整性，让两种判定都以构建号和输入变化为准。
cd "$fixture"
repository_root=$fixture
verify_web_payload() { [[ $1 == "$surface" && $2 == "$stable_root" ]]; }
# 安装树的实际摘要由替身给出；夹具里的依赖树脚本只是指纹输入，不能执行。
solid_installed_tree_matches() { [[ $1 == "$installed_tree" ]]; }
bun_version='bun fixture'
brotli_version=fixture
tree_sha256=$(printf '%064d' 3)
installed_tree=$tree_sha256
mkdir -p "$fixture/web/node_modules"
printf 'lock_sha256=%064d\nbun_version=bun fixture\ntree_sha256=%s\n' 1 "$tree_sha256" \
	>"$fixture/web/node_modules/.auction-prepared"
solid_dependencies_tree=$tree_sha256
build_environment=$(build_env_fingerprint)
stable_root="$fixture/payload"
mkdir "$stable_root"
web_build_info="$stable_root/WEB-BUILD-INFO"
for surface in public admin; do
	AUCTION_BUILD_ID=$(web_build_identity)
	source_identity=$(web_inputs_fingerprint "$surface")
	web_build_fields >"$web_build_info"
	web_payload_reusable || fail "$surface 回执匹配时应能复用"
	web_build_inputs_unchanged || fail "$surface 输入一致时应通过构建结束复核"

	# 构建期间本 surface 的输入变化：回执复核必须失败，旧回执不得复用。
	printf '%s edit during build\n' "$surface" >>"web/$surface/page.tsx"
	if web_build_inputs_unchanged; then fail "$surface 构建期间自身输入变化时复核应失败"; fi
	source_identity=$(web_inputs_fingerprint "$surface")
	AUCTION_BUILD_ID=$(web_build_identity)
	web_build_fields >"$web_build_info"

	# 对端源码变化：本端指纹保持，共享构建号变化，回执必须随之失效。
	other=$(web_other_surface "$surface")
	printf '// 对端源码变化\n' >>"web/$other/page.tsx"
	current_build_id=$(web_build_identity)
	assert_output_same "$surface 单端指纹应保持原值，共享构建号应变化" \
		"$source_identity" web_inputs_fingerprint "$surface"
	[[ "$current_build_id" != "$AUCTION_BUILD_ID" ]] ||
		fail "$surface 单端指纹应保持原值，共享构建号应变化"
	if web_build_inputs_unchanged; then fail "$surface 构建号变化时复核应失败"; fi
	AUCTION_BUILD_ID=$current_build_id
	if web_payload_reusable; then fail "$surface 带旧构建号的回执应拒绝复用"; fi

	web_build_fields >"$web_build_info"
	sed '/^build_id=/d' "$web_build_info" >"$fixture/legacy-receipt"
	mv -- "$fixture/legacy-receipt" "$web_build_info"
	if web_payload_reusable; then fail "$surface 缺少构建号的旧回执应拒绝复用"; fi

	# 构建号一致时，源码身份与构建环境任一不同也要拒绝复用。
	for field in source_fingerprint build_env_sha256; do
		web_build_fields | sed "s/^$field=.*/$field=stale/" >"$web_build_info"
		if web_payload_reusable; then fail "$surface 回执的 $field 不一致时应拒绝复用"; fi
	done
done

# 构建期间重新准备出另一棵依赖树时，复核必须失败。
AUCTION_BUILD_ID=$(web_build_identity)
surface=public
source_identity=$(web_inputs_fingerprint public)
web_build_fields >"$web_build_info"
web_build_inputs_unchanged || fail '安装树摘要一致时复核应通过'
installed_tree=$(printf '%064d' 5)
if web_build_inputs_unchanged; then fail '安装树在构建期间被就地改写后复核应失败'; fi
installed_tree=$tree_sha256
printf 'lock_sha256=%064d\nbun_version=bun fixture\ntree_sha256=%064d\n' 1 4 \
	>"$fixture/web/node_modules/.auction-prepared"
if web_build_inputs_unchanged; then fail '准备凭据的安装树摘要变化后复核应失败'; fi

printf '%s\n' 'Web 构建输入回归检查通过'

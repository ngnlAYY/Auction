#!/usr/bin/env bash
# shellcheck disable=SC1091,SC2030,SC2031,SC2032,SC2034,SC2329
# 验证构建入口：Solid 依赖预检、稳定目录换入、构建回执、发布入口的复用与正式发行拒绝。

set -euo pipefail
cd "$(dirname "$0")/../.."
repository_root=$PWD
unset AUCTION_WEB_STACK
source ci/release/build-identity.sh
source ci/release/web-bundle.sh

fail() {
	printf 'Web 构建入口回归失败：%s\n' "$1" >&2
	exit 1
}

fixture=$(mktemp -d)
trap 'rm -rf -- "$fixture"' EXIT

# 比较有序工具名与提供方，防止漏工具，或改变工具身份的输入顺序。
assert_build_tools() {
	local expected=$1 name actual=''
	# 数组由上面的 source 加载。
	# shellcheck disable=SC2154
	for name in "${build_tool_names[@]}"; do
		actual+="$name=${build_tool_providers[$name]-}"$'\n'
	done
	[[ "$actual" == "$expected"$'\n' && ${#build_tool_providers[@]} -eq ${#build_tool_names[@]} ]] ||
		fail "发布工具集合不正确：$actual"
}
assert_build_tools $'sccache=sccache\nbun=bun'

# 替身只提供候选工作流安装的页面工具与 Rust 包装器。
mkdir -p "$fixture"/tools/{bun,sccache}/bin
printf '#!/usr/bin/env bash\nprintf "bun fixture\\n"\n' >"$fixture/tools/bun/bin/bun"
printf '#!/usr/bin/env bash\nexit 0\n' >"$fixture/tools/sccache/bin/sccache"
chmod +x "$fixture/tools/"*/bin/*
(
	export RUSTC_WRAPPER=sccache
	source ci/release/build-identity.sh
	mise() {
		case "$*" in
		'where bun' | 'where sccache') printf '%s/tools/%s\n' "$fixture" "$2" ;;
		'which bun' | 'which sccache') printf '%s/tools/%s/bin/%s\n' "$fixture" "$2" "$2" ;;
		*) return 1 ;;
		esac
	}
	configure_build_tools || fail '应能使用 mise 的 sccache'
	[[ "$RUSTC_WRAPPER" == "$fixture/tools/sccache/bin/sccache" && -n ${SCCACHE_SERVER_UDS-} ]] ||
		fail '未固定 sccache 路径及 daemon 身份'
)

# 函数级闭集：稳定目录与标题只认 public 与 admin，未知 surface 失败。
[[ $(web_surface_root public "$repository_root") == "$repository_root/target/web/public" &&
	$(web_surface_root admin "$repository_root") == "$repository_root/target/web/admin" ]] ||
	fail 'Web 稳定目录应固定在 target/web/<surface>'
if web_surface_root other "$repository_root" >/dev/null; then fail '未知 surface 的稳定目录应被拒绝'; fi
if web_surface_title other >/dev/null; then fail '未知 surface 的页面标题应被拒绝'; fi

# 只有 release.yml 的 tag push 是正式包；手动选择同一 tag 仍须带候选标记。
formal_suffix=$(GITHUB_ACTIONS=true GITHUB_EVENT_NAME=push GITHUB_REF_TYPE=tag \
	bash -c 'source "$1/ci/release/build-identity.sh"; release_candidate_suffix' _ "$repository_root") ||
	fail '无法判定正式发行包后缀'
[[ -z "$formal_suffix" ]] || fail "正式发行包不应带候选后缀：$formal_suffix"
dispatch_suffix=$(GITHUB_ACTIONS=true GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF_TYPE=tag \
	bash -c 'source "$1/ci/release/build-identity.sh"; release_candidate_suffix' _ "$repository_root") ||
	fail '无法判定手动候选包后缀'
[[ "$dispatch_suffix" == -candidate ]] || fail "手动 tag 构建必须带候选后缀：$dispatch_suffix"

# 原生制品的输入指纹覆盖 web/ 与发布脚本；显式 solid 是唯一放行的开关取值，不改变指纹。
default_inputs=$(bash -c 'source "$1/ci/release/build-identity.sh"; build_inputs_fingerprint' _ "$repository_root") ||
	fail '无法计算原生输入指纹'
solid_inputs=$(AUCTION_WEB_STACK=solid bash -c 'source "$1/ci/release/build-identity.sh"; build_inputs_fingerprint' _ "$repository_root") ||
	fail '无法计算显式 solid 的原生输入指纹'
[[ "$default_inputs" =~ ^[0-9a-f]{64}$ && "$solid_inputs" == "$default_inputs" ]] ||
	fail '显式 solid 不应改变原生输入指纹'

# 构建回执记录 profile、bun 版本与安装树摘要。
surface=public
brotli_version='brotli fixture'
source_identity='source fixture'
build_environment='environment fixture'
AUCTION_BUILD_ID=0123456789abcdef0123456789abcdef
bun_version='bun fixture'
solid_dependencies_tree=$(printf '%064d' 2)
solid_fields=$(web_build_fields)
[[ "$solid_fields" == *$'profile=solid-release'* && "$solid_fields" == *$'stack=solid'* &&
	"$solid_fields" == *'bun_version=bun fixture'* &&
	"$solid_fields" == *"dependencies_tree_sha256=$solid_dependencies_tree"* &&
	"$solid_fields" == *"build_id=$AUCTION_BUILD_ID"* ]] ||
	fail '回执应记录 profile、bun 版本、安装树摘要与构建号'
unset solid_dependencies_tree

# 准备凭据里的安装树摘要必须被读取；缺失或非法时失败关闭，避免回执记为无约束。
prepared_receipt_root=$fixture/prepared-receipt
mkdir -p "$prepared_receipt_root/web/node_modules"
printf 'lock_sha256=%064d\nbun_version=bun fixture\ntree_sha256=%064d\n' 1 3 \
	>"$prepared_receipt_root/web/node_modules/.auction-prepared"
[[ $(repository_root=$prepared_receipt_root solid_prepared_tree_sha256) == "$(printf '%064d' 3)" ]] ||
	fail '准备凭据的安装树摘要未被读取'
printf 'lock_sha256=%064d\ntree_sha256=%064d\n' 1 3 \
	>"$prepared_receipt_root/web/node_modules/.auction-prepared"
if (repository_root=$prepared_receipt_root solid_prepared_tree_sha256) >/dev/null; then
	fail '缺少 bun_version 的准备凭据不应给出安装树摘要'
fi
printf 'lock_sha256=%064d\nbun_version=bun fixture\ntree_sha256=%s\n' 1 short \
	>"$prepared_receipt_root/web/node_modules/.auction-prepared"
if (repository_root=$prepared_receipt_root solid_prepared_tree_sha256) >/dev/null; then
	fail '非法安装树摘要不应被接受'
fi

# 构建阶段要求锁文件、bun 版本与已安装依赖树均与准备凭据一致。
make_prepared_web() {
	local root=$1 tree_sha256
	mkdir -p "$root/web/node_modules/.bin" "$root/ci/release"
	cp ci/release/web-dependency-tree.sh "$root/ci/release/"
	printf 'lock\n' >"$root/web/bun.lock"
	printf '#!/usr/bin/env bash\nexit 0\n' >"$root/web/node_modules/.bin/vite"
	chmod +x "$root/web/node_modules/.bin/vite"
	tree_sha256=$(bash "$root/ci/release/web-dependency-tree.sh" "$root/web/node_modules") || return 1
	printf 'lock_sha256=%s\nbun_version=%s\ntree_sha256=%s\n' \
		"$(sha256_file "$root/web/bun.lock")" 'bun fixture' "$tree_sha256" \
		>"$root/web/node_modules/.auction-prepared"
}

run_prepared_check() {
	local root=$1 diagnostic
	if diagnostic=$(
		(
			repository_root=$root
			bun_version='bun fixture'
			solid_web_dependencies_ready
		) 2>&1
	); then
		return 0
	fi
	printf '%s\n' "$diagnostic" >&2
	return 1
}

missing=$fixture/missing
mkdir -p "$missing/web"
if diagnostic=$(run_prepared_check "$missing" 2>&1); then
	fail 'node_modules 缺失时应失败'
fi
[[ "$diagnostic" == *'mise run web-prepare'* ]] || fail 'node_modules 缺失时缺少准备命令提示'

prepared_ok=$fixture/prepared-ok
make_prepared_web "$prepared_ok"
run_prepared_check "$prepared_ok" || fail '凭据相符的依赖准备应通过'
prepared_tree_sha256=$(bash ci/release/web-dependency-tree.sh "$prepared_ok/web/node_modules")

prepared_missing=$fixture/prepared-missing
cp -a "$prepared_ok" "$prepared_missing"
rm -- "$prepared_missing/web/node_modules/.auction-prepared"
if diagnostic=$(run_prepared_check "$prepared_missing" 2>&1); then
	fail '缺少准备凭据时应失败'
fi
[[ "$diagnostic" == *'缺少准备凭据'* && "$diagnostic" == *'mise run web-prepare'* ]] ||
	fail '缺少准备凭据时缺少可行动诊断'

prepared_digest=$fixture/prepared-digest
cp -a "$prepared_ok" "$prepared_digest"
printf 'lock_sha256=%064d\nbun_version=bun fixture\ntree_sha256=%s\n' 0 "$prepared_tree_sha256" \
	>"$prepared_digest/web/node_modules/.auction-prepared"
if diagnostic=$(run_prepared_check "$prepared_digest" 2>&1); then
	fail '准备凭据摘要不符时应失败'
fi
[[ "$diagnostic" == *'与 web/bun.lock 不一致'* ]] || fail '摘要不符时缺少明确诊断'

prepared_version=$fixture/prepared-version
cp -a "$prepared_ok" "$prepared_version"
printf 'lock_sha256=%s\nbun_version=other bun\ntree_sha256=%s\n' \
	"$(sha256_file "$prepared_version/web/bun.lock")" "$prepared_tree_sha256" \
	>"$prepared_version/web/node_modules/.auction-prepared"
if diagnostic=$(run_prepared_check "$prepared_version" 2>&1); then
	fail '准备凭据的 bun 版本不符时应失败'
fi
[[ "$diagnostic" == *'bun 版本与当前工具不一致'* ]] || fail '版本不符时缺少明确诊断'

prepared_modified=$fixture/prepared-modified
cp -a "$prepared_ok" "$prepared_modified"
printf '\n# 依赖安装后被修改\n' >>"$prepared_modified/web/node_modules/.bin/vite"
if diagnostic=$(run_prepared_check "$prepared_modified" 2>&1); then
	fail '已安装依赖内容与准备凭据不符时应失败'
fi
[[ "$diagnostic" == *'已安装依赖与准备凭据不一致'* ]] || fail '依赖内容变化时缺少明确诊断'

prepared_vite=$fixture/prepared-vite
cp -a "$prepared_ok" "$prepared_vite"
rm -- "$prepared_vite/web/node_modules/.bin/vite"
if diagnostic=$(run_prepared_check "$prepared_vite" 2>&1); then
	fail 'node_modules/.bin/vite 缺失时应失败'
fi
[[ "$diagnostic" == *'node_modules/.bin/vite'* && "$diagnostic" == *'mise run web-prepare'* ]] ||
	fail 'Vite 缺失时缺少准备命令提示'

# 替身 bun 记录调用并生成满足入口门禁的最小 Solid 产物；身份与门禁函数用固定值隔离。
make_bundle_fixture() {
	local directory=$1
	mkdir -p "$directory/ci/release" "$directory/bin"
	cp ci/release/build-identity.sh ci/release/web-bundle.sh "$directory/ci/release/"
	make_prepared_web "$directory" || return 1
	cat >>"$directory/ci/release/build-identity.sh" <<'FIXTURE'
configure_build_tools() { :; }
web_inputs_fingerprint() { printf '%064d\n' 0; }
build_env_fingerprint() { printf '%064d\n' 1; }
web_build_identity() { printf '%032d\n' 2; }
web_payload_reusable() { return 1; }
web_build_inputs_unchanged() { return 0; }
verify_web_payload() { :; }
FIXTURE
	cat >"$directory/bin/git" <<'FIXTURE'
#!/usr/bin/env bash
set -euo pipefail
case "${1:-}" in
rev-parse) printf '%s\n' "${FIXTURE_ROOT:?}" ;;
show) printf '1700000000\n' ;;
*) exit 2 ;;
esac
FIXTURE
	cat >"$directory/bin/bun" <<'FIXTURE'
#!/usr/bin/env bash
set -euo pipefail
if [[ ${1:-} == --version ]]; then
	printf 'bun fixture\n'
	exit 0
fi
printf '%s\n' "$*" >>"${BUN_CALL_LOG:?}"
out=''
while (($#)); do
	case "$1" in
	--outDir)
		out=$2
		shift 2
		;;
	*) shift ;;
	esac
done
[[ -n "$out" ]]
mkdir -p "$out/assets"
printf '%s\n' \
	'<!doctype html>' \
	'<html><head>' \
	'<meta charset="utf-8">' \
	'<title>Auction 公开站点</title>' \
	'<link rel="icon" href="/favicon.ico">' \
	'<script data-cfasync="false" type="module" crossorigin src="/assets/index-AbCd1234.js"></script>' \
	'</head><body><div id="root"></div></body></html>' >"$out/index.html"
printf 'entry\n' >"$out/assets/index-AbCd1234.js"
FIXTURE
	chmod +x "$directory/bin/git" "$directory/bin/bun"
}

run_bundle_fixture() {
	local directory=$1 label=$2
	(
		FIXTURE_ROOT=$directory BUN_CALL_LOG=$directory/calls.log PATH="$directory/bin:$PATH" \
			bash "$directory/ci/release/web-bundle.sh" "${3:-public}"
	) >"$directory/stdout-$label" 2>"$directory/stderr-$label"
}

bundle_fixture=$fixture/bundle
make_bundle_fixture "$bundle_fixture"
run_bundle_fixture "$bundle_fixture" first || fail "Solid 构建入口应成功：$(<"$bundle_fixture/stderr-first")"
grep -Fq -- './node_modules/.bin/vite build --config public/vite.config.ts' "$bundle_fixture/calls.log" ||
	fail 'Solid 构建应经 bun 调用 vite'
bundle_info=$bundle_fixture/target/web/public/WEB-BUILD-INFO
[[ -f "$bundle_info" ]] || fail 'Solid 构建应写入稳定目录回执'
grep -Eq '^profile=solid-release$' "$bundle_info" && grep -Eq '^stack=solid$' "$bundle_info" ||
	fail 'Solid 回执应记录 profile 与 stack'

# 未知 surface 在任何构建与目录副作用之前失败。
unknown_fixture=$fixture/unknown
make_bundle_fixture "$unknown_fixture"
if run_bundle_fixture "$unknown_fixture" unknown other; then
	fail '未知 surface 应被拒绝'
fi
grep -Fq '未知 Web surface：other' "$unknown_fixture/stderr-unknown" || fail '未知 surface 缺少诊断'
[[ ! -e "$unknown_fixture/target" && ! -e "$unknown_fixture/calls.log" ]] ||
	fail '未知 surface 拒绝前已产生构建副作用'

# 构建工具失败时不得发布半成品：旧稳定目录保持原样。
failing_fixture=$fixture/bundle-failing
make_bundle_fixture "$failing_fixture"
mkdir -p "$failing_fixture/target/web/public"
printf 'old payload\n' >"$failing_fixture/target/web/public/SENTINEL"
printf '#!/usr/bin/env bash\n[[ ${1:-} == --version ]] && { printf "bun fixture\\n"; exit 0; }\nexit 1\n' \
	>"$failing_fixture/bin/bun"
if run_bundle_fixture "$failing_fixture" failing; then
	fail 'vite 构建失败时入口应失败'
fi
grep -Fq 'Solid Web 构建失败' "$failing_fixture/stderr-failing" || fail 'vite 构建失败缺少诊断'
[[ $(<"$failing_fixture/target/web/public/SENTINEL") == 'old payload' ]] ||
	fail 'vite 构建失败时改动了旧稳定目录'

# 稳定目录换入必须整体替换已有目标，而不是把候选目录塞进旧目录。
install_fixture=$fixture/install
mkdir -p "$install_fixture/current" "$install_fixture/next"
printf 'old\n' >"$install_fixture/current/old"
printf 'new\n' >"$install_fixture/next/new"
install_generated_directory "$install_fixture/next" "$install_fixture/current" ||
	fail '精确换入目录应成功'
[[ -f "$install_fixture/current/new" && ! -e "$install_fixture/current/next" &&
	! -e "$install_fixture/current/old" ]] || fail '换入应整体替换目标目录'

# 并发走真实构建入口，验证 surface 锁覆盖生成、复用判定和稳定目录换入。
parallel_fixture=$fixture/install-parallel
make_bundle_fixture "$parallel_fixture"
run_bundle_fixture "$parallel_fixture" a &
first_writer=$!
run_bundle_fixture "$parallel_fixture" b &
second_writer=$!
wait "$first_writer" || fail '并发换入 A 失败'
wait "$second_writer" || fail '并发换入 B 失败'
parallel_root="$parallel_fixture/target/web/public"
[[ -f "$parallel_root/public/index.html" && -f "$parallel_root/WEB-BUILD-INFO" ]] ||
	fail '并发换入留下不完整目标'
if compgen -G "$parallel_root.previous.*" >/dev/null; then
	fail '并发换入留下备份目录'
fi

# 中断可能发生在创建备份容器之后，也可能发生在旧目录已保存之后。
interrupted=$fixture/install-interrupted/current
mkdir -p "$interrupted.previous.000000" "$interrupted.previous.111111/payload"
printf 'old\n' >"$interrupted.previous.111111/payload/version"
recover_generated_directory "$interrupted" || fail '中断后应恢复稳定目录'
[[ $(<"$interrupted/version") == old ]] || fail '中断恢复误用了空容器'
if compgen -G "$interrupted.previous.*" >/dev/null; then
	fail '中断恢复留下备份目录'
fi

# brotli 封存的枚举与各步失败必须传出来；函数不能被进程替换或 || 左侧吞掉。
compress_fixture=$fixture/compress
mkdir -p "$compress_fixture/assets"
dd if=/dev/zero of="$compress_fixture/assets/app.js" bs=2048 count=1 status=none
if (
	payload_root=$compress_fixture
	find() { return 42; }
	compress_payload_assets
) >"$fixture/out" 2>"$fixture/diagnostic"; then
	fail 'brotli 输入枚举失败时不应成功'
fi
[[ $(<"$fixture/diagnostic") == *'无法枚举 Web payload 的 brotli 输入'* ]] ||
	fail 'brotli 枚举失败缺少诊断'

if (
	payload_root=$compress_fixture
	mktemp() { return 1; }
	compress_payload_assets
) >"$fixture/out" 2>"$fixture/diagnostic"; then
	fail 'brotli 清单临时文件创建失败时不应成功'
fi
[[ $(<"$fixture/diagnostic") == *'无法创建 brotli 输入清单'* ]] ||
	fail 'brotli 清单创建失败缺少诊断'

if (
	payload_root=$compress_fixture
	stat() { return 1; }
	compress_payload_assets
) >"$fixture/out" 2>"$fixture/diagnostic"; then
	fail 'brotli 输入 stat 失败时不应成功'
fi
[[ $(<"$fixture/diagnostic") == *'无法读取 Web payload 文件大小'* ]] ||
	fail 'brotli 输入 stat 失败缺少诊断'

if (
	payload_root=$compress_fixture
	brotli() { return 1; }
	compress_payload_assets
) >"$fixture/out" 2>"$fixture/diagnostic"; then
	fail 'brotli 压缩失败时不应成功'
fi
[[ $(<"$fixture/diagnostic") == *'brotli 预压缩失败'* ]] || fail 'brotli 压缩失败缺少诊断'

if (
	payload_root=$compress_fixture
	brotli() {
		local output='' file=''
		while (($#)); do
			case "$1" in
			-o) output=$2; shift 2 ;;
			*) file=$1; shift ;;
			esac
		done
		printf 'x' >"$output"
	}
	mv() { return 1; }
	compress_payload_assets
) >"$fixture/out" 2>"$fixture/diagnostic"; then
	fail 'brotli 副本写入失败时不应成功'
fi
[[ $(<"$fixture/diagnostic") == *'无法写入 brotli 副本'* ]] ||
	fail 'brotli 副本写入失败缺少诊断'

# find 即使已经输出部分结果后失败，也不能被下游计数、体积或摘要命令掩盖。
find_fixture=$fixture/find-partial
mkdir -p "$find_fixture/public"
printf 'asset\n' >"$find_fixture/public/index.html"
if (
	set +o pipefail
	find() { printf 'partial\0'; return 42; }
	web_count_files "$find_fixture/public" -type f
) >"$fixture/out" 2>"$fixture/diagnostic"; then
	fail 'find 部分输出后失败时文件计数不应成功'
fi

if (
	set +o pipefail
	find() { printf '1\n'; return 42; }
	web_payload_sizes public "$find_fixture"
) >"$fixture/out" 2>"$fixture/diagnostic"; then
	fail 'find 部分输出后失败时 payload 体积不应成功'
fi

if (
	set +o pipefail
	find() {
		case " $* " in
		*" -o "*) return 0 ;;
		*) printf './index.html\0'; return 42 ;;
		esac
	}
	web_payload_checksums "$find_fixture/public"
) >"$fixture/out" 2>"$fixture/diagnostic"; then
	fail 'find 部分输出后失败时 payload 摘要不应成功'
fi

if ! (
	find() { printf './forbidden.map\0'; return 42; }
	web_find_contains "$find_fixture/public" forbidden.map -type f
); then
	fail 'find 部分输出包含命中项时应先报告匹配'
fi

default_fingerprint=$(bash ci/release/release.sh source-fingerprint 2>/dev/null)
[[ "$default_fingerprint" =~ ^[0-9a-f]{64}$ ]] || fail '发布入口应能给出源码指纹'

# 正式发行 = release.yml 的 tag push；被设置且不是 solid 的 AUCTION_WEB_STACK 必须在任何工具或目录副作用之前拒绝。
make_tagged_release_fixture() {
	local directory=$1
	mkdir -p "$directory/ci/release" "$directory/bin" \
		"$directory/target/dist/artifacts/embedded" "$directory/target/dist/build/embedded" \
		"$directory/target/web/public"
	cp ci/release/release.sh ci/release/build-identity.sh ci/release/web-stack.sh "$directory/ci/release/"
	printf '[workspace.package]\nversion = "9.9.9"\n' >"$directory/Cargo.toml"
	printf 'lock\n' >"$directory/Cargo.lock"
	cat >"$directory/bin/cargo" <<'FIXTURE'
#!/usr/bin/env bash
set -euo pipefail
if [[ " $* " != *' --target-dir '* ]]; then
	printf 'run AUCTION_BUILD_ID=%s args=%s\n' "${AUCTION_BUILD_ID-}" "$*" >>"${CARGO_CALL_LOG:?}"
	exit 0
fi
printf '%s\n' "$*" >>"${CARGO_CALL_LOG:?}"
exit 0
FIXTURE
	for tool in mktemp bun; do
		cat >"$directory/bin/$tool" <<'FIXTURE'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "${0##*/}" >>"${TOOL_SENTINEL_LOG:?}"
exit 1
FIXTURE
	done
	chmod +x "$directory/bin/cargo" "$directory/bin/mktemp" "$directory/bin/bun"
	printf 'artifact sentinel\n' >"$directory/target/dist/artifacts/embedded/SENTINEL"
	printf 'build sentinel\n' >"$directory/target/dist/build/embedded/SENTINEL"
	printf 'schema=auction-web-build/1\nsurface=public\nbuild_id=0123456789abcdef0123456789abcdef\n' \
		>"$directory/target/web/public/WEB-BUILD-INFO"
	(
		cd "$directory"
		git init -q
		git config user.email fixture@example.invalid
		git config user.name fixture
		git add -A
		git commit -qm fixture
		git tag v9.9.9
		printf 'dirty\n' >dirty-worktree
	)
}

tagged=$fixture/tagged
make_tagged_release_fixture "$tagged"
if diagnostic=$(
	(
		cd "$tagged"
		GITHUB_ACTIONS=true GITHUB_EVENT_NAME=push GITHUB_REF_TYPE=tag GITHUB_REF_NAME=v9.9.9 \
			GITHUB_REPOSITORY=fixture/repo AUCTION_WEB_STACK=dioxus \
			GITHUB_WORKFLOW_REF=fixture/repo/.github/workflows/release.yml@refs/tags/v9.9.9 \
			CARGO_CALL_LOG="$tagged/calls.log" TOOL_SENTINEL_LOG="$tagged/tools.log" \
			PATH="$tagged/bin:$PATH" bash ci/release/release.sh release-check --allow-dirty
	) 2>&1
); then
	fail 'AUCTION_WEB_STACK=dioxus 下的正式发行应被拒绝'
fi
[[ "$diagnostic" == *'Dioxus 版页面已移除'* ]] || fail "正式发行拒绝缺少明确诊断：$diagnostic"
[[ ! -e "$tagged/calls.log" ]] || fail '正式发行拒绝前已执行 cargo'
[[ ! -e "$tagged/tools.log" ]] || fail '正式发行拒绝前已调用 mktemp 或 bun'
for sentinel in \
	"$tagged/target/dist/artifacts/embedded/SENTINEL" \
	"$tagged/target/dist/build/embedded/SENTINEL"; do
	[[ -f "$sentinel" ]] || fail "正式发行拒绝前改动了制品目录：$sentinel"
done
if find "$tagged/target/dist" -name '*.next.*' -print -quit | grep -q .; then
	fail '正式发行拒绝前创建了候选目录'
fi

if diagnostic=$(
	(
		cd "$tagged"
		GITHUB_ACTIONS=true GITHUB_EVENT_NAME=push GITHUB_REF_TYPE=tag GITHUB_REF_NAME=v9.9.9 \
			GITHUB_REPOSITORY=fixture/repo AUCTION_WEB_STACK=dioxus \
			GITHUB_WORKFLOW_REF=fixture/repo/.github/workflows/release.yml@refs/tags/v9.9.9 \
			CARGO_CALL_LOG="$tagged/calls.log" TOOL_SENTINEL_LOG="$tagged/tools.log" \
			PATH="$tagged/bin:$PATH" bash ci/release/release.sh package --allow-dirty
	) 2>&1
); then
	fail 'AUCTION_WEB_STACK=dioxus 下的正式发行装包应被拒绝'
fi
[[ "$diagnostic" == *'Dioxus 版页面已移除'* ]] ||
	fail "正式发行装包拒绝缺少明确诊断：$diagnostic"
[[ ! -e "$tagged/calls.log" ]] || fail '正式发行装包拒绝前已执行 cargo'
[[ ! -e "$tagged/tools.log" ]] || fail '正式发行装包拒绝前已调用 mktemp 或 bun'

if (
	cd "$tagged"
	GITHUB_ACTIONS=true GITHUB_REF_TYPE=branch \
		CARGO_CALL_LOG="$tagged/branch-calls.log" TOOL_SENTINEL_LOG="$tagged/branch-tools.log" \
		PATH="$tagged/bin:$PATH" bash ci/release/release.sh run-web public
) >"$tagged/branch.out" 2>&1; then
	:
else
	fail "非 tag 触发不应被正式发行守卫拒绝：$(<"$tagged/branch.out")"
fi
grep -q '^run AUCTION_BUILD_ID=0123456789abcdef0123456789abcdef' "$tagged/branch-calls.log" ||
	fail '本地运行未注入页面构建号'
[[ ! -e "$tagged/branch-tools.log" ]] || fail '本地运行不应调用发布工具'
[[ ! -e "$tagged/target/dist/tmp" ]] || fail '正式发行装包拒绝前创建了临时目录'

# 原生制品的复用以构建输入、feature、制品摘要与两端当前 payload 为准。
make_reuse_release_fixture() {
	local directory=$1
	mkdir -p "$directory/ci/release" "$directory/bin"
	awk '/^usage\(\) \{/ && !done {
		print "verify_surface_size_budget() { :; }"
		done = 1
	}
	{ print }' ci/release/release.sh >"$directory/ci/release/release.sh"
	# 注入必须可验证：锚点改名或格式变化会让 awk 静默写出未修改的 release.sh。
	grep -Fq 'verify_surface_size_budget() { :; }' "$directory/ci/release/release.sh" ||
		fail '复用夹具的 awk 注入未生效'
	cp ci/release/build-identity.sh ci/release/web-stack.sh "$directory/ci/release/"
	cat >>"$directory/ci/release/build-identity.sh" <<'FIXTURE'
configure_build_tools() { :; }
source_fingerprint() { printf '%064d\n' 1; }
build_env_fingerprint() { printf '%064d\n' 2; }
web_build_identity() { printf '%032d\n' 3; }
verify_web_payload() {
	local root
	root=$(web_surface_root "$1" "${FIXTURE_ROOT:?}") || return 2
	[[ -f "$root/PAYLOAD-SHA256" ]] || return 1
	cat "$root/PAYLOAD-SHA256"
}
FIXTURE
	cat >"$directory/ci/release/web-bundle.sh" <<'FIXTURE'
#!/usr/bin/env bash
set -euo pipefail
source "$FIXTURE_ROOT/ci/release/build-identity.sh"
root=$(web_surface_root "$1" "${FIXTURE_ROOT:?}")
mkdir -p "$root/public"
payload_sha=$(printf '%064d' 5)
if [[ ${FIXTURE_CHANGED_PAYLOAD:-0} == 1 && "$1" == public ]]; then
	payload_sha=$(printf '%064d' 6)
elif [[ ${FIXTURE_CHANGED_PAYLOAD:-0} == 1 && "$1" == admin ]]; then
	payload_sha=$(printf '%064d' 7)
fi
printf '%s\n' "$payload_sha" >"$root/PAYLOAD-SHA256"
printf 'schema=auction-web-assets/1\nsurface=%s\npayload_sha256=%s\n' \
	"$1" "$payload_sha" >"$root/public/auction-web-manifest.v1"
printf 'schema=auction-web-build/1\nsurface=%s\nbuild_id=0123456789abcdef0123456789abcdef\n' \
	"$1" >"$root/WEB-BUILD-INFO"
printf '%s\n' "$1" >>"${WEB_BUNDLE_CALL_LOG:?}"
FIXTURE
	cat >"$directory/bin/cargo" <<'FIXTURE'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"${CARGO_CALL_LOG:?}"
target=''
packages=()
while (($#)); do
	case "$1" in
	--target-dir)
		target=$2
		shift 2
		;;
	-p)
		packages+=("$2")
		shift 2
		;;
	*) shift ;;
	esac
done
if [[ -z "$target" ]]; then
	printf 'run AUCTION_BUILD_ID=%s args=%s\n' "${AUCTION_BUILD_ID-}" "$*" >>"${CARGO_CALL_LOG:?}"
	exit 0
fi
mkdir -p "$target/release"
for package in "${packages[@]}"; do
	printf '#!/usr/bin/env bash\nexit 0\n' >"$target/release/$package"
	chmod +x "$target/release/$package"
done
FIXTURE
	chmod +x "$directory/bin/cargo"
	printf '[workspace.package]\nversion = "9.9.9"\n' >"$directory/Cargo.toml"
	printf 'lock\n' >"$directory/Cargo.lock"
	(
		cd "$directory"
		git init -q
		git config user.email fixture@example.invalid
		git config user.name fixture
		git add -A
		git commit -qm fixture
	)
}

run_release_fixture() {
	local directory=$1 output=$2
	(
		cd "$directory"
		FIXTURE_ROOT=$directory CARGO_CALL_LOG="$directory/calls.log" \
			WEB_BUNDLE_CALL_LOG="$directory/web-bundle.log" \
			PATH="$directory/bin:$PATH" bash ci/release/release.sh build-embedded
	) >"$output" 2>&1
}

reuse=$fixture/reuse
make_reuse_release_fixture "$reuse"
run_release_fixture "$reuse" "$reuse/first.out" || fail '发布构建替身应成功'
cp "$reuse/target/dist/artifacts/embedded/BUILD-INFO" "$reuse/first-info"
expected_keys='schema variant source_commit source_worktree source_fingerprint cargo_lock_sha256 features web_stack_public web_stack_admin build_inputs_sha256 build_env_sha256'
actual_keys=$(sed -n 's/^\([^=]*\)=.*/\1/p' "$reuse/first-info" | tr '\n' ' ')
[[ "$actual_keys" == "$expected_keys " ]] ||
	fail "BUILD-INFO 字段顺序发生变化：$actual_keys"
grep -qx 'web_stack_public=solid' "$reuse/first-info" || fail '回执未记录 Public 技术栈'
grep -qx 'web_stack_admin=solid' "$reuse/first-info" || fail '回执未记录 Admin 技术栈'
grep -qx 'features=auction-public-api/web-embed,auction-admin-api/web-embed' "$reuse/first-info" ||
	fail '回执未记录实际 feature'
[[ $(wc -l <"$reuse/calls.log") -eq 1 ]] || fail '发布构建应只调用一次 cargo'
run_release_fixture "$reuse" "$reuse/reuse.out" || fail '发布构建再次运行应成功'
[[ $(<"$reuse/reuse.out") == *'复用'* ]] || fail '构建输入未变时应复用'
[[ $(wc -l <"$reuse/calls.log") -eq 1 ]] || fail '复用不应重新调用 cargo'
# 回执声明的技术栈与当前不符（旧回执或被改写）时必须判为不可复用并重建。
reuse_artifact=$reuse/target/dist/artifacts/embedded
sed -i 's/^web_stack_admin=solid$/web_stack_admin=dioxus/' "$reuse_artifact/BUILD-INFO"
# 同步摘要清单，让失败只能来自技术栈字段而不是校验和。
(cd "$reuse_artifact" && sed -i "s/^[0-9a-f]\{64\}  BUILD-INFO$/$(sha256sum BUILD-INFO | cut -d' ' -f1)  BUILD-INFO/" SHA256SUMS)
run_release_fixture "$reuse" "$reuse/stack-changed.out" || fail '技术栈回执被改写后的构建应成功'
[[ $(<"$reuse/stack-changed.out") != *'复用'* && $(<"$reuse/stack-changed.out") == *'发布构建信息与当前构建输入不一致'* ]] ||
	fail '技术栈回执不符时不得复用制品'
[[ $(wc -l <"$reuse/calls.log") -eq 2 ]] || fail '技术栈回执不符时应重新编译'

# 稳定页面被改写成另一摘要后，原生回执仍匹配也不能复用；两端当前 payload 必须与制品一致。
mixed=$fixture/reuse-mixed
make_reuse_release_fixture "$mixed"
run_release_fixture "$mixed" "$mixed/first.out" || fail '混合场景的首次构建应成功'
[[ $(wc -l <"$mixed/web-bundle.log") -eq 2 ]] || fail '首次构建应生成两端页面'
printf '%064d\n' 6 >"$mixed/target/web/public/PAYLOAD-SHA256"
printf '%064d\n' 7 >"$mixed/target/web/admin/PAYLOAD-SHA256"
FIXTURE_CHANGED_PAYLOAD=1 run_release_fixture "$mixed" "$mixed/mixed-after.out" ||
	fail '混合页面后的构建应成功'
[[ $(<"$mixed/mixed-after.out") != *'复用'* ]] || fail '混合页面摘要与制品不一致时不得复用'
[[ $(wc -l <"$mixed/calls.log") -eq 2 ]] || fail '混合页面不一致时应重新编译'
[[ $(wc -l <"$mixed/web-bundle.log") -eq 4 ]] || fail '混合页面不一致时应重新生成两端页面'

# 稳定目录缺失时先重建页面，只有锁内确认恢复到相同摘要才可复用原生制品。
missing=$fixture/reuse-missing
make_reuse_release_fixture "$missing"
run_release_fixture "$missing" "$missing/first.out" || fail '缺失页面场景的首次构建应成功'
rm -rf "$missing/target/web/public"
run_release_fixture "$missing" "$missing/missing-after.out" || fail '缺失页面后的构建应成功'
[[ $(<"$missing/missing-after.out") == *'复用'* ]] || fail '重新生成相同摘要时应复用原生制品'
[[ $(<"$missing/missing-after.out") == *'当前 Public 页面 payload 缺失或无效'* ]] ||
	fail '稳定 Public 页面缺失时缺少重建诊断'
[[ $(wc -l <"$missing/calls.log") -eq 1 ]] || fail '重新生成相同摘要时不应重新编译'
[[ $(wc -l <"$missing/web-bundle.log") -eq 4 ]] || fail '稳定页面缺失时应重新生成两端页面'

# Admin 的稳定目录缺失时也必须先重建并核对摘要。
missing_admin=$fixture/reuse-missing-admin
make_reuse_release_fixture "$missing_admin"
run_release_fixture "$missing_admin" "$missing_admin/first.out" || fail 'Admin 缺失页面场景的首次构建应成功'
rm -rf "$missing_admin/target/web/admin"
run_release_fixture "$missing_admin" "$missing_admin/missing-after.out" || fail 'Admin 缺失页面后的构建应成功'
[[ $(<"$missing_admin/missing-after.out") == *'复用'* ]] || fail '恢复相同 Admin 摘要时应复用'
[[ $(<"$missing_admin/missing-after.out") == *'当前 Admin 页面 payload 缺失或无效'* ]] ||
	fail '稳定 Admin 页面缺失时缺少重建诊断'
[[ $(wc -l <"$missing_admin/calls.log") -eq 1 ]] || fail '恢复相同 Admin 摘要时不应重新编译'
[[ $(wc -l <"$missing_admin/web-bundle.log") -eq 4 ]] || fail 'Admin 页面缺失时应重新生成两端页面'

# 运行任务：被设置且不是 solid 的开关不能启动 cargo；页面回执缺失时提示先构建；运行时注入页面构建号。
run_fixture() {
	local directory=$1 output=$2
	shift 2
	(
		cd "$directory"
		env "$@" FIXTURE_ROOT=$directory CARGO_CALL_LOG="$directory/run-calls.log" \
			PATH="$directory/bin:$PATH" bash ci/release/release.sh run-web public
	) >"$output" 2>&1
}
if run_fixture "$missing" "$missing/invalid.out" AUCTION_WEB_STACK=dioxus; then
	fail '非法 AUCTION_WEB_STACK 不应启动 cargo'
fi
[[ ! -e "$missing/run-calls.log" ]] || fail '非法 AUCTION_WEB_STACK 时已调用 cargo'
[[ $(<"$missing/invalid.out") == *'AUCTION_WEB_STACK'* ]] || fail '非法开关缺少诊断'

mkdir -p "$missing/target/web/public"
rm -f "$missing/target/web/public/WEB-BUILD-INFO"
if run_fixture "$missing" "$missing/no-info.out"; then
	fail '缺少 WEB-BUILD-INFO 时不应启动 cargo'
fi
[[ ! -e "$missing/run-calls.log" ]] || fail '缺少 WEB-BUILD-INFO 时已调用 cargo'
[[ $(<"$missing/no-info.out") == *'mise run web-build'* ]] || fail '缺少 WEB-BUILD-INFO 时缺少准备命令提示'

printf 'schema=auction-web-build/1\nsurface=public\nbuild_id=0123456789abcdef0123456789abcdef\n' \
	>"$missing/target/web/public/WEB-BUILD-INFO"
run_fixture "$missing" "$missing/with-info.out" || fail '本地运行应成功'
grep -qx 'run --locked -p auction-public-api --features web-embed' "$missing/run-calls.log" ||
	fail '本地运行未带 web-embed'
grep -q '^run AUCTION_BUILD_ID=0123456789abcdef0123456789abcdef' "$missing/run-calls.log" ||
	fail '本地运行未注入页面构建号'
: >"$missing/run-calls.log"
run_fixture "$missing" "$missing/with-solid.out" AUCTION_WEB_STACK=solid || fail '显式 solid 的本地运行应成功'
grep -q '^run AUCTION_BUILD_ID=0123456789abcdef0123456789abcdef' "$missing/run-calls.log" ||
	fail '显式 solid 的本地运行未注入页面构建号'

# 依赖清单先取得 bun.lock 摘要与 bun 版本；任一失败不能写出空值后继续。
awk '/^write_dependencies\(\) \{/ { capture = 1 } capture { print } capture && /^}$/ { exit }' \
	ci/release/release.sh >"$fixture/write-dependencies.sh"
write_dependencies_case() {
	local directory=$1 destination=$2 sha_failure=$3 version_empty=$4
	mkdir -p "$directory"
	(
		source "$fixture/write-dependencies.sh"
		embedded_artifact_root=$directory
		read_build_info() { printf '%064d\n' 1; }
		first_version_line() {
			if [[ "$version_empty" == true && "$*" == 'bun --version' ]]; then
				return 0
			fi
			printf 'fixture\n'
		}
		sha256_file() {
			if [[ "$sha_failure" == true && "$1" == web/bun.lock ]]; then
				printf 'stub: bun.lock 摘要失败\n' >&2
				return 1
			fi
			printf '%064d\n' 1
		}
		cargo() { printf 'fixture-crate v1\n'; }
		write_dependencies "$destination" 0000000000000000000000000000000000000000 1700000000 clean \
			"$(printf '%064d' 2)" 9.9.9
	)
}
# 失败用例必须保留诊断：awk 切出的函数一旦损坏（缺少辅助函数、语法错误、花括号截断），
# 子 shell 也会失败；只断言“非零退出”会让这类损坏看起来像被测行为。
if diagnostic=$(write_dependencies_case "$fixture/deps-sha" "$fixture/deps-sha/DEPENDENCIES.md" true false 2>&1); then
	fail 'bun.lock 摘要失败时依赖清单不应成功'
fi
[[ $diagnostic == *'stub: bun.lock 摘要失败'* ]] ||
	fail "摘要失败用例未走到 bun.lock 摘要读取：$diagnostic"
[[ ! -e "$fixture/deps-sha/DEPENDENCIES.md" ]] || fail 'bun.lock 摘要失败时写出了依赖清单'
if diagnostic=$(write_dependencies_case "$fixture/deps-version" "$fixture/deps-version/DEPENDENCIES.md" false true 2>&1); then
	fail 'bun 版本为空时依赖清单不应成功'
fi
[[ $diagnostic == *'无法读取 web/bun.lock 摘要或 bun 版本'* ]] ||
	fail "bun 版本为空时缺少明确诊断：$diagnostic"
[[ ! -e "$fixture/deps-version/DEPENDENCIES.md" ]] || fail 'bun 版本为空时写出了依赖清单'
# 正例证明切出的函数确实能写出 DEPENDENCIES.md，排除“两个失败用例都因提取损坏而通过”。
if diagnostic=$(write_dependencies_case "$fixture/deps-ok" "$fixture/deps-ok/DEPENDENCIES.md" false false 2>&1); then :
else
	fail "依赖清单正例应成功：$diagnostic"
fi
[[ -s "$fixture/deps-ok/DEPENDENCIES.md" ]] || fail '依赖清单正例没有写出文件'
grep -Fq '## Cargo 解析依赖' "$fixture/deps-ok/DEPENDENCIES.md" ||
	fail '依赖清单正例缺少 Cargo 依赖段落'
grep -Fq 'fixture-crate v1' "$fixture/deps-ok/DEPENDENCIES.md" ||
	fail '依赖清单正例没有记录 cargo tree 输出'

for key in \
	solid_public_initial_js_baseline_bytes \
	solid_public_initial_js_max_bytes \
	solid_public_payload_baseline_bytes \
	solid_public_payload_max_bytes; do
	grep -Eq "^${key}=[1-9][0-9]*$" ci/release/web-size-budget.v1 ||
		fail "体积预算缺少 $key"
done

printf '%s\n' 'Web 构建入口回归检查通过'

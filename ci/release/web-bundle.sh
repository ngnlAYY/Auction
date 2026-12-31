#!/usr/bin/env bash
# 构建单个 Web surface 的固定 payload。复用时核对输入、共享构建号与产物完整性。
# 用法：ci/release/web-bundle.sh public|admin

# 读取准备凭据的 lock/bun/安装树三行；文件缺失、字段多余或格式无效时失败关闭。
solid_prepared_fields() {
	local prepared="$repository_root/web/node_modules/.auction-prepared"
	[[ -f "$prepared" && ! -L "$prepared" ]] || return 1
	awk -F= '
		NF != 2 || ($1 != "lock_sha256" && $1 != "bun_version" && $1 != "tree_sha256") || seen[$1]++ { exit 1 }
		{ value[$1] = $2 }
		END {
			if (NR != 3 || !seen["lock_sha256"] || !seen["bun_version"] || !seen["tree_sha256"]) exit 1
			print value["lock_sha256"]
			print value["bun_version"]
			print value["tree_sha256"]
		}' "$prepared"
}

# Solid 复用回执绑定准备凭据里的安装树摘要：只比较 lock 与 bun 版本时，重新准备出不同依赖树
# 仍会复用旧 payload。凭据缺失或摘要无效时返回失败，由调用方给出可行动诊断。
solid_prepared_tree_sha256() {
	local fields tree
	fields=$(solid_prepared_fields) || return 1
	tree=${fields##*$'\n'}
	[[ "$tree" =~ ^[0-9a-f]{64}$ ]] || return 1
	printf '%s\n' "$tree"
}

# 写入与复用比较共用字段清单。回执须绑定实际编译进 payload 的构建号。
web_build_fields() {
	printf '%s\n' 'schema=auction-web-build/1' "surface=$surface" \
		'profile=solid-release' 'stack=solid' "bun_version=$bun_version" \
		"dependencies_tree_sha256=$solid_dependencies_tree"
	printf '%s\n' \
		"brotli_version=$brotli_version" \
		"source_fingerprint=$source_identity" \
		"build_env_sha256=$build_environment" \
		"build_id=$AUCTION_BUILD_ID"
}

# 命中后既不重新构建，也不改写 mtime，保证内嵌资源与上一份制品逐字节相同。
web_payload_reusable() {
	[[ -d "$stable_root" && ! -L "$stable_root" && -f "$web_build_info" && ! -L "$web_build_info" ]] || return 1
	[[ $(cat "$web_build_info") == "$(web_build_fields)" ]] || return 1
	verify_web_payload "$surface" "$stable_root" >/dev/null
}

web_build_inputs_unchanged() {
	local current_source_identity current_build_environment current_build_id current_dependencies_tree
	current_source_identity=$(web_inputs_fingerprint "$surface") || return 1
	current_build_environment=$(build_env_fingerprint) || return 1
	current_build_id=$(web_build_identity) || return 1
	current_dependencies_tree=$(solid_prepared_tree_sha256) || return 1
	# 凭据只记录准备时的摘要；安装树在构建期间被就地改写时须按实际内容重算才能发现。
	solid_installed_tree_matches "$solid_dependencies_tree" || return 1
	[[ "$current_source_identity" == "$source_identity" &&
		"$current_build_environment" == "$build_environment" &&
		"$current_build_id" == "$AUCTION_BUILD_ID" &&
		"$current_dependencies_tree" == "$solid_dependencies_tree" ]]
}

solid_installed_tree_matches() {
	local installed
	installed=$(bash "$repository_root/ci/release/web-dependency-tree.sh" "$repository_root/web/node_modules") || return 1
	[[ "$installed" == "$1" ]]
}

# 构建阶段不联网：依赖凭据由 mise run web-prepare 在安装成功后写入，这里只核对凭据。
solid_web_dependencies_ready() {
	local web_root="$repository_root/web"
	local prepared="$web_root/node_modules/.auction-prepared"
	local vite="$web_root/node_modules/.bin/vite"
	local lock_sha256 prepared_values prepared_lock prepared_bun current_bun installed_sha256 prepared_tree
	if [[ ! -d "$web_root/node_modules" || -L "$web_root/node_modules" ]]; then
		printf 'web/ 依赖未安装：先运行 mise run web-prepare\n' >&2
		return 1
	fi
	if [[ ! -f "$vite" || ! -x "$vite" ]]; then
		printf 'web/ 依赖不完整：缺少 node_modules/.bin/vite，先运行 mise run web-prepare\n' >&2
		return 1
	fi
	if [[ ! -f "$prepared" || -L "$prepared" ]]; then
		printf 'web/ 依赖缺少准备凭据：先运行 mise run web-prepare\n' >&2
		return 1
	fi
	if ! prepared_values=$(solid_prepared_fields); then
		printf 'web/ 依赖准备凭据格式无效：先运行 mise run web-prepare\n' >&2
		return 1
	fi
	prepared_lock=${prepared_values%%$'\n'*}
	prepared_values=${prepared_values#*$'\n'}
	prepared_bun=${prepared_values%%$'\n'*}
	prepared_tree=${prepared_values#*$'\n'}
	if [[ ! "$prepared_lock" =~ ^[0-9a-f]{64}$ || -z "$prepared_bun" ]]; then
		printf 'web/ 依赖准备凭据内容无效：先运行 mise run web-prepare\n' >&2
		return 1
	fi
	if [[ ! -f "$web_root/bun.lock" || -L "$web_root/bun.lock" ]]; then
		printf 'web/bun.lock 缺失或不是普通文件：先运行 mise run web-prepare\n' >&2
		return 1
	fi
	if ! lock_sha256=$(sha256_file "$web_root/bun.lock"); then
		printf 'web/ 依赖准备凭据无法校验 web/bun.lock：先运行 mise run web-prepare\n' >&2
		return 1
	fi
	if [[ "$lock_sha256" != "$prepared_lock" ]]; then
		printf 'web/ 依赖准备凭据与 web/bun.lock 不一致：先运行 mise run web-prepare\n' >&2
		return 1
	fi
	if [[ ! "$prepared_tree" =~ ^[0-9a-f]{64}$ ]]; then
		printf 'web/ 依赖准备凭据的安装树摘要无效\n' >&2
		return 1
	fi
	if ! installed_sha256=$(bash "$repository_root/ci/release/web-dependency-tree.sh" "$web_root/node_modules"); then
		printf '无法核对 web/ 已安装依赖树\n' >&2
		return 1
	fi
	[[ "$installed_sha256" == "$prepared_tree" ]] || {
		printf 'web/ 已安装依赖与准备凭据不一致：先运行 mise run web-prepare\n' >&2
		return 1
	}
	current_bun=${bun_version:-}
	if [[ -z "$current_bun" ]]; then
		if ! current_bun=$(bun --version); then
			printf '无法读取当前 bun 版本：先运行 mise run web-prepare\n' >&2
			return 1
		fi
		current_bun=${current_bun%%$'\n'*}
	fi
	if [[ "$current_bun" != "$prepared_bun" ]]; then
		printf 'web/ 依赖准备凭据的 bun 版本与当前工具不一致：先运行 mise run web-prepare\n' >&2
		return 1
	fi
}

# 入口文档的唯一模块脚本必须带 Rocket Loader 豁免；引用清单同时拒绝其他标签写法。
verify_solid_entry_opt_out() {
	local references
	references=$(web_entry_references "$payload_root/index.html") || return 1
	[[ "$references" == *$'entry\t/assets/'* ]]
}

# 先把产物写到同目录的临时位置，校验与回执都完成后再换成稳定目录；失败时保留旧 payload。
install_generated_directory() {
	local next=$1 current=$2 backup=''
	# 调用方在复用判定前已持有 surface 锁；这里不重复获取同一把锁，以免本进程自锁。
	if [[ -e "$current" || -L "$current" ]]; then
		backup=$(mktemp -d "$current.previous.XXXXXX") || return 1
		mv -T -- "$current" "$backup/payload" || return 1
	fi
	if ! mv -T -- "$next" "$current"; then
		if [[ -n "$backup" ]]; then
			if ! mv -T -- "$backup/payload" "$current"; then
				printf '旧 Web payload 恢复失败，仍保留在：%s/payload\n' "$backup" >&2
				return 1
			fi
			rmdir -- "$backup" || printf '旧 Web payload 已恢复，但备份目录未清理：%s\n' "$backup" >&2
		fi
		return 1
	fi
	if [[ -n "$backup" ]] && ! rm -rf -- "$backup"; then
		printf 'Web payload 已发布，但旧目录清理失败：%s\n' "$backup" >&2
	fi
}

# 恢复目录替换在两次 rename 之间被中断时留下的稳定 payload；调用方先持有 surface 锁。
recover_generated_directory() {
	local current=$1 backup
	local -a previous=() stale_next=()
	shopt -s nullglob
	previous=("$current".previous.*)
	# 进程被 SIGKILL/OOM 杀掉时 cleanup trap 不会运行，整份 payload 候选目录会一直累积。
	# 本函数在 surface 锁内、本轮 build_root 创建之前运行，所以可以安全回收陈旧候选目录；
	# 它们没有 payload/ 子目录，不会被上面的恢复逻辑误认成旧 payload。
	stale_next=("$current".next.*)
	shopt -u nullglob
	if [[ ! -e "$current" && ! -L "$current" ]]; then
		for backup in "${previous[@]}"; do
			# 中断在保存旧目录之前只会留下空容器。
			[[ -e "$backup/payload" || -L "$backup/payload" ]] || continue
			mv -T -- "$backup/payload" "$current" || return 1
			break
		done
	fi
	if ((${#previous[@]})); then
		rm -rf -- "${previous[@]}"
	fi
	if ((${#stale_next[@]})); then
		rm -rf -- "${stale_next[@]}"
	fi
}

# 构建期生成高等级 brotli 副本；后端按 Accept-Encoding 协商，Caddy 的即时压缩只作兜底。
# 只压缩 >=1 KiB 的静态资源；压缩后不小于原文件 90% 的不保留副本。
compress_payload_assets() {
	local file size compressed compressed_size files
	local -a files_list=()
	if ! files=$(mktemp); then
		printf '无法创建 brotli 输入清单\n' >&2
		return 1
	fi
	if ! find "$payload_root/assets" -type f \
		\( -name '*.js' -o -name '*.css' -o -name '*.ftl' -o -name '*.svg' \) \
		-print0 >"$files"; then
		rm -f -- "$files"
		printf '无法枚举 Web payload 的 brotli 输入\n' >&2
		return 1
	fi
	if ! mapfile -d '' -t files_list <"$files"; then
		rm -f -- "$files"
		printf '无法读取 brotli 输入清单\n' >&2
		return 1
	fi
	if ! rm -f -- "$files"; then
		printf '无法删除 brotli 输入清单\n' >&2
		return 1
	fi
	if [[ -f "$payload_root/index.html" && ! -L "$payload_root/index.html" ]]; then
		files_list+=("$payload_root/index.html")
	fi
	for file in "${files_list[@]}"; do
		if ! size=$(stat -c %s "$file"); then
			printf '无法读取 Web payload 文件大小：%s\n' "$file" >&2
			return 1
		fi
		if ((size < 1024)); then continue; fi
		if ! compressed=$(mktemp "$file.br.next.XXXXXX"); then
			printf '无法创建 brotli 临时文件：%s\n' "$file" >&2
			return 1
		fi
		if ! brotli -q 11 -f -o "$compressed" "$file"; then
			rm -f -- "$compressed"
			printf 'brotli 预压缩失败：%s\n' "$file" >&2
			return 1
		fi
		if ! compressed_size=$(stat -c %s "$compressed"); then
			rm -f -- "$compressed"
			printf '无法读取 brotli 预压缩结果大小：%s\n' "$file" >&2
			return 1
		fi
		if ((compressed_size * 10 >= size * 9)); then
			if ! rm -f -- "$compressed" "$file.br"; then
				printf '无法删除未采用的 brotli 副本：%s\n' "$file.br" >&2
				return 1
			fi
		else
			if ! mv -f -- "$compressed" "$file.br"; then
				rm -f -- "$compressed"
				printf '无法写入 brotli 副本：%s\n' "$file.br" >&2
				return 1
			fi
		fi
	done
}

if [[ ${BASH_SOURCE[0]} != "$0" ]]; then return; fi

set -euo pipefail

repository_root=$(git rev-parse --show-toplevel)
cd "$repository_root"

# 回执验证、工具选择、指纹与 payload 门禁和原生发布入口共用同一份实现。
source ci/release/build-identity.sh

surface=${1:-}
if ! web_surface_title "$surface" >/dev/null; then
	printf '未知 Web surface：%s\n' "$surface" >&2
	exit 2
fi

configure_build_tools

stable_root=$(web_surface_root "$surface" "$repository_root") || exit 2
payload_root="$stable_root/public"
payload_manifest="$stable_root/PAYLOAD-SHA256"
marker="$payload_root/auction-web-manifest.v1"
# 复用标记放在 payload 之外：它不属于内嵌资源，也不计入 payload 哈希。
web_build_info="$stable_root/WEB-BUILD-INFO"

lock_directory="$repository_root/target/web/.locks"
mkdir -p -- "$lock_directory"
exec {surface_lock_fd}>"$lock_directory/$surface.lock"
flock -x "$surface_lock_fd"

recover_generated_directory "$stable_root"

# 复用判定必须基于锁内重新读取的输入：等锁期间源码或工具变化时，不能拿锁前快照复用旧 payload。
# 浏览器与原生程序使用同一构建号，即使单端输入未变，复用也必须维持这一不变量。
AUCTION_BUILD_ID=$(web_build_identity) || exit 1
export AUCTION_BUILD_ID
source_epoch=$(git show -s --format=%ct HEAD)
if [[ ! "$source_epoch" =~ ^[1-9][0-9]*$ ]]; then
	printf '无法取得有效的 SOURCE_DATE_EPOCH：%s\n' "$source_epoch" >&2
	exit 1
fi

# 复用判定还必须区分构建工具：bun 版本与 brotli（压缩副本）。
# 工具缺失/执行失败时命令替换会以非零退出终止脚本（set -euo pipefail 生效），所以这里容忍失败
# 让下面的空值诊断真正可达，而不是只留下一个没有上下文的退出码 1。
bun_version=$(bun --version 2>/dev/null | sed -n '1p') || bun_version=''
if ! brotli_version=$(brotli --version 2>&1); then
	printf '无法读取 brotli 版本：请确认发布工具 brotli 可用\n' >&2
	exit 1
fi
brotli_version=${brotli_version%%$'\n'*}
if [[ -z "$bun_version" ]]; then
	printf '无法读取 bun 版本，Web 构建不能建立复用标记\n' >&2
	exit 1
fi
if [[ -z "$brotli_version" ]]; then
	printf '无法读取 brotli 版本，Web 构建不能建立复用标记\n' >&2
	exit 1
fi
# payload 指纹覆盖共享部分与本 surface 的 web/ 输入（样式、资源与译文也在其中）。
source_identity=$(web_inputs_fingerprint "$surface")
# 构建环境变量与工具身份同样影响页面产物，不能只使外层原生二进制缓存失效。
build_environment=$(build_env_fingerprint)

# bun 版本与 lock 可能不变而依赖树重新准备；复用前先取准备凭据里的树摘要。
solid_dependencies_tree=$(solid_prepared_tree_sha256) || {
	printf 'web/ 依赖准备凭据缺少安装树摘要：先运行 mise run web-prepare\n' >&2
	exit 1
}

if web_payload_reusable; then
	printf '%s Web payload 输入未变，复用：sha256=%s files=%s\n' \
		"$surface" "$(read_build_info "$marker" payload_sha256)" "$(wc -l <"$payload_manifest")"
	exit 0
fi

next_files=()
generated_build_root=''
cleanup() {
	rm -f -- "${next_files[@]}"
	if [[ -n "$generated_build_root" ]]; then
		rm -rf -- "$generated_build_root"
	fi
}
trap cleanup EXIT

mkdir -p "$(dirname "$stable_root")"
build_root=$(mktemp -d "$stable_root.next.XXXXXX") || exit 1
generated_build_root=$build_root
payload_root="$build_root/public"
payload_manifest="$build_root/PAYLOAD-SHA256"
marker="$payload_root/auction-web-manifest.v1"
web_build_info="$build_root/WEB-BUILD-INFO"

solid_web_dependencies_ready || exit 1
(
	cd "$repository_root/web" || exit 1
	NODE_ENV=production SOURCE_DATE_EPOCH=$source_epoch AUCTION_BUILD_ID=$AUCTION_BUILD_ID \
		bun ./node_modules/.bin/vite build \
		--config "$surface/vite.config.ts" \
		--outDir "$payload_root" \
		--emptyOutDir
) || {
	printf 'Solid Web 构建失败；确认 web/node_modules 与 web/bun.lock 一致，必要时运行 mise run web-prepare\n' >&2
	exit 1
}
verify_solid_entry_opt_out || {
	printf '%s Web 入口的唯一模块脚本缺少 data-cfasync="false" 或结构不符\n' "$surface" >&2
	exit 1
}
payload_profile=solid-release

compress_payload_assets || {
	printf '%s Web payload 的 brotli 预压缩失败\n' "$surface" >&2
	exit 1
}

# 先拒绝符号链接和特殊文件，再执行会跟随路径的 chmod/touch。
if [[ ! -f "$payload_root/index.html" ]] || ! web_payload_tree_is_plain "$payload_root"; then
	printf '%s Web payload 缺少 index.html 或含符号链接/特殊文件\n' "$surface" >&2
	exit 1
fi

payload_next=$(mktemp "$build_root/PAYLOAD-SHA256.next.XXXXXX")
next_files+=("$payload_next")
web_payload_checksums "$payload_root" >"$payload_next"
if ! grep -Fq '  ./index.html' "$payload_next"; then
	printf '%s Web payload 清单没有绑定 index.html\n' "$surface" >&2
	exit 1
fi
payload_sha256=$(sha256_file "$payload_next")
printf '%s\n' \
	'schema=auction-web-assets/1' \
	"surface=$surface" \
	"profile=$payload_profile" \
	"payload_sha256=$payload_sha256" \
	>"$marker"
install -m 0644 "$payload_next" "$payload_manifest"

# rust-embed 会保留资源 mtime；统一时间和权限使相同 payload 的二进制元数据可复核。
find "$payload_root" -type f -exec chmod 0644 {} +
find "$payload_root" -type d -exec chmod 0755 {} +
find "$payload_root" -exec touch -d "@$source_epoch" {} +
touch -d "@$source_epoch" "$payload_manifest"

# 新 payload 与复用走同一完整门禁。回执只能绑定构建前冻结的输入和构建号。
verify_web_payload "$surface" "$build_root" >/dev/null
if ! web_build_inputs_unchanged; then
	printf '%s Web 构建期间输入发生变化，请重新构建\n' "$surface" >&2
	exit 1
fi

# 复用标记最后在同目录写好再原子发布：中断留下的半成品 payload 没有匹配标记，下次仍会重建。
web_build_info_next=$(mktemp "$build_root/WEB-BUILD-INFO.next.XXXXXX")
next_files+=("$web_build_info_next")
web_build_fields >"$web_build_info_next"
chmod 0644 "$web_build_info_next"
touch -d "@$source_epoch" "$web_build_info_next"
mv -f -- "$web_build_info_next" "$web_build_info"

rm -f -- "${next_files[@]}"
next_files=()
chmod 0755 "$build_root"
touch -d "@$source_epoch" "$build_root"
install_generated_directory "$build_root" "$stable_root" || {
	printf '%s Web payload 无法换入稳定目录：%s\n' "$surface" "$stable_root" >&2
	exit 1
}
generated_build_root=''
payload_root="$stable_root/public"
payload_manifest="$stable_root/PAYLOAD-SHA256"
marker="$payload_root/auction-web-manifest.v1"
web_build_info="$stable_root/WEB-BUILD-INFO"

printf '%s Web 发布 payload 已生成：sha256=%s files=%s\n' \
	"$surface" "$payload_sha256" "$(wc -l <"$payload_manifest")"

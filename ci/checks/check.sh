#!/usr/bin/env bash

set -euo pipefail
cd "$(dirname "$0")/../.."

# 把 rg 的输出收进变量 $1。退出码 1 只表示没有匹配（变量为空）；rg 自身出错（退出码 > 1）
# 以“$2（rg 退出码 N）。”失败关闭。其余参数原样交给 rg；需要读标准输入时由调用方重定向。
rg_scan() {
	# shellcheck disable=SC2034 # 经 nameref 写回调用方变量。
	local -n scan_result=$1
	local failure=$2 status=0
	shift 2
	scan_result=$(rg "$@") || status=$?
	if ((status > 1)); then
		printf '%s\n' "$failure（rg 退出码 $status）。" >&2
		return 1
	fi
}

check_layout() {
	local ancestor_output ancestor_pid catch_all flat clusters grouped_uses invalid missing_subdirectories source_files split_entries

	# 所有规则共用一次文件清单，避免按每个 crate 反复遍历源码树。
	source_files=$(rg --files apps crates)
	flat=$(awk -F/ '/\/src\/[^\/]+$/ { name=$NF; if (name != "lib.rs" && name != "main.rs") print }' <<<"$source_files")
	if [[ -n "$flat" ]]; then
		printf '%s\n' "源码实现不得平铺在 src 根目录：" >&2
		printf '%s\n' "$flat" >&2
		return 1
	fi

	missing_subdirectories=$(
		awk '
        BEGIN {
          for (i = 1; i < ARGC - 1; i++) {
            roots[i] = ARGV[i]
            ARGV[i] = ""
          }
        }
        /^(apps|crates)\/[^\/]+\/src\/[^\/]+\// {
          root = $0
          sub(/\/src\/.*/, "/src", root)
          found[root] = 1
        }
        END {
          for (i = 1; i < ARGC - 1; i++) {
            if (!(roots[i] in found)) print roots[i]
          }
        }
      ' apps/*/src crates/*/src - <<<"$source_files"
	)
	if [[ -n "$missing_subdirectories" ]]; then
		printf '%s\n' "每个模块的 src 都必须包含按职责划分的源码子目录：" >&2
		printf '%s\n' "$missing_subdirectories" >&2
		return 1
	fi

	clusters=$(awk -F/ '
    /\.rs$/ {
      file=$NF
      dir=$0
      sub("/[^/]+$", "", dir)
      stem=file
      sub(/\.rs$/, "", stem)
      split(stem, parts, "_")
      if (file != "mod.rs" && file != "lib.rs" && file != "main.rs") {
        count[dir SUBSEP parts[1]]++
      }
    }
    END {
      for (key in count) {
        if (count[key] >= 3) {
          split(key, values, SUBSEP)
          print values[1] ": " values[2] "_* (" count[key] " files)"
        }
      }
    }
  ' <<<"$source_files" | sort)
	if [[ -n "$clusters" ]]; then
		printf '%s\n' "同一目录存在至少三个同前缀源码文件，请按职责建立子目录：" >&2
		printf '%s\n' "$clusters" >&2
		return 1
	fi

	invalid=$(awk -F/ '
    /\.rs$/ {
      file=$NF
      if (file !~ /^[a-z][a-z0-9_]*\.rs$/) {
        print
      }
      seen=0
      for (i=1; i<NF; i++) {
        if (seen && $i !~ /^[a-z][a-z0-9_]*$/) {
          print
        }
        if ($i == "src") {
          seen=1
        }
      }
    }
  ' <<<"$source_files" | sort -u)
	if [[ -n "$invalid" ]]; then
		printf '%s\n' "src 下的 Rust 文件和子目录必须使用 snake_case：" >&2
		printf '%s\n' "$invalid" >&2
		return 1
	fi

	# 模块按职责命名；common/helpers/shared/misc/utils 这类兜底名会让无关辅助持续堆积。
	catch_all=$({ grep -E '/src/(.+/)?(common|helpers?|shared|misc|utils?)(/|\.rs$)' <<<"$source_files" || true; } | sort)
	if [[ -n "$catch_all" ]]; then
		printf '%s\n' "模块须按职责命名，不得使用 common/helpers/shared/misc/utils 兜底：" >&2
		printf '%s\n' "$catch_all" >&2
		return 1
	fi

	# 有子模块的模块只用 name/mod.rs 作入口；name.rs 与 name/ 并存会让同一模块的入口和实现分处两层目录。
	split_entries=$(awk '
    /\/src\// {
      if ($0 ~ /\.rs$/) files[$0] = 1
      path = $0
      while (sub("/[^/]+$", "", path)) dirs[path] = 1
    }
    END {
      for (file in files) {
        stem = file
        sub(/\.rs$/, "", stem)
        if (stem in dirs) print file " -> " stem "/mod.rs"
      }
    }
  ' <<<"$source_files" | sort)
	if [[ -n "$split_entries" ]]; then
		printf '%s\n' "目录模块的入口必须是 mod.rs，不得与同名 .rs 文件并存：" >&2
		printf '%s\n' "$split_entries" >&2
		return 1
	fi

	# 生产源码单文件不超过 600 行，目录模块入口 mod.rs 不超过 500 行；mod.rs 是声明与装配入口，
	# 实现按职责放进子模块。生产代码只用显式导入：私有 glob（含 `use super::{a::*, *}` 这类花括号
	# 形式）会让模块悄悄依赖别处的私有导入，删掉那边的导入时才在远处报错；只放行外部
	# `prelude::*`、枚举变体 glob 与 pub use 门面。两项共用 source-layout.pl 的生产范围：截止于首个
	# 后接内联 `mod 名 {` 的行首 #[cfg(test)]，tests/ 与 tests.rs、*_tests.rs 不计。
	# 两项检查互不依赖：祖先导入检查（见下）先在后台运行，输出缓存到临时文件，布局检查通过后再回放。
	ancestor_output=$(mktemp)
	grep -E '^(apps|crates)/[^/]+/src/.+\.rs$' <<<"$source_files" | tr '\n' '\0' |
		perl ci/checks/ancestor-imports.pl >"$ancestor_output" 2>&1 &
	ancestor_pid=$!
	if ! grep -v -e '/tests/' -e 'tests\.rs$' <<<"$source_files" | grep '\.rs$' | tr '\n' '\0' |
		perl ci/checks/source-layout.pl; then
		wait "$ancestor_pid" || true
		rm -f -- "$ancestor_output"
		return 1
	fi

	# 父模块不为子模块囤积导入：子模块经 super::/crate:: 路径借用祖先模块的私有 use 导入时，祖先删掉
	# 只服务自己的导入就会在远处报错。从每个 crate 根按 mod 声明建模块树；#[cfg(test)] 修饰的模块整体
	# 不计，但不按首个内联测试模块截断文件，测试模块之后声明的生产模块照常检查。输入全部 src 源文件：
	# 其余非测试文件都必须能从某个 crate 根到达，孤儿文件失败关闭。
	if ! wait "$ancestor_pid"; then
		cat "$ancestor_output" >&2
		rm -f -- "$ancestor_output"
		return 1
	fi
	rm -f -- "$ancestor_output"

	# 每个 use 单独成句；`use { a::b, c::d };` 总括分组让 rustfmt 无法按路径排序，增删时也易留空行。
	grouped_uses=$(grep '\.rs$' <<<"$source_files" |
		xargs grep -nE '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?use[[:space:]]*\{' || true)
	if [[ -n "$grouped_uses" ]]; then
		printf '%s\n' "不得使用 use { … } 总括分组，请拆成逐条 use：" >&2
		printf '%s\n' "$grouped_uses" >&2
		return 1
	fi
}

check_repository_contracts() {
	local file failures=""

	for file in AGENTS.md .gitignore .editorconfig README.md Cargo.lock mise.toml mise.lock; do
		if ! git ls-files --error-unmatch "$file" >/dev/null 2>&1; then
			failures+="$file 未纳入版本控制"$'\n'
		elif git check-ignore --no-index -q "$file"; then
			failures+="$file 被仓库 .gitignore 忽略"$'\n'
		fi
	done
	# 已跟踪文件一旦命中忽略规则，rg 类门禁会静默跳过它；强制添加的本地配置也由此暴露。
	while IFS= read -r file; do
		[[ -n "$file" ]] && failures+="$file 已纳入版本控制却被 .gitignore 忽略"$'\n'
	done < <(git ls-files -ci --exclude-standard)
	if [[ -n "$failures" ]]; then
		printf '%s\n' "项目契约文件的 Git 规则无效：" >&2
		printf '%s' "$failures" >&2
		return 1
	fi
}

# 仓库公开：本机用户目录、192.168/16 内网地址与本机测试库名会暴露开发机与部署拓扑，一律不得入库。
# 示例与夹具改用 /srv、/var/lib 等系统路径与 example.com、RFC 5737 文档地址。本机测试库按角色命名
# （auction-test- 后接角色名、花括号展开或通配符）；crate 名 auction-test-support、指标测试的进程名与
# CI 缓存键不带这些后缀，不会命中。
# 三类扫描都遵循 .gitignore，被忽略的本地运行配置、草稿与原始采集不读取。rg 的 -g 包含型 glob
# 会覆盖 .gitignore（还会压过排在它前面的排除 glob），所以范围只能用搜索根与 --type 限定，-g 只用于排除。
# 三类扫描都跑完再失败，一次报出全部违规；rg 自身出错（退出码 > 1）立即失败关闭。
check_public_redaction() {
	local addresses hits ipv4 markdown_addresses failed=0
	local -a fixture_roots=() roots=(./docs ./ops ./ci ./.github)
	rg_scan hits "公开仓库脱敏扫描失败" --hidden --line-number --with-filename -g '!.git' -g '!**/target/**' -g '!Cargo.lock' \
		-e '/home/[A-Za-z0-9._-]+(/|[^-A-Za-z0-9._-]|$)' -e '/Users/[A-Za-z][A-Za-z0-9._-]*/' \
		-e '(?-u:\b)192\.168\.[0-9]{1,3}\.[0-9]{1,3}(?-u:\b)' \
		-e 'auction-test-(?:public|admin|worker|\{|\*)' -- . || return 1
	if [[ -n "$hits" ]]; then
		printf '%s\n' "公开仓库不得包含本机用户目录、内网地址或本机测试库名（文件:行）：" >&2
		printf '%s\n' "$hits" >&2
		failed=1
	fi

	# 真实公网地址会暴露服务器。只扫夹具、文档与运维/CI 文件：源码中的四段版本号等字面量不是地址。
	# 搜索根下的非 Markdown 文件与全仓 Markdown 分两次扫描，范围互不重叠；搜索根带 ./ 前缀，与其余扫描的输出路径一致。
	# (?-u:\b) 按 ASCII 判定词边界：中文紧贴数字时 Unicode 词边界不成立，地址会漏检。
	# Caddyfile 的 Cloudflare 回源网段是公开的固定配置，按文件豁免。
	# 夹具与资产夹具都要扫：README 的 IPv4 口径同时覆盖 tests/fixtures/ 与 tests/assets-fixture/。
	shopt -s nullglob
	fixture_roots=(./{apps,crates}/*/tests/fixtures ./{apps,crates}/*/tests/assets-fixture)
	roots+=("${fixture_roots[@]}")
	shopt -u nullglob
	ipv4='(?-u:\b)(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?-u:\b)'
	rg_scan addresses "公开仓库 IPv4 扫描失败" --hidden --line-number --with-filename --only-matching -g '!.git' -g '!**/target/**' \
		-g '!ops/deploy/caddy/Caddyfile' --type-not md -e "$ipv4" -- "${roots[@]}" || return 1
	rg_scan markdown_addresses "公开仓库 Markdown IPv4 扫描失败" --hidden --line-number --with-filename --only-matching -g '!.git' \
		-g '!**/target/**' --type md -e "$ipv4" -- . || return 1
	# 只放行回环、0.0.0.0 与 RFC 5737 文档段；空行来自某次扫描无命中，同样放行。
	# rg 无匹配（退出码 1）表示全部地址都在白名单内。
	rg_scan hits "公开仓库 IPv4 白名单过滤失败" --invert-match -e '^$' \
		-e ':(127\.[0-9]+\.[0-9]+\.[0-9]+|0\.0\.0\.0|192\.0\.2\.[0-9]+|198\.51\.100\.[0-9]+|203\.0\.113\.[0-9]+)$' \
		-- - < <(printf '%s\n' "$addresses" "$markdown_addresses") || return 1
	if [[ -n "$hits" ]]; then
		printf '%s\n' "夹具、文档与运维文件的 IPv4 只允许回环、0.0.0.0 与 RFC 5737 文档段（文件:行:地址）：" >&2
		printf '%s\n' "$hits" >&2
		failed=1
	fi

	# 采集页面残留的用户脚本样式、节点与属性会公开采集账号使用的自动化工具；标记取自已清理的注入。
	# 没有夹具目录时必须跳过：不带搜索根的 rg 会扫整个仓库，命中本脚本与 README 中的标记原文。
	if ((${#fixture_roots[@]} > 0)); then
		rg_scan hits "夹具用户脚本残留扫描失败" --hidden --line-number --with-filename --only-matching --ignore-case -g '!.git' \
			-g '!**/target/**' -e 'data-aad-' -e 'id="aad' -e 'hvAutoAttack' -e 'PonySolver' \
			-e 'id="lastEncounter"' -e '<style id="jpx"' -e 'jpx-widget' -- "${fixture_roots[@]}" || return 1
		if [[ -n "$hits" ]]; then
			printf '%s\n' "采集夹具不得残留浏览器用户脚本注入的样式、节点或属性（文件:行:标记）：" >&2
			printf '%s\n' "$hits" >&2
			failed=1
		fi
	fi
	return "$failed"
}

check_systemd_templates() {
	local failures status

	status=0
	failures=$(
		for file in ops/deploy/systemd/auction-public-api.service.example \
			ops/deploy/systemd/auction-admin-api.service.example; do
			awk -v file="$file" '
        BEGIN { section = ""; bad = 0 }
        /^[[:space:]]*\[/ { section = $0; next }
        section == "[Unit]" && /^[[:space:]]*(After|Wants|Requires|Requisite|BindsTo|PartOf)[[:space:]]*=/ {
          key = $0
          sub(/[[:space:]]*=.*/, "", key)
          gsub(/[[:space:]]/, "", key)
          value = $0
          sub(/^[^=]*=[[:space:]]*/, "", value)
          count = split(value, deps, /[[:space:]]+/)
          for (i = 1; i <= count; i++) {
            dep = deps[i]
            if (dep == "") continue
            # 角色之间只能 Wants=：Requires= 一类会把停止与失败传播到另一个角色。
            if (key != "After" && key != "Wants" && dep ~ /^auction-(public-api|admin-api|worker)\.service$/) {
              printf "%s:%d: 角色依赖不得使用 %s=：%s=%s\n", file, FNR, key, key, dep
              bad = 1
            }
            if (key == "After" || key == "Wants") seen[key SUBSEP dep] = 1
          }
        }
        END {
          targets = (file ~ /public-api/) ? "auction-worker.service auction-admin-api.service" : "auction-worker.service"
          n = split(targets, required, " ")
          for (i = 1; i <= n; i++) {
            if (!(("After" SUBSEP required[i]) in seen)) {
              printf "%s: [Unit] After= 缺少 %s\n", file, required[i]
              bad = 1
            }
            if (!(("Wants" SUBSEP required[i]) in seen)) {
              printf "%s: [Unit] Wants= 缺少 %s\n", file, required[i]
              bad = 1
            }
          }
          exit bad
        }
      ' "$file"
		done
	) || status=1
	if [[ -n "$failures" || $status -ne 0 ]]; then
		printf '%s\n' "systemd 角色模板的依赖与顺序约束无效：" >&2
		printf '%s' "$failures" >&2
		return 1
	fi

	# 每个 service 模板都必须声明资源上限并关闭核心转储。
	# 上限值属于主机容量判断，这里只要求存在、非空且 LimitCORE 恰为 0，
	# 避免新增 unit 或复制模板时悄悄丢掉这些指令。
	status=0
	failures=$(
		for file in ops/deploy/systemd/*.service.example ops/monitoring/*.service.example; do
			awk -v file="$file" '
        BEGIN { section = ""; bad = 0 }
        /^[[:space:]]*\[/ { section = $0; next }
        section ~ /^\[Service\]/ {
          key = $0
          sub(/[[:space:]]*=.*/, "", key)
          gsub(/[[:space:]]/, "", key)
          value = $0
          sub(/^[^=]*=[[:space:]]*/, "", value)
          gsub(/[[:space:]]/, "", value)
          if (key != "MemoryMax" && key != "TasksMax" && key != "LimitCORE") next
          seen[key] = 1
          if (value == "") {
            printf "%s:%d: %s= 不能为空\n", file, FNR, key
            bad = 1
          } else if (key == "LimitCORE" && value != "0") {
            printf "%s:%d: LimitCORE= 必须为 0\n", file, FNR
            bad = 1
          }
        }
        END {
          if (!("MemoryMax" in seen)) { printf "%s: [Service] 缺少 MemoryMax=\n", file; bad = 1 }
          if (!("TasksMax" in seen)) { printf "%s: [Service] 缺少 TasksMax=\n", file; bad = 1 }
          if (!("LimitCORE" in seen)) { printf "%s: [Service] 缺少 LimitCORE=0\n", file; bad = 1 }
          exit bad
        }
      ' "$file"
		done
	) || status=1
	if [[ -n "$failures" || $status -ne 0 ]]; then
		printf '%s\n' "systemd 服务模板缺少资源上限：" >&2
		printf '%s' "$failures" >&2
		return 1
	fi

	# 沙箱基线：与方法无关的加固项必须逐字保留；这些值就是安全边界，不接受等价变体。
	# node-exporter 需保留主机挂载视图，不启用 PrivateTmp/ProtectSystem/ProtectHome。
	status=0
	failures=$(
		for file in ops/deploy/systemd/*.service.example ops/monitoring/*.service.example; do
			awk -v file="$file" -v host_mount_view="$([[ $file == */node-exporter.service.example ]] && echo 1 || echo 0)" '
        BEGIN {
          section = ""
          bad = 0
          required["NoNewPrivileges"] = "true"
          if (!host_mount_view) {
            required["PrivateTmp"] = "true"
            required["ProtectSystem"] = "strict"
            required["ProtectHome"] = "true"
          }
          required["RestrictSUIDSGID"] = "true"
          required["LockPersonality"] = "true"
          required["SystemCallArchitectures"] = "native"
        }
        /^[[:space:]]*\[/ { section = $0; next }
        section ~ /^\[Service\]/ {
          key = $0
          sub(/[[:space:]]*=.*/, "", key)
          gsub(/[[:space:]]/, "", key)
          value = $0
          sub(/^[^=]*=[[:space:]]*/, "", value)
          sub(/[[:space:]]+$/, "", value)
          if (key in required) {
            seen[key] = 1
            if (value != required[key]) {
              printf "%s:%d: %s= 必须为 %s\n", file, FNR, key, required[key]
              bad = 1
            }
          }
          if (key == "RestrictAddressFamilies") {
            seen[key] = 1
            if (value == "") {
              printf "%s:%d: RestrictAddressFamilies= 不能为空\n", file, FNR
              bad = 1
            }
          }
        }
        END {
          for (key in required) {
            if (!(key in seen)) {
              printf "%s: [Service] 缺少 %s=%s\n", file, key, required[key]
              bad = 1
            }
          }
          if (!("RestrictAddressFamilies" in seen)) {
            printf "%s: [Service] 缺少 RestrictAddressFamilies=\n", file
            bad = 1
          }
          exit bad
        }
      ' "$file"
		done
	) || status=1
	if [[ -n "$failures" || $status -ne 0 ]]; then
		printf '%s\n' "systemd 服务模板缺少沙箱基线：" >&2
		printf '%s' "$failures" >&2
		return 1
	fi
}

check_config_examples() {
	local missing list status=0

	if ! list=$(mktemp); then
		printf '%s\n' "配置示例枚举失败：无法创建临时文件" >&2
		return 1
	fi
	rg --files ops/config/examples -g '*.toml' >"$list" || status=$?
	if ((status != 0)) || [[ ! -s "$list" ]]; then
		printf '%s\n' "配置示例枚举失败：ops/config/examples 缺失或没有 .toml 文件" >&2
		rm -f -- "$list"
		return 1
	fi
	missing=$(
		while IFS= read -r file; do
			awk '
        BEGIN { previous = "" }
        /^[[:space:]]*#[[:space:]]*[A-Za-z0-9_-]+[[:space:]]*=/ {
          if (previous !~ /(可选|必填)/) {
            print FILENAME ":" FNR ":" $0
          }
          previous = $0
          next
        }
        /^[[:space:]]*#/ { previous = $0; next }
        /^[[:space:]]*$/ { previous = ""; next }
        /^[[:space:]]*\[/ { previous = $0; next }
        /^[[:space:]]*[A-Za-z0-9_-]+[[:space:]]*=/ {
          if (previous !~ /(可选|必填)/) {
            print FILENAME ":" FNR ":" $0
          }
          previous = $0
          next
        }
        { previous = $0 }
      ' "$file"
		done <"$list"
	)
	rm -f -- "$list"
	if [[ -n "$missing" ]]; then
		printf '%s\n' "配置示例字段缺少紧邻的中文可选/必填注释：" >&2
		printf '%s\n' "$missing" >&2
		return 1
	fi
}

fluent_ids() {
	sed -nE 's/^([A-Za-z][A-Za-z0-9_-]*)[[:space:]]*=.*$/\1/p' "$1" | sort
}

# i18n 的源码与译文检查共用先枚举、逐条核对退出码的清单：$1 为 ts（.ts/.tsx 源码）或 ftl（译文），
# $2 为结果数组名，$3 为文案中的标签。`rg` 在目录为空时以 1 退出、读取失败时以 2 退出；两者都必须变成
# 带目录名的诊断，不能让后面的命令把失败盖掉。
i18n_enumerate() {
	local kind=$1 label=$3 prefix empty_directory empty_all directory part status
	local -n target=$2
	local -a globs
	shift 3
	case $kind in
	ts)
		prefix="源码枚举失败"
		globs=(-g '*.ts' -g '*.tsx')
		empty_directory="没有 .ts/.tsx 源文件"
		empty_all="没有受支持的源文件"
		;;
	ftl)
		prefix="枚举失败"
		globs=(-g '*.ftl')
		empty_directory="没有 .ftl 译文文件"
		empty_all="没有译文文件"
		;;
	esac
	target=()
	if ! part=$(mktemp); then
		printf '%s\n' "i18n $label$prefix：无法创建临时文件" >&2
		return 1
	fi
	for directory in "$@"; do
		if [[ ! -d "$directory" ]]; then
			printf 'i18n %s%s：目录 %s 不存在\n' "$label" "$prefix" "$directory" >&2
			rm -f "$part"
			return 1
		fi
		status=0
		rg --files "$directory" "${globs[@]}" --null >"$part" || status=$?
		if ((status != 0)); then
			if ((status == 1)); then
				printf 'i18n %s%s：目录 %s %s\n' "$label" "$prefix" "$directory" "$empty_directory" >&2
			else
				printf 'i18n %s%s：无法读取目录 %s（rg 退出码 %s）\n' "$label" "$prefix" "$directory" "$status" >&2
			fi
			rm -f "$part"
			return 1
		fi
		mapfile -d '' -t -O "${#target[@]}" target <"$part"
	done
	rm -f "$part"
	if [[ ${#target[@]} -eq 0 ]]; then
		printf 'i18n %s%s：%s\n' "$label" "$prefix" "$empty_all" >&2
		return 1
	fi
}

# check_i18n 的单项 perl 检查，读取调用方的 root 与源码清单。
# 缺键：TypeScript 的 t("…") 必须指向本 surface 的译文；共享层被两端共用，它的测试夹具使用不属于
# 任何 surface 的假键，只扫描生产源码。FTL 键必须在同一 surface 源码（含共享层）的字符串字面量中
# 可达，动态拼接规则见脚本头部说明。译文变量与调用参数一致：五种语言引用同一组变量，字面量键调用
# 须传入且只能传入这些变量。TypeScript 加载器只接受平铺 Fluent 子集。
i18n_perl_check() {
	local surface locale
	local -a ftl=()
	case "$1" in
	refs-public) printf '%s\0' "${public_surface[@]}" | perl ci/checks/i18n-referenced-keys.pl "$root/web/public/i18n/en.ftl" ;;
	refs-public-shared) printf '%s\0' "${shared_sources[@]}" | perl ci/checks/i18n-referenced-keys.pl "$root/web/public/i18n/en.ftl" --skip-tests ;;
	refs-admin) printf '%s\0' "${admin_surface[@]}" | perl ci/checks/i18n-referenced-keys.pl "$root/web/admin/i18n/en.ftl" ;;
	refs-admin-shared) printf '%s\0' "${shared_sources[@]}" | perl ci/checks/i18n-referenced-keys.pl "$root/web/admin/i18n/en.ftl" --skip-tests ;;
	unused-public) printf '%s\0' "${public_all[@]}" | perl ci/checks/i18n-unused-keys.pl "$root/web/public/i18n/en.ftl" ;;
	unused-admin) printf '%s\0' "${admin_all[@]}" | perl ci/checks/i18n-unused-keys.pl "$root/web/admin/i18n/en.ftl" ;;
	placeholders-public | placeholders-admin)
		surface=${1#placeholders-}
		for locale in en ja ko zh-CN zh-TW; do
			ftl+=("$root/web/$surface/i18n/$locale.ftl")
		done
		if [[ $surface == public ]]; then
			printf '%s\0' "${public_all[@]}" | perl ci/checks/i18n-placeholders.pl "${ftl[@]}"
		else
			printf '%s\0' "${admin_all[@]}" | perl ci/checks/i18n-placeholders.pl "${ftl[@]}"
		fi
		;;
	flat-subset) perl ci/checks/i18n-flat-subset.pl "${flat_files[@]}" ;;
	esac
}

check_i18n() {
	local actual_locales base candidate directory dotted duplicates expected_locales repeated root surface
	local dotted_status=0
	local -a admin_all admin_surface flat_files locale_files public_all public_surface shared_sources
	root=${AUCTION_I18N_ROOT:-$PWD}
	expected_locales=$(printf '%s\n' en.ftl ja.ftl ko.ftl zh-CN.ftl zh-TW.ftl)

	# 源码清单只枚举一次；三项检查都复用它。任一源码目录缺失、读取失败或意外为空都终止。
	i18n_enumerate ts public_surface "Public " "$root/web/public/src" || return 1
	i18n_enumerate ts admin_surface "Admin " "$root/web/admin/src" || return 1
	i18n_enumerate ts shared_sources "共享层" "$root/web/shared/src" || return 1
	public_all=("${public_surface[@]}" "${shared_sources[@]}")
	admin_all=("${admin_surface[@]}" "${shared_sources[@]}")

	for surface in public admin; do
		directory="$root/web/$surface/i18n"
		base="$directory/en.ftl"
		i18n_enumerate ftl locale_files "$directory " "$directory" || return 1
		actual_locales=$(
			for file in "${locale_files[@]}"; do
				printf '%s\n' "${file##*/}"
			done | sort
		)
		if [[ "$actual_locales" != "$expected_locales" ]]; then
			printf '%s\n' "$directory 必须且只能包含五种受支持语言：" >&2
			diff -u <(printf '%s\n' "$expected_locales") <(printf '%s\n' "$actual_locales") || true
			return 1
		fi

		for locale in ja ko zh-CN zh-TW; do
			candidate="$directory/$locale.ftl"
			if ! diff -u <(fluent_ids "$base") <(fluent_ids "$candidate"); then
				printf '%s\n' "$candidate 的消息键与 $base 不一致" >&2
				return 1
			fi
		done
	done

	i18n_enumerate ftl flat_files "译文" "$root/web/public/i18n" "$root/web/admin/i18n" || return 1
	dotted=$(rg -n '^[A-Za-z][A-Za-z0-9_-]*\.[A-Za-z0-9_.-]*[[:space:]]*=' "${flat_files[@]}") || dotted_status=$?
	if [[ $dotted_status -gt 1 ]]; then
		printf '%s\n' "i18n 译文枚举失败：无法读取平铺检查的译文清单" >&2
		return 1
	fi
	if [[ -n "$dotted" ]]; then
		printf '%s\n' "Fluent 消息 ID 不得包含点号：" >&2
		printf '%s\n' "$dotted" >&2
		return 1
	fi

	duplicates=$(
		for file in "${flat_files[@]}"; do
			repeated=$(fluent_ids "$file" | uniq -d)
			if [[ -n "$repeated" ]]; then
				while IFS= read -r key; do
					printf '%s: %s\n' "$file" "$key"
				done <<<"$repeated"
			fi
		done
	)
	if [[ -n "$duplicates" ]]; then
		printf '%s\n' "Fluent 消息 ID 不得重复：" >&2
		printf '%s\n' "$duplicates" >&2
		return 1
	fi

	# 三项源码检查读取同一批文件：先解析一次供各检查取用。预解析失败时不用缓存，由各检查
	# 自行解析并报告。local -x 同时屏蔽环境里继承的同名变量。
	local parse_cache status=0
	parse_cache=$(mktemp) || return 1
	local -x AUCTION_I18N_PARSE_CACHE=$parse_cache
	printf '%s\0' "${public_surface[@]}" "${admin_surface[@]}" "${shared_sources[@]}" |
		perl ci/checks/i18n-parse-cache.pl "$parse_cache" >/dev/null 2>&1 || AUCTION_I18N_PARSE_CACHE=

	# 缺键、未用键、变量一致与平铺子集五组检查互不依赖，并发运行（函数见 i18n_perl_check）。
	run_concurrently i18n_perl_check refs-public refs-public-shared refs-admin refs-admin-shared \
		unused-public unused-admin placeholders-public placeholders-admin flat-subset || status=1
	rm -f -- "$parse_cache"
	return "$status"
}

# MSRV 等于固定工具链：项目不为更旧的 Rust 保留兼容，升级工具链时 rust-version 一起提高。
# 两处漂移时，Clippy 会按旧 MSRV 屏蔽新写法的提示，文档里的版本也会失真。
check_rust_version() {
	local toolchain msrv manifest manifests failures=""
	toolchain=$(sed -n 's/^channel[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' rust-toolchain.toml)
	msrv=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^rust-version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml)
	if [[ -z "$toolchain" || -z "$msrv" ]]; then
		printf '%s\n' "无法读取 rust-toolchain.toml 的 channel 或 Cargo.toml 的 workspace.package.rust-version" >&2
		return 1
	fi
	if [[ "$toolchain" != "$msrv" ]]; then
		failures+="Cargo.toml 的 rust-version（$msrv）与 rust-toolchain.toml 的 channel（$toolchain）不一致"$'\n'
	fi
	# 进程替换会丢掉退出码，清单读不到时逐包检查会被静默跳过。
	if ! manifests=$(git ls-files 'apps/*/Cargo.toml' 'crates/*/Cargo.toml') || [[ -z "$manifests" ]]; then
		printf '%s\n' "无法枚举工作区包的 Cargo.toml" >&2
		return 1
	fi
	while IFS= read -r manifest; do
		grep -qxF 'rust-version.workspace = true' "$manifest" ||
			failures+="$manifest 未继承工作区的 rust-version"$'\n'
	done <<<"$manifests"
	if [[ -n "$failures" ]]; then
		printf '%s\n' "MSRV 必须等于固定的工具链版本：" >&2
		printf '%s' "$failures" >&2
		return 1
	fi
}

# Axum 的 WebSocket 错误只能按同一 tungstenite 版本 downcast。服务二进制里出现第二个版本时，
# 编译、Clippy 与其它门禁都不会报错，但 v1 的 1009 close 契约会在运行期静默失效。
check_dependency_versions() {
	local versions
	if ! versions=$(cargo tree -p auction-server -e normal --locked --prefix none); then
		printf '%s\n' "无法解析 auction-server 的依赖图" >&2
		return 1
	fi
	versions=$(awk '$1 == "tungstenite" { print $2 }' <<<"$versions" | sort -u)
	if [[ -z "$versions" || $(wc -l <<<"$versions") -ne 1 ]]; then
		printf '%s\n' "auction-server 的传递依赖必须只包含一个 tungstenite 版本：" >&2
		printf '%s\n' "${versions:-<未找到>}" >&2
		return 1
	fi
}

# JS 依赖以 web/bun.lock 为准；审计需要联网读取公告库，离线或镜像不可达也必须失败，
# 不能在没有公告数据时把“没有输出”当作通过。
check_web_dependency_audit() {
	if ! command -v bun >/dev/null 2>&1; then
		printf '%s\n' "未找到 bun：请先安装 mise 工具，再运行 JS 依赖审计" >&2
		return 1
	fi
	if [[ ! -f web/bun.lock || ! -f web/package.json ]]; then
		printf '%s\n' "缺少 web/package.json 或 web/bun.lock，无法审计 JS 依赖" >&2
		return 1
	fi
	if ! (cd web && bun audit); then
		printf '%s\n' "JS 依赖审计未通过：bun audit 发现已知漏洞或无法连接公告源（离线时按失败处理）" >&2
		return 1
	fi
}

check_source_ratchet() {
	rg --files --null apps/*/src crates/*/src -g '*.rs' -g '!**/tests/**' -g '!**/target/**' |
		perl ci/checks/source-ratchet.pl "$@"
}

# SQL 只在 auction-storage；每条 audit_records 写入须在执行语句内接入审计失败分类，口径见 audit-writes.pl。
check_audit_writes() {
	rg --files --null crates/auction-storage/src -g '*.rs' -g '!**/target/**' |
		perl ci/checks/audit-writes.pl
}

check_sql_clock() {
	rg --files --null crates/auction-storage/src -g '*.rs' |
		perl ci/checks/sql-clock.pl
}

# Web 样式的层归属、断点允许集与层级/圆角/字重/颜色字面量，口径见 web-css.pl。
check_web_css() {
	rg --files --null web -g '*.css' |
		perl ci/checks/web-css.pl
}

# 生产 SQL 所需的运行账号权限对照 ci/checks/runtime-privileges.manifest，口径见 runtime-grants.pl。
check_runtime_grants() {
	rg --files --null crates/auction-storage/src -g '*.rs' |
		perl ci/checks/runtime-grants.pl ci/checks/runtime-privileges.manifest ci/checks/runtime-grants.allow
}

# 每个数据库用例都须被 mise run test-db 的分片选中，口径见 db-test-selection.pl。
check_db_test_selection() {
	# 脚本是 mise.toml 中 test-db 过滤约定的镜像：约定的字面量变了先在这里失败，提示同步。
	local filter
	# shellcheck disable=SC2016 # 核对的是 mise.toml 里的 shell 原文，不能展开。
	for filter in '"${suite[@]}" postgres_ ;;' '"${suite[@]}" consignment::' \
		'"${suite[@]}" postgres_ --skip consignment:: ;;' '--test postgres_audit -- postgres_'; do
		if ! grep -Fq -- "$filter" mise.toml; then
			printf '%s\n' "数据库用例选择门禁：mise.toml 的 test-db 任务不再包含过滤 $filter" \
				"请同步 ci/checks/db-test-selection.pl、本函数与 ci/checks/README.md。" >&2
			return 1
		fi
	done
	rg --files --null crates/auction-storage/tests -g '*.rs' |
		perl ci/checks/db-test-selection.pl
}

# 导入按 std → 外部 crate → 本 crate 三组排列，模块级私有 use 只出现在模块开头的导入区；稳定版
# rustfmt 只排序不分组，口径见 import-groups.pl。
check_import_groups() {
	rg --files --null apps crates -g '*.rs' -g '!**/target/**' | perl ci/checks/import-groups.pl
}

# 每个非测试源码文件以 //! 说明模块职责；测试文件由被测模块说明，不重复要求。
check_module_docs() {
	local missing
	missing=$(rg --files --null apps/*/src crates/*/src -g '*.rs' \
		-g '!**/tests/**' -g '!**/tests.rs' -g '!**/*_tests.rs' |
		xargs -0 awk 'FNR == 1 { if ($0 !~ /^\/\/!/) print FILENAME; nextfile }' | sort)
	if [[ -n "$missing" ]]; then
		printf '%s\n' "源码文件必须以 //! 模块说明开头：" >&2
		printf '%s\n' "$missing" >&2
		return 1
	fi
}

# Admin 页面不能依赖后端 crate，只能镜像应用层的热字段闭集；两张表必须逐项同序，
# 否则参数页会把需要重启的字段标成“立即生效”，或反过来。
check_hot_fields() {
	perl ci/checks/hot-fields.pl
}

# src 的 #[path] 由计数棘轮（all:#[path]，基线 0）覆盖；tests 不在棘轮范围内，这里单独兜底。
check_test_module_paths() {
	local failures="" file
	while IFS= read -r -d '' file; do
		if grep -HnE '#!?\[path[[:space:]]*=' "$file"; then
			failures=1
		elif [[ $? -gt 1 ]]; then
			printf '%s\n' "无法读取 $file" >&2
			return 1
		fi
	done < <(find apps crates -path '*/tests/*.rs' -print0)
	if [[ -n "$failures" ]]; then
		printf '%s\n' "测试树不得用 #[path] 重排模块；请把文件放到自然目录层级。" >&2
		return 1
	fi
}

# 历史计划台账已删除；仓库文件（含 .github/ 与 docs/）不得再引用其工作项编号或决策编号。
# rg 遵循 .gitignore 并跳过二进制文件；已发布迁移 SQL 逐字节不可改，锁文件由工具生成，
# 测试夹具是外部语料，均不扫描。W11.4 是迁移演练回执的协议固定值（模板、校验与文档一致），
# 只豁免这一个编号本身，同一行的其他编号照常报错。
# 台账的切片与决策措辞（本切片、按决策）同样不得留在 Rust 源码与 Markdown 文档中；ci/README.md
# 列出词表本身，按文件豁免。“本批”在源码中另有运行期批次含义，不列入。
check_work_item_ids() {
	local failed=0 hits phrases
	# 显式传入 `.`，避免 rg 在非终端环境改读标准输入。
	rg_scan hits "工作项编号扫描失败" --hidden --only-matching --line-number --with-filename \
		-g '!.git' -g '!**/target/**' -g '!migrations/postgres/*.sql' -g '!Cargo.lock' \
		-g '!mise.lock' -g '!**/tests/fixtures/**' -g '!**/tests/assets-fixture/**' \
		-e '(?-u:\b)W(?:[0-9]+\.)+[0-9]+(?-u:\b)' -e '决策 ?[0-9]+' -e 'D-W[0-9]' -- . || return 1
	hits=$(grep -v ':W11\.4$' <<<"$hits" || true)
	if [[ -n "$hits" ]]; then
		printf '%s\n' "不得引用已删除计划台账的工作项或决策编号（文件:行:编号）：" >&2
		printf '%s\n' "$hits" >&2
		failed=1
	fi

	rg_scan phrases "计划措辞扫描失败" --hidden --only-matching --line-number --with-filename --type rust --type md \
		-g '!.git' -g '!**/target/**' -g '!**/tests/fixtures/**' -g '!**/tests/assets-fixture/**' \
		-g '!ci/README.md' -e '本切片' -e '按决策' -- . || return 1
	if [[ -n "$phrases" ]]; then
		printf '%s\n' "源码与文档不得沿用已删除计划台账的切片或决策措辞（文件:行:措辞）：" >&2
		printf '%s\n' "$phrases" >&2
		failed=1
	fi
	return "$failed"
}

check_markdown_links() {
	rg --files --hidden --null -g '*.[mM][dD]' -g '!.git' -g '!**/target/**' |
		perl ci/checks/markdown-links.pl
}

check_port_coverage() {
	perl ci/checks/port-coverage.pl "$@"
}

check_migration_compatibility() {
	local files=()
	mapfile -d '' -t files < <(
		find migrations/postgres -mindepth 1 ! \( -path 'migrations/postgres/README.md' -type f \) -print0 |
			LC_ALL=C sort -z
	)
	perl ci/checks/migration-compatibility.pl "${files[@]}"
}

check_published_migrations() {
	bash ci/checks/published-migrations.sh
}

# web/ 的静态检查。依赖必须已由 mise run web-prepare 安装；门禁自身不安装依赖、不联网。
# 工具必须是普通可执行文件，避免同名目录让 -x 误判为已安装。
check_web() {
	local tool
	if [[ ! -d web/node_modules ]]; then
		printf '%s\n' "web/ 依赖未安装：先运行 mise run web-prepare" >&2
		return 1
	fi
	for tool in web/node_modules/.bin/tsc web/node_modules/.bin/biome; do
		if [[ ! -f "$tool" || ! -x "$tool" ]]; then
			printf '%s\n' "web/ 依赖不完整：缺少 ${tool#web/}，先运行 mise run web-prepare" >&2
			return 1
		fi
	done
	# 六个 tsc 工程、Biome 与包边界检查互不依赖，并发运行；`typecheck` 脚本串行版仍供手工使用。
	run_concurrently check_web_step typecheck:contracts typecheck:shared typecheck:public \
		typecheck:admin typecheck:tooling typecheck:test lint boundaries
}

# check_web 的单个并发步骤：`typecheck:*` 与 `lint` 是 web/package.json 脚本，boundaries 是包边界检查。
check_web_step() {
	local boundary_status=0
	if [[ $1 != boundaries ]]; then
		( cd web && bun run "$1" )
		return
	fi
	bun --no-install web/tooling/check-boundaries.ts "$PWD" || boundary_status=$?
	if [[ $boundary_status -eq 1 ]]; then
		printf '%s\n' "Web 包边界检查发现越界导入。" >&2
	elif [[ $boundary_status -eq 2 ]]; then
		printf '%s\n' "Web 包边界检查无法完成：工具、配置、依赖或解析器失败。" >&2
	fi
	return "$boundary_status"
}

# 互不依赖的检查并发执行：对每个参数在子 shell 里调用一次 $1，两路输出各自写入临时文件，按传入
# 顺序回放到原来的流，任一失败则整体失败。失败项不中止其余各项，一次运行报出全部失败。
run_concurrently() {
	local runner=$1 failed=0 index item output
	local -a pids=()
	shift
	output=$(mktemp -d)
	for item in "$@"; do
		("$runner" "$item") >"$output/${#pids[@]}.out" 2>"$output/${#pids[@]}.err" &
		pids+=("$!")
	done
	for index in "${!pids[@]}"; do
		wait "${pids[index]}" || failed=1
		cat "$output/$index.out"
		cat "$output/$index.err" >&2
	done
	rm -rf -- "$output"
	return "$failed"
}

run_gate_self_test() {
	local status=0
	printf '运行门禁自测：%s\n' "$1"
	bash "$1" || status=$?
	if ((status != 0)); then
		printf '门禁自测失败：%s（退出码 %s）\n' "$1" "$status" >&2
	fi
	return "$status"
}

run_gate_self_tests() (
	# 发布入口自测自行构造 tag、分支和本地场景。
	unset GITHUB_ACTIONS GITHUB_REF_TYPE
	# 各项自测只在自己的临时目录里写文件，互不依赖。
	run_concurrently run_gate_self_test ci/checks/*-test.sh
)

# 本地 mise 任务与 CI 共用命令定义，避免编译参数在两处漂移。
run_checks() {
	local check
	for check in "$@"; do
		case "$check" in
		layout) check_layout ;;
		module-docs) check_module_docs ;;
		hot-fields) check_hot_fields ;;
		config) check_config_examples ;;
		systemd-templates) check_systemd_templates ;;
		i18n) check_i18n ;;
		equipment-contract) bash ci/checks/equipment-contract.sh ;;
		ratchet) check_source_ratchet ;;
		ratchet-counts) check_source_ratchet --counts ;;
		ratchet-functions) check_source_ratchet --long-functions ;;
		audit-writes) check_audit_writes ;;
		sql-clock) check_sql_clock ;;
		web-css) check_web_css ;;
		runtime-grants) check_runtime_grants ;;
		db-test-selection) check_db_test_selection ;;
		import-groups) check_import_groups ;;
		test-module-paths) check_test_module_paths ;;
		work-item-ids) check_work_item_ids ;;
		markdown-links) check_markdown_links ;;
		port-coverage) check_port_coverage --uncovered ;;
		migration-compatibility) check_migration_compatibility ;;
		published-migrations) check_published_migrations ;;
		web) check_web ;;
		gate-self-test) run_gate_self_tests ;;
		dependency-versions) check_dependency_versions ;;
		repository) check_repository_contracts ;;
		rust-version) check_rust_version ;;
		public-redaction) check_public_redaction ;;
		fmt) cargo fmt --all -- --check ;;
		check) cargo check --locked --workspace --all-targets ;;
		lint)
			cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
			;;
		rustdoc)
			# 文档注释里的符号链接、HTML 标签与代码块属性须能被 rustdoc 解析；失效链接是过期注释的信号。
			RUSTDOCFLAGS="-D rustdoc::all" cargo doc --locked --workspace --no-deps --document-private-items --all-features
			;;
		dependency-audit) bash ci/checks/dependency-audit.sh Cargo.lock ;;
		web-dependency-audit) check_web_dependency_audit ;;
		release-dependency-audit) bash ci/checks/release-dependency-audit.sh ;;
		dependency-unused) cargo machete ;;
		all) run_concurrently run_checks repository rust-version public-redaction layout import-groups module-docs hot-fields config systemd-templates i18n equipment-contract ratchet audit-writes sql-clock web-css runtime-grants db-test-selection test-module-paths work-item-ids markdown-links migration-compatibility published-migrations ;;
		*)
			printf '未知静态检查：%s\n' "$check" >&2
			return 2
			;;
		esac
	done
}

# 无参数仍只执行策略门禁；允许 CI 一次选择多项，不隐式运行测试。
if [[ $# -eq 0 ]]; then set -- all; fi

# 一次选择多项时，占用 target 目录锁的 cargo 门禁（check、lint、rustdoc、dependency-versions）保持原顺序
# 串行并实时输出；其余互不依赖的门禁（策略、fmt、web）与之并发，结束后回放输出。门禁集合与口径不变。
run_selected_checks() {
	local gate output pid status=0 other_status=0
	local -a cargo_gates=() other_gates=()
	for gate in "$@"; do
		case "$gate" in
		check | lint | rustdoc | dependency-versions) cargo_gates+=("$gate") ;;
		*) other_gates+=("$gate") ;;
		esac
	done
	if [[ ${#cargo_gates[@]} -eq 0 || ${#other_gates[@]} -eq 0 ]]; then
		run_checks "$@"
		return
	fi
	output=$(mktemp -d)
	run_concurrently run_checks "${other_gates[@]}" >"$output/out" 2>"$output/err" &
	pid=$!
	# `||` 上下文会关闭 errexit，一次传多项时只剩最后一项的状态；逐项调用才不吞掉前面的失败。
	for gate in "${cargo_gates[@]}"; do
		run_checks "$gate" || status=1
	done
	wait "$pid" || other_status=1
	cat "$output/out"
	cat "$output/err" >&2
	rm -rf -- "$output"
	return $((status | other_status))
}
run_selected_checks "$@"

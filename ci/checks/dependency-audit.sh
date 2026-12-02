#!/usr/bin/env bash
# 用 cargo audit 审计指定的 Cargo.lock：警告即失败，已核实的例外逐条以 --ignore 传入。
# 例外登记在 ci/checks/dependency-audit.ignore（每行一个 RUSTSEC 编号，# 为注释）；格式不符即失败关闭。
# 用法：ci/checks/dependency-audit.sh <Cargo.lock>

set -euo pipefail

if (($# != 1)); then
	printf '用法：%s <Cargo.lock>\n' "$0" >&2
	exit 2
fi

# 调用方可能从任意目录传入相对路径；先固定为绝对路径，再切到仓库根，锁文件和例外清单
# 都不再依赖调用方的 cwd。`-e` 让拼错或缺失的锁文件在这里就带着路径失败，而不是变成
# cargo audit 的一条含糊错误。
lockfile=$(realpath -e -- "$1") || {
	printf '无法解析 Cargo.lock 路径（文件不存在？）：%s\n' "$1" >&2
	exit 2
}
script_directory=$(dirname -- "$(realpath -- "${BASH_SOURCE[0]}")")
cd -- "$script_directory/../.." || exit 2
exceptions="$script_directory/dependency-audit.ignore"
# 例外清单缺失（删名、部分检出）时也要失败关闭并说明是哪个文件，而不是让 bash 的重定向
# 报一句没有上下文的 No such file or directory。
if [[ ! -r "$exceptions" ]]; then
	printf '依赖审计例外清单缺失或不可读：%s\n' "$exceptions" >&2
	exit 1
fi

arguments=(--file "$lockfile" --deny warnings)
while IFS= read -r line || [[ -n "$line" ]]; do
	# 例外清单由人维护、也可能在 Windows 上编辑：先去掉行尾 CR 与首尾空白，
	# 空行/纯空白行与注释照旧跳过，只有真正的非空条目仍按编号格式失败关闭。
	line=${line%$'\r'}
	line=${line#"${line%%[![:space:]]*}"}
	line=${line%"${line##*[![:space:]]}"}
	[[ -z "$line" || "$line" == \#* ]] && continue
	if [[ ! "$line" =~ ^RUSTSEC-[0-9]{4}-[0-9]{4}$ ]]; then
		printf '依赖审计例外格式无效：%s\n' "$line" >&2
		exit 1
	fi
	arguments+=(--ignore "$line")
done <"$exceptions"

cargo audit "${arguments[@]}"

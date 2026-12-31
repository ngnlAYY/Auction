#!/usr/bin/env bash
# 已发布迁移不可变：任何发布 tag（v<版本>）中存在的 migrations/postgres/*.up.sql
# 都必须在当前工作树中逐字节保持不变。迁移只允许追加新文件，不允许修改或删除
# 已经随发布 tag 交付的文件。检查不联网、不执行 SQL，只比较 Git 对象与工作树。

set -euo pipefail
cd "$(dirname "$0")/../.."

workdir=$(mktemp -d)
trap 'rm -rf -- "$workdir"' EXIT

if [[ $(git rev-parse --is-shallow-repository 2>/dev/null || printf 'unknown') != false ]]; then
	printf '%s\n' '已发布迁移检查需要完整 Git 历史与 tag；请先 git fetch --tags --unshallow。' >&2
	exit 1
fi

# 只把 v<数字> 开头的 tag 视为发布版本；其他 tag（如临时标记）不定义已发布迁移集合。
# 读完整 refname 再显式去掉 refs/tags/：%(refname:short) 在同名分支/tag 存在时会返回
# tags/v1.4.0，看起来不以 v 开头，发布 tag 会被静默漏掉而失去保护。
tag_list=$(git for-each-ref --format='%(refname)' refs/tags) || {
	printf '%s\n' '无法枚举 Git tag；已发布迁移检查不能跳过。' >&2
	exit 1
}
mapfile -t release_tags < <(
	printf '%s\n' "$tag_list" | sed 's|^refs/tags/||' |
		grep -E '^v[0-9]' | LC_ALL=C sort || true
)
failures=0
# 迁移目录只允许顶层 *.up.sql（与 README.md），拒绝 .sql/.down.sql 等会被 sqlx::migrate! 纳入的非规范条目。
shopt -s nullglob dotglob
for path in migrations/postgres/*; do
	base=${path##*/}
	if [[ $base == README.md && -f $path && ! -L $path ]]; then
		continue
	fi
	if [[ ! -f $path || -L $path || $path != *.up.sql ]]; then
		printf '迁移目录只允许 *.up.sql（与 README.md），发现非法条目：%s\n' "$path" >&2
		failures=1
	# SQLx 按前导数字解析版本；名称必须是六位编号，否则会绕过下面的顺序比较。
	# 放在本循环里：尚无发布 tag 时同样生效，点文件也不会漏掉。
	elif [[ ! $base =~ ^[0-9]{6}_ ]]; then
		printf '迁移文件名必须是六位编号：%s\n' "$path" >&2
		failures=1
	fi
done
shopt -u nullglob dotglob

if [[ ${#release_tags[@]} -eq 0 ]]; then
	if [[ $failures -ne 0 ]]; then
		exit 1
	fi
	printf '%s\n' '没有发布 tag（v<版本>）；仅有未发布的迁移，检查通过。'
	exit 0
fi

checked=0
# 已发布迁移的编号上界与路径集合：新增文件只能追加在最大编号之后。
max_published=0
declare -A published_paths=()
# 工作树文件在一次运行内不变：各 tag 比对同一路径时只计算一次对象名。
declare -A current_hashes=()
for tag in "${release_tags[@]}"; do
	if ! git rev-parse --verify --quiet "$tag^{commit}" >/dev/null; then
		printf '发布 tag 无法解析为提交：%s\n' "$tag" >&2
		failures=1
		continue
	fi
	listing="$workdir/ls-tree"
	if ! git ls-tree -r -z "$tag" -- migrations/postgres >"$listing"; then
		printf '%s: 无法读取发布 tag 的迁移目录（对象库损坏或抓取不完整）\n' "$tag" >&2
		failures=1
		continue
	fi
	# -z 用 NUL 分隔，路径不会被 C 风格引用；每条记录仍是 "<mode> <type> <object>\t<path>"。
	while IFS= read -r -d '' record; do
		metadata=${record%%$'\t'*}
		path=${record#*$'\t'}
		if [[ $path == "$record" ]]; then
			printf '%s: 无法解析发布 tag 的迁移清单\n' "$tag" >&2
			failures=1
			continue
		fi
		[[ -z $path || $path == migrations/postgres/README.md ]] && continue
		if [[ $path != migrations/postgres/*.up.sql || $path == migrations/postgres/*/* ]]; then
			printf '%s: 发布 tag 的迁移目录含非 *.up.sql 条目：%s\n' "$tag" "$path" >&2
			failures=1
			continue
		fi
		base=${path##*/}
		if [[ $base =~ ^([0-9]+)_ ]]; then
			version=$((10#${BASH_REMATCH[1]}))
			if ((version > max_published)); then max_published=$version; fi
		fi
		published_paths[$path]=1
		read -r mode type object <<<"$metadata"
		if [[ $type != blob || ($mode != 100644 && $mode != 100755) ]]; then
			printf '%s: 已发布迁移不是普通文件：%s（%s %s）\n' \
				"$tag" "$path" "$mode" "$type" >&2
			failures=1
			continue
		fi
		if [[ ! -e $path ]]; then
			printf '%s: 已发布迁移被删除：%s\n' "$tag" "$path" >&2
			failures=1
			continue
		fi
		if [[ ! -f $path || -L $path ]]; then
			printf '%s: 已发布迁移不再是普通文件：%s\n' "$tag" "$path" >&2
			failures=1
			continue
		fi
		[[ -n ${current_hashes[$path]-} ]] || current_hashes[$path]=$(git hash-object -- "$path")
		if [[ ${current_hashes[$path]} != "$object" ]]; then
			printf '%s: 已发布迁移被修改：%s\n' "$tag" "$path" >&2
			failures=1
			continue
		fi
		checked=$((checked + 1))
	done <"$listing"
done

# 新增迁移只能追加在已发布最大编号之后：编号不大于该值的文件必须已随某个发布 tag 交付。
# SQLx 按编号顺序应用尚未记录的迁移，插到历史中间的新文件会在已升级的库上晚于更高版本执行。
for path in migrations/postgres/*.up.sql; do
	[[ -f $path ]] || continue
	base=${path##*/}
	# 不合规的名称已在上面的目录遍历里判为失败。
	[[ $base =~ ^([0-9]{6})_ ]] || continue
	version=$((10#${BASH_REMATCH[1]}))
	if ((version <= max_published)) && [[ -z ${published_paths[$path]-} ]]; then
		printf '新增迁移编号 %06d 不大于已发布最大编号 %06d；只能追加更大的编号：%s\n' \
			"$version" "$max_published" "$path" >&2
		failures=1
	fi
done

if [[ $failures -ne 0 ]]; then
	printf '%s\n' '已发布迁移文件必须保持不变；新增迁移请追加新的六位编号文件。' >&2
	exit 1
fi

printf '已发布迁移检查通过：%d 个发布 tag，%d 个 tag 内迁移文件比对未变。\n' \
	"${#release_tags[@]}" "$checked"

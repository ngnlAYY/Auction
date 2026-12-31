#!/usr/bin/env bash
# 已发布迁移门禁自测：在临时 Git 仓库里用真实 tag 验证两件事——已发布文件逐字节不变，
# 新迁移只能追加在已发布最大编号之后（否则 SQLx 会在升级库上把它插到历史中间执行）。
# 全程离线，不读取本仓库的 tag，也不执行任何 SQL。
#
# 临时仓库与 git 调用都隔离用户/系统级配置：全局 tag.gpgSign、core.hooksPath、
# core.autocrlf、init.defaultObjectFormat 等会改变 fixture 基线或让 tag 尝试签名。

set -euo pipefail
cd "$(dirname "$0")/../.."

SELFTEST_LABEL='已发布迁移自测失败'
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh

# 所有 git 调用（包括被测脚本内部的）都只读隔离配置，不读用户/系统配置，也不允许交互提示。
git_isolated() {
	GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_TERMINAL_PROMPT=0 git "$@"
}

selftest_fixture
repo=$fixture/repo
mkdir -p "$repo/ci/checks" "$repo/migrations/postgres"
cp ci/checks/published-migrations.sh ci/checks/check.sh ci/checks/migration-compatibility.pl "$repo/ci/checks/"

git_isolated -C "$repo" init -q
git_isolated -C "$repo" config user.name 'fixture'
git_isolated -C "$repo" config user.email 'fixture@example.invalid'
printf 'published first\n' >"$repo/migrations/postgres/000001_first.up.sql"
printf 'published second\n' >"$repo/migrations/postgres/000002_second.up.sql"
git_isolated -C "$repo" add -A
git_isolated -C "$repo" commit -q -m 'initial'

run() {
	(cd "$repo" && GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_TERMINAL_PROMPT=0 \
		bash ci/checks/published-migrations.sh 2>&1)
}

# 首次发布前没有发布 tag：常态路径，必须通过并明确提示。
output=$(run) || fail "没有发布 tag 时应通过：$output"
[[ $output == *'没有发布 tag'* ]] || fail "无 tag 摘要不符：$output"

# 尚无发布 tag 时编号格式同样强制，点文件也不例外。
for illegal in 3_nopad.up.sql .000003_hidden.up.sql; do
	printf 'nopad\n' >"$repo/migrations/postgres/$illegal"
	if output=$(run); then fail "无 tag 时非六位编号应失败：$illegal"; fi
	[[ $output == *'迁移文件名必须是六位编号'* ]] || fail "无 tag 时编号拒绝缺少诊断：$output"
	rm -f "$repo/migrations/postgres/$illegal"
done

git_isolated -C "$repo" tag v0.1.0
# 非 v<数字> 形式的 tag 必须被忽略，也不计入发布 tag 摘要。
git_isolated -C "$repo" tag nightly-1
git_isolated -C "$repo" tag latest

# 基线：已发布文件未改动时通过。
output=$(run) || fail "未改动时应通过：$output"
[[ $output == *'检查通过'* ]] || fail "通过时缺少摘要：$output"
[[ $output == *'1 个发布 tag'* ]] || fail "非 v<数字> tag 不应计入发布 tag：$output"

# 已发布文件被改写、删除：都必须失败。
printf 'rewritten\n' >>"$repo/migrations/postgres/000001_first.up.sql"
if output=$(run); then fail '改写已发布迁移应失败'; fi
[[ $output == *'已发布迁移被修改'* ]] || fail "改写拒绝缺少诊断：$output"
git_isolated -C "$repo" checkout -q -- migrations/postgres/000001_first.up.sql
rm -f "$repo/migrations/postgres/000002_second.up.sql"
if output=$(run); then fail '删除已发布迁移应失败'; fi
[[ $output == *'已发布迁移被删除'* ]] || fail "删除拒绝缺少诊断：$output"
git_isolated -C "$repo" checkout -q -- migrations/postgres/000002_second.up.sql

# 追加更大编号：通过。
printf 'appended\n' >"$repo/migrations/postgres/000003_third.up.sql"
output=$(run) || fail "追加更大编号应通过：$output"

# 新增文件插到已发布最大编号之前（含使用同一编号的不同文件名）：失败并点名新规则。
printf 'inserted\n' >"$repo/migrations/postgres/000002_other.up.sql"
if output=$(run); then fail '新增编号不大于已发布最大编号应失败'; fi
[[ $output == *'只能追加更大的编号'* ]] || fail "顺序拒绝缺少诊断：$output"
rm -f "$repo/migrations/postgres/000002_other.up.sql"

# 严格小于最大编号的新文件同样拒绝：不能只拦“等于最大编号”。
printf 'inserted\n' >"$repo/migrations/postgres/000001_extra.up.sql"
if output=$(run); then fail '新增编号小于已发布最大编号应失败'; fi
[[ $output == *'只能追加更大的编号'* ]] || fail "低编号顺序拒绝缺少诊断：$output"
rm -f "$repo/migrations/postgres/000001_extra.up.sql"

# 编号格式不是六位：必须失败并点名文件名规则（正是防止绕过编号比较的关键防线）。
printf 'seven\n' >"$repo/migrations/postgres/0000003_seven.up.sql"
if output=$(run); then fail '七位编号应失败'; fi
[[ $output == *'迁移文件名必须是六位编号'* ]] || fail "七位编号拒绝缺少诊断：$output"
rm -f "$repo/migrations/postgres/0000003_seven.up.sql"

printf 'nopad\n' >"$repo/migrations/postgres/3_nopad.up.sql"
if output=$(run); then fail '未补零编号应失败'; fi
[[ $output == *'迁移文件名必须是六位编号'* ]] || fail "未补零编号拒绝缺少诊断：$output"
rm -f "$repo/migrations/postgres/3_nopad.up.sql"

# 删除新迁移后恢复通过，确认前面的拒绝没有留下失败状态。
output=$(run) || fail "删除越序文件后应恢复通过：$output"

# 第二个发布 tag：门禁必须检查全部 tag（旧 tag 的文件仍受保护），并跨 tag 取最大已发布编号。
git_isolated -C "$repo" add -A
git_isolated -C "$repo" commit -q -m 'v0.2.0'
git_isolated -C "$repo" tag v0.2.0
output=$(run) || fail "增加第二个发布 tag 后应通过：$output"
[[ $output == *'2 个发布 tag'* ]] || fail "多 tag 摘要不符：$output"
printf 'rewritten\n' >>"$repo/migrations/postgres/000001_first.up.sql"
if output=$(run); then fail '较早 tag 的已发布迁移改写应失败'; fi
[[ $output == *'已发布迁移被修改'* ]] || fail "较早 tag 改写拒绝缺少诊断：$output"
git_isolated -C "$repo" checkout -q -- migrations/postgres/000001_first.up.sql

# 跨 tag 取最大已发布编号：v0.2.0 已含 000003，此后新增同编号文件必须被拒；只按“首个 tag”
# 或只按已提交文件计算上界时，这里会错误通过。
printf 'other\n' >"$repo/migrations/postgres/000003_other.up.sql"
if output=$(run); then fail '第二个 tag 之后新增同编号文件应失败'; fi
[[ $output == *'只能追加更大的编号'* ]] || fail "跨 tag 最大编号拒绝缺少诊断：$output"
rm -f "$repo/migrations/postgres/000003_other.up.sql"

# annotated tag 同样参与保护：实际发布流程打的是 annotated tag。
git_isolated -C "$repo" commit -q --allow-empty -m 'v0.3.0'
git_isolated -C "$repo" tag -a v0.3.0 -m 'v0.3.0'
output=$(run) || fail "annotated tag 应通过：$output"
[[ $output == *'3 个发布 tag'* ]] || fail "annotated tag 摘要不符：$output"
printf 'rewritten\n' >>"$repo/migrations/postgres/000002_second.up.sql"
if output=$(run); then fail 'annotated tag 的已发布迁移改写应失败'; fi
[[ $output == *'已发布迁移被修改'* ]] || fail "annotated tag 改写拒绝缺少诊断：$output"
git_isolated -C "$repo" checkout -q -- migrations/postgres/000002_second.up.sql

# 迁移目录正反例：允许 README.md 与 *.up.sql，拒绝 .sql/.down.sql 与子目录（含 check.sh migration-compatibility）。
printf '# migrations\n' >"$repo/migrations/postgres/README.md"
output=$(run) || fail "包含 README.md 时应通过：$output"
output=$( (cd "$repo" && bash ci/checks/check.sh migration-compatibility 2>&1) ) ||
	fail "包含 README.md 时 migration-compatibility 应通过：$output"

for illegal in \
	"$repo/migrations/postgres/000004_plain.sql" \
	"$repo/migrations/postgres/000004_plain.down.sql"; do
	printf 'SELECT 1;\n' >"$illegal"
	if output=$(run); then fail "非法迁移文件 $illegal 应被 published-migrations 拒绝"; fi
	[[ $output == *'迁移目录只允许 *.up.sql'* ]] || fail "非法迁移文件缺少诊断：$output"
	if output=$( (cd "$repo" && bash ci/checks/check.sh migration-compatibility 2>&1) ); then
		fail "非法迁移文件 $illegal 应被 migration-compatibility 拒绝"
	fi
	[[ $output == *'迁移文件名不符合 NNNNNN_<snake_case>.up.sql'* ]] ||
		fail "migration-compatibility 非法文件缺少诊断：$output"
	rm -f "$illegal"
done

mkdir -p "$repo/migrations/postgres/nested"
printf 'SELECT 1;\n' >"$repo/migrations/postgres/nested/000004_nested.up.sql"
if output=$(run); then fail '迁移子目录应被 published-migrations 拒绝'; fi
[[ $output == *'迁移目录只允许 *.up.sql'* ]] || fail "迁移子目录缺少诊断：$output"
if output=$( (cd "$repo" && bash ci/checks/check.sh migration-compatibility 2>&1) ); then
	fail '迁移子目录应被 migration-compatibility 拒绝'
fi
rm -rf "$repo/migrations/postgres/nested"

# 浅克隆守卫：缺失历史不能被当成“没有发布 tag”而通过。
shallow=$fixture/shallow
git_isolated clone -q --depth=1 "file://$repo" "$shallow" || fail '无法构造浅克隆'
if output=$( (cd "$shallow" && GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null \
	GIT_TERMINAL_PROMPT=0 bash ci/checks/published-migrations.sh 2>&1) ); then
	fail '浅克隆应失败'
fi
[[ $output == *'完整 Git 历史'* ]] || fail "浅克隆缺少诊断：$output"

printf '已发布迁移门禁自测通过\n'

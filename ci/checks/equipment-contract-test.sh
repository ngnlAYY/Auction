#!/usr/bin/env bash

# 用临时工作树验证装备诊断闭集门禁核对 TypeScript 的 Admin 实现。
set -euo pipefail
cd "$(dirname "$0")/../.."

SELFTEST_LABEL='equipment-contract 自测失败'
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh

# 变异必须是可验证的：源码布局变化时 sed 会静默写出未修改的文件，用例随后在正确门禁上
# 误报失败。用目标文本的出现次数变化确认 sed 真的命中。
sed_applied() {
	local file=$1 pattern=$2 label=$3
	shift 3
	local before after
	before=$(grep -c -F -- "$pattern" "$file" || true)
	sed -i "$@" "$file"
	after=$(grep -c -F -- "$pattern" "$file" || true)
	[[ "$before" != "$after" ]] ||
		fail "$label：sed 变异未生效（$file 中 '$pattern' 计数仍为 $before）"
}

selftest_fixture

mkdir -p "$fixture/ci/checks" "$fixture/migrations/postgres" \
	"$fixture/crates/auction-application/src/ports/mail/equipment_diagnostics" \
	"$fixture/web/admin/src/api" "$fixture/web/admin/src/surface/mail" "$fixture/web/admin/i18n"
cp ci/checks/equipment-contract.sh "$fixture/ci/checks/equipment-contract.sh"
cp crates/auction-application/src/ports/mail/equipment_diagnostics/reason.rs \
	"$fixture/crates/auction-application/src/ports/mail/equipment_diagnostics/reason.rs"
cp migrations/postgres/*.up.sql "$fixture/migrations/postgres/"
cp web/admin/i18n/*.ftl "$fixture/web/admin/i18n/"
cp web/admin/src/api/mail-response.ts "$fixture/web/admin/src/api/mail-response.ts"
cp web/admin/src/surface/mail/messages.ts "$fixture/web/admin/src/surface/mail/messages.ts"

bash "$fixture/ci/checks/equipment-contract.sh" || fail '镜像一致的正例应通过'

check_decoder_comments() {
	local source=$1 label=$2 block_comment=$3
	local decoder="$fixture/$source" diagnostic
	local reason_line='^[[:space:]]*(\||detailCode ===) "equipment_quality_unknown"'
	sed_applied "$decoder" '// "equipment_quality_unknown"' "$label 注释里的已有原因" \
		-e '/"equipment_name_invalid"/s|$| // "equipment_quality_unknown"|' \
		-e "/\"equipment_kind_unknown\"/s|$| $block_comment|"
	bash "$fixture/ci/checks/equipment-contract.sh" ||
		fail "$label 解码器在注释中提及已有原因时应通过"

	grep -Eq "$reason_line" "$decoder" || fail "$label 解码器夹具缺少可删除的原因行"
	sed -i -E "/$reason_line/d" "$decoder"
	if grep -Eq "$reason_line" "$decoder"; then
		fail "$label 解码器删除原因未生效"
	fi
	if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
		fail "$label 解码器只在行尾注释中保留缺失原因时应失败"
	fi
	[[ "$diagnostic" == *"$label 诊断原因 与装备来源原因枚举不一致"* ]] ||
		fail "$label 解码器缺项时缺少明确诊断：$diagnostic"
	cp "$source" "$decoder"
}

check_decoder_comments web/admin/src/api/mail-response.ts 'TypeScript Admin' \
	'/* "equipment_kind_unknown" */'

sed_applied "$fixture/web/admin/src/api/mail-response.ts" \
	'detailCode === "equipment_canonical_mismatch"' 'TypeScript 解码器缺少原因' \
	'/detailCode === "equipment_canonical_mismatch"/d'
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail 'TypeScript 解码器缺少原因时应失败'
fi
[[ "$diagnostic" == *'TypeScript Admin 诊断原因'* ]] ||
	fail "TypeScript 解码器漂移缺少明确诊断：$diagnostic"

cp web/admin/src/api/mail-response.ts "$fixture/web/admin/src/api/mail-response.ts"
sed_applied "$fixture/web/admin/src/surface/mail/messages.ts" \
	'case "equipment_canonical_mismatch":' 'TypeScript 文案缺少原因' \
	'/case "equipment_canonical_mismatch":/,+1d'
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail 'TypeScript 文案缺少原因时应失败'
fi
[[ "$diagnostic" == *'TypeScript Admin 诊断说明'* ]] ||
	fail "TypeScript 文案漂移缺少明确诊断：$diagnostic"

cp web/admin/src/surface/mail/messages.ts "$fixture/web/admin/src/surface/mail/messages.ts"
# 该 sed 是真正的互换（两个键各出现一次，行号互换），计数不变，所以用相邻行内容证明生效。
swap_file="$fixture/web/admin/src/surface/mail/messages.ts"
swap_before=$(grep -A1 -F 'case "equipment_attributes_invalid":' "$swap_file")
sed -i 's/admin-mail-detail-source-attributes-invalid/admin-mail-detail-source-canonical-mismatch/; t; s/admin-mail-detail-source-canonical-mismatch/admin-mail-detail-source-attributes-invalid/' \
	"$swap_file"
swap_after=$(grep -A1 -F 'case "equipment_attributes_invalid":' "$swap_file")
[[ "$swap_before" != "$swap_after" && "$swap_after" == *'admin-mail-detail-source-canonical-mismatch'* ]] ||
	fail 'TypeScript 两个原因的译文键互换：sed 变异未生效'
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail 'TypeScript 两个原因的译文键互换时应失败'
fi
[[ "$diagnostic" == *'equipment_attributes_invalid 应为 admin-mail-detail-source-attributes-invalid，实际为 admin-mail-detail-source-canonical-mismatch'* ]] ||
	fail "TypeScript 译文键互换缺少明确诊断：$diagnostic"

cp web/admin/src/surface/mail/messages.ts "$fixture/web/admin/src/surface/mail/messages.ts"
sed_applied "$fixture/web/admin/i18n/en.ftl" \
	'admin-mail-detail-source-canonical-mismatch' 'en 缺少译文' \
	'/^admin-mail-detail-source-canonical-mismatch =/d'
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail '译文缺失时应失败'
fi
[[ "$diagnostic" == *'en 缺少诊断译文 admin-mail-detail-source-canonical-mismatch'* ]] ||
	fail "译文缺失缺少明确诊断：$diagnostic"
cp web/admin/i18n/en.ftl "$fixture/web/admin/i18n/en.ftl"

# 其余闭集分支：每条变异都必须命中并让门禁在对应分支失败，否则删除/改名一个分支后
# 自测仍会绿。
reason=crates/auction-application/src/ports/mail/equipment_diagnostics/reason.rs
reason_fixture=$fixture/$reason

sed_applied "$reason_fixture" '    UnknownKind,' '原因枚举缺项' '/^    UnknownKind,$/d'
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail '原因枚举缺项应失败'
fi
[[ "$diagnostic" == *'原因枚举'* ]] || fail "原因枚举缺项缺少明确诊断：$diagnostic"
cp "$reason" "$reason_fixture"

sed_applied "$reason_fixture" 'Self::UnknownKind,' '原因反向映射缺项' \
	'/^[[:space:]]*Self::UnknownKind,$/d'
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail '原因反向映射缺项应失败'
fi
[[ "$diagnostic" == *'原因反向映射'* ]] || fail "原因反向映射缺项缺少明确诊断：$diagnostic"
cp "$reason" "$reason_fixture"

sed_applied "$reason_fixture" '    UnknownKind,' '原因枚举重复' '/^    UnknownKind,$/p'
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail '原因枚举重复项应失败'
fi
[[ "$diagnostic" == *'含重复项'* ]] || fail "原因枚举重复缺少明确诊断：$diagnostic"
cp "$reason" "$reason_fixture"

ja=web/admin/i18n/ja.ftl
sed_applied "$fixture/$ja" 'admin-mail-detail-source-canonical-mismatch' '日语缺少译文' \
	'/^admin-mail-detail-source-canonical-mismatch =/d'
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail '日语缺少译文应失败'
fi
[[ "$diagnostic" == *'ja 缺少诊断译文 admin-mail-detail-source-canonical-mismatch'* ]] ||
	fail "日语缺少译文缺少明确诊断：$diagnostic"
cp "$ja" "$fixture/$ja"

sql=migrations/postgres/000056_equipment_source_diagnostic_codes.up.sql
sed_applied "$fixture/$sql" "'equipment_canonical_mismatch'" '数据库诊断原因缺项' \
	"s/'equipment_canonical_mismatch'/'equipment_canonical_removed'/"
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail '数据库诊断原因缺项应失败'
fi
[[ "$diagnostic" == *'数据库诊断原因'* ]] || fail "数据库诊断原因缺项缺少明确诊断：$diagnostic"
cp "$sql" "$fixture/$sql"

# 迁移目录正反例：允许 README.md，拒绝 .sql/.down.sql 与子目录绕过 *.up.sql 扫描。
printf '# migrations\n' >"$fixture/migrations/postgres/README.md"
bash "$fixture/ci/checks/equipment-contract.sh" || fail '包含 README.md 的正例应通过'

for illegal in \
	"$fixture/migrations/postgres/000999_drop.sql" \
	"$fixture/migrations/postgres/000999_drop.down.sql"; do
	printf 'ALTER TABLE public.inbound_mail DROP CONSTRAINT inbound_mail_equipment_diagnostic_check;\n' >"$illegal"
	if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
		fail "非 *.up.sql 迁移 $illegal 应被拒绝"
	fi
	[[ "$diagnostic" == *'迁移目录只允许 *.up.sql'* ]] ||
		fail "非 *.up.sql 拒绝缺少诊断：$diagnostic"
	rm -f "$illegal"
done

mkdir -p "$fixture/migrations/postgres/nested"
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail '迁移目录子目录应被拒绝'
fi
[[ "$diagnostic" == *'迁移目录只允许 *.up.sql'* ]] ||
	fail "迁移子目录拒绝缺少诊断：$diagnostic"
rm -rf "$fixture/migrations/postgres/nested"

# 后续迁移删除闭集约束：已发布的库上不再有该 CHECK。
drop=migrations/postgres/000999_drop_equipment_check.up.sql
printf 'ALTER TABLE public.inbound_mail DROP CONSTRAINT inbound_mail_equipment_diagnostic_check;\n' \
	>"$fixture/$drop"
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail '后续迁移删除闭集约束应失败'
fi
[[ "$diagnostic" == *'装备诊断数据库约束已由'* && "$diagnostic" == *'000999'* ]] ||
	fail "约束被删除缺少明确诊断：$diagnostic"
rm -f "$fixture/$drop"

# 完全没有约束（迁移缺失对应 ADD）也必须失败。
rm -f "$fixture/migrations/postgres/"*.up.sql
printf 'SELECT 1;\n' >"$fixture/migrations/postgres/000001_dummy.up.sql"
if diagnostic=$(bash "$fixture/ci/checks/equipment-contract.sh" 2>&1); then
	fail '缺少闭集约束应失败'
fi
[[ "$diagnostic" == *'未找到装备诊断数据库约束'* ]] ||
	fail "缺少约束缺少明确诊断：$diagnostic"

printf '%s\n' 'equipment-contract 自测通过'

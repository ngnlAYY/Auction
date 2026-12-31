#!/usr/bin/env bash

# 只读取源码和迁移定义，核对装备解析诊断闭集；不连接数据库或执行业务流程。
set -euo pipefail
cd "$(dirname "$0")/../.."

perl <<'PERL'
use strict;
use warnings;
use utf8;
binmode STDERR, ':encoding(UTF-8)';

sub read_source {
    my ($path) = @_;
    open my $file, '<:encoding(UTF-8)', $path or die "无法读取 $path: $!\n";
    local $/;
    my $source = <$file>;
    if ($path =~ /\.(rs|ts)\z/) {
        my $is_rust = $1 eq 'rs';
        my $quoted = qr{"(?:\\.|[^"\\])*"}s;
        my $literal = $is_rust
            ? qr{
                (?:br|cr|r)(?<hashes>\#*)".*?"\k<hashes>
                | $quoted
                | b?'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\r\n])'
            }xs
            : qr{ $quoted | '(?:\\.|[^'\\])*' | \x60(?:\\.|[^\x60\\])*\x60 }xs;
        my $line_comment = $is_rust ? qr{//[^\n]*} : qr{//[^\r\n\x{2028}\x{2029}]*};
        my $block_comment = $is_rust
            ? qr{(?<block> /\* (?: [^*/]++ | /(?!\*) | \*(?!/) | (?&block) )* \*/ )}x
            : qr{/\*.*?\*/}s;
        # 完整保留字面量，注释换成空白，避免相邻的源码记号拼接。
        $source =~ s{
            (?<literal>$literal) | (?<comment>$line_comment|$block_comment)
        }{$+{literal} // ($+{comment} =~ s/[^\r\n\x{2028}\x{2029}]/ /gr)}gex;
    } else {
        # 注释换成空白（保留换行与记号边界）：直接删除会把相邻记号粘连成别的词；行尾的
        # `-- 注释` 也必须整段作废，否则紧随其后的 DROP/ADD 会被当成真实迁移逻辑。
        # 字符串字面量原样保留，避免把字符串里的 `--` 或 `/*` 误当注释。
        $source =~ s{
            (?<text> '(?:\\.|[^'\\])*' )
            | (?<block> /\*.*?\*/ )
            | (?<line> (?:--|//)[^\n]* )
        }{ $+{text} // ($+{block} // $+{line}) =~ s/[^\n]/ /gr }gexs;
    }
    return $source;
}

# 从 $open（指向 `{`）开始按花括号配对取出一段完整函数体；用于把反向映射的搜索范围
# 限制在 from_code 内，避免 `.*?` 越过函数边界抓到后面的无关数组。
sub braced_body {
    my ($source, $open) = @_;
    my $depth = 0;
    for (my $index = $open; $index < length $source; $index++) {
        my $char = substr($source, $index, 1);
        if ($char eq '{') {
            $depth++;
        } elsif ($char eq '}') {
            $depth--;
            return substr($source, $open, $index - $open + 1) if $depth == 0;
        }
    }
    return;
}

sub equal_set {
    my ($name, $expected, $actual) = @_;
    my %seen;
    die "$name 含重复项\n" if grep { $seen{$_}++ } @$actual;
    die "$name 与装备来源原因枚举不一致\n"
        unless join("\n", sort @$expected) eq join("\n", sort @$actual);
}

sub translation_map {
    my ($name, $codes, @pairs) = @_;
    my (%translations, @actual_codes);
    while (@pairs) {
        my ($code, $key) = splice @pairs, 0, 2;
        push @actual_codes, $code;
        $translations{$code} = $key;
    }
    equal_set($name, $codes, \@actual_codes);
    return %translations;
}

my $reason = read_source(
    'crates/auction-application/src/ports/mail/equipment_diagnostics/reason.rs'
);
# 兼容 closed_enum! 的变体行 `Name => "equipment_…"` 与手写 match 的 `Self::Name => "…"`。
my @pairs = $reason =~ /(\w+)\s*=>\s*"(equipment_[a-z_]+)"/g;
die "装备来源原因映射为空\n" unless @pairs;
my (@variants, @codes);
while (@pairs) {
    push @variants, shift @pairs;
    push @codes, shift @pairs;
}
my ($enum) = $reason =~ /pub enum EquipmentSourceDetailCode\s*\{([^}]+)\}/s;
# 先按花括号配对截出 from_code 的函数体，再在函数体内取数组；`.*?` 不能越过函数边界。
# closed_enum! 的 parse 由同一张表生成，只需确认宏声明了 `parse = from_code`。
my $reverse;
if ($reason =~ /pub fn from_code\b[^{]*\{/s) {
    my $body = braced_body($reason, $+[0] - 1);
    ($reverse) = $body =~ /\[\s*(.*?)\s*\]/s if defined $body;
} elsif ($reason =~ /\[\s*(?:all\s*,\s*)?parse\s*=\s*from_code\s*\]/) {
    $reverse = join ',', map { "Self::$_" } @variants;
} elsif (defined $enum) {
    die "装备来源原因反向映射缺少 parse = from_code，请同步静态门禁\n";
}
die "装备来源原因枚举或反向映射结构变化，请同步静态门禁\n"
    unless defined $enum && defined $reverse;
# Rust 允许最后一个变体不带逗号；只接受逗号会把合法枚举误报成缺项。
my @declared = $enum =~ /^\s*(\w+)\s*(?:=>\s*"[^"]*"\s*)?(?:,|$)/mg;
my @reverse = $reverse =~ /Self::(\w+)/g;
equal_set('原因枚举', \@variants, \@declared);
equal_set('原因反向映射', \@variants, \@reverse);

# 按迁移文件名顺序跟踪同名约束的 ADD/DROP：最后一次操作必须是 ADD，否则闭集已不在库上生效。
# 同时拒绝迁移目录中的非 *.up.sql 文件（如 .sql/.down.sql），避免绕过本检查却被 sqlx::migrate! 纳入。
opendir my $migrations_dir, 'migrations/postgres' or die "无法读取 migrations/postgres: $!\n";
my @migration_paths;
for my $name (sort readdir $migrations_dir) {
    next if $name eq '.' || $name eq '..';
    my $path = "migrations/postgres/$name";
    next if $name eq 'README.md' && -f $path && !-l $path;
    die "迁移目录只允许 *.up.sql（与 README.md），发现非法条目：$path\n"
        if -d $path || -l $path || !-f $path || $name !~ /\A[0-9]{6}_[a-z][a-z0-9_]*\.up\.sql\z/;
    push @migration_paths, $path;
}
closedir $migrations_dir;

my ($constraint, $migration, $dropped_at);
for my $path (@migration_paths) {
    my $source = read_source($path);
    while ($source =~ /
        ADD\s+CONSTRAINT\s+inbound_mail_equipment_diagnostic_check\s+CHECK\s*\((.*?)\);
        | DROP\s+CONSTRAINT\s+(?:IF\s+EXISTS\s+)?"?inbound_mail_equipment_diagnostic_check\b"?
        # 删列会连带删掉单列 CHECK，改列名会让约束改查新名字：都视为闭集摘除。
        | ALTER\s+TABLE\s+(?:IF\s+EXISTS\s+)?(?:ONLY\s+)?(?:public\.)?inbound_mail\b[^;]*?
          \b(?:DROP|RENAME)\s+COLUMN\s+(?:IF\s+EXISTS\s+)?"?equipment_diagnostic\b
    /sgx) {
        if (defined $1) {
            ($constraint, $migration) = ($1, $path);
            undef $dropped_at;
        } else {
            undef $constraint;
            $dropped_at = $path;
        }
    }
}
die "装备诊断数据库约束已由 $dropped_at 删除\n" if defined $dropped_at;
die "未找到装备诊断数据库约束\n" unless defined $constraint;
my ($sql_codes) = $constraint =~ /
    equipment_diagnostic\s*->>\s*'category'\s*=\s*'protocol_drift'\s*
    AND\s+equipment_diagnostic\s*->>\s*'stage'\s*=\s*'parse'\s*
    AND\s+equipment_diagnostic\s*->>\s*'detail_code'\s+IN\s*\(([^)]+)\)
/sx;
die "$migration 缺少 parse/protocol_drift 原因闭集分支\n" unless defined $sql_codes;
# 再多一条 protocol_drift 分支就能放宽闭集而不改动上面匹配到的那条。
my @drift_branches = $constraint =~ /'category'\s*=\s*'protocol_drift'/g;
die "$migration 的 protocol_drift 分支必须唯一\n" unless @drift_branches == 1;
my @sql_codes = $sql_codes =~ /'([^']+)'/g;
equal_set('数据库诊断原因', \@codes, \@sql_codes);

my $typescript_decoder = read_source('web/admin/src/api/mail-response.ts');
my ($typescript_web_codes) = $typescript_decoder =~ /
    if\s*\(\s*category\s*===\s*"protocol_drift"\s*&&\s*detailCode\s*!==\s*null\s*&&\s*stage\s*===\s*"parse"\s*\)\s*\{\s*
    return\s*\(\s*(.*?)\s*\);/sx;
die "TypeScript Admin 缺少 parse/protocol_drift 原因闭集分支\n"
    unless defined $typescript_web_codes;
# 提取该分支中的原因字符串，再与应用层闭集比较。
my @typescript_web_codes = $typescript_web_codes =~ /"([^"]+)"/g;
equal_set('TypeScript Admin 诊断原因', \@codes, \@typescript_web_codes);

my $typescript_messages = read_source('web/admin/src/surface/mail/messages.ts');
my @typescript_translated = $typescript_messages =~
    /case\s+"(equipment_[a-z_]+)":\s*return\s+t\("(admin-mail-detail-source-[a-z-]+)"\);/g;
my %translations = translation_map('TypeScript Admin 诊断说明', \@codes, @typescript_translated);
# 译文键由原因机械派生（去掉 equipment_ 前缀、下划线改连字符），互换两个原因的键会被拦下。
for my $code (@codes) {
    (my $suffix = $code) =~ s/\Aequipment_//;
    $suffix =~ tr/_/-/;
    my $expected = "admin-mail-detail-source-$suffix";
    my $actual = $translations{$code};
    die "TypeScript Admin 诊断译文键与原因不对应：$code 应为 $expected，实际为 $actual\n"
        unless $expected eq $actual;
}

for my $locale (qw(en ja ko zh-CN zh-TW)) {
    my $translation = read_source("web/admin/i18n/$locale.ftl");
    for my $id (map { $translations{$_} } @codes) {
        die "$locale 缺少诊断译文 $id\n" unless $translation =~ /^\Q$id\E\s*=/m;
    }
}
PERL

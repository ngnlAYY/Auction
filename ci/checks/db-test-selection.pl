#!/usr/bin/env perl
# 核对每个数据库用例都会被 mise run test-db 的分片选中，输入为 NUL 分隔的测试源文件路径。
#
# 过滤约定的唯一来源是 mise.toml 的 test-db 任务（libtest 对完整路径做子串过滤）：
#   postgres 目标：不带分片参数与 rest 分片只选路径含 postgres_ 的用例，consignment 分片选路径含
#   consignment:: 的用例；postgres_audit 目标：选中路径含 postgres_ 的用例。
# 因此每个用例的路径都须含 postgres_：只靠 consignment:: 被选中的用例在不带分片参数的本地全量里
# 不会运行，两片之和也就不等于全量。
# 本脚本是该约定的镜像；check.sh 在调用前核对 mise.toml 仍含这些过滤字面量，改动过滤时必须同步
# 这里、check.sh 与 ci/checks/README.md。
# 已知范围：只看 tests/postgres 与 tests/postgres_audit 下的源文件（不含 support/），
# 不覆盖 --lib 里的 postgres_ 源码用例，也不展开文件内联的 mod { }。
# 带 #[ignore] 的用例（perf 与热点基准）由显式入口运行，不要求被选中。

use strict;
use warnings;
use utf8;
use open qw(:std :encoding(UTF-8));
use FindBin qw($Bin);
use lib $Bin;
use RustSource qw($BLOCK_COMMENT $CHAR_LITERAL read_nul_paths slurp);

my $token = qr{
    //[^\n]*
    | $BLOCK_COMMENT
    | (?<literal> (?:br|cr|r)(?<hashes>\#*)"(?:(?!"\k<hashes>)[\s\S])*"\k<hashes>
                | (?:b|c)?"(?:\\.|[^"\\])*" )
    | $CHAR_LITERAL
}xs;

my @files = read_nul_paths();
die "数据库用例选择门禁：未找到测试源码\n" unless @files;

my (@failures, %scanned);
for my $file (@files) {
    next unless $file =~ m{(?:^|/)tests/(postgres_audit|postgres)/(.+)\.rs$};
    my ($target, $relative) = ($1, $2);
    next if $relative =~ m{^support/};
    $scanned{$target}++;
    (my $module = $relative) =~ s{(?:^|/)(?:mod|main)$}{};
    $module =~ s{/}{::}g;

    my $code = slurp($file);
    # 注释与字面量换成等长空白，避免其中的属性与 fn 字样误判，同时保持行号。
    $code =~ s{$token}{ my $text = $&; $text =~ s/[^\n]/ /g; $text }gex;

    while ($code =~ /((?:#\[[^\]]*\]\s*)+)(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)/g) {
        my ($attributes, $function) = ($1, $2);
        my $line = 1 + (() = substr($code, 0, $-[2]) =~ /\n/g);
        next unless $attributes =~ /#\[\s*(?:[a-z_]+::)*test\b/;
        next if $attributes =~ /#\[\s*ignore\b/;
        my $path = length $module ? "${module}::$function" : $function;
        push @failures, "$file:$line $function" unless $path =~ /postgres_/;
    }
}

# 测试目标换了目录时本门禁会空转，逐目标失败关闭。
for my $target (qw(postgres postgres_audit)) {
    die "数据库用例选择门禁：tests/$target 下未找到测试源码，扫描范围可能失效\n" unless $scanned{$target};
}

if (@failures) {
    print STDERR "这些数据库用例不会被 mise run test-db 的全量选中；名称须含 postgres_，";
    print STDERR "或标注 #[ignore]：\n";
    print STDERR "$_\n" for @failures;
    exit 1;
}
print "数据库用例选择门禁通过\n";

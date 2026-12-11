#!/usr/bin/env perl
# 按 Rust 字符串字面量限制墙上时钟调用次数，输入为 NUL 分隔的源文件路径。

use strict;
use warnings;
use utf8;
use open qw(:std :encoding(UTF-8));
use FindBin qw($Bin);
use lib $Bin;
use RustSource qw($BLOCK_COMMENT $CHAR_LITERAL read_nul_paths line_number slurp);

my $token = qr{
    //[^\n]*
    | $BLOCK_COMMENT
    # raw 字面量在首个「" + 与开引号相同数量的 #」处结束；其后多出的 # 是独立 token，
    # 不能把紧跟的 # 当成「未结束」（如 r##"x"### 是 r##"x"## 加一个 #）。
    | (?<literal> (?:br|cr|r)(?<hashes>\#*)"(?:(?!"\k<hashes>)[\s\S])*"\k<hashes>
                | (?:b|c)?"(?:\\.|[^"\\])*" )
    | $CHAR_LITERAL
}xs;

my $clock = qr/\bclock_timestamp\s*\(\s*\)/i;
my @files = read_nul_paths();
die "SQL 时钟门禁：未找到 Rust 源码\n" unless @files;

my @failures;
for my $file (@files) {
    my $code = slurp($file);
    while ($code =~ /$token/g) {
        next unless defined $+{literal};
        my $start = $-[0];
        next unless $+{literal} =~ /$clock.*$clock/s;
        my $line = line_number($code, $start);
        push @failures, "$file:$line";
    }
}

if (@failures) {
    print STDERR "每个 SQL 字面量只允许调用一次 clock_timestamp()，请复用同一墙钟读数：\n";
    print STDERR "$_\n" for @failures;
    exit 1;
}
print "SQL 时钟门禁通过\n";

#!/usr/bin/env perl
# 三项 i18n 源码检查读取同一批 TypeScript 文件：先在这里每个文件解析一次，结果写入缓存，
# 检查脚本经 I18nSource 的 parse_typescript_file 取用。缓存只省解析时间：空文件与解析时
# 带告警的文件不写入，由检查脚本现场解析，诊断与不用缓存时相同。
#
# 用法：perl i18n-parse-cache.pl <缓存文件>
# 标准输入是 NUL 分隔的源码路径。

use strict;
use warnings;
use utf8;
use open qw(:std :encoding(UTF-8));

use FindBin qw($Bin);
use lib $Bin;
use I18nSource qw(parse_typescript);
use RustSource qw(map_files_in_parallel read_nul_paths slurp);
use Storable qw(nstore);

my $cache = shift // die "用法：i18n-parse-cache.pl <缓存文件>\n";

my @parts = map_files_in_parallel(
    sub {
        my %parsed;
        for my $path (@_) {
            my $source = slurp($path);
            next unless defined $source && length $source;
            my $warned;
            local $SIG{__WARN__} = sub { $warned = 1 };
            my $result = parse_typescript($source);
            next if $warned;
            # 实参标记只在解析期使用，检查脚本不读，不进缓存。
            delete @{$_}{qw(arguments dynamic_literals)} for @{ $result->{calls} };
            $parsed{$path} = $result;
        }
        return \%parsed;
    },
    grep { /\.tsx?$/ } read_nul_paths(),
);

nstore({ map { %$_ } @parts }, $cache);

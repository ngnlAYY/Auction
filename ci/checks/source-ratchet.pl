#!/usr/bin/env perl
# Rust 源码模式计数、函数长度超出量与只降不升的基线比较；口径与更新步骤见本目录 README。
use strict;
use warnings;
use utf8;
use open qw(:std :encoding(UTF-8));
use FindBin qw($Bin);
use lib $Bin;
use RustSource qw($BLOCK_COMMENT $CHAR_LITERAL $INLINE_TEST $NON_CODE blank_out line_number read_nul_paths map_files_in_parallel slurp);

my $mode = @ARGV ? $ARGV[0] : '';
die "用法：source-ratchet.pl [--counts|--long-functions]\n"
    if @ARGV > 1 || $mode !~ /^(?:|--counts|--long-functions)$/;
my @layers = qw(jobs application http storage integrations apps);
# 单个函数的代码行数上限；超出部分的合计由下面的函数长度项记录。
my $fn_line_limit = 200;
my $fn_key = "all:fn_lines_over_$fn_line_limit";
my @keys = ('all:#[path]', 'all:use_super::*', 'all:let_=_error', $fn_key,
    (map { ("$_:Err(_)", "$_:map_err(|_|)") } @layers), 'service-apps:english_message');
my %counts = map { $_ => 0 } @keys;
my %files_per_layer;
my %service_files;

# 英文消息（错误消息与 tracing 消息）只统计四个服务装配根的生产范围：tests.rs 与 *_tests.rs
# 整个文件不计；文件内截止口径与 source-layout.pl 一致（首个行首 #[cfg(test)]，可隔属性与注释行，
# 紧跟内联 `mod 名 {`）。
my @service_apps = qw(server worker admin-api public-api);
my $service_app = qr{^apps/auction-(server|worker|admin-api|public-api)/src/};
# 按完整文件名匹配：contests.rs 这类只是以 tests 结尾的生产模块照常统计。
my $test_file = qr{(?:^|/)(?:\w+_)?tests\.rs$};
# 注释与字符字面量换成空白；字符串换成带序号的占位符，正文另存，只在消息位置取出判定。
my $comment_or_literal = qr{
    (?<skip> //[^\n]*
        | $BLOCK_COMMENT
        | $CHAR_LITERAL )
    | (?:br|cr|r)(?<hashes>\#*)"(?<raw>.*?)"\k<hashes>
    | (?:b|c)?"(?<text>(?:\\.|[^"\\])*)"
}xs;
# 消息位置：`.context(`、`.with_context(||`（两者可再包一层 `format!(`）、`bail!(`、`anyhow!(`、
# `#[error(` 之后紧跟的字符串字面量，以及 `ensure!(` 第一个顶层逗号之后紧跟的字符串字面量。
my $message_literal = qr{
    (?: \.context \s*\( \s* (?: format! \s*\( \s* )?
      | \.with_context \s*\( \s* (?: move \s+ )? \|\| \s* (?: format! \s*\( \s* )?
      | \b(?:bail|anyhow)! \s*\( \s*
      | \bensure! \s*\( (?&condition) , \s*
      | \#\[ \s* error \s*\( \s*
    )
    \x{E000}(?<index>\d+)\x{E001}
    (?(DEFINE)
        (?<condition> (?: [^()\[\]{},]++ | (?&group) )* )
        (?<group> \( (?&nested) \) | \[ (?&nested) \] | \{ (?&nested) \} )
        (?<nested> (?: [^()\[\]{}]++ | (?&group) )* )
    )
}x;
# tracing 消息位置：`trace!`/`debug!`/`info!`/`warn!`/`error!`/`event!`（可带路径前缀）顶层参数中第一个
# 单独成项的字符串字面量。`字段 = 值`、`%字段`/`?字段`、`target:`/`parent:`/`name:` 与级别参数都不
# 单独成项，其中的字面量（字段值、target、事件名）不计。
my $tracing_call = qr{
    \b(?:trace|debug|info|warn|error|event)! \s* \( (?<arguments> (?&nested) ) \)
    (?(DEFINE)
        (?<group> \( (?&nested) \) | \[ (?&nested) \] | \{ (?&nested) \} )
        (?<nested> (?: [^()\[\]{}]++ | (?&group) )* )
    )
}x;

# 按括号深度为 0 的逗号切分宏参数；字符串已换成占位符、字符字面量已换成空白，不会干扰深度。
sub top_level_arguments {
    my ($arguments) = @_;
    my @items = ('');
    my $depth = 0;
    for my $char (split //, $arguments) {
        if ($char eq ',' && $depth == 0) {
            push @items, '';
            next;
        }
        $depth++ if $char =~ /[(\[{]/;
        $depth-- if $char =~ /[)\]}]/;
        $items[-1] .= $char;
    }
    return @items;
}

# 消息字面量去掉转义、`{{`/`}}` 与 `{…}` 占位后仍含 ASCII 字母，且全文不含汉字，即计为英文。
sub is_english {
    my ($text) = @_;
    (my $words = $text) =~ s/\\(?:u\{[0-9a-fA-F_]*\}|x[0-9a-fA-F]{2}|.)//gs;
    $words =~ s/\{\{|\}\}//g;
    $words =~ s/\{[^{}]*\}//g;
    return $words =~ /[A-Za-z]/ && $text !~ /\p{Han}/;
}

sub english_messages {
    my ($code) = @_;
    if ($code =~ /^\#\[cfg\(test\)\]/m) {
        my $masked = blank_out($code, $NON_CODE);
        if ($masked =~ $INLINE_TEST) {
            my $cut = $-[0];
            $code = substr($code, 0, $cut);
        }
    }
    my @literals;
    $code =~ s{$comment_or_literal}{
        defined $+{skip} ? ' '
            : do { push @literals, $+{raw} // $+{text}; "\x{E000}$#literals\x{E001}" }
    }ge;
    my $count = 0;
    while ($code =~ /$message_literal/g) {
        $count++ if is_english($literals[$+{index}]);
    }
    while ($code =~ /$tracing_call/g) {
        my @arguments = top_level_arguments($+{arguments});
        for my $argument (@arguments) {
            next unless $argument =~ /^\s*\x{E000}(\d+)\x{E001}\s*$/;
            $count++ if is_english($literals[$1]);
            last;
        }
    }
    return $count;
}

# 带函数体的 `fn`：签名里的圆括号与方括号成组跳过，之后首个 `;` 是没有函数体的声明，首个 `{` 起是
# 函数体。须在掩码文本上匹配，注释与字面量里的括号已换成空白。
my $fn_item = qr{
    \bfn \s+ (?:r\#)? (?<name>\w+)
    (?: [^;{}()\[\]]++ | \( (?&nested) \) | \[ (?&nested) \] )*+
    (?: ; | (?<body> \{ (?&nested) \} ) )
    (?(DEFINE)
        (?<group> \( (?&nested) \) | \[ (?&nested) \] | \{ (?&nested) \} )
        (?<nested> (?: [^()\[\]{}]++ | (?&group) )* )
    )
}x;

# 生产范围内代码行数超过上限的函数，逐个返回 [代码行数, 起始行号, 函数名]。代码行是从 `fn` 关键字到
# 函数体闭合花括号之间、掩码后仍有非空白字符的行：纯注释行、空行与多行字符串（如 SQL）的正文行不计。
# 生产范围与英文消息项相同（截止于内联测试模块）；函数体内再定义的 fn 随外层计入，不单独统计。
sub long_functions {
    my ($code) = @_;
    my $masked = blank_out($code, $NON_CODE);
    $masked = substr($masked, 0, $-[0]) if $masked =~ $INLINE_TEST;
    my @long;
    while ($masked =~ /$fn_item/g) {
        next unless defined $+{body};
        my ($start, $name) = ($-[0], $+{name});
        my $lines = () = substr($masked, $start, $+[0] - $start) =~ /^[^\n]*\S/mg;
        push @long, [$lines, line_number($masked, $start), $name] if $lines > $fn_line_limit;
    }
    return @long;
}

my @files = read_nul_paths();
die "计数棘轮：未找到 Rust 源码\n" unless @files;

# 各文件的计数互不依赖：每段连续区间在子进程里统计，再逐项相加。
sub count_files {
    my %counts = map { $_ => 0 } @keys;
    my (%files_per_layer, %service_files, @long_functions);
    for my $file (@_) {
        my $code = slurp($file);
        # 与 source-layout.pl 同一读入口径：CRLF 先归一，内联测试截止与计数都不受行尾影响。
        $code =~ s/\r\n/\n/g;
        if ($file =~ $service_app && $file !~ $test_file) {
            $service_files{$1}++;
            $counts{'service-apps:english_message'} += english_messages($code);
        }
        if ($file !~ $test_file) {
            for my $long (long_functions($code)) {
                $counts{$fn_key} += $long->[0] - $fn_line_limit;
                push @long_functions, [$long->[0], "$file:$long->[1]", $long->[2]];
            }
        }
        $code =~ s/$NON_CODE/ /g;
        $counts{'all:#[path]'} += () = $code =~ /\#\s*!?\s*\[\s*path\s*=/g;
        # `use super::*` 与花括号第一层中单独的 `*`（`use super::{a, *}`）都是对父模块的 glob。
        while ($code =~ /\buse\s+super\s*::\s*(?:(\*)|\{((?:[^{}]++|\{(?2)\})*)\})/g) {
            if (defined $1) {
                $counts{'all:use_super::*'}++;
                next;
            }
            (my $items = $2) =~ s/\{(?:[^{}]++|(?R))*\}//g;
            $counts{'all:use_super::*'} += grep { /^\s*\*\s*$/ } split /,/, $items;
        }
        # 绑定错误后立即丢弃，等价于被统计的 `_` 形态；不得用它绕过下面两项错误模式。
        $counts{'all:let_=_error'} += () = $code =~ /\blet\s+_\s*=\s*(?:error|err|e)\s*;/g;

        my ($layer) = $file =~ m{^crates/auction-(jobs|application|http|storage|integrations)/src/};
        $layer = 'apps' if $file =~ m{^apps/[^/]+/src/};
        next unless defined $layer;
        $files_per_layer{$layer}++;
        $counts{"$layer:Err(_)"} += () =
            $code =~ /\bErr\s*\(\s*(?:ref\s+)?(?:mut\s+)?_\w*\s*\)/g;
        $counts{"$layer:map_err(|_|)"} += () =
            $code =~ /\bmap_err\s*\(\s*(?:move\s+)?\|\s*(?:mut\s+)?_\w*\s*\|/g;
    }
    return {
        counts => \%counts,
        layers => \%files_per_layer,
        service => \%service_files,
        long_functions => \@long_functions,
    };
}

my @long_functions;
for my $part (map_files_in_parallel(\&count_files, @files)) {
    $counts{$_} += $part->{counts}{$_} for @keys;
    push @long_functions, @{$part->{long_functions}};
    $files_per_layer{$_} += $part->{layers}{$_} for keys %{$part->{layers}};
    $service_files{$_} += $part->{service}{$_} for keys %{$part->{service}};
}
for my $layer (@layers) {
    die "计数棘轮：$layer 层未找到源码\n" unless $files_per_layer{$layer};
}
# 逐个要求命中：装配根改名或移动时失败关闭，不让它的消息悄悄移出统计范围。
for my $app (@service_apps) {
    die "计数棘轮：服务装配根 auction-$app 未找到源码\n" unless $service_files{$app};
}
if ($mode eq '--counts') {
    print "$_ $counts{$_}\n" for @keys;
    exit 0;
}
if ($mode eq '--long-functions') {
    # 代码行数从多到少；同行数按位置排序，输出与并发分段无关。
    printf "%d\t%s\t%s\n", @$_
        for sort { $b->[0] <=> $a->[0] || $a->[1] cmp $b->[1] } @long_functions;
    exit 0;
}

# SOURCE_RATCHET_BASELINE 仅供自测指向夹具基线；默认是仓库基线。
my $baseline_file = $ENV{SOURCE_RATCHET_BASELINE} // 'ci/checks/source-ratchet.baseline';
open my $baseline, '<', $baseline_file or die "$baseline_file: $!\n";
my %limits;
while (<$baseline>) {
    chomp;
    next if /^\s*(?:#|$)/;
    die "$baseline_file:$.: 无效或重复的基线条目\n"
        unless /^(\S+) (0|[1-9][0-9]*)$/ && exists $counts{$1} && !exists $limits{$1};
    $limits{$1} = $2;
}
my $failures = 0;
for my $key (@keys) {
    die "$baseline_file: 缺少 $key\n" unless exists $limits{$key};
    if ($counts{$key} > $limits{$key}) {
        printf STDERR "计数棘轮超出基线：%s 当前 %d > 基线 %d（+%d）\n",
            $key, $counts{$key}, $limits{$key}, $counts{$key} - $limits{$key};
        print STDERR "  函数代码行数上限为 $fn_line_limit；用 bash ci/checks/check.sh ratchet-functions 列出超出上限的函数\n"
            if $key eq $fn_key;
        $failures++;
    } elsif ($counts{$key} < $limits{$key}) {
        # 余量会被之后的新代码回填，使“只减不增”退化为“不超过历史最高”，因此低于基线同样失败。
        printf STDERR "计数棘轮低于基线：%s 当前 %d < 基线 %d；请把 %s 中该项下调为 %d\n",
            $key, $counts{$key}, $limits{$key}, $baseline_file, $counts{$key};
        $failures++;
    }
}
exit 1 if $failures;
print "计数棘轮通过（", scalar(@keys), " 项）\n";

#!/usr/bin/env perl
# Web 样式门禁：层归属、媒体查询断点、层级/圆角/字重/颜色字面量。输入为 NUL 分隔的 CSS 路径。
# 口径见 ci/checks/README.md 的“Web 样式”一节；新增断点或例外先改 web/README.md 的样式约定，再同步下方允许集。

use strict;
use warnings;
use utf8;
use open qw(:std :encoding(UTF-8));
use FindBin qw($Bin);
use lib $Bin;
use RustSource qw(read_nul_paths slurp);

# 只有变量定义处可以写颜色字面量；其余文件一律经 var() 取色。
my $TOKEN_FILE = qr{(?:^|/)web/shared/style/base\.css$};

# 媒体特性按原子条件比对：断点只能取约定刻度，组合方式（逗号、and、or、not）不限。
my %MEDIA_FEATURE = map { $_ => 1 } (
    '(max-width: 48rem)',               # 触控：窄屏
    '(max-width: 64rem)',               # 触控：平板宽度（须与 pointer: coarse 同用）
    '(pointer: coarse)',
    '(width > 48rem)',                  # 触控窄屏的补集（与 not (pointer: coarse) 同用）
    '(width > 64rem)',                  # 桌面
    '(width > 80rem)',                  # 桌面宽档
    '(width <= 80rem)',
    '(min-width: 40rem)',               # 触控断点内卡片排两列
    '(max-width: 23rem)',               # 极窄手机
    '(orientation: landscape)',         # 矮横屏
    '(max-height: 30rem)',
    '(max-height: 40rem)',              # 矮视口：小屏手机竖屏与横屏（拍品抽屉底栏）
    '(hover: hover)',
    '(prefers-reduced-motion: reduce)',
    '(forced-colors: active)',
    '(prefers-contrast: more)',
);
my %MEDIA_WORD = map { $_ => 1 } qw(screen print all and or not only);

# 层级：共享阶梯经 var(--z-*) 取值；只允许局部叠放用的小整数。
my %LOCAL_Z = map { $_ => 1 } qw(auto 0 1 2 -1 inherit);
my %GLOBAL_KEYWORD = map { $_ => 1 } qw(inherit initial unset revert revert-layer);

my @files = read_nul_paths();
die "Web 样式门禁：未找到 CSS 文件\n" unless @files;

my %failures;
for my $file (@files) {
    check_file($file, slurp($file));
}

if (%failures) {
    my %title = (
        layer  => '规则必须写在 @layer 块内（只有顶层 @media print 可以层外）：',
        media  => '媒体查询只能使用约定断点，新增断点先改 web/README.md 的样式约定：',
        zindex => 'z-index 只能取 var(--z-*) 或局部小整数（auto、-1、0、1、2）：',
        radius => '圆角只能取 var(--radius-*) 或 0：',
        weight => '字重只能取 var(--font-weight-*)：',
        hex    => '十六进制颜色只能写在 web/shared/style/base.css 的变量定义中：',
    );
    for my $kind (qw(layer media zindex radius weight hex)) {
        next unless $failures{$kind};
        print STDERR "$title{$kind}\n";
        print STDERR "  $_\n" for @{ $failures{$kind} };
    }
    exit 1;
}
print "Web 样式门禁通过\n";

# 当前文件的换行偏移表：按偏移二分求行号，避免每次从文件头数换行。
my @newlines;

sub fail_at {
    my ($kind, $file, $code, $offset, $detail) = @_;
    my ($low, $high) = (0, scalar @newlines);
    while ($low < $high) {
        my $mid = int(($low + $high) / 2);
        if ($newlines[$mid] < $offset) { $low = $mid + 1 } else { $high = $mid }
    }
    (my $flat = $detail) =~ s/\s+/ /g;
    push @{ $failures{$kind} }, "$file:" . ($low + 1) . ": $flat";
}

sub check_file {
    my ($file, $source) = @_;
    # 注释换成等长空白：保留偏移与行号，注释里的示例不计。
    # 字符串与注释同一遍从左到右匹配：字符串里的 /* 不开启注释。
    (my $code = $source) =~ s{("(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*')|(/\*.*?\*/)}{
        my ($string, $comment) = ($1, $2);
        if (defined $comment) { $comment =~ tr/\n/ /c }
        $string // $comment
    }gse;
    @newlines = ();
    push @newlines, $-[0] while $code =~ /\n/g;
    my $is_token_file = $file =~ $TOKEN_FILE;
    my @stack;
    my $segment_start = 0;
    # 字符串整体跳过，其中的花括号与分号不参与结构切分。
    while ($code =~ /\G(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^"'{};]+|([{};])|["'])/gc) {
        my $ch = $1;
        next unless defined $ch;
        my $i = $-[1];
        if ($ch eq '{') {
            my ($prelude, $at) = segment($code, $segment_start, $i);
            check_block($file, $code, $at, $prelude, scalar @stack);
            push @stack, $prelude;
            $segment_start = $i + 1;
        } elsif ($ch eq ';' || $ch eq '}') {
            my ($text, $at) = segment($code, $segment_start, $i);
            if (length $text) {
                if ($text =~ /^@/) {
                    check_statement($file, $code, $at, $text, scalar @stack);
                } elsif (@stack) {
                    check_declaration($file, $code, $at, $text, $is_token_file);
                }
            }
            pop @stack if $ch eq '}';
            $segment_start = $i + 1;
        }
    }
}

sub segment {
    my ($code, $start, $end) = @_;
    my $raw = substr($code, $start, $end - $start);
    $raw =~ /^(\s*)/;
    my $at = $start + length $1;
    (my $text = $raw) =~ s/^\s+|\s+$//g;
    $text =~ s/\s+/ /g;
    return ($text, $at);
}

sub check_block {
    my ($file, $code, $at, $prelude, $depth) = @_;
    # CSS 的 at-rule 名、媒体特性与关键字都不区分大小写。
    if ($prelude =~ /^\@media\b\s*(.*)$/si) {
        check_media($file, $code, $at, $1);
    }
    return if $depth > 0;
    return if $prelude =~ /^\@layer\b/i;
    return if $prelude =~ /^\@media print$/i;
    fail_at('layer', $file, $code, $at, $prelude);
}

sub check_statement {
    my ($file, $code, $at, $text, $depth) = @_;
    return if $text =~ /^\@(?:layer|import|charset)\b/i;
    fail_at('layer', $file, $code, $at, $text) if $depth == 0;
}

sub check_media {
    my ($file, $code, $at, $query) = @_;
    my $rest = lc $query;
    # 由内向外取出最内层括号：内层抽空后只剩 and/or/not 的是分组括号，其余（含 (hover) 这类布尔
    # 语境写法）一律按媒体特性核对。
    while ($rest =~ s/(\([^()]*\))/ /) {
        my $group = $1;
        next if $group =~ /^\(\s*(?:(?:not|and|or)\s*)*\)$/;
        (my $feature = $group) =~ s/\s+/ /g;
        $feature =~ s/\(\s+/(/;
        $feature =~ s/\s+\)/)/;
        $feature =~ s/\s*:\s*/: /;
        next if $MEDIA_FEATURE{$feature};
        fail_at('media', $file, $code, $at, "\@media $query → $feature");
    }
    for my $word (split /[\s,]+/, $rest) {
        next if $word eq '' || $MEDIA_WORD{$word};
        fail_at('media', $file, $code, $at, "\@media $query → $word");
    }
}

sub value_without_functions {
    my ($value, $name) = @_;
    # 去掉字符串与 url()，再逐层剥掉 var()（含嵌套回退值），剩下的才是字面量。
    $value =~ s/"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/ /g;
    $value =~ s/\burl\([^)]*\)/ /g;
    1 while $value =~ s/\bvar\([^()]*\)/ /g;
    return $value;
}

sub check_declaration {
    my ($file, $code, $at, $text, $is_token_file) = @_;
    return unless $text =~ /^(--[\w-]+|[a-zA-Z-]+)\s*:\s*(.*)$/s;
    my ($property, $value) = (lc $1, $2);
    $value =~ s/\s*!important$//;
    my $bare = value_without_functions($value);
    (my $hex_scope = $value) =~ s/"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/ /g;
    $hex_scope =~ s/\burl\([^)]*\)/ /g;
    if ($hex_scope =~ /#[0-9a-fA-F]{3,8}\b/) {
        fail_at('hex', $file, $code, $at, $text)
            unless $is_token_file && $property =~ /^--/;
    }
    return if $property =~ /^--/;
    (my $trimmed = $bare) =~ s/^\s+|\s+$//g;
    if ($property eq 'z-index') {
        fail_at('zindex', $file, $code, $at, $text)
            unless $value =~ /^var\(--z-[\w-]+\)$/ || $LOCAL_Z{$trimmed};
    } elsif ($property =~ /^border(?:-[a-z]+)*-radius$/) {
        # 0 可以出现在多值写法里（如只保留上方两角）；其余数值都要换成刻度变量。
        my @literal = grep { !/^0(?:\.0+)?(?:px|rem|em|%)?$/ } grep { /\d/ } split /[\s\/]+/, $trimmed;
        fail_at('radius', $file, $code, $at, $text) if @literal;
    } elsif ($property eq 'font-weight') {
        fail_at('weight', $file, $code, $at, $text)
            unless $trimmed eq '' || $GLOBAL_KEYWORD{$trimmed};
    }
}

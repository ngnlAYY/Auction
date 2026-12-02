#!/usr/bin/env perl
# 存储端口方法与覆盖率报告：统计 auction-storage 为应用端口实现的方法，有多少在
# PostgreSQL 18 集成测试中被调用过。只输出报告、不作门禁；口径见本目录 README。
use strict;
use warnings;
use utf8;
use open qw(:std :encoding(UTF-8));

my $list_uncovered = @ARGV == 1 && $ARGV[0] eq '--uncovered';
die "用法：port-coverage.pl [--uncovered]\n" if @ARGV && !$list_uncovered;

my $source_root = 'crates/auction-storage/src';
my $test_root = 'crates/auction-storage/tests/postgres';

sub rust_files {
    my ($root) = @_;
    my $listing = `rg --files "$root" -g '*.rs'`;
    my $status = $? >> 8;
    # rg 未安装（127）或执行失败与“目录里没有源码”是不同的问题；先区分再报错，
    # 免得把工具缺失误报成源码缺失。
    die "端口覆盖率：无法执行 rg（退出码 $status），请先安装 ripgrep\n" if $status > 1;
    my @files = sort split /\n/, $listing;
    die "端口覆盖率：$root 下未找到 Rust 源码\n" unless @files;
    return @files;
}

# 去掉注释与字符串字面量，避免文档示例或 SQL 文本被当成实现或调用。
# 字符字面量（含 b'{' 与 b'}'）也必须整体去掉，否则会打乱后面的花括号配对与顶层方法提取；
# 只匹配恰好一个字符或一个转义，避免把生命周期（'a、'static）误吞进后续代码。
my $non_code = qr{
    //[^\n]*
    | (?<comment> /\* (?: [^*/]++ | /(?!\*) | \*(?!/) | (?&comment) )* \*/ )
    | (?:br|cr|r)(?<hashes>\#*)".*?"\k<hashes>
    | (?:b|c)?"(?:\\.|[^"\\])*"
    | (?:b|c)?'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])'
}xs;

sub read_code {
    my ($file) = @_;
    open my $handle, '<', $file or die "$file: $!\n";
    my $code = do { local $/; <$handle> };
    $code =~ s/$non_code/ /g;
    return $code;
}

# 只统计“应用端口 trait for 存储类型”的实现块：实现者是 `DatabaseStore` 或 `Database*`
# 适配器；标准库 trait（如 `fmt::Display`）不是端口，测试模块与私有辅助 impl 不计入。
my %std_trait = map { $_ => 1 }
    qw(Display Debug Clone Default From TryFrom PartialEq Eq PartialOrd Ord Hash Iterator Drop
    AsRef AsMut Deref DerefMut Borrow);
# 泛型参数可以嵌套（如 `DatabaseStore<Arc<T>>` 或 `Port<Vec<u8>>`）；递归组按任意深度匹配。
# trait 与实现者改用命名捕获，避免可变的尖括号层级打乱捕获编号。
my $generic = qr{ (?<ga> < (?: [^<>{}]++ | (?&ga) )* > ) }x;
my %methods;
for my $file (rust_files($source_root)) {
    next if $file =~ m{/tests?/};
    my $code = read_code($file);
    $code =~ s/\#\[cfg\(test\)\]\s*mod\s+tests\s*\{.*//s;
    # 实现者后的 `where` 子句可跨行（如 `impl<C> AdminMailReader for DatabaseAdminMailCommands<C> where …`）。
    while ($code =~ /\bimpl(?:$generic)?\s+(?:(?:[A-Za-z_][A-Za-z0-9_]*::)*(?<trait>[A-Z][A-Za-z0-9_]*))(?:$generic)?\s+for\s+(?<implementer>Database[A-Za-z0-9_]*)(?:$generic)?\s*(?:where\b[^{;]*)?\{/g) {
        my ($trait, $implementer) = ($+{trait}, $+{implementer});
        next if $std_trait{$trait};
        my $start = pos($code);
        my ($depth, $index) = (1, $start);
        while ($depth > 0 && $index < length $code) {
            my $char = substr($code, $index, 1);
            $depth++ if $char eq '{';
            $depth-- if $char eq '}';
            $index++;
        }
        my $body = substr($code, $start, $index - $start - 1);
        # 只取 impl 块顶层的方法：去掉方法体后再匹配 `fn name`。
        my $top = '';
        my $level = 0;
        for my $char (split //, $body) {
            $level-- if $char eq '}';
            $top .= $char if $level == 0;
            $level++ if $char eq '{';
        }
        # 键须包含实现者：同一端口 trait 可由多个 Database* 适配器实现，只按 trait::method
        # 去重会把各自的实现合并成一条，报告总数偏少。
        while ($top =~ /\bfn\s+([a-z_][a-z0-9_]*)/g) {
            $methods{"$trait\::$implementer\::$1"} =
                { trait => $trait, method => $1, implementer => $implementer };
        }
        pos($code) = $index;
    }
}
die "端口覆盖率：未找到任何端口实现\n" unless %methods;

my $tests = join "\n", map { read_code($_) } rust_files($test_root);
my (@covered, @uncovered);
for my $key (sort keys %methods) {
    my $method = $methods{$key}{method};
    # 方法调用或 UFCS 形式都算被执行过；只按名称匹配，同名方法会被一并计为覆盖。
    if ($tests =~ /(?:\.|::)\Q$method\E\s*(?:::<[^>]*>)?\s*\(/) {
        push @covered, $key;
    } else {
        push @uncovered, $key;
    }
}
my %traits = map { $methods{$_}{trait} => 1 } keys %methods;
my $total = keys %methods;
my $hit = @covered;
printf "存储端口覆盖率：%d / %d 个方法（%.1f%%），涉及 %d 个端口 trait\n",
    $hit, $total, 100 * $hit / $total, scalar keys %traits;
print "口径：按方法名在 $test_root 中出现调用即计为覆盖；只报告、不作门禁。\n";
if ($list_uncovered) {
    print "未覆盖：\n";
    print "  $_\n" for @uncovered;
}

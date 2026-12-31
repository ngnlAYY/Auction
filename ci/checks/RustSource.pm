package RustSource;

# Rust 源码门禁脚本共用的词法片段与文件清单读取；各 .pl 只引用，不各自复制。

use strict;
use warnings;
use utf8;

use Exporter 'import';
use Storable qw(fd_retrieve store_fd);

our @EXPORT_OK = qw($BLOCK_COMMENT $CHAR_LITERAL $INLINE_TEST $NON_CODE blank_out line_number read_nul_paths slurp map_files_in_parallel);

# 块注释可嵌套；命名组仅供自身递归，调用方不得依赖它。
our $BLOCK_COMMENT = qr{ (?<rust_block_comment> /\* (?: [^*/]++ | /(?!\*) | \*(?!/) | (?&rust_block_comment) )* \*/ ) }xs;

# 字符字面量必须有闭合引号，因此不会吞掉 Rust 生命周期。
our $CHAR_LITERAL = qr{ b?'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n]) ' }xs;

# 注释、字符串与字符字面量（raw 字符串按首个同数量 # 的闭合引号结束）；前置断言只是加速。
our $NON_CODE = qr{
    (?=[/"'bcr])
    (?: //[^\n]*
    | $BLOCK_COMMENT
    | (?:br|cr|r)(?<hashes>\#*)".*?"\k<hashes>
    | (?:b|c)?"(?:\\.|[^"\\])*"
    | $CHAR_LITERAL
    )
}xs;

# 内联测试模块之后不是生产代码（cfg 与 mod 之间可隔属性、注释行或空行，也允许
# #[cfg(test)] #[allow(…)] mod tests { 写在同一行；CRLF 行尾同样匹配）；外部
# #[cfg(test)] mod x; 声明不截断。须在掩码文本上匹配，注释或字面量里的同形文本已被换成空白。
our $INLINE_TEST = qr{
    ^\#\[cfg\(test\)\][ \t]*
    (?:\r?\n[ \t]*|[ \t]*\#[^\n]*\][ \t]*)*
    [ \t]*(?:pub(?:\([^)]*\))?\s+)?mod\s+(?:r\#)?\w+\s*\{
}xm;

# 把 $regex 命中的片段换成等长空白（保留换行），偏移与行号不变。
sub blank_out {
    my ($text, $regex) = @_;
    $text =~ s{$regex}{ (my $blank = $&) =~ tr/\n/ /c; $blank }ge;
    return $text;
}

# $start 偏移所在的 1 起行号。
sub line_number {
    my ($text, $start) = @_;
    return 1 + (() = substr($text, 0, $start) =~ /\n/g);
}

# 整文件读入；打不开时带路径报错。
sub slurp {
    open my $handle, '<:encoding(UTF-8)', $_[0] or die "$_[0]: $!\n";
    return do { local $/; <$handle> };
}

# 标准输入是 NUL 分隔的路径清单；排序后返回。
sub read_nul_paths {
    return sort split /\0/, do { local $/; <STDIN> // '' };
}

# 把有序文件清单切成至多 AUCTION_GATE_JOBS（默认 4）段连续区间，各由一个子进程调用
# $worker->(@区间) 并经 Storable 回传结果；按区间顺序返回各段结果，因此合并后的输出与单进程一致。
# 子进程失败（含 die）时整体失败，错误文本已由子进程写到 stderr。
sub map_files_in_parallel {
    my ($worker, @files) = @_;
    my $jobs = ($ENV{AUCTION_GATE_JOBS} // 4) + 0;
    $jobs = 1 if $jobs < 1;
    return () unless @files;
    $jobs = @files if $jobs > @files;
    my $size = int((@files + $jobs - 1) / $jobs);
    my @children;
    while (my @slice = splice @files, 0, $size) {
        pipe my $reader, my $writer or die "pipe: $!\n";
        my $pid = fork // die "fork: $!\n";
        if ($pid == 0) {
            close $reader;
            my $result = eval { $worker->(@slice) };
            if ($@) {
                print STDERR $@;
                exit 255;
            }
            store_fd(\$result, $writer);
            close $writer;
            exit 0;
        }
        close $writer;
        push @children, [$pid, $reader];
    }
    my ($failed, @results) = (0);
    for my $child (@children) {
        my ($pid, $reader) = @$child;
        my $result = eval { fd_retrieve($reader) };
        close $reader;
        waitpid $pid, 0;
        $failed = 1 if $? != 0 || !$result;
        push @results, $result ? $$result : undef;
    }
    exit 255 if $failed;
    return @results;
}

1;

#!/usr/bin/env perl
# 按 SQL 字面量核对生产语句所需的运行账号（auction_runtime）权限，输入为 NUL 分隔的源文件路径。
#
# 用法：runtime-grants.pl <权限清单> <放行文件>
#   清单 ci/checks/runtime-privileges.manifest：每行「表名 权限集」，由 test-db 用例对真实库校验。
#   放行文件 ci/checks/runtime-grants.allow：每行「路径<TAB>中文原因」。
#
# 口径（保护「只追加账本不得为查重而被放开 UPDATE」，运行期缺权会报 42501）：
#   R1 行锁（FOR [NO KEY] UPDATE / [KEY] SHARE）：被锁的表须有表级或任一列级 UPDATE。
#      行锁只作用于该 SELECT 顶层 FROM/JOIN 的表，WHERE 里 EXISTS 等子查询的表不被锁，
#      故按括号深度取作用域；带 OF 时只取其指明的别名或表名。
#   R2 写语句：UPDATE 要 UPDATE、DELETE FROM 要 DELETE、INSERT INTO 要 INSERT；
#      INSERT ... ON CONFLICT ... DO UPDATE 的目标表还要 UPDATE。
# 不在清单里的名字（CTE、别名、函数）一律忽略，新表的登记由清单漂移用例保证。
# 含行锁却解析不到任何表、或 OF 指明的别名在本字面量里解析不到的字面量（宏、concat! 拼接的片段）失败关闭，须在放行文件登记；
# 放行只豁免这类字面量，同文件里可解析的字面量照常检查；放行项不再需要时同样失败，防止过期。

use strict;
use warnings;
use utf8;
use open qw(:std :encoding(UTF-8));
use FindBin qw($Bin);
use lib $Bin;
use RustSource qw($BLOCK_COMMENT $CHAR_LITERAL read_nul_paths slurp);

my ($manifest_path, $allow_path) = @ARGV;
die "用法：runtime-grants.pl <权限清单> <放行文件>\n" unless defined $allow_path;

my (%insert, %update, %delete, %known);
open my $manifest, '<', $manifest_path or die "$manifest_path: $!\n";
while (my $row = <$manifest>) {
    chomp $row;
    next if $row eq '' || $row =~ /^#/;
    my ($table, $privileges) = split / /, $row, 2;
    die "$manifest_path：清单行格式错误：$row\n" unless defined $privileges;
    $known{$table} = 1;
    $insert{$table} = 1 if $privileges =~ /\bINSERT\b/;
    $update{$table} = 1 if $privileges =~ /\bUPDATE\b/;
    $delete{$table} = 1 if $privileges =~ /\bDELETE\b/;
}
close $manifest;

my %allowed;
open my $allow, '<', $allow_path or die "$allow_path: $!\n";
while (my $row = <$allow>) {
    chomp $row;
    next if $row eq '' || $row =~ /^#/;
    my ($path, $reason) = split /\t/, $row, 2;
    die "$allow_path：放行项须为「路径<TAB>中文原因」：$row\n"
        unless defined $reason && $reason ne '';
    $allowed{$path} = 0;
}
close $allow;

my $token = qr{
    //[^\n]*
    | $BLOCK_COMMENT
    # raw 字面量在首个「" + 与开引号相同数量的 #」处结束，口径同 sql-clock.pl。
    | (?<literal> (?:br|cr|r)(?<hashes>\#*)"(?:(?!"\k<hashes>)[\s\S])*"\k<hashes>
                | (?:b|c)?"(?:\\.|[^"\\])*" )
    | $CHAR_LITERAL
}xs;

my $name = qr/[a-z_][a-z0-9_]*/i;
my $stop = qr/WHERE|JOIN|LEFT|RIGHT|INNER|CROSS|FULL|ON|GROUP|ORDER|LIMIT|FOR|SET|USING|NATURAL|UNION|WINDOW|HAVING|RETURNING|OFFSET/i;

# 取括号深度 0 的 FROM/JOIN 表，返回 别名或表名 => 表名。
sub tables_in_scope {
    my ($sql) = @_;
    my ($depth, $top) = (0, '');
    for my $ch (split //, $sql) {
        if ($ch eq '(') { $depth++; $top .= ' '; next }
        # concat! 片段可以从上一段的括号内开始：不配对的 `)` 结束的是那一段，它之前的内容不属于本层。
        if ($ch eq ')') { if ($depth) { $depth--; $top .= ' ' } else { $top = '' } next }
        $top .= $depth == 0 ? $ch : ' ';
    }
    my %aliases;
    while ($top =~ /\b(?:FROM|JOIN)\s+((?:ONLY\s+)?(?:public\.)?$name)(?:\s+(?:AS\s+)?(?!(?:$stop)\b)($name))?/gi) {
        my ($table, $alias) = ($1, $2);
        $table =~ s/^ONLY\s+//i;
        $table =~ s/^public\.//;
        $aliases{$alias // $table} = $table;
        $aliases{$table} = $table;
        # FROM a, b 逗号列表：继续取紧随其后的表名。
        my $rest = substr($top, pos($top));
        while ($rest =~ /\G\s*,\s*((?:public\.)?$name)(?:\s+(?:AS\s+)?(?!(?:$stop)\b)($name))?/gci) {
            my ($extra, $extra_alias) = ($1, $2);
            $extra =~ s/^public\.//;
            $aliases{$extra_alias // $extra} = $extra;
            $aliases{$extra} = $extra;
        }
    }
    return \%aliases;
}

my @files = read_nul_paths();
die "运行账号权限门禁：未找到 Rust 源码\n" unless @files;

my (@failures, %unresolved_in);
for my $file (@files) {
    my $code = slurp($file);
    while ($code =~ /$token/g) {
        next unless defined $+{literal};
        my $start = $-[0];
        my $sql = $+{literal};
        $sql =~ s/^(?:br|cr|r|b|c)?#*"//;
        $sql =~ s/"#*$//;
        my $line = 1 + (() = substr($code, 0, $start) =~ /\n/g);
        my $report = sub { push @failures, "$file:$line $_[0] $_[1]" };

        while ($sql =~ /\bFOR\s+(?:NO\s+KEY\s+UPDATE|UPDATE|KEY\s+SHARE|SHARE)\b(?:\s+OF\s+($name(?:\s*,\s*$name)*))?/gi) {
            my $of = $1;
            my $before = substr($sql, 0, $-[0]);
            my ($depth, $scope_start) = (0, 0);
            for (my $i = length($before) - 1; $i >= 0; $i--) {
                my $ch = substr($before, $i, 1);
                if ($ch eq ')') { $depth++ }
                elsif ($ch eq '(') {
                    if ($depth == 0) { $scope_start = $i + 1; last }
                    $depth--;
                }
            }
            my $aliases = tables_in_scope(substr($before, $scope_start));
            my @locked;
            my $unknown_of = 0;
            if (defined $of) {
                # 别名只在本字面量里解析；解析不到且也不是清单表名时，不能当作“非运行账号表”放过。
                for my $target (split /\s*,\s*/, $of) {
                    if (exists $aliases->{$target}) { push @locked, $aliases->{$target} }
                    elsif ($known{$target}) { push @locked, $target }
                    else { $unknown_of = 1 }
                }
            } else {
                my %unique = map { $_ => 1 } values %$aliases;
                @locked = sort keys %unique;
            }
            if (!@locked || $unknown_of) {
                # 片段字面量解析不到表：仅放行文件登记的文件可豁免。
                if (exists $allowed{$file}) { $allowed{$file}++ } else { $report->('?', '行锁无法解析表') }
            }
            for my $table (@locked) {
                $report->($table, '行锁') if $known{$table} && !$update{$table};
            }
        }

        (my $plain = $sql) =~ s/\bFOR\s+(?:NO\s+KEY\s+)?UPDATE\b//gi;
        $plain =~ s/\bDO\s+UPDATE\b/DO_UPD/gi;
        $plain =~ s/\b(?:BEFORE|AFTER|ON)\s+UPDATE\b//gi;
        while ($plain =~ /\bUPDATE\s+(?:ONLY\s+)?(?:public\.)?($name)/gi) {
            $report->($1, 'UPDATE') if $known{$1} && !$update{$1};
        }
        while ($plain =~ /\bDELETE\s+FROM\s+(?:ONLY\s+)?(?:public\.)?($name)/gi) {
            $report->($1, 'DELETE') if $known{$1} && !$delete{$1};
        }
        # 每个 INSERT 自成一段，避免 CTE 里别的语句的 ON CONFLICT 误算到它头上。
        for my $segment (split /(?=\bINSERT\s+INTO\b)/i, $plain) {
            next unless $segment =~ /^INSERT\s+INTO\s+(?:public\.)?($name)/i;
            my $table = $1;
            next unless $known{$table};
            $report->($table, 'INSERT') unless $insert{$table};
            $report->($table, 'ON CONFLICT DO UPDATE')
                if $segment =~ /\bON\s+CONFLICT\b.*?\bDO_UPD\b/is && !$update{$table};
        }
    }
}

for my $path (sort keys %allowed) {
    push @failures, "$path - 放行项已过期（该文件没有无法解析的行锁字面量），请从放行文件删除"
        unless $allowed{$path} > 0;
}

if (@failures) {
    print STDERR "运行账号没有这些权限，生产 SQL 会在运行时报 42501（行锁需要 UPDATE 权限）：\n";
    print STDERR "$_\n" for @failures;
    exit 1;
}
print "运行账号权限门禁通过\n";

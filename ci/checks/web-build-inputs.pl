# 从 Cargo metadata 提取浏览器的工作区路径依赖闭包，核对 Web 指纹清单。

use strict;
use warnings;
use utf8;
use File::Basename qw(dirname);
use JSON::PP qw(decode_json);

binmode STDERR, ':encoding(UTF-8)';

my $raw = do { local $/; <STDIN> };
my $metadata = eval { decode_json($raw) };
die "无法解析 cargo metadata JSON：$@" if $@;
die "cargo metadata 输出必须是 JSON 对象\n" unless ref($metadata) eq 'HASH';
my $workspace_root = $metadata->{workspace_root};
die "cargo metadata 缺少字符串 workspace_root\n"
    unless defined $workspace_root && !ref($workspace_root);
my $workspace_members = $metadata->{workspace_members};
die "cargo metadata 缺少数组 workspace_members\n" unless ref($workspace_members) eq 'ARRAY';
my $metadata_packages = $metadata->{packages};
die "cargo metadata 缺少数组 packages\n" unless ref($metadata_packages) eq 'ARRAY';
for my $member (@$workspace_members) {
    die "cargo metadata 的 workspace_members 条目必须是字符串\n"
        unless defined $member && !ref($member);
}
for my $package (@$metadata_packages) {
    die "cargo metadata 的 packages 条目必须是对象\n" unless ref($package) eq 'HASH';
    for my $field (qw(id name manifest_path)) {
        die "cargo metadata 的包缺少字符串 $field\n"
            unless defined $package->{$field} && !ref($package->{$field});
    }
    die "cargo metadata 的包 $package->{id} 缺少数组 dependencies\n"
        unless ref($package->{dependencies}) eq 'ARRAY';
}
my %members = map { $_ => 1 } @$workspace_members;
my %packages = map { dirname($_->{manifest_path}) => $_ }
    grep { $members{$_->{id}} } @$metadata_packages;
my %package_paths = map { $packages{$_}->{name} => $_ } keys %packages;

my @pending = map {
    $package_paths{$_} // die "未找到浏览器工作区成员：$_\n"
} qw(auction-web-public auction-web-admin auction-web-shared);

# 按 Cargo 给出的绝对目录跟随依赖，依赖别名和不同目标的声明同样参与指纹。
my (%visited, %dependencies);
while (@pending) {
    my $directory = pop @pending;
    next if $visited{$directory}++;

    for my $dependency (@{ $packages{$directory}->{dependencies} }) {
        die "cargo metadata 的依赖条目必须是对象\n" unless ref($dependency) eq 'HASH';
        my $path = $dependency->{path};
        next unless defined $path;
        die "cargo metadata 的路径依赖必须是字符串\n" if ref($path);
        if (exists $packages{$path}) {
            push @pending, $path;
            my $relative = $path;
            $relative =~ s{^\Q$workspace_root\E/}{}
                or die "工作区依赖超出仓库根目录：$path\n";
            $dependencies{$relative} = 1;
            next;
        }
        # --no-deps 不提供非工作区成员的源码；仓库根内的路径依赖若被静默跳过，
        # Web 指纹会漏掉实际编译输入，因此这里失败关闭而不是忽略。
        die "工作区路径依赖不是工作区成员，Web 指纹会漏项：$path\n"
            if index($path, "$workspace_root/") == 0;
    }
}

my %listed = map { $_ => 1 } @ARGV;
my @missing = sort grep { !exists $listed{$_} } keys %dependencies;
my @extra = sort grep { !exists $dependencies{$_} } keys %listed;
print STDERR "Web 指纹清单缺少工作区依赖：$_\n" for @missing;
print STDERR "Web 指纹清单多出工作区依赖：$_\n" for @extra;
exit(@missing || @extra ? 1 : 0);

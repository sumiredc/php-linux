# 使い方: perl ci/inspect-process.pl <PID>
# プロセスの環境変数 (16 進数)、作業ディレクトリ、fd の指す先を、「名前=値」の行で出力する。テストが使う。
# ワーカーは PR_SET_DUMPABLE=0 のため、特権で動かす。CI のコンテナでは、このためだけに権限を付けた perl
# ($SANDBOX_PRIVILEGED_PERL)、ランナーでは sudo を使う。テスト自体には特権を与えない。
use strict;
use warnings;

my $proc = "/proc/$ARGV[0]";
open(my $environ, "<", "$proc/environ") or die "environ: $!";
print "environ=", unpack("H*", join("", <$environ>)), "\n";
opendir(my $dir, "$proc/fd") or die "fd: $!";
for my $name ("cwd", map { "fd/$_" } grep { /^\d+$/ } readdir $dir) {
    print "$name=", readlink("$proc/$name") // die("$name: $!"), "\n";
}

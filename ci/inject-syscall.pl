# 使い方: perl ci/inject-syscall.pl <TID> <システムコールの番号>
# 動いているスレッドが次に呼ぶシステムコールを、指定した番号にすり替える。乗っ取られたワーカーの代わりに、本物の
# ワーカーに違反させるテストが使う。待機中のスレッドも、割り込みを受けて待ち直すときに呼ぶ。
# 特権で動かす (ci/inspect-process.pl と同じ)。
use strict;
use warnings;
use POSIX ();

my ($tid, $number) = map { int } @ARGV;
my $machine = (POSIX::uname())[4];
my ($ptrace, $wait4) = @{
    { x86_64 => [101, 61], aarch64 => [117, 260] }->{$machine} // die "未対応の CPU: $machine"
};
use constant {
    POKEUSER => 6, SYSCALL => 24, DETACH => 17,
    SETREGSET => 0x4205, SEIZE => 0x4206, INTERRUPT => 0x4207,
    TRACESYSGOOD => 1, WALL => 0x40000000,
};

sub request {
    my ($name, $address, $data) = @_;
    syscall($ptrace, $name, $tid, $address, $data) != -1 or die "ptrace $name: $!";
}

# Perl の waitpid は、停止の理由を返さない
sub stopped {
    my $status = pack('i', 0);
    syscall($wait4, $tid, $status, WALL, 0) == $tid or die "wait4: $!";
    return unpack('i', $status) >> 8;
}

request(SEIZE, 0, TRACESYSGOOD);
request(INTERRUPT, 0, 0);
stopped();
request(SYSCALL, 0, 0);
my $reason = stopped();
$reason == (POSIX::SIGTRAP | 0x80) or die "システムコールの入口で止まらない: $reason";
if ($machine eq 'x86_64') {
    request(POKEUSER, 15 * 8, $number); # orig_rax
} else {
    my $value = pack('i', $number);
    my $vector = pack('PQ', $value, length $value);
    request(SETREGSET, 0x404, $vector); # NT_ARM_SYSTEM_CALL
}
# seccomp は、すり替えた後の番号を調べる
request(DETACH, 0, 0);

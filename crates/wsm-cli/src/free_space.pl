# Reserve the free space of the macOS disk without writing to it, then let it go. APFS then tells
# the disk that those blocks are unused, and QEMU frees them in the disk image. Each file is
# deleted as soon as it exists and only held open, so nothing stays behind if this is interrupted.
use strict;
my $keep = 4 << 30;    # apps must never see a full disk
sub avail { my @l = split /\n/, `/bin/df -k /private/tmp`; (split ' ', $l[1])[3] * 1024 }
my $piece = int(avail() / 200);
$piece = 1 << 30 if $piece < 1 << 30;
my ($got, @held) = (0);
while (avail() > $keep + $piece) {
    my $path = "/private/tmp/.orchard-free-space.$$";
    open my $file, '>', $path or die "$path: $!\n";
    unlink $path;
    # F_PREALLOCATE with struct fstore: F_ALLOCATEALL, F_PEOFPOSMODE, offset, length, allocated
    my $store = pack 'L l q q q', 4, 3, 0, $piece, 0;
    fcntl $file, 42, $store or last;
    $got += (unpack 'L l q q q', $store)[4];
    push @held, $file;
}
print $got;

#!/usr/bin/perl
use strict;
use warnings;
use Errno qw(EINTR);
use File::Temp qw(tempfile);
use JSON::PP;
use MIME::Base64 qw(decode_base64 encode_base64);
use POSIX qw(_exit);

my $json = JSON::PP->new->utf8;
$| = 1;

# One base64 input line and one JSON response per conversion. Anonymous
# files on the sandbox's temporary filesystem keep all three streams
# independent, including when the parser prints before reading EOF.
sub scratch {
  my ($handle, $path) = tempfile(DIR => '/tmp');
  unlink $path or die "unlink $path: $!\n";
  binmode $handle or die "binmode: $!\n";
  return $handle;
}

sub rewind_file {
  seek $_[0], 0, 0 or die "seek scratch file: $!\n";
}

sub contents {
  rewind_file($_[0]);
  return do { local $/; readline($_[0]) } // '';
}

sub convert {
  my ($input) = @_;
  my ($in, $out, $err) = (scratch(), scratch(), scratch());
  print {$in} $input or die "write input: $!\n";
  rewind_file($in);
  my $pid = fork();
  die "fork: $!\n" unless defined $pid;
  if ($pid == 0) {
    open(STDIN, '<&', $in) && open(STDOUT, '>&', $out) && open(STDERR, '>&', $err)
      or _exit(125);
    exec {$^X} $^X, '/upstream/changelog2spec', '--target', 'rpm' or _exit(126);
  }
  my $status;
  {
    local $SIG{ALRM} = sub { kill 'KILL', $pid };
    alarm 30;
    my $waited;
    do { $waited = waitpid($pid, 0) } while $waited == -1 && $! == EINTR;
    $status = $?;
    alarm 0;
    die "waitpid: $!\n" unless $waited == $pid;
  }
  my $stderr = contents($err);
  return {stdout => encode_base64(contents($out), '')} if $status == 0;
  # Only the pinned parser's explicit format diagnostics count as rejections.
  # A parser may have emitted partial stdout before rejecting a later entry.
  if ($status == (255 << 8) &&
      $stderr =~ /(?:^|\n)(?:unknown changelog format|bad changelog heading|bad line: [^\n]*|bad maintainer line|bad change details line: [^\n]*|no maintainer line in last entry)\n\z/) {
    return {rejected => JSON::PP::true};
  }
  die "changelog2spec wait status $status: $stderr\n";
}

while (defined(my $line = <STDIN>)) {
  chomp $line;
  my $input = decode_base64($line);
  die "invalid base64 input\n" unless encode_base64($input, '') eq $line;
  my $result = eval { convert($input) };
  print $json->encode($result // {error => $@}), "\n";
}

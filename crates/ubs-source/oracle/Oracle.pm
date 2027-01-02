package Oracle;
use strict;
use warnings;

use Digest::MD5;
use Exporter 'import';
our @EXPORT_OK = qw(read_bytes upstream_subs load_calcsrcmd5);

sub read_bytes {
  my ($path) = @_;
  open my $file, '<:raw', $path or die "$path: $!\n";
  return do { local $/; <$file> } // '';
}

sub upstream_subs {
  my ($path, @names) = @_;
  my $source = read_bytes($path);
  return join "\n", map {
    my @matches = $source =~ /^(sub \Q$_\E \{.*?^\})$/msg;
    @matches == 1 or die "$path: expected exactly one upstream $_ function\n";
    $matches[0];
  } @names;
}

sub load_calcsrcmd5 {
  my ($backend) = @_;
  my $source = upstream_subs("$backend/BSSrcrep.pm", 'calcsrcmd5');
  my $calcsrcmd5 = eval "package BSSrcrep; $source\n\\&calcsrcmd5"
    or die "Cannot load upstream calcsrcmd5: $@\n";
  return $calcsrcmd5;
}

1;

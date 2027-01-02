#!/usr/bin/env perl
use strict;
use warnings;

use BSVerify;
use BSXML;
use Digest::MD5;
use Encode qw(decode FB_CROAK LEAVE_SRC);
use FindBin qw($Bin);
use lib $Bin;
use Oracle qw(load_calcsrcmd5);

@ARGV == 3 or die "Usage: $0 OBS_BACKEND TREE PACKAGE\n";
my ($backend, $tree, $package) = @ARGV;
BSVerify::verify_packid($package);
decode('UTF-8', $package, FB_CROAK | LEAVE_SRC);
require "$backend/worker/Structured.pm";

my $calcsrcmd5 = load_calcsrcmd5($backend);

opendir my $dir, $tree or die "$tree: $!\n";
my (%files, @entries);
for my $name (sort grep { $_ ne '.' && $_ ne '..' } readdir $dir) {
  decode('UTF-8', $name, FB_CROAK | LEAVE_SRC);
  die "Not a flat regular-file tree: $tree/$name\n" if -l "$tree/$name" || !-f _;
  open my $file, '<:raw', "$tree/$name" or die "$tree/$name: $!\n";
  my $size = -s $file;
  my $md5 = Digest::MD5->new->addfile($file)->hexdigest;
  close $file or die "$tree/$name: $!\n";
  $files{$name} = $md5;
  push @entries, { name => $name, md5 => $md5, size => $size };
}
closedir $dir or die "$tree: $!\n";

print XML::Structured::XMLout($BSXML::dir, {
  name => $package,
  srcmd5 => $calcsrcmd5->(\%files),
  entry => \@entries,
});

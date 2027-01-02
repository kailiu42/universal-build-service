#!/usr/bin/env perl
use strict;
use warnings;

use BSVerify;
use BSXML;
use Digest::MD5;
use Encode qw(decode FB_CROAK);
use File::Copy qw(copy);
use File::Spec;
use File::Temp qw(tempdir);
use FindBin qw($Bin);
use JSON::PP;
use lib $Bin;
use Oracle qw(read_bytes upstream_subs load_calcsrcmd5);

@ARGV == 2 || @ARGV == 3 or die "Usage: $0 OBS_BACKEND FIXTURE [OUTPUT_TREE]\n";
my ($backend, $fixture, $output) = map { File::Spec->rel2abs($_) } @ARGV;
my $scratch = tempdir(CLEANUP => 1);
my $calcsrcmd5 = load_calcsrcmd5($backend);
my $json = JSON::PP->new->utf8->canonical->pretty;
my $input = $json->decode(read_bytes("$fixture/input.json"));

require "$backend/worker/Structured.pm";
$INC{'XML/Structured.pm'} = "$backend/worker/Structured.pm";
require BSUtil;
chdir $backend or die "$backend: $!\n"; # applylink invokes ./bs_mergechanges.

# Execute full upstream traversal and patch application. The backing store
# below only resolves fixture revisions and stores content-addressed blobs.
my $code = upstream_subs("$backend/BSSrcServer/Link.pm",
  qw(isascii patchspec topaddspec applylink handlelinks));
eval <<"PERL" or die "Cannot load upstream link functions: $@\n";
package BSSrcServer::Link;
BSUtil->import(qw(ls mkdir_p str2utf8xml xfork));
our (\$getrev, \$lsrev_linktarget);
my \$uploaddir = "$scratch";
$code
1;
PERL

my (%trees, %blobs);

sub record_tree {
  my ($role) = @_;
  my $rev = $input->{$role};
  BSVerify::verify_projid($rev->{project});
  BSVerify::verify_packid($rev->{package});
  BSVerify::verify_rev($rev->{rev});
  $rev->{vrev} =~ /\A[0-9]+\z/ or die "$role needs a numeric vrev\n";
  my $dir = "$fixture/$role";
  opendir my $dh, $dir or die "$dir: $!\n";
  my %files;
  for my $name (grep { $_ ne '.' && $_ ne '..' } readdir $dh) {
    BSVerify::verify_filename($name);
    die "$dir/$name: expected a regular file\n" if -l "$dir/$name" || !-f _;
    die "$dir/$name: delta-backed obscpio is not a flat blob\n" if $name =~ /\.obscpio\z/;
    open my $fh, '<:raw', "$dir/$name" or die "$dir/$name: $!\n";
    my $md5 = Digest::MD5->new->addfile($fh)->hexdigest;
    close $fh or die "$dir/$name: $!\n";
    $files{$name} = $md5;
    $blobs{$md5}{$name} = "$dir/$name";
  }
  closedir $dh or die "$dir: $!\n";
  # OBS includes /SERVICE in the stored checksum, but lsrev removes it.
  my $srcmd5;
  if (defined(my $marker = $rev->{service_xsrcmd5})) {
    BSVerify::verify_md5($marker);
    $srcmd5 = $calcsrcmd5->({ %files, '/SERVICE' => $marker });
  } else {
    $srcmd5 = $calcsrcmd5->(\%files);
  }
  $trees{$rev->{project}}{$rev->{package}}{$srcmd5} = \%files;
  return { %$rev, srcmd5 => $srcmd5 };
}

sub blob {
  my ($name, $md5) = @_;
  return $blobs{$md5}{$name} // die "Missing fixture blob $name ($md5)\n";
}

sub BSRevision::lsrev {
  my ($rev) = @_;
  my $files = $trees{$rev->{project}}{$rev->{package}}{$rev->{srcmd5}}
    // die "Missing fixture tree $rev->{project}/$rev->{package}:$rev->{srcmd5}\n";
  return { %$files };
}

sub BSRevision::revfilename { return blob($_[1], $_[2]) }
sub BSRevision::revreadxml { return XML::Structured::XMLin($_[3], read_bytes(blob($_[1], $_[2]))) }

sub BSSrcrep::existstree_nocompat { return exists $trees{$_[0]}{$_[1]}{$_[2]} }
sub BSSrcrep::getlinkerror { return undef }
sub BSSrcrep::copyfiles {} # Both fixture revisions use the same blob store.

sub BSSrcrep::copyonefile_tmp {
  my (undef, undef, $name, $md5, $dest) = @_;
  copy(blob($name, $md5), $dest) or die "$dest: $!\n";
}

sub BSSrcrep::addfile {
  my (undef, undef, $source, $name, $md5) = @_;
  return if exists $blobs{$md5}{$name};
  my $dest = "$scratch/$md5-$name";
  copy($source, $dest) or die "$dest: $!\n";
  $blobs{$md5}{$name} = $dest;
}

sub BSSrcrep::addmeta_link { $trees{$_[0]}{$_[1]}{$_[3]} = $_[2] }
sub BSSrcrep::addmeta_linkerror { print STDERR read_bytes($_[3]) }

my $target = record_tree('target');
my $link = record_tree('link');
record_tree('base') if exists $input->{base};

sub BSSrcServer::Access::checksourceaccess {
  my ($project, $package) = @_;
  die "Target not staged: $project/$package\n"
    unless $project eq $target->{project} && $package eq $target->{package};
}

{
  package BSSrcServer::Link;
  our $getrev = sub {
    my ($project, $package, $rev) = @_;
    BSSrcServer::Access::checksourceaccess($project, $package);
    return undef if defined($rev) && $rev ne 'latest' && $rev ne $target->{rev} && $rev ne $target->{srcmd5};
    return { %$target };
  };
  our $lsrev_linktarget = \&BSRevision::lsrev;
}

my $files = BSRevision::lsrev($link);
die "Fixture link must contain _link\n" unless exists $files->{_link};
my %expanded = %$link;
my $expanded_files = BSSrcServer::Link::handlelinks(\%expanded, $files);
ref($expanded_files) eq 'HASH' or die "Upstream link expansion failed: $expanded_files\n";

if (defined $output) {
  mkdir $output or die "$output: $!\n";
  for my $name (keys %$expanded_files) {
    copy(blob($name, $expanded_files->{$name}), "$output/$name") or die "$output/$name: $!\n";
  }
}
print $json->encode({
  srcmd5 => $target->{srcmd5},
  lsrcmd5 => $link->{srcmd5},
  xsrcmd5 => $expanded{srcmd5},
  vrev => "$expanded{vrev}",
  files => { map { decode('UTF-8', $_, FB_CROAK | Encode::LEAVE_SRC) => $expanded_files->{$_} }
    keys %$expanded_files },
});

use strict;
use warnings;
use Build;
use Build::Rpm;
use Build::Rpmmd;
use Digest::SHA;
use File::Path qw(make_path);
use File::Temp qw(tempdir);
use JSON::XS qw(decode_json);

my ($out, $boot_spec) = @ARGV;
my $cdn = 'https://downloadcontentcdn.opensuse.org';
my $obs = 'https://api.opensuse.org';
my ($backports, $slfo) = ('openSUSE:Backports:SLE-16.0', 'SUSE:SLFO:1.2');
my @projects = ($backports, $slfo);
my %repo = map { $_ => "public/build/$_/standard/x86_64/_repository" } @projects;
my $source = 'source/distribution/leap/16.0/repo/oss';
my $work = tempdir(TMPDIR => 1, CLEANUP => 1);
my $build = '/usr/lib/build';
$ENV{LC_ALL} = 'C';

my $boot_package = 'kernel-ubs';
my $upstream_boot_package = 'kernel-obs-build';
my $bootstrap_config = "$out/bootstrap.prjconf";
my $leap_config = "$out/leap-offline.prjconf";
my $bootstrap = Build::read_config_dist($bootstrap_config, 'x86_64', "$build/configs");
my $leap = Build::read_config_dist("$out/leap.prjconf", 'x86_64', "$build/configs");
my $leap_offline = Build::read_config_dist($leap_config, 'x86_64', "$build/configs");
!@{$bootstrap->{vminstall}} && !grep { /\Avmfs(?:type|options):/i } @{$bootstrap->{buildflags}}
    or die "Bootstrap inherits VM settings\n";
my @leap_vm = @{$leap->{vminstall}};
my @external_vm = grep { $_ ne $boot_package } @leap_vm;
@external_vm && @leap_vm == @external_vm + 1
    && !grep($_ eq $upstream_boot_package, @external_vm)
    && "@external_vm" eq "@{$leap_offline->{vminstall}}"
    or die "Offline Leap config must exclude only its local boot package\n";

sub run {
    system(@_) == 0 or die "Command failed ($?): @_\n";
}

sub capture {
    open(my $pipe, '-|', @_) or die "Cannot start @_: $!\n";
    my @lines = <$pipe>;
    close($pipe) or die "Command failed ($?): @_\n";
    chomp @lines;
    return @lines;
}

sub download {
    my ($origin, @paths) = @_;
    open(my $curl, '|-', qw(curl --disable --silent --show-error --fail --fail-early
                            --proto =https --globoff
                            --parallel --parallel-max 8 --retry 3 --config -))
        or die "Cannot start curl: $!\n";
    for my $path (@paths) {
        ($origin eq $obs ? grep($path =~ m{\A\Q$_\E(?:\?view=solv|/[a-zA-Z0-9_.+-]+\.rpm)\z}, values %repo)
                         : $path =~ m{\A(?:[a-zA-Z0-9_.+~-]+/)*[a-zA-Z0-9_.+~-]+\z})
            && !grep(/\A\.\.?\z/, split m{/}, $path)
            or die "Unexpected upstream path: $path\n";
        my $file = local_path($path);
        $file =~ m{\A(.+)/};
        make_path($1);
        print {$curl} "url = \"$origin/$path\"\noutput = \"$file\"\n";
    }
    close($curl) or die "Downloading from $origin failed ($?)\n";
}

sub local_path {
    my ($path) = @_;
    $path =~ s/\?view=solv\z/.solv/;
    return "$work/$path";
}

sub hashes {
    my ($path, $expected, $lock_hash) = @_;
    my ($algorithm, $digest) = $expected =~ /\A(sha256|sha512):([0-9a-f]+)\z/
        or die "Unsupported checksum for $path: $expected\n";
    my $official = Digest::SHA->new(substr($algorithm, 3));
    my $sha256 = $algorithm eq 'sha512' && $lock_hash ? Digest::SHA->new(256) : undef;
    open(my $file, '<:raw', "$work/$path") or die "$path: $!\n";
    while (1) {
        my $n = read($file, my $block, 64 * 1024);
        defined $n or die "$path: $!\n";
        last unless $n;
        $official->add($block);
        $sha256->add($block) if $sha256;
    }
    close($file) or die "$path: $!\n";
    $official->hexdigest eq $digest or die "Digest mismatch: $path\n";
    return $sha256 ? $sha256->hexdigest : $digest;
}

sub primary {
    my ($repo) = @_;
    my $repomd = "$work/$repo/repodata/repomd.xml";
    run('gpgv', '--homedir', "$work/gpg", '--keyring', 'verify.gpg',
        "$repomd.asc", $repomd);
    my ($entry) = grep { $_->{type} eq 'primary' } @{Build::Rpmmd::parse_repomd($repomd)};
    my $path = "$repo/$entry->{location}";
    download($cdn, $path);
    hashes($path, $entry->{checksum}, 0);
    return "$work/$path";
}

sub read_primary {
    my ($path, $visit) = @_;
    my @unpack = $path =~ /\.zst\z/ ? ('zstd', '-dc') : ('gzip', '-dc');
    open(my $pipe, '-|', @unpack, $path) or die "Cannot open $path: $!\n";
    Build::Rpmmd::parse($pipe, $visit, withchecksum => 1);
    close($pipe) or die "Cannot decompress $path\n";
}

sub version {
    my ($p) = @_;
    return ($p->{epoch} || 0) . ":$p->{version}-$p->{release}";
}

sub trusted_rpm_identity {
    my ($path) = @_;
    my $file = "$work/$path";
    my @sigs = capture('rpmkeys', '--dbpath', "$work/rpmdb", '--checksig', '--verbose', $file);
    grep(/\bSignature,? .*: OK\z/, @sigs) or die "RPM has no trusted signature: $path\n";
    my ($identity) = capture('rpm', '-qp', '--qf',
        '%{NAME} %{EPOCHNUM}:%{VERSION}-%{RELEASE} %{ARCH} %{SOURCEPACKAGE} %{PAYLOADCOMPRESSOR}', $file);
    return $identity;
}

sub verified_srpm {
    my ($repo, $p) = @_;
    my $path = "$repo/$p->{location}";
    my $identity = trusted_rpm_identity($path);
    my ($name, $evr, undef, $source_package, $compressor) = split ' ', $identity;
    $name eq $p->{name} && $evr eq version($p)
        && $source_package eq '1' && $compressor eq 'gzip'
        or die "Unexpected RPM metadata in $path: $identity\n";
    my $sha = hashes($path, $p->{checksum}, 1);
    return ($path, $sha, -s "$work/$path");
}

make_path("$work/gpg", {mode => 0700});
my @keys = glob '/keys/*.asc';
run('gpg', '--batch', '--homedir', "$work/gpg", '--import', @keys);
# Export a binary keyring for gpgv, rather than using the GnuPG keybox.
run('gpg', '--batch', '--homedir', "$work/gpg",
    '--output', "$work/gpg/verify.gpg", '--export');
run('rpmkeys', '--dbpath', "$work/rpmdb", '--import', @keys);
download($cdn, "$source/repodata/repomd.xml", "$source/repodata/repomd.xml.asc");
my $source_index = primary($source);

my %recipes = (gawk => 'gawk.spec', glibc => 'glibc.spec', hello => 'hello.spec',
               kernel => 'kernel-default.spec', zlib => 'zlib.spec');
my %wanted = map { $_ => $_ } grep { $_ ne 'kernel' } keys %recipes;
$wanted{$_} = 'kernel' for qw(kernel-source kernel-default);
my (%srpm, %kernel_sources);
read_primary($source_index, sub {
    my ($p) = @_;
    my $name = $p->{name};
    return unless exists $wanted{$name};
    # Leap indexes .nosrc.rpm as src as well; distinguish by the path.
    my $kind = $name eq 'kernel-default' ? 'nosrc' : 'src';
    return unless $p->{arch} eq 'src' && $p->{location} =~ /\.\Q$kind\E\.rpm\z/;
    $kernel_sources{version($p)} = $p if $name eq 'kernel-source';
    $srpm{$name} = $p if !exists($srpm{$name})
        || Build::Rpm::verscmp(version($srpm{$name}), version($p), 0) < 0;
});
for my $name (sort keys %wanted) {
    exists $srpm{$name} or die "No Leap source RPM for $name\n";
}
$srpm{'kernel-source'} = $kernel_sources{version($srpm{'kernel-default'})}
    or die "No matching kernel-source RPM for the newest kernel-default\n";

my @sources = sort { $a->{location} cmp $b->{location} }
    values %srpm;
download($cdn, map { "$source/$_->{location}" } @sources);
my ($source_bytes, @source_lines) = (0);
for my $p (@sources) {
    my ($path, $sha, $size) = verified_srpm($source, $p);
    my $package = $wanted{$p->{name}};
    my $keep = $p->{name} eq 'kernel-source' ? '-' : $recipes{$package};
    push @source_lines, "$package $path $sha $keep\n";
    $source_bytes += $size;
    make_path("$work/specs/$package");
    # The kernel spec needs its sibling kernel-spec-macros (in kernel-source).
    run('bash', '-e', '-o', 'pipefail', '-c',
        'cd "$1"; rpm2cpio "$2" | cpio --quiet --no-absolute-filenames -idm',
        'extract-rpm', "$work/specs/$package", "$work/$path");
}

sub obs_packages {
    my ($project) = @_;
    my $path = local_path("$repo{$project}?view=solv");
    open(my $dump, '-|', 'dumpsolv', '-j', $path) or die "Cannot start dumpsolv: $!\n";
    my $json = do { local $/; <$dump> };
    close($dump) or die "dumpsolv failed for $project ($?)\n";
    my ($repository) = @{decode_json($json)->{repositories}};
    my %packages;
    for my $p (@{$repository->{solvables}}) {
        my ($name, $arch, $evr, $file) = @{$p}{map { "solvable:$_" } qw(name arch evr mediafile)};
        next unless defined $arch && $arch =~ /\A(?:x86_64|noarch)\z/;
        defined $name && $name =~ /\A[a-zA-Z0-9_.+-]+\z/
            && defined $file && $file eq "$name.rpm"
            && $evr =~ /\A(?:(\d+):)?([^\s-]+)-([^\s-]+)\z/
            or die "Unexpected package in $project: $name $arch $evr\n";
        my ($epoch, $version, $release) = ($1 || 0, $2, $3);
        next if $name =~ /\A(?:\Q$boot_package\E|\Q$upstream_boot_package\E)(?:-|\z)/
            || exists $packages{$name};
        my $location = "$repo{$project}/$file";
        my %pkg = (name => $name, arch => $arch, epoch => $epoch, version => $version,
            release => $release, location => local_path($location), path => $location);
        for my $field (qw(provides requires conflicts obsoletes recommends supplements)) {
            next unless $p->{"solvable:$field"};
            $pkg{$field} = [grep { $_ ne 'solvable:prereqmarker' } @{$p->{"solvable:$field"}}];
        }
        $packages{$name} = \%pkg;
    }
    return \%packages;
}

download($obs, map { "$repo{$_}?view=solv" } @projects);
my %upstream = map { $_ => obs_packages($_) } @projects;

sub write_pool {
    my ($file, $packages, @path) = @_;
    my %selected;
    open(my $deps, '>:encoding(UTF-8)', $file) or die "$file: $!\n";
    for my $project (@path) {
        for my $name (sort keys %{$packages->{$project}}) {
            next if exists $selected{$name};
            my $pkg = $packages->{$project}{$name};
            Build::writedeps($deps, $pkg);
            $selected{$name} = $pkg;
        }
    }
    close($deps) or die "$file: $!\n";
    return \%selected;
}

sub solve {
    my ($depsfile, $packages, $case, $config, @args) = @_;
    my %selected;
    for my $line (capture("$build/expanddeps", '--dist', $config,
                        '--archpath', 'x86_64', '--depfile', $depsfile, @args)) {
        if ($line =~ m{\A(\S+) \Q$work/\E(\S+\.rpm)\z}) {
            my ($name, $path) = ($1, $2);
            $packages->{$name} && $packages->{$name}{path} eq $path
                or die "Unexpected dependency path for $case: $line\n";
            $selected{$name} = $path;
        } elsif ($line =~ m{\A\S+ /\S+\.rpm\z}) {
            die "Unexpected dependency path for $case: $line\n";
        }
    }
    %selected or die "No build dependency result for $case\n";
    return \%selected;
}

my %leap_cases = ('C++ toolchain' => ['gcc-c++']);
for my $package (keys %recipes) {
    my $spec = "$work/specs/$package/$recipes{$package}";
    -s $spec or die "Missing spec: $spec\n";
    $leap_cases{$package} = ['--obspackage', $package, $spec];
}

-s $boot_spec or die "Missing spec: $boot_spec\n";
my @targets = (
    { name => 'Bootstrap', config => $bootstrap_config, path => [$slfo],
      cases => { $boot_package => ['--obspackage', $boot_package, $boot_spec] } },
    { name => 'Leap', config => $leap_config, vm => 1, path => [$backports, $slfo],
      cases => \%leap_cases },
);
my %base;
for my $target (@targets) {
    my $depsfile = "$work/$target->{name}.deps";
    my $packages = write_pool($depsfile, \%upstream, @{$target->{path}});
    my @vm = $target->{vm} ? ('--vm') : ();
    for my $case (sort keys %{$target->{cases}}) {
        my $result = $target->{expected}{$case} =
            solve($depsfile, $packages, $case, $target->{config}, @vm, @{$target->{cases}{$case}});
        for my $name (keys %$result) {
            $base{$result->{$name}} = $packages->{$name};
        }
        printf STDERR "%s %s: %d build packages (%s VM, including preinstall)\n",
            $target->{name}, $case, scalar keys %$result, @vm ? 'with' : 'without';
        print STDERR "  toolchain: ", join(', ', map { "$_ " . version($packages->{$_}) }
            sort grep { /\A(?:cpp|gcc)(?:-build.*|(?:13|15)(?:-PIE|-c\+\+)?)?\z/ } keys %$result), "\n";
    }
}

# Backports hello provides a prebuilt example while Leap builds the SRPM.
my $hello = $upstream{$backports}{hello} or die "Missing prebuilt Backports hello\n";
$base{$hello->{path}} = $hello;

download($obs, sort keys %base);
my ($base_bytes, @base_lines) = (0);
my %locked;
for my $path (sort keys %base) {
    my $p = $base{$path};
    my $name = $p->{name};
    my ($project) = grep { index($path, "$repo{$_}/") == 0 } @projects;
    my $identity = trusted_rpm_identity($path);
    my ($actual, $evr, $arch, $source_package) = split ' ', $identity;
    $actual eq $name && $evr eq version($p) && $arch eq $p->{arch} && $source_package eq '(none)'
        or die "RPM changed since reading $project metadata: $path ($identity)\n";
    open(my $rpm, '<:raw', "$work/$path") or die "$path: $!\n";
    my $sha = Digest::SHA->new(256)->addfile($rpm)->hexdigest;
    close($rpm) or die "$path: $!\n";
    push @base_lines, "$project $name $path $sha\n";
    $base_bytes += -s "$work/$path";
    my $q = Build::query("$work/$path", addselfprovides => 1, conflicts => 1, evra => 1,
        buildtime => 1, weakdeps => 1, filedeps => 1)
        or die "Cannot read dependency headers: $path\n";
    $q->{path} = $path;
    $q->{location} = "$work/$path";
    $locked{$project}{$name} = $q;
}

# Verify the build closure with the actual binary headers and no upstream pool.
for my $target (@targets) {
    my $depsfile = "$work/$target->{name}.locked-deps";
    my $packages = write_pool($depsfile, \%locked, @{$target->{path}});
    my @vm = $target->{vm} ? ('--vm') : ();
    for my $case (sort keys %{$target->{cases}}) {
        my $only = solve($depsfile, $packages, $case, $target->{config}, @vm, @{$target->{cases}{$case}});
        my $all = $target->{expected}{$case};
        keys(%$only) == keys(%$all) && !grep { ($only->{$_} // '') ne $all->{$_} } keys %$all
            or die "Build dependency result for $case differs against the locked repository\n";
        print STDERR "$target->{name} $case: verified locked closure\n";
        # Match the worker's dependency check before any scriptlets run.
        my $root = tempdir(DIR => $work);
        run('rpm', '--noplugins', '--root', $root, '--initdb');
        run('rpm', '--noplugins', '--root', $root, qw(--test --noscripts --notriggers
            --install --nosignature --), map { "$work/$_" } sort values %$only);
        print STDERR "$target->{name} $case: verified empty-root RPM transaction\n";
    }
}

sub write_lock {
    my ($name, $header, @rows) = @_;
    open(my $lock, '>', "$out/$name") or die "$name: $!\n";
    print {$lock} "# Generated by deploy/staging/seed/refresh-lock.sh; do not edit.\n";
    print {$lock} "# $header\n", @rows;
    close($lock) or die "$name: $!\n";
}

write_lock('sources.lock', 'package relative-CDN-path sha256 kept-spec-or--', sort @source_lines);
write_lock('base.lock', 'owning-project rpm-name relative-OBS-path sha256', sort @base_lines);
printf STDERR "Verified %d source RPMs (%d bytes) and %d binary RPMs (%d bytes)\n",
    scalar @sources, $source_bytes, scalar @base_lines, $base_bytes;

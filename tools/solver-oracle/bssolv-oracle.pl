#!/usr/bin/perl
# SPDX-License-Identifier: GPL-2.0-or-later
use strict;
use warnings;
use BSSolv;
use Cwd qw(abs_path);
use Digest::MD5 qw(md5_hex);
use File::Temp qw(tempdir);
use JSON::PP;

my $json = JSON::PP->new->utf8->canonical;
my @flags = qw(ignoreconflicts dorecommends dosupplements keepfilerequires);
my %sort_modes = (cycles => 0, sccs => 1, both => 2);
my %meta_modes = (legacy => 0, cycle_aware => 1);
my %tools = (rpm => 'rpms2solv', deb => 'deb2solv',
             arch => 'archpkgs2solv', apk => 'apk2solv');
my %index_tools = (
    rpm => ['rpmmd2solv'], deb => ['deb2solv', '-r'],
    arch => ['archrepo2solv'], apk => ['apk2solv', '-r'],
);
my $tools_dir = '/opt/bssolv/libsolv/build/tools';

sub read_json {
    local $/;
    return $json->decode(<STDIN>);
}

sub load_pool {
    my ($input) = @_;
    my $pool = BSSolv::pool->new;
    $pool->settype($input->{dist} // 'rpm');
    my @repos;
    for my $repo (@{$input->{repositories}}) {
        if (exists $repo->{solv}) {
            push @repos, $pool->repofromfile($repo->{name}, $repo->{solv});
        } else {
            push @repos, $pool->repofromdata($repo->{name}, $repo->{packages});
        }
    }
    $pool->createwhatprovides($input->{unordered} // 0);
    return ($pool, \@repos);
}

sub identity {
    my ($pool, $p) = @_;
    my $data = $pool->pkg2data($p);
    return [ $pool->pkg2reponame($p), @{$data}{qw(name arch epoch version release)} ];
}

sub expand {
    my ($pool, $case) = @_;
    my $config = $case->{config} // {};
    my %conf = %$config;
    for my $flag (@flags) {
        $conf{"expandflags:$flag"} = $conf{$flag};
    }
    for my $ignore (@{$conf{ignore} // []}) {
        if ($ignore =~ /:/) {
            my ($package, @targets) = split /[:,]/, $ignore;
            $conf{ignoreh}{"$package:$_"} = 1 for @targets;
        } else {
            $conf{ignoreh}{$ignore} = 1;
        }
    }
    my @answers;
    for my $request (@{$case->{requests}}) {
        # Run each request from the same provider state. Creating the expander
        # can add file providers; do not accumulate them across requests.
        $pool->createwhatprovides($case->{pool}{unordered} // 0);
        my $xp = BSSolv::expander->new($pool, \%conf);
        my (@args, @native);
        my $extract;
        for my $arg (@$request) {
            if ($arg eq '--extractnative--') {
                push @args, $arg, \@native;
                $extract = 1;
            } else {
                push @args, $arg;
            }
        }
        my ($ok, @items) = $xp->expand(@args);
        my $answer = $ok ? { packages => [sort @items] } : { errors => \@items };
        if ($ok && $extract) {
            my (@direct, @indirect);
            my $part = \@direct;
            for my $name (@native) {
                if ($name eq '--directdepsend--') {
                    $part = \@indirect;
                } else {
                    push @$part, $name;
                }
            }
            $answer->{native} = { direct => [sort @direct], indirect => [sort @indirect] };
        }
        push @answers, $answer;
    }
    return \@answers;
}

sub evaluate {
    my ($case) = @_;
    my $kind = $case->{kind};
    if ($kind eq 'sort') {
        my @cycles;
        my @args = ($case->{dependencies}, $case->{map});
        my $source_sort = exists $case->{sources};
        push @args, $case->{sources} if $source_sort;
        push @args, \@cycles, @{$case->{packages}};
        BSSolv::setdepsortsccs($sort_modes{$case->{mode} // 'cycles'});
        my @order = $source_sort ? BSSolv::depsort2(@args) : BSSolv::depsort(@args);
        return { order => \@order, cycles => \@cycles };
    }
    if ($kind eq 'gen_meta') {
        BSSolv::setgenmetaalgo($meta_modes{$case->{algo} // 'legacy'});
        return [BSSolv::gen_meta($case->{subpackages}, @{$case->{lines}})];
    }
    if ($kind eq 'add_meta') {
        my @lines = @{$case->{base}};
        my @args = (\@lines, $case->{input}, $case->{bin});
        push @args, $case->{packid} if defined $case->{packid};
        BSSolv::add_meta(@args);
        return \@lines;
    }
    if ($kind eq 'depth_of_difference') {
        return BSSolv::diffdepth_meta($case->{left}, $case->{right});
    }
    my ($pool) = load_pool($case->{pool});
    return expand($pool, $case) if $kind eq 'expand';
    if ($kind eq 'providers') {
        my @results;
        for my $query (@{$case->{queries}}) {
            my @entries = map { identity($pool, $_) } grep { $_ > 1 } $pool->whatprovides($query);
            push @results, [sort { $json->encode($a) cmp $json->encode($b) } @entries];
        }
        return \@results;
    }
    if ($kind eq 'scheduling_maps') {
        my %notready = map {
            $_ => { map { $_ => 1 } @{$case->{notready}{$_}} }
        } sort keys %{$case->{notready} // {}};
        my ($pkg, $src, $local, $blocked, $subpacks) =
            $pool->preparehashes($case->{local}, \%notready);
        my %packages = map { $_ => identity($pool, $pkg->{$_}) } sort keys %$pkg;
        my %subs = map { $_ => [sort @{$subpacks->{$_}}] } sort keys %$subpacks;
        return { dep2pkg => \%packages, dep2src => $src, depislocal => [sort keys %$local],
                 notready => [sort keys %$blocked], subpacks => \%subs };
    }
    if ($kind eq 'record') {
        return [map { $pool->pkg2data($_) } $pool->allpackages];
    }
    die "unknown case kind: $kind\n";
}

sub expansion_config {
    my ($config) = @_;
    my %result = map { $_ => $config->{$_} // [] } qw(prefer conflict);
    $result{ignore} = [sort keys %{$config->{ignoreh} // {}}];
    $result{fileprovides} = $config->{fileprovides} // {};
    for my $flag (@flags) {
        $result{$flag} = $config->{"expandflags:$flag"} ? JSON::PP::true : JSON::PP::false;
    }
    return \%result;
}

sub read_config {
    my ($spec) = @_;
    require Build;
    my $dir = "$ENV{OBS_BUILD}/configs";
    my $config = Build::read_config_dist($spec->{prjconf}, $spec->{arch}, $dir);
    die "$spec->{prjconf}: expected $spec->{dist}, read $config->{binarytype}\n"
        unless $config->{binarytype} eq $spec->{dist};
    return expansion_config($config);
}

sub prepare {
    my ($specs) = @_;
    my @cases;
    for my $spec (@$specs) {
        my ($name, $dist) = @{$spec}{qw(name dist)};
        my $tool = $tools{$dist} // die "unknown package format: $dist\n";
        my $solv = "$name.solv";
        my @packages = map { $_->{file} } @{$spec->{packages}};
        if ($spec->{convert}) {
            my @opts = $dist eq 'rpm' ? ('-i') : ();
            open my $input, '-|', "$tools_dir/$tool", @opts, '--', @packages
                or die "start $tool: $!";
            open my $out, '>:raw', $solv or die "$solv: $!";
            while (read($input, my $bytes, 65536)) {
                print {$out} $bytes;
            }
            close $input or die "$tool failed: $?\n";
            close $out or die "$solv: $!";
        }

        my $pool_input = { dist => $dist, repositories => [{ name => $name, solv => $solv }] };
        my ($pool) = load_pool($pool_input);
        my @all = $pool->allpackages;
        die "$name: expected " . @packages . ' packages, read ' . @all . "\n"
            unless @all == @packages;
        my @data = map { $pool->pkg2data($_) } @all;
        if ($spec->{rich_deps}) {
            die "$name: snapshot no longer exercises rich RPM dependencies\n"
                unless grep { / <IF> | <UNLESS> | & | \| / } map { @{$_->{requires} // []} } @data;
        }
        my @names = map { $_->{name} } @data;
        my @queries = (@names, @{$spec->{queries}});
        my @requests = map { [$_] } @names;
        push @requests, map { ['--directdepsend--', $_] } @{$spec->{expand_queries} // []};
        my %graph = map {
            my $pkg = $_;
            my %seen;
            $pkg->{name} => [
                grep { $_ ne $pkg->{name} && !$seen{$_}++ }
                map { $pool->pkg2name($_) }
                grep { $_ > 1 }
                map { $pool->whatprovides($_) } @{$pkg->{requires} // []}
            ];
        } @data;
        my %sources = map { $_->{name} => $_->{source} // $_->{name} } @data;
        my %source_graph;
        for my $package (@names) {
            push @{$source_graph{$sources{$package}}}, map { $sources{$_} } @{$graph{$package}};
        }
        my %md5 = map { $_->{name} => md5_hex($json->encode($_)) } @data;
        my @base_meta = map { "$md5{$_}  $_" } @names;
        my @edge_meta = map {
            my $dependent = $_;
            map { "$md5{$_}  $dependent/$_" } @{$graph{$dependent}}
        } @names;
        push @cases,
            { name => "$name/expand", kind => 'expand', pool => $pool_input,
              config => read_config($spec), requests => \@requests },
            { name => "$name/whatprovides", kind => 'providers', pool => $pool_input,
              queries => \@queries },
            { name => "$name/prepare_hashes", kind => 'scheduling_maps', pool => $pool_input,
              local => $name },
            { name => "$name/depsort", kind => 'sort', dependencies => \%graph,
              packages => \@names, mode => 'cycles' },
            { name => "$name/depsort2", kind => 'sort', dependencies => \%source_graph,
              packages => \@names, sources => \%sources, mode => 'sccs' },
            { name => "$name/gen_meta", kind => 'gen_meta', subpackages => [], algo => 'cycle_aware',
              lines => [@base_meta, @edge_meta] },
            { name => "$name/diffdepth", kind => 'depth_of_difference', left => \@base_meta,
              right => join("\n", @base_meta, @edge_meta, '') },
            { name => "$name/pkg2data", kind => 'record', pool => $pool_input };
    }
    return \@cases;
}

sub convert_index {
    my ($dist, $input) = @_;
    my ($file, $solv) = @{$input}{qw(file solv)};
    if (exists $input->{filelists}) {
        die "filelists are only supported for rpm\n" unless $dist eq 'rpm';
        my $dir = tempdir(CLEANUP => 1);
        mkdir "$dir/repodata" or die "mkdir $dir/repodata: $!";
        open my $repomd, '>', "$dir/repodata/repomd.xml" or die "repomd.xml: $!";
        print {$repomd} qq{<repomd xmlns="http://linux.duke.edu/metadata/repo">\n};
        my %paths = (primary => $file, filelists => $input->{filelists});
        for my $kind (sort keys %paths) {
            my $from = abs_path($paths{$kind}) // die "$paths{$kind}: $!";
            symlink $from, "$dir/repodata/$kind.xml" or die "link $kind: $!";
            print {$repomd} qq{<data type="$kind"><location href="repodata/$kind.xml"/></data>\n};
        }
        print {$repomd} "</repomd>\n";
        close $repomd or die "repomd.xml: $!";
        system("$tools_dir/repo2solv", '-F', '-o', $solv, $dir) == 0
            or die "$solv: repo2solv failed ($?)\n";
        return;
    }
    my ($tool, @options) = @{$index_tools{$dist} // die "unknown index format: $dist\n"};
    my $pid = fork() // die "fork $tool: $!";
    if (!$pid) {
        open STDIN, '<:raw', $file or die "$file: $!";
        open STDOUT, '>:raw', $solv or die "$solv: $!";
        exec "$tools_dir/$tool", @options or die "exec $tool: $!";
    }
    waitpid($pid, 0) == $pid && $? == 0 or die "$file: $tool failed ($?)\n";
}

sub prepare_indexes {
    my ($input) = @_;
    my $dist = $input->{dist};
    for my $index (@{$input->{inputs}}) {
        convert_index($dist, $index);
        my $pool = BSSolv::pool->new;
        $pool->settype($dist);
        my $file = $index->{solv};
        my $repo = $pool->repofromfile($file, $file) or die "$file: unreadable snapshot\n";
        my @packages = $repo->allpackages;
        die "$file: no packages after conversion\n" unless @packages;
        if (defined $index->{count} && @packages != $index->{count}) {
            die "$file: expected $index->{count} packages, read " . @packages . "\n";
        }
    }
    return { repositories => scalar @{$input->{inputs}} };
}

sub graph_config {
    my ($input) = @_;
    require Build;
    my $arch = $input->{arch} // 'x86_64';
    $arch = 'x86_64' if $input->{dist} eq 'deb' && $arch eq 'amd64';
    my $config = Build::read_config($arch, $input->{prjconf})
        or die "$input->{prjconf}: config parse failed\n";
    die "$input->{prjconf}: expected $input->{dist}, read $config->{binarytype}\n"
        unless $config->{binarytype} eq $input->{dist};
    return ($config, $arch);
}

sub config_roots {
    my ($config) = graph_config($_[0]);
    my @roots = map { @{$config->{$_} // []} } qw(preinstall vminstall required support);
    my @substitutes = map { @$_ } values %{$config->{substitute} // {}};
    my %seen;
    return [sort grep { !$seen{$_}++ } @roots, @substitutes];
}

sub build_graph {
    my ($input, $case_name) = @_;
    my ($config, $arch) = graph_config($input);
    require Build::Deb if $input->{dist} eq 'deb';
    my ($pool) = load_pool($input);
    my ($bin, $source, $local, undef, $subpacks) =
        $pool->preparehashes($input->{repositories}[0]{name});
    my @packages = sort { $a->{name} cmp $b->{name} } @{$input->{packages}};
    my %owners;
    if ($input->{dist} eq 'arch' || $input->{dist} eq 'apk') {
        # These binary formats do not carry a trusted OBS producer key.
        # Resolve only catalog-owned outputs, as the scheduler does.
        for my $pkg (@packages) {
            for my $binary (@{$pkg->{subpacks}}) {
                $owners{$binary} = exists $owners{$binary} ? undef : $pkg->{name};
            }
        }
        $source = { map { $_ => $owners{$_} }
            grep { exists $local->{$_} && defined $owners{$_} } keys %owners };
        # Build::get_deps needs the reverse of the same trusted ownership map.
        # The headers alone cannot identify another split binary of this source.
        $subpacks = {};
        push @{$subpacks->{$source->{$_}}}, $_ for sort keys %$source;
    }
    my (%answers, %dependencies, %pkg2src, @case_packages);
    my $expander = BSSolv::expander->new($pool, $config);
    {
        no warnings qw(redefine once);
        # Exercise obs-build's BuildRequires/config pipeline with the same
        # expander used by OBS, not Build::Expand's pure Perl implementation.
        my $arguments;
        local *Build::expand = sub {
            shift;
            $arguments = [@_] if defined $case_name;
            return $expander->expand(@_);
        };
        for my $package (@packages) {
            my $name = $package->{name};
            die "duplicate source: $name\n" if exists $pkg2src{$name};
            my $src = $name;
            $src =~ s/:[^:]+$// if exists $package->{multibuild};
            my $deps = $package->{deps};
            if (defined $package->{dsc}) {
                my @lines = split /\n/, $package->{dsc};
                unshift @lines, "Source: $src" unless grep { /^Source:/i } @lines;
                my $dsc = Build::Deb::parse($config, \@lines);
                die "$name: $dsc->{error}\n" if exists $dsc->{error};
                $src = $dsc->{name};
                $deps = $dsc->{deps};
                $pkg2src{$name} = $src;
                if (exists $dsc->{exclarch} && !grep { $_ eq $arch } @{$dsc->{exclarch}}) {
                    push @case_packages, { name => $name, source => $src,
                        subpacks => $subpacks->{$src} // [] } if defined $case_name;
                    next;
                }
            }
            die "$name: missing build dependencies\n" unless ref($deps) eq 'ARRAY';
            $pkg2src{$name} = $src;
            my $outputs = $subpacks->{$src} // [];
            $arguments = undef;
            my ($ok, @answer) = Build::get_deps($config, $outputs, @$deps);
            if (defined $case_name) {
                die "$name: no expansion request was produced\n" unless defined $arguments;
                # Only preinstall/support names that were not explicitly
                # requested are filtered from the installed graph result.
                my %requested = map { $_ => 1 } @$arguments;
                my %excluded = map { $_ => 1 } grep { !$requested{$_} }
                    (@{$config->{preinstall}}, @{$config->{support}});
                push @case_packages, { name => $name, source => $src, subpacks => $outputs,
                    args => $arguments, fallback => $deps, exclude => [sort keys %excluded] };
                next;
            }
            $answers{$name} = $ok ? { deps => \@answer } : { errors => \@answer };
            my $used = $ok ? \@answer : $deps;
            $dependencies{$name} = [grep { exists $source->{$_} || !exists $bin->{$_} } @$used];
        }
    }
    if (defined $case_name) {
        return { name => $case_name, kind => 'build_graph',
            pool => { dist => $input->{dist}, repositories => $input->{repositories} },
            config => expansion_config($config), packages => \@case_packages,
            binary_to_source => $source, known_binaries => [sort keys %$bin] };
    }
    my @groups;
    BSSolv::setdepsortsccs($sort_modes{both});
    my @order = BSSolv::depsort2(\%dependencies, $source, \%pkg2src, \@groups,
        map { $_->{name} } @packages);
    my (@cycles, @sccs);
    my $after_separator;
    for my $group (@groups) {
        if (!@$group) {
            $after_separator = 1;
        } elsif ($after_separator) {
            push @cycles, $group;
        } else {
            push @sccs, $group;
        }
    }
    return { packages => \%answers, order => \@order, cycles => \@cycles, sccs => \@sccs };
}

my $mode = shift @ARGV // 'run';
my $input = read_json();
my $output;
if ($mode eq 'prepare') {
    $output = prepare($input);
} elsif ($mode eq 'prepare_index') {
    $output = prepare_indexes($input);
} elsif ($mode eq 'dump') {
    my ($pool) = load_pool($input);
    $output = [map { +{ %{$pool->pkg2data($_)}, repository => $pool->pkg2reponame($_) } }
        $pool->allpackages];
} elsif ($mode eq 'build_graph') {
    $output = build_graph($input);
} elsif ($mode eq 'graph-case') {
    my $name = shift @ARGV // die "graph-case requires a case name\n";
    $output = build_graph($input, $name);
} elsif ($mode eq 'config_roots') {
    $output = config_roots($input);
} elsif ($mode eq 'run') {
    my %answers;
    for my $case (@$input) {
        my $name = $case->{name};
        die "duplicate case: $name\n" if exists $answers{$name};
        $answers{$name} = eval { evaluate($case) };
        die "$name: $@" if $@;
    }
    $output = \%answers;
} else {
    die "usage: bssolv-oracle.pl [run|prepare|prepare_index|dump|build_graph|graph-case NAME|config_roots] < input.json\n";
}
print $json->pretty->encode($output);

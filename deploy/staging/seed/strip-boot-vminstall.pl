use strict;
use warnings;

# Run with perl -p (and -i to update files in place).
if (/\A(\h*VMinstall\h*:)([^#\r\n]*)(#[^\r\n]*)?(\r?\n)?\z/i) {
    my ($directive, $names, $comment, $eol) = ($1, $2, $3, $4);
    my @names = split ' ', $names;
    my @keep = grep { !/\A!?kernel-(?:obs-build|ubs)\z/ } @names;
    if (@keep != @names) {
        $_ = @keep ? "$directive @keep" : '';
        $_ .= (@keep ? ' ' : '') . $comment if defined $comment;
        $_ .= $eol if length($_) && defined $eol;
    }
}

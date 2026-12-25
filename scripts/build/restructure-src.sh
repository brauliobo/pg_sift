#!/usr/bin/env bash
# The layout checker of src/. The move of the files into one folder per area (core/, bm25/, col/, agg/, table/) and
# the rename of every file to its short name (x.c in bm25/, not sift_x.c) are done; this script keeps the layout from drifting. A big context of an
# area is a folder of its own, one level down (agg/topn/run.c; col/f1/ and table/f1/ hold the Format 1 files and col/f2/ and core/f2/ the Format 2 ones, whose contexts are one level down in them); a source includes it by its path from src/ (#include "agg/topn/run.h").
#
#   scripts/build/restructure-src.sh --check    exit 1 and list: a file of src/ outside the area folders, a file of a renamed area that still has the
#                                         sift_ prefix, a reference to a file of src/ that does not exist, a
#                                         reference by the old name of a renamed file. Run it after a merge, before the build.
#   scripts/build/restructure-src.sh --map      the files of src/, area and name
#
# RENAMED lists the areas whose files have short names; the other areas are renamed one at a time (a source includes a file of a renamed area
# by its path from src/: #include "bm25/query.h"). Not checked (history): releases/, results/, docs/releases/, docs/results/, bench/xbench/,
# the old renames' scripts, the design notes; of a CHANGELOG.md only the Unreleased part.
set -euo pipefail
cd "$(dirname "$0")/../.."

AREAS='core bm25 col agg table host_pg'
RENAMED='bm25 col agg table core'
KEEP='areas.mk portable.list portable-col.list pg-only.list'

src_files() { git ls-files -- src | grep -v -E "^src/($(tr ' ' '|' <<<"$KEEP"))\$" || true; }

check_layout() {
	local f dir area name rc=0
	while read -r f; do
		dir=${f#src/}; area=${dir%%/*}; name=${dir#*/}
		if [[ $dir != */* || $name == */*/*/*/* ]] || [[ " $AREAS " != *" $area "* ]]; then echo "$f: not in a folder of src/ ($AREAS), or deeper than area/d1/d2/d3/ (four folders)"; rc=1; continue; fi
		if [[ " $RENAMED " == *" $area "* && ${name##*/} == sift_* && $f != src/core/sift_rs_ffi.h ]]; then echo "$f: a file of $area/ still has the sift_ prefix"; rc=1; fi
	done < <(src_files)
	return $rc
}

# the tracked text files whose references are checked
EXCLUDE='^(releases/|results/|docs/results/|docs/releases/|bench/xbench/|LICENSE$|scripts/compat/old-lib-patches/|scripts/(build/restructure-src|check/path-redundancy)\.|scripts/check/retired-c-sources\.list$|scripts/test/perf-select\.py$)'
files() { git grep -I -l -E "src/(${AREAS// /|})/|sift_[A-Za-z0-9_]+\.(c|h)" -- . | grep -Ev "$EXCLUDE" || true; }

read -r -d '' PERL <<'EOF' || true
use strict; use warnings;
my $areas = join '|', split ' ', $ENV{AREAS};
my %renamed = map { $_ => 1 } split ' ', $ENV{RENAMED};
my $bad = 0;
my %moved;
if (open my $mv, '<', 'scripts/ci/moved-sources.tsv') { while (<$mv>) { next if /^#/; chomp; my @c = split /\t/; $moved{$c[1]} = 1 if @c > 1 } close $mv }
my %retired;
if (open my $rt, '<', 'scripts/check/retired-c-sources.list') { while (<$rt>) { next if /^#/ || /^\s*$/; chomp; $retired{$_} = 1 } close $rt }
my %src_exists;
my %sift_unrenamed;
my %base_areas;
if (open my $ls, '-|', 'git', 'ls-files', '--', 'src') {
	while (<$ls>) {
		chomp;
		$src_exists{$_} = 1;
		if (m{^src/([^/]+)/([^/]+)$}) {
			my ($a, $f) = ($1, $2);
			$sift_unrenamed{$f} = 1 if $f =~ /^sift_/;
			push @{ $base_areas{$f} }, $a if $renamed{$a};
		}
	}
	close $ls;
}
sub report { my ($f, $text, $pos, $msg) = @_; my $n = 1 + (() = substr($text, 0, $pos) =~ /\n/g); print "$f:$n: $msg\n"; $bad++ }
while (my $f = <STDIN>) {
	chomp $f;
	open my $in, '<:raw', $f or next;
	my $text = do { local $/; <$in> };
	close $in;
	my $head = $text;
	$head = $1 if $f =~ /CHANGELOG\.md$/ && $text =~ /^(.*?)(?=\n## [0-9])/s;
	while ($head =~ m{\bsrc/($areas)/([A-Za-z0-9_.]+(?:/[A-Za-z0-9_.]+){0,4})}g) {
		my ($a, $n, $pos) = ($1, $2, $-[0]);
		next unless $n =~ /\.(?:c|h|comp|py)$/ && $n !~ /\.$/;
		next if $retired{"src/$a/$n"};
		next if $f =~ m{^(?:scripts/(?:focus/[\w/-]+\.tsv|ci/(?:focus-pins|moved-sources)\.tsv)|sql/(?:pg_sift(?:_test)?--[0-9.-]+|[0-9.]+/[\w-]+)\.sql|rust/.*\.rs)$} && $moved{"src/$a/$n"};	# the rows made for a file that was split into a folder (scripts/ci/moved-sources.tsv), and the comments of a released script (frozen: scripts/release/sql.sha256), and a patch of the research notes (it applies to the tree it was made on)
		report($f, $head, $pos, "no such file src/$a/$n") unless $src_exists{"src/$a/$n"} || -e "src/$a/$n";
	}
	# the old name of a file of a renamed area, written with its folder (bm25/sift_x.c), with src/ too, or alone (sift_x.c)
	while ($head =~ m{(?<![\w/.-])(?:src/)?(?:($areas)/)?sift_(\w+\.(?:c|h))\b}g) {
		my ($a, $n, $pos) = ($1, $2, $-[0]);
		next if $sift_unrenamed{"sift_$n"};	# the file of an area that is not renamed yet
		if ($a) { report($f, $head, $pos, "old name $a/sift_$n (the files of $a/ have no sift_ prefix)") if $renamed{$a}; next }
		for my $r (@{ $base_areas{$n} || [] }) { report($f, $head, $pos, "old name sift_$n (now $r/$n)") }
	}
}
exit($bad ? 1 : 0);
EOF

check() {
	local rc=0
	check_layout || rc=1
	files | AREAS="$AREAS" RENAMED="$RENAMED" perl -e "$PERL" || rc=1
	return $rc
}

case "${1:-}" in
	--check) check ;;
	--map)   src_files | sed -E 's#^src/([^/]+)/(.*)#\1 \2#' | sort ;;
	*)       sed -n '2,13p' "$0"; exit 2 ;;
esac

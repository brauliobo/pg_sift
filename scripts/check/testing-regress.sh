#!/usr/bin/env bash
# A regress test that calls a sift._test_ function, binds a sift_test_ C function of pg_sift, creates the test-only extension (pg_sift_test) or sets a test-only setting (sift.test_*, and the settings of src/ defined only
# under SIFT_TESTING in a test release-library-regress picks) needs the test-only build: its name matches
# TESTING_REGRESS (scripts/build/testing-regress/*.mk), or release-library-regress (the stock build) runs it and fails on a missing function or setting (needs no PostgreSQL and no build). The settings the stock
# library has (scripts/check/test-settings-shipped.allow) and a test that probes a setting with current_setting(name, true) are exempt.
#
#   scripts/check/testing-regress.sh
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
cd "$(dirname "$0")/../.."

shipped=$(sed -n 's/^\(sift\.test_[a-z0-9_]*\)\t.*/\1/p' scripts/check/test-settings-shipped.allow | tr '\n' '|' | sed 's/|$//')
lists=(scripts/build/testing-regress.mk scripts/build/testing-regress/*.mk)
mapfile -t pats < <(sed -En 's/^TESTING_REGRESS \+?= //p' "${lists[@]}" | tr ' ' '\n')
bad=0
# the list is one name for each line, in byte order inside a block (the lines up to the next comment), no name twice: concurrent additions merge cleanly
grep -nE '^TESTING_REGRESS \+?= .* ' "${lists[@]}" && { echo "TESTING_REGRESS: one name or pattern for each line"; bad=1; }
dups=$(printf '%s\n' "${pats[@]}" | sort | uniq -d)
[[ -z $dups ]] || { echo "TESTING_REGRESS: listed twice: $dups"; bad=1; }
unsorted=$(LC_ALL=C awk 'FNR == 1 { prev = "" } /^TESTING_REGRESS \+= / { if (prev != "" && $3 < prev) print FILENAME ": " $3 " after " prev; prev = $3; next } { prev = "" }' "${lists[@]}" | LC_ALL=C sort)
[[ -z $unsorted ]] || { echo "TESTING_REGRESS: not in byte order (LC_ALL=C sort): $unsorted"; bad=1; }
# the tests that need the test-only build, with the files they include (\ir): one perl for all of them
mapfile -t sqls < <(find test/sql -name '*.sql' | LC_ALL=C sort)
# the settings of the test-only build whose names do not say so (sift.agg_force...): a test release-library-regress runs (it names a sift.test_ setting or forces a parallel
# build, scripts/ci/plan.sh) sets one only after it probed it
testing=$(scripts/check/test-settings.sh --testing | grep -v '^sift\.test_' | sed 's/\./\\./g' | paste -sd'|' -)
mapfile -t needing < <(SHIPPED=$shipped TESTING=$testing perl -0777 -ne '
	BEGIN { $shipped = qr/^(?:$ENV{SHIPPED})$/; $testing = qr/\b(?:$ENV{TESTING})\b/ }
	sub slurp { my ($f) = @_; open my $h, "<", $f or die "$ARGV: \\ir $f: $!\n"; local $/; my $t = <$h>; (my $d = $f) =~ s{[^/]*$}{}; inline($t, $d) }
	sub inline { my ($t, $d) = @_; $t =~ s/^\\ir[ \t]+(\S+)[ \t]*$/slurp("$d$1")/gme; $t }
	$_ = inline($_, "");
	if (/sift\._test_|\x27(?:\$libdir\/)?pg_sift\x27\s*,\s*\x27sift_test_|^create extension (?:if not exists )?pg_sift_test/mi) { print "$ARGV\n"; next }
	my %probed = map { $_ => 1 } /current_setting\(\s*\x27(sift\.\w+)\x27\s*,\s*true\s*\)/g;
	if (/sift\.test_|max_parallel_maintenance_workers (?:=|TO) [1-9]/ && grep { !$probed{$_} } /(?:^[ \t]*(?:set|reset)[ \t]+(?:(?:local|session)[ \t]+)?|set_config\(\s*\x27)($testing)/gmi) { print "$ARGV\n"; next }
	if (!/^[ \t]*\\if\b/m && grep { !/$shipped/ } /^[ \t]*(?:set|reset)[ \t]+(?:(?:local|session)[ \t]+)?(sift\.test_\w+)/gmi) { print "$ARGV\n"; next }
	for (/sift\.test_\w+/g) { if (!$probed{$_} && !/$shipped/) { print "$ARGV\n"; last } }
' "${sqls[@]}")
for f in "${needing[@]}"; do
	t=${f#test/sql/}; t=${t%.sql}
	for p in "${pats[@]}"; do [[ $t == ${p//%/*} ]] && continue 2; done
	echo "$t calls a sift._test_ function, binds a sift_test_ C function, sets a test-only setting or creates pg_sift_test: add it to TESTING_REGRESS in the scripts/build/testing-regress/*.mk of its area"; bad=1
done
((! bad)) || exit 1
echo "check-testing-regress: ok, the tests that call sift._test_ functions, bind sift_test_ C functions, set test-only settings or create pg_sift_test are in TESTING_REGRESS"

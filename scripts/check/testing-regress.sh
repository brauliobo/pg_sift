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
# the tests that need the test-only build, with the files they include (\i and \ir): shared resolver validates every include
# Other test-only settings used by release-library-regress must be probed before use (scripts/ci/plan.sh).
testing=$(scripts/check/test-settings.sh --testing | grep -v '^sift\.test_' | sed 's/\./\\./g' | paste -sd'|' -)
mapfile -t needing < <(python3 -I scripts/ci/sql-inputs.py --root "$PWD" --testing-needing --shipped "$shipped" --testing "$testing")
for f in ${needing[@]+"${needing[@]}"}; do
	t=${f#test/sql/}; t=${t%.sql}
	for p in "${pats[@]}"; do [[ $t == ${p//%/*} ]] && continue 2; done
	echo "$t calls a sift._test_ function, binds a sift_test_ C function, sets a test-only setting or creates pg_sift_test: add it to TESTING_REGRESS in the scripts/build/testing-regress/*.mk of its area"; bad=1
done
((! bad)) || exit 1
echo "check-testing-regress: ok, the tests that call sift._test_ functions, bind sift_test_ C functions, set test-only settings or create pg_sift_test are in TESTING_REGRESS"

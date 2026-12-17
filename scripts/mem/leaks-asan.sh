#!/usr/bin/env bash
# The leak set (scripts/mem/valgrind/leaks.tests) on the ASan and UBSan build: the same tests the memcheck leak gate runs (scripts/mem/valgrind/run.sh --leaks) and the Format 2.0 store and
# aggregate tests of scripts/mem/leaks-asan.tests, in a private copy with its own cluster, then the sanitizer report (scripts/pgtest.sh sanitizer-report: AddressSanitizer, UndefinedBehaviorSanitizer and LeakSanitizer findings of every process of the run fail it).
# LeakSanitizer sees malloc, strdup and handle leaks, not palloc (memcheck's job); ASan and UBSan see overruns, use after free and undefined arithmetic that memcheck does not on a build with
# the server's own checks. In scripts/ci.sh: the job asan-leaks, queued by SIFT_CI_LEAKS=1 or SIFT_CI_JOBS=asan-leaks (the asan-ubsan job of ci-san.yml).
#
#   scripts/mem/leaks-asan.sh [TEST...]        (SIFT_TMP and SIFT_PORT as scripts/pgtest.sh)
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
source "$REPO/scripts/build/source-snapshot.sh"
TMP=${SIFT_TMP:-/tmp/sift-leaks-asan-$$}
WORK=$TMP/leaks-asan
TESTS=("$@")
if (( ! ${#TESTS[@]} )); then
	mapfile -t TESTS < <(awk -F'\t' '!/^#/ && NF { print $1 }' "$REPO/scripts/mem/valgrind/leaks.tests" "$REPO/scripts/mem/leaks-asan.tests")
	if [[ ${SIFT_LEAKS_SLICE:-} =~ ^([0-9]+)/([0-9]+)$ ]]; then
		k=${BASH_REMATCH[1]} n=${BASH_REMATCH[2]}
		mapfile -t TESTS < <(awk -F'\t' -v k="$k" -v n="$n" '
			NR == FNR { if ($0 !~ /^#/ && NF >= 2) sec[$1] = $2 + 0; next }
			{ t[FNR] = $1; w[FNR] = ($1 in sec ? sec[$1] : 1); m = FNR }
			END {
				for (i = 1; i <= m; i++) ord[i] = i
				for (i = 1; i <= m; i++)
					for (j = i + 1; j <= m; j++)
						if (w[ord[j]] > w[ord[i]]) { tmp = ord[i]; ord[i] = ord[j]; ord[j] = tmp }
				for (i = 1; i <= m; i++) {
					idx = ord[i]; b = 1
					for (s = 2; s <= n; s++) if (load[s] < load[b]) b = s
					load[b] += w[idx]
					if (b == k) print t[idx]
				}
			}
		' "$REPO/scripts/ci/regress-times.tsv" <(printf '%s\n' ${TESTS[@]+"${TESTS[@]}"}))
	fi
fi
PREBUILT_ASAN=
[[ ${SANITIZE:-} != 1 || -z ${SIFT_ROOT:-} || ! -d ${SIFT_ROOT} ]] || PREBUILT_ASAN=$SIFT_ROOT
export SANITIZE=1

if [[ -n $PREBUILT_ASAN ]]; then
	rm -rf "$WORK" && mkdir -p "$WORK"
	cd "$REPO"
	export SIFT_TMP=$WORK/cluster SIFT_ROOT=$PREBUILT_ASAN
else
	rm -rf "$WORK" && mkdir -p "$WORK/tree"
	copy_git_sources "$REPO" "$WORK/tree"
	cd "$WORK/tree"
	export SIFT_TMP=$WORK/cluster SIFT_ROOT=$WORK/root
	scripts/pgtest.sh install
fi
trap 'scripts/pgtest.sh stop >/dev/null 2>&1 || true; [[ -n ${KEEP:-} ]] || rm -rf "$WORK"' EXIT
scripts/pgtest.sh start
scripts/pgtest.sh regress ${TESTS[@]+"${TESTS[@]}"}
scripts/pgtest.sh stop
scripts/pgtest.sh sanitizer-report
echo "leaks-asan: ${#TESTS[@]} tests passed on the ASan and UBSan build, no sanitizer finding"

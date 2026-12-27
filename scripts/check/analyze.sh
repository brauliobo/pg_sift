#!/usr/bin/env bash
# The static analysis of the C sources that a build does not run, on the files a change touches (a header stands for the sources that include it):
#   clang       the focused warnings (a constant cut by a conversion is an error), when clang is installed (required under CI)
#   gcc         -O2 -fanalyzer with the allocation attributes of scripts/check/pg-alloc-attrs.h: a use after pfree(), a double pfree(), a NULL argument and a dereference
#               before its NULL check are errors
#   clang-tidy  the bugprone checks that report no false positive here and the uninitialized reads of the clang analyzer, in the sources and the headers of src/, when
#               enabled under CI (required), or locally with ANALYZE_TIDY=1 or --tidy
# A pass reports every finding; the exit status is 1 when any pass found an error. A warning made an error counts, with --diff, on a line of the change only; any other error
# (a syntax error, a bad flag, a crash, a tool that fails without a diagnostic) counts wherever it is. ANALYZE_JOBS (default 4) files run at a time.
#
#   scripts/check/analyze.sh [--diff BASE]    the files changed from the merge base of BASE (default ANALYZE_BASE, else origin/$GITHUB_BASE_REF, else origin/main), committed or not
#   scripts/check/analyze.sh --all            every source of src/
#   scripts/check/analyze.sh --files FILE...  those files
#   scripts/check/analyze.sh --tidy [...]    also run clang-tidy
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
cd "$(dirname "$0")/../.."

CLANG_FLAGS='-Wconstant-conversion -Wconditional-uninitialized -Warray-bounds -Wformat=2 -Wloop-analysis -Wunterminated-string-initialization -Werror=constant-conversion
	-Wno-comma -Wno-cast-function-type-strict -Wno-format-nonliteral -Wno-unknown-warning-option'
GCC_FLAGS='-O2 -fanalyzer -include scripts/check/pg-alloc-attrs.h -Wno-analyzer-too-complex -Wno-analyzer-malloc-leak -Wno-analyzer-fd-leak
	-Wno-analyzer-imprecise-fp-arithmetic -Werror=analyzer-use-after-free -Werror=analyzer-double-free -Werror=analyzer-null-argument -Werror=analyzer-deref-before-check'
TIDY_CHECKS='-*,bugprone-*,clang-analyzer-core.uninitialized.*,clang-analyzer-core.CallAndMessage,-bugprone-easily-swappable-parameters,-bugprone-implicit-widening-of-multiplication-result,-bugprone-narrowing-conversions,-bugprone-signed-bitwise,-bugprone-assignment-in-if-condition,-bugprone-multi-level-implicit-pointer-conversion,-bugprone-macro-parentheses,-bugprone-reserved-identifier,-bugprone-branch-clone,-bugprone-switch-missing-default-case,-bugprone-sizeof-expression,-bugprone-suspicious-include,-bugprone-casting-through-void,-bugprone-inc-dec-in-conditions,-bugprone-too-small-loop-variable,-bugprone-not-null-terminated-result,-bugprone-suspicious-string-compare,-bugprone-misplaced-widening-cast,-bugprone-tagged-union-member-count,-bugprone-unchecked-string-to-number-conversion,-bugprone-command-processor,-bugprone-bitwise-pointer-cast,-bugprone-signal-handler,-bugprone-unhandled-self-assignment,-bugprone-forward-declaration-namespace,-bugprone-incorrect-roundings,-bugprone-integer-division,-bugprone-chained-comparison,-bugprone-suspicious-missing-comma,-bugprone-suspicious-realloc-usage,-bugprone-misleading-setter-of-reference,-bugprone-derived-method-shadowing-base-method,-bugprone-invalid-enum-default-initialization'
INC="-Iinclude -Ipostgres/include -Ipostgres -I. -I$(${PG_CONFIG:-pg_config} --includedir-server) -D_GNU_SOURCE -DSIFT_HAVE_LZ4 -DSIFT_HAVE_ZSTD -DSIFT_TESTING"

# includers HEADER: the sources of postgres/ that include it, directly or through one header of include/ or postgres/
includers() {
	local h=${1#include/} i
	h=${h#postgres/include/}
	h=${h#postgres/}
	git grep -l -F "#include \"$h\"" -- 'postgres/*.c' || true
	for i in $(git grep -l -F "#include \"$h\"" -- 'include/*.h' 'postgres/*.h'); do
		local ih=${i#include/}
		ih=${ih#postgres/include/}
		ih=${ih#postgres/}
		git grep -l -F "#include \"$ih\"" -- 'postgres/*.c' || true
	done
}

# sources FILE...: the sources the files stand for, once each
sources() {
	local f
	for f; do
		case $f in postgres/*.c) [[ -f $f ]] && echo "$f" ;; include/*.h|postgres/*.h) [[ -f $f ]] && includers "$f" ;; esac
	done | sort -u || true
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
tools=(clang gcc)
tidy=${ANALYZE_TIDY:-0}
args=()
for arg; do
	if [[ $arg == --tidy ]]; then tidy=1; else args+=("$arg"); fi
done
set -- ${args[@]+"${args[@]}"}
if [[ -n ${CI:-} || $tidy == 1 ]]; then tools+=(clang-tidy); fi
diff_mode=0
case ${1:---diff} in
	--all) mapfile -t files < <(sources $(git ls-files 'postgres/*.c')) ;;
	--files) shift; mapfile -t files < <(sources "$@") ;;
	--diff)
		base=${2:-${ANALYZE_BASE:-origin/${GITHUB_BASE_REF:-main}}}
		base=$(git merge-base "$base" HEAD)
		diff_mode=1
		mapfile -t files < <(sources $(git diff --name-only --diff-filter=d "$base" -- 'include/*.h' 'postgres/*.c' 'postgres/*.h'))
		# the lines the change wrote, as FILE:LINE: an error elsewhere in the files predates it, and is reported without failing the change
		git diff -U0 --diff-filter=d "$base" -- 'include/*.h' 'postgres/*.c' 'postgres/*.h' | awk '/^\+\+\+ b\// { f = substr($0, 7) } /^@@/ { split($3, a, ","); n = a[2] == "" ? 1 : a[2]
			for (i = 0; i < n; i++) print f ":" substr(a[1], 2) + i }' >"$tmp/changed" ;;
	*) sed -n '2,/^((/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 2 ;;
esac
((${#files[@]})) || { echo "analyze: no C source changed"; exit 0; }

build="$tmp/build"
make -s -j2 USE_PGXS=1 SIFT_TESTING=1 SIFT_BUILD_DIR="$build" "$build/gen/core/build_id.h" "$build/gen/core/code_id.h"
INC="$INC -I$build/gen"

clang_file() { clang -fsyntax-only $CLANG_FLAGS $INC "$1"; }
gcc_file() { gcc -c -o /dev/null $GCC_FLAGS $INC "$1"; }
clang_tidy_file() { clang-tidy --quiet --header-filter="(^|$PWD/)(include|postgres)/" --checks="$TIDY_CHECKS" --warnings-as-errors='*' "$1" -- $INC; }
# one FUNCTION FILE DIR: the output of FUNCTION FILE, and an error when it was killed or failed without reporting an error, in a file of its own under DIR
one() {
	local out rc=0
	out=$("$1" "$2" 2>&1) || rc=$?
	{
		printf '%s\n' "$out"
		if ((rc >= 128)) || { ((rc)) && ! grep -qE ': (fatal error|error): ' <<<"$out"; }; then echo "$2: error: $1 exited with status $rc"; fi
	} >"$(mktemp "$3/XXXXXX")"
}
export INC CLANG_FLAGS GCC_FLAGS TIDY_CHECKS
export -f clang_file gcc_file clang_tidy_file one

# pass NAME FUNCTION: FUNCTION FILE on every file side by side; its findings, then the errors and the seconds it took
pass() {
	local name=$1 start=$SECONDS errors
	mkdir "$tmp/$name.d"
	printf '%s\n' ${files[@]+"${files[@]}"} | xargs -P "${ANALYZE_JOBS:-4}" -I{} bash -c 'one "$@"' _ "$2" {} "$tmp/$name.d" ||
		echo "$name: error: xargs exited with status $?" >"$tmp/$name.d/xargs"
	cat "$tmp/$name.d"/* >"$tmp/$name.out"
	sed "s#^$PWD/##" "$tmp/$name.out" | grep -E ': (fatal error|internal compiler error|error|warning): ' | sort -u >"$tmp/$name" || true
	sed 's/^/  /' "$tmp/$name"
	errors=$(awk -F: -v gate="$diff_mode" -v changed="$tmp/changed" 'BEGIN { while (gate && (getline l <changed) > 0) on[l] = 1 }
		/: (fatal error|internal compiler error|error): / && !(gate && /(\[-W[^ ]*|,-warnings-as-errors)\]$/ && !(($1 ":" $2) in on)) { n++ }
		END { print n + 0 }' "$tmp/$name")
	echo "analyze: $name: ${#files[@]} files, $(wc -l <"$tmp/$name") findings, $errors errors$(((diff_mode)) && echo ' (warnings on the lines of the change)') ($((SECONDS - start)) s)"
	((errors == 0))
}

bad=0
for tool in ${tools[@]+"${tools[@]}"}; do
	if ! command -v "$tool" >/dev/null; then
		[[ $tool == gcc || ${CI:-} ]] && { echo "analyze: $tool: not installed"; exit 1; }
		echo "analyze: $tool: not installed, skipped"
		continue
	fi
	pass "$tool" "${tool/-/_}_file" || bad=1
done
exit "$bad"

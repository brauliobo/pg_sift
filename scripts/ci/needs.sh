# shellcheck shell=bash
# What a job needs from the runner besides the staged roots: the compiler (needs_toolchain) and the history of the release tags (needs_git_history). The workflow installs
# each only for the shard that holds a job that needs it (`scripts/ci.sh --toolchain`, `--history`). Sourced by scripts/ci.sh; not a script of its own.
# TOOLCHAIN_USE: what a test says when it builds, or reads the tags of the repository (a shallow clone would skip it, silently)
TOOLCHAIN_USE='build_old|compat/old-lib\.sh|old-lib-check|SIFT_PG_OLD|pg_upgrade.*OLD_?BIN|\b(g?make[[:space:]]+-[Cj]|gcc[[:space:]]|cc[[:space:]]+-)|git -C|git (archive|show|tag|describe)'
[[ -n ${SIFT_SB_DIR:-} ]] || TOOLCHAIN_USE+='|scaling-gate'   # the 8-page flavour of scripts/run/scaling-gate.sh compiles unless the build stage staged it (SIFT_SB_DIR)
# HISTORY_USE: what a test says when it reads a release tag or builds a release from it. pg_upgrade.sh builds the old side from a copy of the working tree unless SIFT_PG_OLD_REF names a
# release (pg_upgrade_31, 32 and 33 do), so the test of the plain upgrade reads no tag
HISTORY_USE='compat/old-lib\.sh|old-lib-check|git -C|git (archive|show|tag|describe)|build_old (v[0-9]|"\$(ref|OLD_REF|\{[A-Za-z0-9_]+:-))'
NO_HISTORY_JOBS=' tap-shell-compat/pg_upgrade/basic '
# needs_toolchain ID: whether the job compiles (the compiler, the headers of the libraries): the fuzz harnesses and the analyzers, a test that builds an older release,
# the 8-page flavour or pg_upgrade's target. Every other job runs on the staged roots of scripts/ci/build.sh
declare -A NEEDS_TOOLCHAIN NEEDS_HISTORY
needs_toolchain() {
	[[ -v NEEDS_TOOLCHAIN[$1] ]] || { _needs_toolchain "$1" && NEEDS_TOOLCHAIN[$1]=0 || NEEDS_TOOLCHAIN[$1]=1; }
	return "${NEEDS_TOOLCHAIN[$1]}"
}
# needs_git_history ID: whether the job reads a release tag or builds an older release from it. The released libraries build on PostgreSQL 18 only (scripts/compat/old-lib.sh: 17 cannot hold
# two builds, no release builds on 19), so no other major unshallows the clone
needs_git_history() {
	(( PG_MAJOR == 18 )) || return 1
	[[ -v NEEDS_HISTORY[$1] ]] || { _needs_history "$1" && NEEDS_HISTORY[$1]=0 || NEEDS_HISTORY[$1]=1; }
	return "${NEEDS_HISTORY[$1]}"
}
# Find tests that build or read history by their code, ignoring comments.
# One grep of test/t for each, not two forks for each of the 400 TAP jobs of every plan (the selftest makes a hundred plans)
code_files() {
	grep -rHE --include='*.sh' --include='*.pl' "$1" "$REPO/test/t" |
		grep -vE '^[^:]*:[[:space:]]*#' |
		sed -E 's/[[:space:]]+#.*//' |
		grep -E "^[^:]*:.*($1)" |
		cut -d: -f1 | sort -u
}
declare -A USES_TOOLCHAIN=() USES_HISTORY=()
while IFS= read -r f; do USES_TOOLCHAIN[$f]=1; done < <(code_files "$TOOLCHAIN_USE")
while IFS= read -r f; do USES_HISTORY[$f]=1; done < <(code_files "$HISTORY_USE")
# tap_file ID VAR: the script of a TAP job into VAR (no fork: called for each job of every plan)
tap_file() {
	local f=${1#tap-shell-}
	if [[ $1 == tap-shell-* ]]; then
		[[ -f $REPO/test/t/$f.sh ]] || f=${f%-*}
		printf -v "$2" '%s' "$REPO/test/t/$f.sh"
	else
		printf -v "$2" '%s' "$REPO/test/t/${1#tap-}.pl"
	fi
}
# tap_uses ID FILES: look up the script of a TAP job in the files that need a resource.
tap_uses() {
	local file
	local -n files=$2
	tap_file "$1" file
	[[ -v files[$file] ]]
}
# old_lib_refs ID: the older libraries a shell TAP job builds by a ref its code names (build_old REF, ref=v..., OLD_REF=..., upgrade v..., or git tag -l 'v...'), one a line.
# The workflow builds them before the tests (scripts/ci.sh --old-libs), as it does the releases of old_lib_refusal: built in the test, a cold cache took a lane past CI_JOB_TIMEOUT
old_lib_refs() {
	local file code pat tag
	[[ $1 == tap-shell-* ]] || return 0
	tap_file "$1" file
	code=$(grep -vE '^[[:space:]]*#' "$file" || true)
	grep -oE 'build_old ("\$\{[A-Za-z0-9_]+:-)?[0-9A-Za-z][0-9A-Za-z._+-]*' <<<"$code" | sed -E 's/^build_old ("\$\{[A-Za-z0-9_]+:-)?//' || true
	grep -oE '\b(ref|OLD_REF)=("\$\{[A-Za-z0-9_]+:-|\$\{[A-Za-z0-9_]+:-)?v[0-9][0-9A-Za-z._+-]*' <<<"$code" | sed -E 's/^(ref|OLD_REF)=("\$\{[A-Za-z0-9_]+:-|\$\{[A-Za-z0-9_]+:-)?//' || true
	grep -oE '\bupgrade v[0-9][0-9A-Za-z._+-]*' <<<"$code" | awk '{print $2}' || true
	while IFS= read -r pat; do
		[[ -n $pat ]] || continue
		tag=$(git -C "$REPO" tag -l "$pat" --sort=-v:refname 2>/dev/null | head -n 1 || true)
		[[ -z $tag ]] || echo "$tag"
	done < <(grep -oE "tag -l 'v[^']*'" <<<"$code" | sed -E "s/^tag -l '(.*)'$/\1/" || true)
}
_needs_toolchain() {
	case $1 in
		fuzz) [[ -z ${FZ_PREBUILT:-} ]] ;;
		lifecycle|static|scaling-c|valgrind*|assert|massif|asan-leaks*) return 0 ;;
		tap-*) tap_uses "$1" USES_TOOLCHAIN ;;
		*) return 1 ;;
	esac
}
_needs_history() {
	[[ $NO_HISTORY_JOBS != *" $1 "* ]] || return 1
	case $1 in
		tap-*) tap_uses "$1" USES_HISTORY ;;
		*) return 1 ;;
	esac
}

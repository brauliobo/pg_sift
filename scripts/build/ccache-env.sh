#!/usr/bin/env bash
# The compiler cache and bounded make helpers: sourced by scripts/pgtest.sh, scripts/build/wt-tmpfs.sh and build scripts (or run with --make-env by Makefiles).
#   ccache_user_configured      true (0) when CCACHE_DIR is set in env or user ccache.conf sets cache_dir or max_size
#   ccache_ram_env [BASEDIR]    exports CCACHE_* defaults for cross-worktree hits; configures /dev/shm/sift-ccache only when no user ccache.conf/env overrides it
#                               and /dev/shm is writable with >= 4 GiB free
#   ccache_ram_maxsize          the size cap of the RAM cache: CCACHE_MAXSIZE, else SIFT_CCACHE_MAXSIZE, else scaled by /dev/shm free space (1G < 16G, 4G < 24G, 6G < 32G, 8G >= 32G)
#   sift_make_jobs [CAP] [REPO] compiler jobs: SIFT_MAKE_JOBS, else cores (capped at CAP, or 6 when multiple git worktrees exist)
#   sift_make [CAP] [REPO] ...  runs nice -n 10 make with bounded -j, -l, and optional GNU Make 4.4+ SIFT_JOBSERVER_FIFO
CCACHE_RAM_DIR=${SIFT_SHM_ROOT:-/dev/shm}/sift-ccache
shm_free_kb() { df -Pk "${SIFT_SHM_ROOT:-/dev/shm}" 2>/dev/null | awk 'NR == 2 { print $4 }'; }

ccache_user_configured() {
	[[ -z ${CCACHE_DIR:-} ]] || return 0
	command -v ccache >/dev/null 2>&1 || return 1
	local cfg
	cfg=$(ccache -p 2>/dev/null) || return 1
	printf '%s\n' "$cfg" | awk '/[[:space:]](cache_dir|max_size)[[:space:]]*=/ && $1 != "(default)" && $1 != "(environment)" { found = 1; exit } END { exit !found }'
}

ccache_ram_maxsize() {
	if [[ -n ${CCACHE_MAXSIZE:-}${SIFT_CCACHE_MAXSIZE:-} ]]; then
		echo "${CCACHE_MAXSIZE:-${SIFT_CCACHE_MAXSIZE}}"
		return
	fi
	local kb
	kb=$(shm_free_kb)
	kb=${kb:-0}
	if [[ $kb -lt 16777216 ]]; then echo 1G
	elif [[ $kb -lt 25165824 ]]; then echo 4G
	elif [[ $kb -lt 33554432 ]]; then echo 6G
	else echo 8G
	fi
}

ccache_ram_eligible() {
	command -v ccache >/dev/null 2>&1 || return 1
	! ccache_user_configured || return 1
	local shm=${SIFT_SHM_ROOT:-/dev/shm} kb
	[[ -w $shm ]] || return 1
	kb=$(shm_free_kb)
	[[ ${kb:-0} -ge 4194304 ]]
}

ccache_ram_env() {
	command -v ccache >/dev/null 2>&1 || return 0
	export CCACHE_NOHASHDIR=${CCACHE_NOHASHDIR:-1}
	export CCACHE_BASEDIR=${CCACHE_BASEDIR:-${1:-$PWD}}
	export CCACHE_SLOPPINESS=${CCACHE_SLOPPINESS:-time_macros,include_file_mtime,file_stat_matches}
	ccache_ram_eligible || return 0
	local maxsize
	maxsize=$(ccache_ram_maxsize)
	export CCACHE_DIR=$CCACHE_RAM_DIR CCACHE_MAXSIZE=$maxsize CCACHE_COMPRESS=1 CCACHE_COMPRESSLEVEL=1
}

sift_cores() { nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4; }

sift_make_jobs() {
	local cap=${1:-} repo=${2:-${REPO:-.}} cores wt
	if [[ -n ${SIFT_MAKE_JOBS:-} ]]; then
		echo "$SIFT_MAKE_JOBS"
		return
	fi
	cores=$(sift_cores)
	if [[ -z $cap ]]; then
		wt=$(git -C "$repo" worktree list 2>/dev/null | wc -l | tr -d ' ')
		if [[ ${wt:-0} -gt 1 ]]; then cap=6; fi
	fi
	if [[ -n $cap && $cores -gt $cap ]]; then
		echo "$cap"
	else
		echo "$cores"
	fi
}

sift_make_load() {
	local cores
	cores=$(sift_cores)
	if [[ $cores -gt 4 ]]; then echo $((cores - 4)); else echo "$cores"; fi
}

sift_make() {
	local jobs=$1 repo=$2 makeflags load_args=()
	shift 2
	jobs=$(sift_make_jobs "$jobs" "$repo")
	# Small bounded builds (jobs <= 4) must not collapse to -j1 under -l on a busy shared host and hit CI_JOB_TIMEOUT.
	if [[ -n ${SIFT_MAKE_LOAD:-} ]]; then
		load_args=(-l "$SIFT_MAKE_LOAD")
	elif (( jobs > 4 )); then
		load_args=(-l "$(sift_make_load)")
	fi
	if [[ -n ${SIFT_JOBSERVER_FIFO:-} && -p ${SIFT_JOBSERVER_FIFO} && ${MAKEFLAGS:-} != *--jobserver-auth=* ]] &&
		make --version 2>/dev/null | awk 'NR == 1 { split($NF, v, "."); exit !(v[1] > 4 || (v[1] == 4 && v[2] >= 4)) }'; then
		makeflags="${MAKEFLAGS:+$MAKEFLAGS }-j$jobs --jobserver-auth=fifo:$SIFT_JOBSERVER_FIFO"
		env MAKEFLAGS="$makeflags" nice -n 10 make ${load_args[@]+"${load_args[@]}"} "$@"
	elif [[ ${MAKEFLAGS:-} == *--jobserver-auth=* ]]; then
		nice -n 10 make ${load_args[@]+"${load_args[@]}"} "$@"
	else
		nice -n 10 make -j"$jobs" ${load_args[@]+"${load_args[@]}"} "$@"
	fi
}

if [[ ${1:-} == --make-env ]]; then
	if ccache_ram_eligible; then
		printf 'CCACHE_DIR=%s\nCCACHE_MAXSIZE=%s\nCCACHE_COMPRESS=1\nCCACHE_COMPRESSLEVEL=1\n' \
			"$CCACHE_RAM_DIR" "$(ccache_ram_maxsize)"
	fi
	exit 0
fi

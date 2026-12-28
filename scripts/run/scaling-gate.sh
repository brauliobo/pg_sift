#!/usr/bin/env bash
# The scaling gate's library: this tree built as a SIFT_TESTING=1 flavour with 8-page units (SIFT_SB_SHIFT=3, src/core/sift.h), so that a few MB of heap hold
# thousands of column units. It is a build of its own (the geometry differs from the shipped one: never install it) kept in a cache, keyed by the tree.
#
#   scripts/run/scaling-gate.sh build      build or find the flavour; prints its root (PostgreSQL 18 or later: 77 when there is no extension_control_path to hold it)
#
# SIFT_SB_DIR (default ~/.cache/sift/sb-flavour/<key>, a symlink to tmpfs on a development host) says where it is kept. The test is test/t/core/scaling_slope.sh.
set -uo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
source "$REPO/scripts/build/ccache-env.sh"
SHIFT=3
unset SIFT_BUILD_DIR
PG_MAJOR=$(pg_config --version | sed -n 's/^PostgreSQL \([0-9][0-9]*\).*/\1/p')
(( PG_MAJOR >= 18 )) || { echo "SKIP the 8-page flavour needs PostgreSQL 18 (extension_control_path)" >&2; exit 77; }

# the Makefile compiles through ccache when it is installed: the flavour is the whole library again (58 s cold, 3 s when the sources were compiled before with these flags). The copy of the
# tree is at a path of its key, so the cache is keyed by content (CCACHE_BASEDIR, CCACHE_NOHASHDIR) and the debug info is the line tables (SIFT_FAST_DEBUG: the same code, a faster link).
# SIFT_MAKE_JOBS: the compiler processes (default 4)

paths=(Makefile BUILD_ID META.json 'pg_sift*.control' include postgres shaders rust sql tools scripts/build scripts/compat/upgrade-head.sql scripts/compat/upgrade-tail.sql)
key=$({ git -C "$REPO" ls-files -s -- "${paths[@]}"; git -C "$REPO" diff HEAD -- "${paths[@]}"; echo "shift=$SHIFT sanitize=${SANITIZE:-} $(pg_config --version)"; } | "$REPO/scripts/build/sha256.sh" | cut -c1-16)
DIR=${SIFT_SB_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/sift/sb-flavour/$key}

# Two jobs of a CI run build it at the same time (scaling_slope, sb_mask_small): serialize on an advisory flock (released by the kernel on exit or signal, so a killed build never leaves a stale lock) and build in fast scratch before publishing $DIR/root.
build() (
	local work=""
	[[ -f $DIR/root/.flavor ]] && { echo "$DIR/root"; return; }
	mkdir -p "$(dirname "$DIR")" || return 1
	exec 9>"$DIR.flock" || return 1
	perl -e 'flock(STDIN, 2) or die "lock: $!"' <&9 || return 1
	[[ -f $DIR/root/.flavor ]] && { echo "$DIR/root"; return; }
	if [[ -n ${SIFT_BUILD_ROOT:-} ]]; then work=$SIFT_BUILD_ROOT/sb-flavour-$key-$$
	elif [[ -n ${SIFT_TMP:-} ]]; then work=$SIFT_TMP/sb-flavour-$key-$$
	elif [[ -w /dev/shm ]]; then work=/dev/shm/sift-sb-flavour-$key-$$
	else work=$DIR.work.$$; fi
	trap 'rm -rf "${work:-}" "$DIR/root.tmp"' EXIT
	trap '[[ ! -s ${work:-}/build.log ]] || tail -20 "$work/build.log" >&2; exit 130' INT
	trap '[[ ! -s ${work:-}/build.log ]] || tail -20 "$work/build.log" >&2; exit 143' TERM
	rm -rf "$work" && mkdir -p "$work/src" "$work/root" || return 1
	export CCACHE_BASEDIR=$work/src CCACHE_NOHASHDIR=1
	ccache_ram_env "$work/src"
	git -C "$REPO" ls-files -z -c -o --exclude-standard -- "${paths[@]}" | tar -C "$REPO" --null -T - -cf - | tar -C "$work/src" -xf -
	local flavor=(USE_PGXS=1 SIFT_TESTING=1 SIFT_SB_SHIFT=$SHIFT SIFT_FAST_DEBUG=1)
	{ sift_make 4 "$REPO" -C "$work/src" "${flavor[@]}" && make -C "$work/src" "${flavor[@]}" DESTDIR="$work/root" install; } >"$work/build.log" 2>&1 \
		|| { tail -20 "$work/build.log" >&2; return 1; }
	echo "testing sb-shift-$SHIFT" >"$work/root/.flavor"
	mkdir -p "$DIR" && rm -rf "$DIR/root.tmp" && cp -a "$work/root" "$DIR/root.tmp" && rm -rf "$DIR/root" && mv "$DIR/root.tmp" "$DIR/root" || return 1
	echo "$DIR/root"
)

case ${1:-} in
	build) build ;;
	*) echo "usage: $0 build" >&2; exit 2 ;;
esac

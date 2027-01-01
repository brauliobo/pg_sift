#!/usr/bin/env bash
# The build stage of the CI workflow: every library flavor the test shards of a (PostgreSQL major, architecture) install, compiled once, staged as a root each
# (the layout scripts/pgtest.sh install makes with DESTDIR), the checks that need the build tree, and one archive the shards unpack and point
# SIFT_PREBUILT_ROOT, SIFT_PREBUILT_RELEASE and SIFT_PREBUILT_HARDENED at (scripts/pgtest.sh install, release-library-check.sh and hardened.sh then compile nothing).
#
#   scripts/ci/build.sh OUT FLAVOR...        FLAVOR: testing (the test library), release, hardened, asan (the test library with ASan+UBSan), sb8 (the 8-page flavour of scripts/run/scaling-gate.sh)
#   scripts/ci/build.sh --check NAME         the result of a check the testing build ran (isa-baseline, tools-build), from the staged root SIFT_ROOT: the plan's jobs of that name
#   scripts/ci/build.sh --rust FLAVOR        libsift_rs.a of one flavor alone, into the cache of scripts/build/rust.sh: FLAVOR above, embed (the tools host), sqlite (the crate of the SQLite extension), scalar (sqlite without vector code) or tsan (testing under ThreadSanitizer, needs rust-src)
#                                            The host-pg flavors are built for the PostgreSQL 18 declarations, FLAVOR-pgN for those of major N
#   scripts/ci/build.sh --rust-tests         the unit tests of the crates with unsafe code that need no PostgreSQL, linked with the crates that --rust sqlite compiled
#   scripts/ci/build.sh --simd-tests         the unit tests of sift-simd alone, linked with the crates that --rust testing compiled (for ARM NEON)
#   scripts/ci/build.sh --rust-matrix        the flavors of --rust the jobs of a run link, from the outputs of the `changes` job: rust=[...], rust_other=[...] and rust_arm=[...]
#   scripts/ci/build.sh --selftest           every flavor has its environment, an unknown one is refused, a build that fails ends with status 1 and the compiler's error
#
# The flavors are built one after the other, each with SIFT_MAKE_JOBS workers (default four), in one copy of the tree at OUT/src (SIFT_SRC_DIR: a path that does not change from one run
# to the next); the workflow gives each flavor a runner of its own, so they build side by side. The Makefile compiles through ccache when it is installed (the cache is content-addressed:
# CCACHE_NOHASHDIR and CCACHE_BASEDIR make an object depend on the file, not on the directory it was built in) and the library is linked with ld.lld when it is installed and SIFT_LTO is unset.
# OUT/root-FLAVOR holds the staged library, OUT/sift-bin.tar.zst the roots as one archive. The testing flavor also runs scripts/build/isa.sh on its objects and scripts/check/tools-build.sh
# side by side, which the shards no longer compile for. sb8 is SIFT_SB_DIR=OUT/root-sb8 of scripts/run/scaling-gate.sh: the shards that point SIFT_SB_DIR at it build nothing.
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
# shellcheck source=scripts/build/source-snapshot.sh
source "$REPO/scripts/build/source-snapshot.sh"

flavor_env() { # FLAVOR: the environment of its build
	case $1 in
		testing) echo "SIFT_TESTING=1 SANITIZE= SIFT_FAST_DEBUG=1" ;;
		release) echo "SIFT_TESTING= SANITIZE= SIFT_TEST_HELPERS=1 SIFT_FAST_DEBUG=1" ;;
		hardened) echo "SIFT_TESTING=1 SANITIZE= SIFT_HARDEN=1 SIFT_FAST_DEBUG=1" ;;
		asan) echo "SIFT_TESTING=1 SANITIZE=1" ;;
		sb8) echo "SIFT_TESTING=1 SIFT_SB_SHIFT=3 SIFT_FAST_DEBUG=1" ;;
		*) echo "ci-build: unknown flavor $1 (testing, release, hardened, asan, sb8)" >&2; return 1 ;;
	esac
}

fast_build_env() { # SRC: exports what makes a build quicker: a compiler cache keyed by content (the Makefile runs the compiler through it), and ld.lld for the library
	export CARGO_NET_OFFLINE=true
	if command -v ccache >/dev/null; then
		# Keep pgtest's RAM cache selection from overriding the directory CI restores.
		export CCACHE_DIR="${CCACHE_DIR:-$(ccache --get-config cache_dir)}"
		export CCACHE_NOHASHDIR=1 CCACHE_BASEDIR=$1 CCACHE_COMPRESS=1 CCACHE_COMPRESSLEVEL=${CCACHE_COMPRESSLEVEL:-1} CCACHE_COMPILERCHECK=${CCACHE_COMPILERCHECK:-content} CCACHE_MAXSIZE=${CCACHE_MAXSIZE:-500M}
	fi
	[[ -n ${SIFT_LTO:-} ]] || ! command -v ld.lld >/dev/null || export PG_LDFLAGS="${PG_LDFLAGS:-} -fuse-ld=lld"
}

rust_flavor() { # FLAVOR[-pgN] [GOAL]
	local vars major=18 goal=${2:-rust-lib}
	local -a extra=()
	[[ $1 != *-pg[0-9]* ]] || major=${1##*-pg}
	case ${1%-pg[0-9]*} in
		embed) vars="SIFT_TESTING= SIFT_RUST_HOST_FEATURE=host-embed" ;;
		sqlite | scalar)
			vars="SIFT_TESTING= SIFT_RUST_HOST_FEATURE=extension SIFT_RUST_CRATE=sift-sqlite SIFT_RUST_ARCHIVE=libsift_sqlite.a"
			[[ $1 != scalar ]] || vars+=" SIMD=none"
			;;
		scaling)
			vars="SIFT_TESTING=1 SIFT_RUST_HOST_FEATURE=host-pg"
			extra=(
				CARGO_PROFILE_SIFT_OPT_INCREMENTAL=false
				"RUSTC_WORKSPACE_WRAPPER=$REPO/test/scaling/rustc-sancov.sh"
				"RUSTC_SANCOV=-Cpasses=sancov-module -Cllvm-args=-sanitizer-coverage-level=3 -Cllvm-args=-sanitizer-coverage-trace-pc -Cllvm-args=-sanitizer-coverage-trace-compares"
			)
			;;
		# LTO within a crate changes no check of the flavor
		hardened) vars="$(flavor_env hardened) CARGO_PROFILE_SIFT_HARDEN_LTO=off" ;;
		tsan) vars="SIFT_TESTING=1 SIFT_RUST_HOST_FEATURE=host-pg SIFT_RUST_TSAN=1" ;;
		*) vars=$(flavor_env "${1%-pg[0-9]*}") || return ;;
	esac
	# the includes of the root Makefile that decide the flags of the archive, without PostgreSQL
	# shellcheck disable=SC2086  # the words of vars are assignments
	env $vars SIFT_PG_MAJOR="$major" ${extra[@]+"${extra[@]}"} make -C "$REPO" -f - "$goal" <<-'EOF'
		CC ?= cc
		.PHONY: rust-lib rust-tests simd-tests FORCE
		rust-lib:
		include scripts/build/flags.mk
		SIFT_RUST_HOST_FEATURE ?= host-pg
		include scripts/build/rust.mk
		rust-lib: $(SIFT_RS_LIB)
		$(SIFT_RS_LIB): FORCE
		rust-tests: ; CARGO_NET_OFFLINE=true CARGO_TARGET_DIR=$(SIFT_CARGO_TARGET) RUSTFLAGS="$(SIFT_RUSTFLAGS) $(RUSTFLAGS)" $(CARGO) test --manifest-path $(SIFT_RUST_DIR)/Cargo.toml --locked --no-fail-fast --profile $(SIFT_CARGO_PROFILE) -p sift-sqlite -p sift-simd --features sift-host/host-embed
		simd-tests: ; CARGO_NET_OFFLINE=true CARGO_TARGET_DIR=$(SIFT_CARGO_TARGET) RUSTFLAGS="$(SIFT_RUSTFLAGS) $(RUSTFLAGS)" $(CARGO) test --manifest-path $(SIFT_RUST_DIR)/Cargo.toml --locked --no-fail-fast --profile $(SIFT_CARGO_PROFILE) -p sift-simd
		FORCE:
	EOF
}

# rust_matrix: rust, the archives the jobs of PostgreSQL 18 on x86 link, rust_other, those only other jobs wait for, and rust_arm. BUILDS, BUILDS17, BUILDS19 and ARM_BUILDS are the build legs of the run (x86 with PostgreSQL 18, 17 and 19, arm64); CASSERT, SANITIZERS, HARDENED, SQLITE and REPLICATION the jobs beside them
rust_matrix() {
	local x86=() other=() arm=() major legs all=${BUILDS:-}${BUILDS17:-}${BUILDS19:-}
	[[ ${BUILDS//'[]'/} == '' && ${BUILDS19:-} != *'"prev-pg"'* && ${CASSERT:-[]} == '[]' && ${SANITIZERS:-} != true ]] || x86+=(testing)
	[[ ${SANITIZERS:-} != true ]] || other+=(tsan)
	[[ ${BUILDS//'[]'/} == '' ]] || x86+=(scaling)
	[[ ${BUILDS:-} != *'"release"'* && ${REPLICATION:-} != true ]] || x86+=(release)
	[[ ${BUILDS:-} != *'"sb8"'* ]] || x86+=(sb8)
	[[ ${HARDENED:-} != true ]] || other+=(hardened)
	[[ ${all//'[]'/} == '' ]] || x86+=(embed)
	[[ ${SQLITE:-} != true && ${MARIADB:-} != true ]] || other+=(sqlite)
	[[ ${SQLITE:-} != true ]] || other+=(scalar)
	for major in 17 19; do
		legs=BUILDS$major legs=${!legs:-}
		[[ ${legs//'[]'/} == '' ]] || other+=("testing-pg$major")
		[[ $legs != *'"release"'* && ${REPLICATION:-} != true ]] || other+=("release-pg$major")
		[[ $legs != *'"sb8"'* ]] || other+=("sb8-pg$major")
	done
	[[ ${BUILDS17:-[]} != '[]' || ${BUILDS:-} != *'"prev-pg"'* ]] || other+=(testing-pg17)
	[[ ${ARM_BUILDS:-[]} == '[]' ]] || arm+=(testing)
	[[ ${ARM_BUILDS:-} != *'"release"'* ]] || arm+=(release)
	printf 'rust=%s\nrust_other=%s\nrust_arm=%s\n' "$(json ${x86[@]+"${x86[@]}"})" "$(json ${other[@]+"${other[@]}"})" "$(json ${arm[@]+"${arm[@]}"})"
}

json() { # WORD...: a JSON array of the words
	local q=() w IFS=,
	for w; do q+=("\"$w\""); done
	echo "[${q[*]-}]"
}

bundle_pgtools() { # OUT: bundle pg_config, pgxs.mk and pgxs/src/test (pg_regress, pg_isolation_regress, isolationtester, perl TAP modules) so thin test shards skip postgresql-server-dev
	local out=$1 bindir pgxs_makefiles pgxs_src sub
	bindir=$(pg_config --bindir)
	pgxs_makefiles=$(dirname "$(pg_config --pgxs)")
	pgxs_src=$(dirname "$pgxs_makefiles")
	mkdir -p "$out/pgtools$bindir" "$out/pgtools$pgxs_makefiles" "$out/pgtools$pgxs_src/test"
	cp -aL "$bindir/pg_config" "$out/pgtools$bindir/"
	[[ ! -f $pgxs_makefiles/pgxs.mk ]] || cp -aL "$pgxs_makefiles/pgxs.mk" "$out/pgtools$pgxs_makefiles/"
	for sub in regress isolation perl; do
		[[ ! -d $pgxs_src/test/$sub ]] || cp -aL "$pgxs_src/test/$sub" "$out/pgtools$pgxs_src/test/"
	done
}

build_failure() { # FLAVOR LOG: the lines that name the failure (compiler and linker errors, the check that failed, the make rule), then the end of the log
	echo "ci-build: the $1 build failed; $2:"
	grep -nE 'error:|error\[E[0-9]+\]:|undefined reference|undefined symbol|linker command failed|fatal error|ld: |does not build|Error [0-9]+$|\*\*\*|^(check-|ci-build|scripts/)[^ ]*: ' "$2" | head -n 60 || true
	echo "ci-build: the end of $2:"
	tail -n 20 "$2"
}

stage_flavor() { # OUT FLAVOR: runs as its own process (--stage), where set -e holds; in a `||` list it would be off and a failed build would go on to be staged
	local out=$1 f=$2 src=${SIFT_SRC_DIR:-$1/src} jobs=${SIFT_MAKE_JOBS:-$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4)} name=${SIFT_ROOT_NAME:-$2} root isa tools=0 isa_st=0
	root=$1/root-$name
	fast_build_env "$src"
	[[ $f != sb8 ]] || root=$root/root
	[[ -e $src/.sources ]] || { mkdir -p "$src"; copy_git_sources "$REPO" "$src"; touch "$src/.sources"; }
	cd "$src"
	# the staged tree has no .git: the build id is the checkout's
	# shellcheck disable=SC2046  # the words of flavor_env are assignments
	env $(flavor_env "$f") SIFT_BUILD_ID="$(scripts/build/id.sh "$REPO")" SIFT_STAGE=1 SIFT_TMP="$out/tmp-$f" SIFT_ROOT="$root" SIFT_PORT="${SIFT_PORT:-56100}" \
		SIFT_MAKE_JOBS="$jobs" scripts/pgtest.sh install
	if [[ $f == testing && -z ${SIFT_SKIP_BUILD_CHECKS:-} ]]; then
		mkdir -p "$out/root-$name/.checks"
		scripts/build/isa.sh >"$out/root-$name/.checks/isa-baseline" &
		isa=$!
		SIFT_TMP="$out/tmp-$f" scripts/check/tools-build.sh | tee "$out/root-$name/.checks/tools-build" || tools=$?
		echo "$tools" >"$out/root-$name/.checks/tools-build.rc"
		wait "$isa" || isa_st=$?
		cat "$out/root-$name/.checks/isa-baseline"
		(( isa_st == 0 )) || exit 1
	fi
	rm -rf "$out/tmp-$f"
}

build_flavor() { # OUT FLAVOR
	local out=$1 f=$2 name=${SIFT_ROOT_NAME:-$2} t0=$SECONDS
	if ! "$REPO/scripts/ci/build.sh" --stage "$out" "$f" >"$out/build-$f.log" 2>&1; then
		build_failure "$f" "$out/build-$f.log"
		rm -rf "$out/tmp-$f"
		return 1
	fi
	grep '^rust-build:' "$out/build-$f.log" || true
	echo "ci-build: $f staged in $out/root-$name ($(du -sk "$out/root-$name" | cut -f1) kB, $((SECONDS - t0)) s)"
}

if [[ ${1:-} == --stage ]]; then
	stage_flavor "$2" "$3"
	exit 0
fi
if [[ ${1:-} == --rust ]]; then
	rust_flavor "${2:?flavor}"
	exit 0
fi
if [[ ${1:-} == --rust-tests ]]; then
	if grep -qw avx512f /proc/cpuinfo 2>/dev/null; then echo 'cpu: avx512f=yes'; else echo 'cpu: avx512f=no'; fi
	rust_flavor sqlite rust-tests
	exit 0
fi
if [[ ${1:-} == --simd-tests ]]; then
	rust_flavor testing simd-tests
	exit 0
fi
if [[ ${1:-} == --rust-matrix ]]; then
	rust_matrix
	exit 0
fi
if [[ ${1:-} == --check ]]; then
	check="${SIFT_ROOT:?SIFT_ROOT names the staged root}/.checks/${2:?check name}"
	cat "$check" 2>/dev/null || { echo "ci-build: no result of $2 in $SIFT_ROOT: the build stage did not run it" >&2; exit 1; }
	[[ ! -f "$check.rc" ]] || exit "$(cat "$check.rc")"
	exit 0
fi
if [[ ${1:-} == --selftest ]]; then
	d=$(mktemp -d) && trap 'rm -rf "$d"' EXIT
	for f in testing release hardened asan sb8; do flavor_env "$f" >/dev/null || { echo "selftest: $f has no environment"; exit 1; }; done
	flavor_env nonsense 2>/dev/null && { echo "selftest: an unknown flavor was accepted"; exit 1; }
	{ echo "cc -c a.c"; echo "test/fuzz/fz.c:102:5: error: call to undeclared function 'sift_count'"; seq 1 200 | sed 's/^/noise /'; } >"$d/log"
	[[ $(build_failure selftest "$d/log" | grep -c "call to undeclared function") == 1 ]] || { echo "selftest: the failure report lacks the compiler error that precedes 200 lines of noise"; exit 1; }
	[[ $(BUILDS='[][]' CASSERT='[]' SANITIZERS=false HARDENED=false SQLITE=false REPLICATION=false ARM_BUILDS='[]' rust_matrix) == $'rust=[]\nrust_other=[]\nrust_arm=[]' ]] ||
		{ echo "selftest: a run that links no Rust library builds one"; exit 1; }
	[[ $(BUILDS='[{"name":"testing"},{"name":"release"},{"name":"sb8"}]' HARDENED=true SQLITE=true ARM_BUILDS='[{"name":"testing"}]' rust_matrix) == \
		$'rust=["testing","scaling","release","sb8","embed"]\nrust_other=["hardened","sqlite","scalar"]\nrust_arm=["testing"]' ]] || { echo "selftest: the Rust flavors of a full run are wrong"; exit 1; }
	[[ $(BUILDS='[{"name":"testing"},{"name":"prev-pg","pg":17}]' BUILDS17='[]' BUILDS19='[{"name":"testing"},{"name":"sb8"}]' REPLICATION=true rust_matrix) == \
		$'rust=["testing","scaling","release","embed"]\nrust_other=["release-pg17","testing-pg19","release-pg19","sb8-pg19","testing-pg17"]\nrust_arm=[]' ]] ||
		{ echo "selftest: the Rust flavors of the other majors are wrong"; exit 1; }
	# the compiler cache keys an object by its content and the linker is lld, unless SIFT_LTO links through the compiler's own plugin
	if command -v ccache >/dev/null; then
		[[ $(unset CCACHE_BASEDIR CCACHE_NOHASHDIR CCACHE_COMPRESS CCACHE_COMPRESSLEVEL CCACHE_COMPILERCHECK CCACHE_MAXSIZE; fast_build_env /src/tree; echo "$CCACHE_BASEDIR $CCACHE_NOHASHDIR $CCACHE_COMPRESS $CCACHE_COMPRESSLEVEL $CCACHE_COMPILERCHECK $CCACHE_MAXSIZE") == '/src/tree 1 1 1 content 500M' ]] ||
			{ echo "selftest: the build does not configure ccache defaults (CCACHE_BASEDIR, CCACHE_NOHASHDIR, CCACHE_COMPRESS, CCACHE_COMPRESSLEVEL, CCACHE_COMPILERCHECK, CCACHE_MAXSIZE)"; exit 1; }
	fi
	if command -v ld.lld >/dev/null; then
		[[ $(unset SIFT_LTO; PG_LDFLAGS=; fast_build_env /src/tree; echo "$PG_LDFLAGS") == *-fuse-ld=lld* ]] || { echo "selftest: the library is not linked with lld"; exit 1; }
		[[ $(SIFT_LTO=1; PG_LDFLAGS=; fast_build_env /src/tree; echo "$PG_LDFLAGS") != *-fuse-ld=lld* ]] || { echo "selftest: an LTO build is linked with lld"; exit 1; }
	fi
	mkdir -p "$d/repo/scripts/ci" "$d/repo/scripts/build" "$d/repo/scripts/check" "$d/out"
	cp "$REPO/scripts/ci/build.sh" "$d/repo/scripts/ci/"
	cp "$REPO/scripts/build/source-snapshot.sh" "$d/repo/scripts/build/"
	printf '#!/usr/bin/env bash\necho "stub.c:1:1: error: stub compile failure"\nexit 1\n' >"$d/repo/scripts/pgtest.sh"
	chmod +x "$d/repo/scripts/pgtest.sh"
	git -C "$d/repo" init -q && git -C "$d/repo" add scripts
	"$d/repo/scripts/ci/build.sh" "$d/out" release >"$d/run.log" 2>&1 && { echo "selftest: a build that failed was reported as staged"; exit 1; }
	[[ $(grep -c "error: stub compile failure" "$d/run.log") -ge 1 && ! -e $d/out/sift-bin.tar.zst ]] || { echo "selftest: a failed build does not end with its compiler error and no archive"; cat "$d/run.log"; exit 1; }
	printf '#!/usr/bin/env bash\nexit 0\n' >"$d/repo/scripts/pgtest.sh"
	printf '#!/usr/bin/env bash\necho .\n' >"$d/repo/scripts/build/id.sh"
	printf '#!/usr/bin/env bash\necho "src/x.o: calls a libgcc popcount helper"\nexit 1\n' >"$d/repo/scripts/build/isa.sh"
	printf '#!/usr/bin/env bash\necho tools ok\n' >"$d/repo/scripts/check/tools-build.sh"
	chmod +x "$d/repo/scripts/pgtest.sh" "$d/repo/scripts/build/"*.sh "$d/repo/scripts/check/"*.sh
	git -C "$d/repo" add scripts
	"$d/repo/scripts/ci/build.sh" "$d/out" testing >"$d/run.log" 2>&1 && { echo "selftest: a failed isa_check.sh was reported as staged"; exit 1; }
	grep -q "calls a libgcc popcount helper" "$d/run.log" || { echo "selftest: a failed isa_check.sh does not print its findings"; cat "$d/run.log"; exit 1; }
	# bundle_pgtools stages pg_config, pgxs.mk and pgxs/src/test/{regress,isolation,perl} under OUT/pgtools
	mkdir -p "$d/pg/bin" "$d/pg/lib/pgxs/src/makefiles" "$d/pg/lib/pgxs/src/test/regress" "$d/pg/lib/pgxs/src/test/isolation" "$d/pg/lib/pgxs/src/test/perl/PostgreSQL/Test"
	printf '#!/bin/sh\ncase $1 in --bindir) echo "%s/pg/bin" ;; --pgxs) echo "%s/pg/lib/pgxs/src/makefiles/pgxs.mk" ;; esac\n' "$d" "$d" >"$d/pg/bin/pg_config"
	printf '#!/bin/sh\nexit 0\n' >"$d/pg/lib/pgxs/src/test/regress/pg_regress"
	printf '#!/bin/sh\nexit 0\n' >"$d/pg/lib/pgxs/src/test/isolation/pg_isolation_regress"
	printf '#!/bin/sh\nexit 0\n' >"$d/pg/lib/pgxs/src/test/isolation/isolationtester"
	touch "$d/pg/lib/pgxs/src/makefiles/pgxs.mk" "$d/pg/lib/pgxs/src/test/perl/PostgreSQL/Test/Cluster.pm"
	chmod +x "$d/pg/bin/pg_config" "$d/pg/lib/pgxs/src/test/regress/pg_regress" "$d/pg/lib/pgxs/src/test/isolation/pg_isolation_regress" "$d/pg/lib/pgxs/src/test/isolation/isolationtester"
	PATH="$d/pg/bin:$PATH" bundle_pgtools "$d/out"
	[[ -x $d/out/pgtools$d/pg/bin/pg_config && -f $d/out/pgtools$d/pg/lib/pgxs/src/makefiles/pgxs.mk && -x $d/out/pgtools$d/pg/lib/pgxs/src/test/regress/pg_regress && -x $d/out/pgtools$d/pg/lib/pgxs/src/test/isolation/pg_isolation_regress && -x $d/out/pgtools$d/pg/lib/pgxs/src/test/isolation/isolationtester && -f $d/out/pgtools$d/pg/lib/pgxs/src/test/perl/PostgreSQL/Test/Cluster.pm ]] ||
		{ echo "selftest: bundle_pgtools missed expected pgtools files"; exit 1; }
	echo "ci-build selftest ok"
	exit 0
fi

out=${1:?usage: scripts/ci/build.sh OUT FLAVOR...}
shift
(( $# )) || { echo "usage: scripts/ci/build.sh OUT FLAVOR..." >&2; exit 1; }
mkdir -p "$out"
for f in "$@"; do flavor_env "$f" >/dev/null; done
for f in "$@"; do build_flavor "$out" "$f" || { rm -rf "${SIFT_SRC_DIR:-$out/src}"; exit 1; }; done
rm -rf "${SIFT_SRC_DIR:-$out/src}"
roots=("${@/#/root-}")
[[ -z ${SIFT_ROOT_NAME:-} || $# -ne 1 ]] || roots=("root-$SIFT_ROOT_NAME")
if [[ -n ${SIFT_BUNDLE_PGTOOLS:-} ]]; then
	bundle_pgtools "$out"
	roots+=(pgtools)
fi
tar -C "$out" -cf - ${roots[@]+"${roots[@]}"} | zstd -T4 -3 -q -o "$out/sift-bin.tar.zst" -f
echo "ci-build: $out/sift-bin.tar.zst ($(du -k "$out/sift-bin.tar.zst" | cut -f1) kB): $*"

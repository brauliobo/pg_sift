#!/usr/bin/env bash
# Throwaway PostgreSQL cluster that loads sift from the repo build output, without a
# system-wide install (extension_control_path, dynamic_library_path). PostgreSQL 17 has no
# extension_control_path: install then copies sift into the server's own directories, as
# SIFT_SUDO (e.g. sudo) when those are not writable. Two checkouts that install for PostgreSQL 17 on one machine overwrite each other's library there (a test then fails with an
# option or a behavior of the other checkout): use PostgreSQL 18 when several work on a machine, or install, start and run in one go.
#
#   scripts/pgtest.sh install    build + install into $SIFT_TMP/root
#   scripts/pgtest.sh tree-build the library under SIFT_ROOT is the build of this tree (HEAD): start, regress and tap refuse to run another
#   scripts/pgtest.sh start      initdb (first time) + start, without autovacuum (see start)
#   scripts/pgtest.sh psql [...] psql into the test database
#   scripts/pgtest.sh env        print exports for libpq clients (eval "$(...)")
#   scripts/pgtest.sh conf       print the postgresql.conf lines that make sift loadable
#   scripts/pgtest.sh behavior  run the fast end-to-end tests of scripts/ci/behavior.txt: run it before and after a change
#   scripts/pgtest.sh smoke     run the SQL schedule in order, stopping at the first failure, then behavior and a check of standby reads
#   scripts/pgtest.sh regress [--shard I/N] [--list] [t...]  make installcheck against the cluster; with test names, ONE pg_regress run for all of them in one fresh database
#                                (contrib_regression_<first>, the output in $SIFT_TMP/regress/<first>), then one leak check of the server log and one look at what the run left in the
#                                database (scripts/run/leftovers.sql, exceptions in scripts/run/leftovers.allow). A run that only differs names the tests that differ and runs each alone; a run
#                                with a leak or a leftover is cut in halves, each in a fresh database, until the failing tests are named, at most SIFT_BISECT_REDS (4) of them. A crashed
#                                backend (TRAP, PANIC, a signal) stops at once and names the test that crashed it; SIFT_REGRESS_NO_BISECT=1 never runs a test again: the findings of the batch, exit 1
#                                (SIFT_REGRESS_DIR: another directory of sql/ and expected/, for scripts/test/regress-batch.sh)
#                                A list longer than one batch of scripts/ci.sh (all of test/sql) runs in batches side by side, each on a cluster of its own under $SIFT_TMP/par (regress_par):
#                                SIFT_REGRESS_JOBS (else SIFT_JOBS, else every core while free memory holds BATCH_MB for each) at a time; 1 is the single run above
#                                Run the tests that compare heap-free reads (col_heapfree_*, col_track_*, col_tomb_*, col_stmt_cid*) on a quiet cluster: a session
#                                of another test holds back the xmin horizon, and what a read may take from the log without the heap (free_reads_heap) changes by design
#   scripts/pgtest.sh fresh [t...]    regress with a NEW backend for every statement outside a transaction (scripts/run/fresh-psql.py, test/fresh/README.md)
#   scripts/pgtest.sh leftovers [t...]  each test alone in a database of its own; lists what it left behind (scripts/run/leftovers.sql)
#   scripts/pgtest.sh tap [t...] TAP shell tests test/t/*.sh (or test/t/<t>.sh), own clusters (SIFT_TAP_KEEP=1 keeps the data directories of a failed test); several run
#                                SIFT_TAP_JOBS (else SIFT_JOBS, else every core) at a time, each in a slot of its own under $SIFT_TMP/tap-slot
#   scripts/pgtest.sh ready      wait until the cluster accepts connections (recovery after a crashed backend)
#   scripts/pgtest.sh clean      drop the databases a job left in the cluster (all but postgres and the test database), once it is ready
#   scripts/pgtest.sh run CMD... CMD against a cluster of its own (SIFT_FORMAT, port SIFT_PORT + 1: the lane of scripts/ci.sh keeps SIFT_PORT), then the leak gate of stop
#   scripts/pgtest.sh stop       stop the cluster
#   scripts/pgtest.sh destroy    stop and remove $SIFT_TMP
#   scripts/pgtest.sh clean-build  remove the build directories of this checkout (all flavors; SIFT_BUILD_DIR: that one); `destroy` keeps them, so that a restart rebuilds nothing
#   scripts/pgtest.sh sanitizer-report  print ASan/UBSan findings (exit 1 if any)
#   scripts/pgtest.sh initdb-template DIR   the data directory SIFT_INITDB_TEMPLATE points at (1 MB WAL segments)
#   scripts/pgtest.sh new-data DIR [wal]    a fresh data directory (the template copied, else initdb); wal: the default 16 MB WAL
#                                           segments, for the tests whose point is WAL (always a real initdb)
#
# SIFT_FORMAT=2|1 (default 2): the format the clusters create (1 sets sift.test_create_format1 = on; testing library only).
# SIFT_PG_PRELOAD=1: set shared_preload_libraries = 'pg_sift' in postgresql.conf when start() initializes a cluster.
# SIFT_TMP (default /tmp/sift-arch) and SIFT_PORT (56100-56999, default
# 56100) let several jobs run clusters side by side, SIFT_PORT_MAX (default 56999) the last port of the block of the job: the batches of regress and tap run fewer at
# once when their ports do not fit (port_slots); SIFT_ROOT (default
# $SIFT_TMP/root) lets clusters in other SIFT_TMP directories share one install; TAP clusters use
# SIFT_PORT + 1 and up. SIFT_TESTING=1 (default) builds the sift._test_*
# functions; SIFT_TESTING= builds the release library.
#
# VULKAN=1 install builds the opt-in Vulkan backend (docs/GPU.md).
# SIFT_PREBUILT_ROOT: a root a build job staged (scripts/ci/build.sh, flavor in its .flavor): install compiles nothing, and before 18 copies it into the server's directories.
# SIFT_STAGE=1 stages the install under SIFT_ROOT on any major (the build job). SIFT_MAKE_JOBS: the compiler processes of install (default: cores, capped at 6 when multiple worktrees exist).
# SANITIZE=1 install builds with ASan+UBSan; SIFT_HARDEN=pkg|init|1 builds with the hardening flags of scripts/build/harden.mk
# (docs/SAFETY.md; SIFT_POINTER_OVERFLOW=1 adds the pointer-wrap trap). install builds every flavor (SANITIZE, SIFT_TESTING, SIFT_HARDEN, the PostgreSQL it builds for...) in a directory of its own,
# $SIFT_BUILD_ROOT/<checkout>/<flavor> (SIFT_BUILD_DIR: this one directory; SIFT_BUILD_ROOT default /tmp/sift-build): going back to a flavor compiles nothing. It is on when SIFT_BUILD_DIR, SIFT_BUILD_ROOT or
# SIFT_TMP is set or /tmp is a tmpfs; otherwise the objects stay beside the sources. In the sources or SIFT_BUILD_DIR, install runs make clean whenever the flavor changes. A compiler cache in RAM
# (scripts/build/ccache-env.sh) is set up when CCACHE_DIR is not, and a full /tmp or /dev/shm is pruned in the background (scripts/build/wt-tmpfs.sh auto-prune). start then preloads the sanitizer runtimes
# into the server, with LeakSanitizer (scripts/mem/lsan.supp); reports go to
# $SIFT_TMP/sanitizer/ (sanitizer-report). SIFT_INITDB_TEMPLATE, a data directory made by `initdb-template`, is copied
# instead of running initdb for every cluster (scripts/ci.sh makes one per run, test/t/lib/common.bash uses it too).
# Every cluster is under the leak gate of scripts/mem/leakcheck.sh: start records the memory of the
# long-lived processes, stop checks the cluster, stops it cleanly (fast, so that LeakSanitizer
# reports) and scans the logs. Exit 1 on a finding.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }   # first: bash 3.2 (stock macOS) fails on the syntax below
set -euo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
# macOS: the postmaster dies with "became multithreaded" unless LC_ALL names a valid locale (the default C of a non-login shell does not count)
[[ $(uname) != Darwin ]] || export LC_ALL=en_US.UTF-8
TMP=${SIFT_TMP:-/tmp/sift-arch}
PORT=${SIFT_PORT:-56100}
PORT_MAX=${SIFT_PORT_MAX:-56999}
DB=${SIFT_DB:-sift}
ROOT=${SIFT_PREBUILT_ROOT:-${SIFT_ROOT:-$TMP/root}}
export SIFT_ROOT=$ROOT
DATA=$TMP/data
SOCK=$TMP/sock
SANDIR=$TMP/sanitizer
. "$(dirname "$0")/mem/leakcheck.sh"
. "$(dirname "$0")/build/ccache-env.sh"
. "$(dirname "$0")/ci/weights.sh"   # regress cuts a long list as the lanes of scripts/ci.sh do (regress_pack)
PG_MAJOR=$(pg_config --version | sed -n 's/^PostgreSQL \([0-9][0-9]*\).*/\1/p')
SHAREDIR=$( (( PG_MAJOR < 18 )) || printf %s "$ROOT")$(pg_config --sharedir)   # where install puts the extension: before 18 the server's own directories
PKGLIBDIR=$( (( PG_MAJOR < 18 )) || printf %s "$ROOT")$(pg_config --pkglibdir)
# the cluster is this one and no other: a default of the caller (a service, a database) must not send a client to the system PostgreSQL
unset PGDATABASE PGSERVICE PGSERVICEFILE
export PGHOST=$SOCK PGPORT=$PORT
export SIFT_TESTING=${SIFT_TESTING-1}
for s in $(sed -n 's/^SIFT_SWITCHES := //p' "$REPO/scripts/build/rust.mk"); do
	[[ ! ${!s:-} =~ ^(0|no|off|false)$ ]] || { echo "pgtest: $s=${!s} does not switch it off: set it to nothing ($s=)" >&2; exit 1; }
done
FLAVOR="${SANITIZE:+asan }${SIFT_TESTING:+testing }${SIFT_HARDEN:+harden$SIFT_HARDEN${SIFT_UBSAN_SET:+(${SIFT_UBSAN_SET// /,})}${SIFT_POINTER_OVERFLOW:++ptr} }$([[ -n ${SIFT_LTO:-} ]] && echo lto || echo nolto)${VULKAN:+ vulkan} pg$PG_MAJOR"

(( PORT >= 56100 && PORT <= PORT_MAX && PORT_MAX <= 56999 )) || { echo "SIFT_PORT must be in 56100-56999, at most SIFT_PORT_MAX ($PORT_MAX, at most 56999)" >&2; exit 1; }

DLSUFFIX=.so; [[ $(uname) != Darwin ]] || DLSUFFIX=.dylib   # the suffix of a PostgreSQL module

# tree_build: the clusters load the library of this tree. With none under SIFT_ROOT a server loads another pg_sift through $libdir (an older system install), and the library of
# another commit is not the code under test. The commit is the one of the build id (scripts/build/id.sh, the version of the module magic). SIFT_FOREIGN_ROOT=REF: SIFT_ROOT
# holds the release REF on purpose (scripts/compat/old-lib.sh); only its presence is checked then
tree_build() {
	local lib=$PKGLIBDIR/pg_sift$DLSUFFIX id tree
	[[ -f $lib ]] || { echo "pgtest: no $lib: a server would load another pg_sift; run scripts/pgtest.sh install (SIFT_ROOT=$ROOT)" >&2; return 1; }
	[[ -z ${SIFT_FOREIGN_ROOT:-} ]] || return 0
	id=$(LC_ALL=C grep -m1 -aoE '[0-9]+\.[0-9][0-9A-Za-z.~-]*\+[0-9a-f]{7,40}' "$lib" || :)
	tree=${SIFT_BUILD_ID:-$("$REPO/scripts/build/id.sh" "$REPO")}
	[[ -n $id && ( ${id##*+} == "${tree##*+}"* || ${tree##*+} == "${id##*+}"* ) ]] && return 0
	echo "pgtest: $lib is build ${id:-unknown}, not this tree ($tree): run scripts/pgtest.sh install" >&2
	return 1
}

# stage_prebuilt: SIFT_PREBUILT_ROOT is a root a build job staged (scripts/ci/build.sh): nothing is compiled here. Before 18 the files go into the server's own directories
stage_prebuilt() {
	[[ -f $ROOT/.flavor ]] || { echo "pgtest: SIFT_PREBUILT_ROOT=$ROOT holds no staged build (.flavor is missing)" >&2; return 1; }
	echo "pgtest: install: prebuilt root (flavor $(<"$ROOT/.flavor"))" >&2
	(( PG_MAJOR < 18 )) || return 0
	local files
	files=$(cd "$ROOT" && find . -path ./.checks -prune -o \( -type f -o -type l \) ! -path ./.flavor -print)
	[[ -z $files ]] || (cd "$ROOT" && printf '%s\n' "$files" | tar -cf - -T -) | ${SIFT_SUDO:-} tar -C / -xf -
}

checkout_key() { echo "$(basename "$REPO")-$(printf %s "$REPO" | cksum | awk '{ printf "%08x", $1 }')"; }

# flavor_key: the flavor and the PostgreSQL it builds for (a cassert server and a plain one of the same major compile the headers differently)
flavor_key() { echo "$(tr ' +(),' '_____' <<<"${FLAVOR% }")-$(pg_config --bindir --configure --cppflags | cksum | awk '{ printf "%08x", $1 }')"; }

# build_dir: the SIFT_BUILD_DIR of this flavor, empty for objects beside the sources. The staging build of scripts/ci/build.sh keeps them in its own throwaway SIFT_TMP, one directory
# for each flavor, so that the next flavor neither cleans nor overwrites them
build_dir() {
	[[ -z ${SIFT_BUILD_DIR:-} ]] || { echo "$SIFT_BUILD_DIR"; return; }
	[[ -z ${SIFT_STAGE:-} ]] || { echo "$TMP/build/$(flavor_key)"; return; }
	[[ -n ${SIFT_BUILD_ROOT:-}${SIFT_TMP:-} || $(df -P /tmp 2>/dev/null | awk 'NR == 2 { print $1 }') == tmpfs ]] || return 0
	echo "${SIFT_BUILD_ROOT:-/tmp/sift-build}/$(checkout_key)/$(flavor_key)"
}

clean_build() { rm -rf "${SIFT_BUILD_DIR:-${SIFT_BUILD_ROOT:-/tmp/sift-build}/$(checkout_key)}"; }

install() {
	[[ -z ${SIFT_PREBUILT_ROOT:-} ]] || { stage_prebuilt; return; }
	echo "pgtest: install: $([[ -n $SIFT_TESTING ]] && echo 'test library' || echo 'release library') (flavor ${FLAVOR% })" >&2   # SIFT_TESTING set and empty is the release library: an inherited empty value builds it
	local out; out=$(build_dir)
	local mark=${out:-$REPO}/.build-flavor key; key=$(flavor_key)
	if [[ -z $out || -n ${SIFT_BUILD_DIR:-} ]]; then
		[[ $(cat "$mark" 2>/dev/null) == "$key" ]] || { make -C "$REPO" USE_PGXS=1 SIFT_BUILD_DIR="$out" clean >/dev/null && mkdir -p "${out:-$REPO}" && echo "$key" >"$mark"; }
	else
		mkdir -p "$(dirname "$out")" && printf %s "$REPO" >"$(dirname "$out")/.repo"
	fi
	"$REPO/scripts/build/wt-tmpfs.sh" auto-prune
	ccache_ram_env "$REPO"
	# on the make command line: sudo resets the environment, which would install another flavor
	local flavor=(USE_PGXS=1 SIFT_BUILD_DIR="$out" SIFT_TESTING="$SIFT_TESTING" SANITIZE="${SANITIZE:-}" SIFT_LTO="${SIFT_LTO:-}" SIFT_HARDEN="${SIFT_HARDEN:-}" ${SIFT_UBSAN_SET:+"SIFT_UBSAN_SET=$SIFT_UBSAN_SET"} ${SIFT_POINTER_OVERFLOW:+SIFT_POINTER_OVERFLOW=1} ${VULKAN:+VULKAN=1})
	sift_make "" "$REPO" -C "$REPO" ${flavor[@]+"${flavor[@]}"}
	"$REPO/scripts/check/undefined.sh" "$REPO/pg_sift$DLSUFFIX"
	"$REPO/scripts/check/sql-symbols.sh" "$REPO/pg_sift$DLSUFFIX"
	if (( PG_MAJOR >= 18 )) || [[ -n ${SIFT_STAGE:-} ]]; then
		make -C "$REPO" ${flavor[@]+"${flavor[@]}"} DESTDIR="$ROOT" install >/dev/null
	else
		${SIFT_SUDO:-} make -C "$REPO" ${flavor[@]+"${flavor[@]}"} install >/dev/null
		mkdir -p "$ROOT"
	fi
	echo "$FLAVOR" >"$ROOT/.flavor"
}

# The setting only the test library of this tree defines (the release library has none): a released library that runs on the data directory of the cluster (scripts/compat/old-lib.sh) warns that
# "sift" is a reserved prefix for it. The cluster of `start` gets it on the command line of the server of this tree, not in its postgresql.conf (`conf common`).
# The clusters run with the default sift.on_corruption (quarantine), so that every write of every test goes through the guard of the quarantine; a test that asserts a corruption error says SET sift.on_corruption = error
# the build chooser (sift.col_build_source = auto) reads the index a REINDEX replaces and says so in a notice with the seconds it took: the clusters of the regression tests read the heap, as
# before 5.1, so that no expected output carries those seconds; the tests of the chooser say SET sift.col_build_source = auto
# SIFT_FORMAT picks the format CREATE INDEX and CREATE TABLE build: 2 (default, what a release builds) or 1 (the testing build only, sift.test_create_format1); the tests of format major 1
# say SET sift.test_create_format1 = on themselves
SIFT_FORMAT=${SIFT_FORMAT:-2}
[[ $SIFT_FORMAT == [12] ]] || { echo "pgtest: SIFT_FORMAT must be 2 (default) or 1, not '$SIFT_FORMAT'" >&2; exit 1; }
[[ $SIFT_FORMAT == 2 || -n $SIFT_TESTING ]] || { echo "pgtest: SIFT_FORMAT=1 needs the testing library (SIFT_TESTING=1): the release library has no sift.test_create_format1" >&2; exit 1; }
TREE_CONF="sift.progress_notices = off"
TREE_CONF+="${SIFT_TESTING:+$'\n'sift.col_build_source = heap$'\n'sift.test_quiet_build_notice = on}"
[[ $SIFT_FORMAT == 2 ]] || TREE_CONF+=$'\n'"sift.test_create_format1 = on"
# SIFT_MEMCENSUS=KB|on: every statement of every test that grows memory by KB (on: 1024) writes a SIFTMEM line to the server log
[[ -z ${SIFT_TESTING:-} || -z ${SIFT_MEMCENSUS:-} ]] || TREE_CONF+=$'\n'"sift.test_memctx_census = $([[ $SIFT_MEMCENSUS == on ]] && echo 1024 || echo "$SIFT_MEMCENSUS")"
tree_options() { local l; [[ -z $TREE_CONF ]] || while IFS= read -r l; do printf -- '-c %s ' "${l// = /=}"; done <<<"$TREE_CONF"; }

# The lines that make the staged sift loadable (the server's own install on PostgreSQL 17); `conf common`: those that any release of the library accepts
conf() {
	leak_conf
	# the background pass of a sift_table is on by default; a test counts the segments, blocks and dead rows its own statements leave, so the
	# clusters run without it as without autovacuum, and the tests of the pass switch it on
	# CREATE EXTENSION ends with a notice that the library is not preloaded (sql/5.0/24-install-notices.sql); no expected output carries it. Not a sift. setting: any release accepts it
	echo "pg_sift.install_notice = off"
	echo "sift.async_maintenance = off"
	[[ ${1:-} == common || -z $TREE_CONF ]] || echo "$TREE_CONF"
	# a server with LLVM compiles every plan above jit_above_cost, and the tests that force a plan with page costs of 10000 reach it: the normal plan of 1,200
	# partitions took 5.6 s to compile and 11 ms to run (PostgreSQL 17 of the CI runners has the library in its package, 18 in another one)
	echo "jit = off"
	# 19 can aggregate below a join (eager aggregation) and prices that plan under some of those of the pushdown tests, which then keep the normal plan
	(( PG_MAJOR < 19 )) || echo "enable_eager_aggregate = off"
	(( PG_MAJOR >= 18 )) || return 0
	echo "extension_control_path = '$SHAREDIR:\$system'"
	echo "dynamic_library_path = '$PKGLIBDIR:\$libdir'"
}

# The server binary is not instrumented, so the ASan runtime must be preloaded.
sanitizer_env() { [[ $(cat "$ROOT/.flavor" 2>/dev/null) != asan* ]] || leak_sanitizer_env "$SANDIR"; }

# The cluster every test starts from: superuser postgres, UTF8, no locale. The clusters run with fsync off, so initdb need not sync
# either. WAL segments of 1 MB (the default 16 MB is a floor of 64 MB of pg_wal per cluster) except for KIND wal.
initdb_template() {
	local seg=(--wal-segsize=1)
	[[ ${2:-} != wal ]] || seg=()
	initdb --no-sync -D "$1" -A trust -U postgres -E UTF8 --no-locale --no-instructions ${seg[@]+"${seg[@]}"} >/dev/null
}

# new_data DIR [wal]: a fresh data directory, copied from SIFT_INITDB_TEMPLATE when there is one
new_data() {
	if [[ -n ${SIFT_INITDB_TEMPLATE:-} && ${2:-} != wal ]]; then cp -a "$SIFT_INITDB_TEMPLATE" "$1"; else initdb_template "$1" "${2:-}"; fi
}

# No autovacuum in the cluster: a worker holds a snapshot while it analyzes a table, a catalog too, and VACUUM removes only the rows older
# than every snapshot of the database, so the rows a test deleted stay and its plan or its dead-document count differs now and then (the
# reloption autovacuum_enabled cannot switch off the workers' catalogs). The one job that needs it (scripts/run/soak.sh) turns it on for its run.
# max_wal_size 512MB: with 48MB a test that writes 30 MB of WAL in 14 s (col_sorted_run) checkpointed all the time, and on a runner disk that wrote
# 0.1 MB/s a backend waited 100 to 250 s for a dirty buffer (33 to 255 "checkpoints are occurring too frequently" per lane in a PostgreSQL 19 quick shard).
# The WAL a lane keeps is at most this, 1 MB segments, no recycling. A data directory in RAM (tmpfs) has no disk to wait for, and 8 lanes at 512MB
# held 2 GB of WAL at once: there it is 128MB.
wal_cap() { [[ $(df -P "$TMP" 2>/dev/null | awk 'NR == 2 { print $1 }') == tmpfs ]] && echo 128MB || echo 512MB; }
# reset_auto_conf DIR: the settings an ALTER SYSTEM of an earlier session left (max_parallel_workers_per_gather = 0, a small shared_buffers, work_mem) change the plans of
# the tests: 18 of them failed on a clean tree for it. The cluster starts from the conf above alone.
reset_auto_conf() {
	if grep -qv '^#' "$1/postgresql.auto.conf" 2>/dev/null; then
		echo "pgtest: $1/postgresql.auto.conf held settings from ALTER SYSTEM; emptied" >&2
		: >"$1/postgresql.auto.conf"
	fi
}

start() {
	local sock=$SOCK/.s.PGSQL.$PORT
	tree_build || return 1
	(( ${#sock} <= 107 )) || { echo "pgtest: the socket $sock is ${#sock} bytes, past the 107 PostgreSQL takes: give a shorter SIFT_TMP" >&2; return 1; }
	mkdir -p "$SOCK"
	if [[ ! -f $DATA/PG_VERSION ]]; then
		new_data "$DATA"
		cat >>"$DATA/postgresql.conf" <<-EOF
			port = $PORT
			listen_addresses = ''
			unix_socket_directories = '$SOCK'
			$(conf common)
			fsync = off
			max_wal_size = $(wal_cap)
			min_wal_size = 80MB
			wal_recycle = off
			shared_buffers = 64MB
			max_worker_processes = 16
			max_locks_per_transaction = 256
			max_prepared_transactions = 8
			autovacuum = off
		EOF
		[[ ${SIFT_PG_PRELOAD:-} != 1 ]] || echo "shared_preload_libraries = 'pg_sift'" >>"$DATA/postgresql.conf"
	fi
	reset_auto_conf "$DATA"
	( sanitizer_env; pg_ctl -D "$DATA" -l "$TMP/postgres.log" -o "-p $PORT $(tree_options)" -w start >/dev/null )
	createdb -U postgres "$DB" 2>/dev/null || true
	leak_baseline "$DATA"
}

stop() {
	[[ -f $DATA/postmaster.pid ]] || return 0
	PGUSER=postgres leak_end "$DATA" "$TMP" pg_ctl -D "$DATA" -m fast -w stop >/dev/null
}

# run CMD... | TEST...: start, run CMD with the libpq environment (or regress TEST... when $1 names a test/sql/*.sql), stop; the leak gate of stop fails the run
run() {
	local rc=0
	export SIFT_PORT=$((PORT + 1))
	PORT=$SIFT_PORT
	"$0" start || return 1
	if (( $# >= 1 )) && [[ -f "${SIFT_REGRESS_DIR:-$REPO/test}/sql/$1.sql" ]] && ! command -v "$1" >/dev/null 2>&1; then
		"$0" regress "$@" || rc=$?
	else
		( eval "$("$0" env)"; "$@" ) || rc=$?
	fi
	"$0" stop || rc=1
	return $rc
}

# ready: waits until the cluster accepts connections (SIFT_READY_SECS, 300), polling 10, 20, then every 50 ms. A backend that dies (a sanitizer that halts it, a PANIC test) makes the
# postmaster recover every other session; under ASan that takes a minute, and a job that starts in it fails at once with "the database system is not yet accepting connections"
ready() {
	local i
	for ((i = 0; i < ${SIFT_READY_SECS:-300} * 20; i++)); do
		pg_isready -q -h "$SOCK" -p "$PORT" && return 0
		[[ -f $DATA/postmaster.pid ]] || break
		case $i in 0) sleep 0.01 ;; 1) sleep 0.02 ;; *) sleep 0.05 ;; esac
	done
	echo "pgtest: the cluster at $SOCK does not accept connections (no postmaster, or not ready after ${SIFT_READY_SECS:-300} s)" >&2
	return 1
}

# clean: drops every database but the template ones, postgres, tpl_sift and the test database: what a job created
clean() {
	local d
	ready || return 1
	for d in $(psql -U postgres -d postgres -X -qAt -c "SELECT datname FROM pg_database WHERE datname NOT IN ('postgres', 'template0', 'template1', 'tpl_sift', '$DB')"); do
		dropdb -U postgres --force "$d"
	done
	psql -U postgres -d postgres -X -qAt -c CHECKPOINT >/dev/null   # the WAL of the job goes with its databases (no recycling: a checkpoint removes it; scripts/ci.sh counts the cluster in the scratch of the lane)
}

# test_needs_preinstall TEST: 0 when TEST runs against a database with pg_sift pre-installed (no CREATE/DROP EXTENSION pg_sift in its SQL),
# 1 when it manages the extension itself, tests lifecycle/roles, or belongs to a custom SIFT_REGRESS_DIR fixture directory.
test_needs_preinstall() {
	local f="$REPO/test/sql/$1.sql"
	[[ -z ${SIFT_REGRESS_DIR:-} && -f $f ]] || return 1
	case $1 in core/ext_recreate|core/roles/*|bm25/reference) return 1 ;; esac
	! grep -iE '^[[:space:]]*((CREATE|DROP)[[:space:]]+EXTENSION[[:space:]].*pg_sift([^_a-z0-9]|$)|CREATE[[:space:]]+EXTENSION[[:space:]].*pg_sift_test.*CASCADE)' "$f" >/dev/null 2>&1
}

# tpl_stamp: a checksum of the installed control file, scripts and library: what CREATE EXTENSION pg_sift builds tpl_sift from
tpl_stamp() { cat "$SHAREDIR"/extension/pg_sift.control "$SHAREDIR"/extension/pg_sift--*.sql "$PKGLIBDIR/pg_sift$DLSUFFIX" | cksum | awk '{ print $1 "-" $2 }'; }

tpl_built_from() { psql -U postgres -d postgres -X -qAt -v ON_ERROR_STOP=1 -c "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = 'tpl_sift'"; }

# ensure_tpl_sift: create tpl_sift with pg_sift installed, so pre-installed batches clone it via FILE_COPY instead of running CREATE EXTENSION per test. Its comment is the
# tpl_stamp it was built from; an install that changes the extension rebuilds it. Jobs that start together serialize the rebuild on tpl_sift.lock
ensure_tpl_sift() {
	local stamp tmpdb
	stamp=$(tpl_stamp)
	[[ $(tpl_built_from) != "$stamp" ]] || return 0
	(
		exec 9>"$TMP/tpl_sift.lock"
		if command -v flock >/dev/null 2>&1; then flock 9; fi
		[[ $(tpl_built_from) != "$stamp" ]] || exit 0
		echo "pgtest: building tpl_sift ($stamp)" >&2
		tmpdb=tpl_sift_init_$$
		psql -U postgres -d postgres -X -qAt -v ON_ERROR_STOP=1 \
			-c "DROP DATABASE IF EXISTS $tmpdb" \
			-c "CREATE DATABASE $tmpdb TEMPLATE template0" >/dev/null || exit 1
		if ! psql -U postgres -d "$tmpdb" -X -qAt -v ON_ERROR_STOP=1 -c "CREATE EXTENSION pg_sift" >/dev/null; then
			dropdb -U postgres --force --if-exists "$tmpdb" >/dev/null 2>&1 || true
			exit 1
		fi
		leak_wait_backends "$DATA" "$tmpdb" || true
		psql -U postgres -d postgres -X -qAt -v ON_ERROR_STOP=1 \
			-c "DROP DATABASE IF EXISTS tpl_sift WITH (FORCE)" \
			-c "ALTER DATABASE $tmpdb RENAME TO tpl_sift" \
			-c "COMMENT ON DATABASE tpl_sift IS '$stamp'" >/dev/null
	)
}

# create_preinstalled_db DB: clone tpl_sift via STRATEGY FILE_COPY (PG15+, works on PG17/18/19) with pg_regress's locale settings and
# session_preload_libraries = 'pg_sift' so GUC lookups (SHOW, pg_settings, current_setting) see pg_sift before the first sift function call.
create_preinstalled_db() {
	local db=$1
	psql -U postgres -d postgres -X -qAt -v ON_ERROR_STOP=1 \
		-c "DROP DATABASE IF EXISTS \"$db\" WITH (FORCE)" \
		-c "CREATE DATABASE \"$db\" TEMPLATE tpl_sift STRATEGY FILE_COPY" \
		-c "ALTER DATABASE \"$db\" SET lc_messages TO 'C'; ALTER DATABASE \"$db\" SET lc_monetary TO 'C'; ALTER DATABASE \"$db\" SET lc_numeric TO 'C'; ALTER DATABASE \"$db\" SET lc_time TO 'C'; ALTER DATABASE \"$db\" SET bytea_output TO 'hex'; ALTER DATABASE \"$db\" SET timezone_abbreviations TO 'Default'; ALTER DATABASE \"$db\" SET session_preload_libraries TO 'pg_sift'" >/dev/null
}

# all_regress_tests: every test/sql/*.sql eligible for the current SIFT_TESTING setting (mirrors Makefile REGRESS filtering)
all_regress_tests() {
	local t p sqldir=${SIFT_REGRESS_DIR:-$REPO/test}/sql
	local -A exact=()
	local globs=()
	if [[ -z $SIFT_TESTING && -f $REPO/scripts/build/testing-regress.mk ]]; then
		while IFS= read -r p; do
			[[ -z $p ]] && continue
			p=${p//%/*}
			if [[ $p == *[*?\[]* ]]; then globs+=("$p"); else exact[$p]=1; fi
		done < <(sed -En 's/^TESTING_REGRESS \+?= //p' "$REPO"/scripts/build/testing-regress{.mk,/*.mk} | tr ' ' '\n')
	fi
	[[ -d $sqldir ]] || return 0
	for t in $(cd "$sqldir" && find . -name '*.sql' | sed 's|^\./||; s|\.sql$||' | LC_ALL=C sort); do
		[[ -z ${exact[$t]:-} ]] || continue
		for p in ${globs[@]+"${globs[@]}"}; do [[ $t == $p ]] && continue 2; done
		printf '%s\n' "$t"
	done
}

# regress [--shard I/N] [--list] [TEST...]: without names, every test eligible for the build. With --shard I/N, slice the sorted eligible inventory before preinstall grouping and never dispatch empty argv. With names, ONE pg_regress run per mode (pre-installed pg_sift from tpl_sift vs clean DB) in one
# fresh database (contrib_regression_<first>, the output in $TMP/regress/<first>), then ONE look at the server log (leak_after) and ONE at what the
# run left in the database (scripts/run/leftovers.sql; scripts/run/leftovers.allow gives the objects a test may leave, and why). A run that finds a leak or a
# leftover is cut in halves, each in a fresh database, until the single tests that fail are named; a run that only differs runs the tests that differ alone (name_failures):
# the green path pays the checks once for the batch, and the failure path says which test is guilty, whatever an earlier test of the batch left behind. The first pass stays whole in $TMP/regress/<first> (its
# regression.diffs and report): a cut keeps its output in $TMP/regress/cut/ and drops its database at once, so that a batch of failures does not fill the scratch
# directory of the lane (the watchdog of scripts/ci/scratch.sh stops every server of the run when it passes its cap).
regress() {
	local shard= list_only= _all=() t pre=() clean=() rc=0 jobs
	while (( $# )); do
		case $1 in
			--shard) shard=${2:?pgtest: regress: --shard expects I/N}; shift 2 ;;
			--shard=*) shard=${1#*=}; shift ;;
			--list) list_only=1; shift ;;
			--) shift; break ;;
			-*) echo "pgtest: regress: unknown option '$1'" >&2; return 2 ;;
			*) break ;;
		esac
	done
	if (( ! $# )); then
		mapfile -t _all < <(all_regress_tests)
		set -- ${_all[@]+"${_all[@]}"}
	fi
	if [[ -n $shard ]]; then
		local idx total _sharded=() i=0
		[[ $shard =~ ^([1-9][0-9]*)/([1-9][0-9]*)$ ]] || { echo "pgtest: regress: --shard expects I/N (1 <= I <= N), got '$shard'" >&2; return 2; }
		idx=${BASH_REMATCH[1]} total=${BASH_REMATCH[2]}
		(( idx <= total )) || { echo "pgtest: regress: --shard $shard out of range (1..$total)" >&2; return 2; }
		for t in "$@"; do
			if (( i % total == idx - 1 )); then _sharded+=("$t"); fi
			i=$((i + 1))
		done
		set -- ${_sharded[@]+"${_sharded[@]}"}
	fi
	if [[ -n $list_only ]]; then
		if (( $# )); then printf '%s\n' "$@"; fi
		return 0
	fi
	if (( ! $# )); then
		echo "pgtest: regress: no tests selected${shard:+ for shard $shard}" >&2
		return 0
	fi
	tree_build || return 1
	jobs=$(port_slots "$(par_jobs "${SIFT_REGRESS_JOBS:-${SIFT_JOBS:-}}" "$BATCH_MB")" 1)
	if (( jobs > 1 )) && (( $(regress_part_secs 1 "$@") > REGRESS_BATCH_SECS )); then regress_par "$jobs" "$@"; return; fi
	for t in "$@"; do
		if test_needs_preinstall "$t"; then pre+=("$t"); else clean+=("$t"); fi
	done
	if (( ${#pre[@]} )); then REGRESS_PREINSTALL=1 regress_mode ${pre[@]+"${pre[@]}"} || rc=1; fi
	if (( ${#clean[@]} )); then REGRESS_PREINSTALL= regress_mode ${clean[@]+"${clean[@]}"} || rc=1; fi
	return $rc
}

regress_mode() {
	batch_run "$@" && return 0
	if (( $# == 1 )); then batch_report "$(batch_key "$1")" "$1"; return 1; fi
	name_failures "$@"
	return 1
}

# What a backend that died leaves in the findings of leak_after: the server log of the batch (TRAP, PANIC, a signal) or a sanitizer that halted it
CRASH_RE='TRAP:|PANIC:|terminated by (signal|exception)|ERROR: AddressSanitizer|runtime error:'

# failed_tests KEY: the tests pg_regress marked "not ok" in the output of the batch KEY, in the order they ran (pg_regress removes regression.out when every test passed)
failed_tests() { [[ ! -f $TMP/regress/$1/regression.out ]] || sed -n 's/^not ok  *[0-9][0-9]*  *- *\([^ ]*\).*/\1/p' "$TMP/regress/$1/regression.out"; }

# crashed_test KEY: the test whose process pg_regress reports as exited abnormally in the batch KEY (the "not ok" line that stands just before the report), none when no test did
crashed_test() { [[ ! -f $TMP/regress/$1/regression.out ]] || awk '/^not ok/ { name = $5 } /^# \(test process exited/ { print name; exit }' "$TMP/regress/$1/regression.out"; }

# name_failures TEST...: the batch of TEST... failed; says which tests are to blame, running the fewest more batches that can tell:
#  - a crashed backend: the test whose process pg_regress reports as exited abnormally is the one that crashed it (the tests that only differ before it are not), and the tests after it fail for the recovery; nothing is run again
#  - SIFT_REGRESS_NO_BISECT set: nothing is run again, the findings are all there is
#  - only diffs (no leak, no leftover): the tests that differ run alone; one that fails alone is guilty. If all of them pass alone, an earlier test of the batch bleeds into them, and the cuts find it
#  - a leak or a leftover: the batch is cut in halves, because no test is named yet
name_failures() {
	local key report failed crashed after rc=0
	key=$(batch_key "$1") report=$TMP/regress/$key.report
	failed=$(failed_tests "$key" | paste -sd' ' -) crashed=$(crashed_test "$key")
	after=${failed#*"${crashed:-$failed}"}
	BISECT_NAMED=0
	if grep -qE "^leak in .*($CRASH_RE)" "$report"; then
		echo "pgtest: regress: a backend crashed in the batch of $# tests starting at $1; not cutting it. Crashed in: ${crashed:-no test exited abnormally in the progress, see the findings}; failed after it:${after:- none}" >&2
		grep -E "^leak in .*($CRASH_RE)" "$report" | head -n 5 >&2
		return
	fi
	if [[ -n ${SIFT_REGRESS_NO_BISECT:-} ]]; then
		echo "pgtest: regress: SIFT_REGRESS_NO_BISECT: not cutting the batch of $# tests starting at $1; failed in the batch: ${failed:-none named, see the findings}; what the batch found:" >&2
		cat "$report"
		return
	fi
	if [[ -n $failed ]] && ! grep -q '^not ok - ' "$report"; then
		rerun_alone $failed && return || rc=$?
		(( rc == 1 )) || return
		echo "pgtest: regress: $failed fail in the batch and pass alone; cutting the batch in halves to find the test they depend on" >&2
	else
		echo "pgtest: regress: the batch of $# tests starting at $1 failed; cutting it in halves to name the tests" >&2
	fi
	bisect_batch "$(<"$report")" "$@" || true
}

# rerun_alone TEST...: each TEST in a fresh database of its own. 0 when one of them fails alone (it is named), 1 when all pass alone, 2 when the server is gone
rerun_alone() {
	local t rc
	for t; do
		cut_batch "$t" && rc=0 || rc=$?
		(( rc != 2 )) || return 2
	done
	(( BISECT_NAMED > 0 )) || return 1
}

# safe_id NAME: NAME as one identifier of a database and one directory: a test in a folder (col/f2/smoke) has its / as __, and a name past 32 bytes is cut and ends in 8 hex of its hash
safe_id() {
	local s=${1//\//__} h
	(( ${#s} <= 32 )) || { h=$(printf '%s' "$1" | "$REPO/scripts/build/sha256.sh" | cut -c1-8); s=${s:0:23}_$h; }
	printf '%s\n' "$s"
}

# batch_key TEST...: the name of the output of a batch in $TMP/regress: <first> for the whole batch, cut/<first>-<count> for a half or less of it (REGRESS_CUT is set)
batch_key() { echo "${REGRESS_CUT:+cut/}$(safe_id "$1")${REGRESS_CUT:+-$#}"; }

# batch_run TEST...: the batch in one pg_regress run and its checks; the findings (diffs, leaks, leftovers) go to $TMP/regress/<key>.report, not to the terminal
# (a cut, REGRESS_CUT=1, also keeps the progress of pg_regress back, and drops its database and the output of a batch that passed). 0 when every test passed and left nothing
# The database of a batch that passed is dropped (SIFT_KEEP_DB=1 keeps it); a failed batch keeps it for a look, but a cut drops it all the same
batch_run() {
	local key db rc=0
	key=$(batch_key "$@")
	db=contrib_regression_$(safe_id "$1")${REGRESS_CUT:+_$#}
	batch_checks "$key" "$db" "$@" || rc=1
	! drop_db "$rc" || dropdb -U postgres --force --if-exists "$db" || rc=1
	(( rc )) || [[ -z ${REGRESS_CUT:-} ]] || rm -rf "$TMP/regress/$key" "$TMP/regress/$key.report"
	return $rc
}

# drop_db RC: true when the database of a batch that ended with RC goes: always in a cut, else when it passed and SIFT_KEEP_DB is unset
drop_db() { [[ -n ${REGRESS_CUT:-} ]] || { (( $1 == 0 )) && [[ -z ${SIFT_KEEP_DB:-} ]]; }; }

# run_isolated_batch OUT DB REPORT TEST...: run each TEST in its own fresh database so a mid-test failure never pollutes later tests in the batch.
run_isolated_batch() {
	local out=$1 db=$2 report=$3 t tout i=0 failed=0 rc=0 trc allow_file left now pg_out
	shift 3
	rm -rf "$out" && mkdir -p "$out/results"
	: >"$out/regression.diffs"
	: >"$out/regression.out"
	allow_file=${SIFT_LEFTOVERS_ALLOW:-$REPO/scripts/run/leftovers.allow}
	for t; do
		i=$((i + 1))
		tout=$out/.t_$i
		trc=0
		if [[ -n ${REGRESS_PREINSTALL:-} ]] && ! create_preinstalled_db "$db" 2>>"$report"; then
			trc=1
		elif ! pg_out=$(pg_regress "$tout" "$db" "$t" 2>&1); then
			trc=1
		fi
		if [[ -n ${pg_out:-} ]]; then
			printf '%s\n' "$pg_out" | { grep -E '^(ok|not ok) ' || true; } | sed "s/^\(not \)\?ok  *[0-9][0-9]*/\1ok $i/" | tee -a "$out/regression.out"
			printf '%s\n' "$pg_out" | { grep -E '^# \(test process exited' || true; } | tee -a "$out/regression.out"
		fi
		if [[ -d $tout/results ]]; then
			cp -a "$tout/results/." "$out/results/" 2>/dev/null || true
		fi
		pg_out=
		if (( trc )); then
			failed=$((failed + 1))
			rc=1
			[[ ! -f $tout/regression.diffs ]] || cat "$tout/regression.diffs" >>"$out/regression.diffs"
		else
			now=$(db_left "$db")
			left=$(grep -vEf <(sed -En "s@^($t): (.*[^ ]) *# .*@\2@p" "$allow_file") <<<"$now" || true)
			if [[ -n $left ]]; then
				failed=$((failed + 1))
				rc=1
				{ sed "s/^/LEFTOVER $t: /" <<<"$left"; echo "not ok - $t leaves objects behind: end each test with the DROPs of what it creates (the extension last), or give the object and the reason in scripts/run/leftovers.allow"; } >>"$report"
			fi
		fi
		[[ -n ${REGRESS_PREINSTALL:-} ]] || dropdb -U postgres --force --if-exists "$db" >/dev/null 2>&1 || true
		rm -rf "$tout"
	done
	[[ -z ${REGRESS_PREINSTALL:-} ]] || dropdb -U postgres --force --if-exists "$db" >/dev/null 2>&1 || true
	printf '1..%d\n' "$i" | tee -a "$out/regression.out"
	if (( failed )); then
		printf '# %d of %d tests failed.\n' "$failed" "$i" | tee -a "$out/regression.out"
		cat "$out/regression.diffs" >>"$report" 2>/dev/null || true
	else
		printf '# All %d tests passed.\n' "$i" | tee -a "$out/regression.out"
		rm -f "$out/regression.diffs" "$out/regression.out"
	fi
	return $rc
}

batch_checks() {
	local key=$1 db=$2 out report pats now left rc=0 unit
	shift 2
	out=$TMP/regress/$key report=$TMP/regress/$key.report unit=regress-${key//\//-}
	mkdir -p "$(dirname "$out")"; : >"$report"
	if [[ -n ${REGRESS_PREINSTALL:-} ]]; then
		ensure_tpl_sift 2>>"$report" || return 1
	fi
	leak_before "$unit" "$TMP/postgres.log"
	if (( $# > 1 )); then
		if [[ -n ${REGRESS_CUT:-} ]]; then run_isolated_batch "$out" "$db" "$report" "$@" >/dev/null || rc=1
		else run_isolated_batch "$out" "$db" "$report" "$@" || rc=1; fi
		leak_after "$unit" "$DATA" "$db" 2>>"$report" || { rc=1; echo "not ok - leaks memory or resources" >>"$report"; }
		return $rc
	fi
	if [[ -n ${REGRESS_PREINSTALL:-} ]] && ! create_preinstalled_db "$db" 2>>"$report"; then
		rc=1
	elif ! if [[ -n ${REGRESS_CUT:-} ]]; then pg_regress "$out" "$db" "$@" >/dev/null; else pg_regress "$out" "$db" "$@"; fi; then
		rc=1; cat "$out/regression.diffs" >>"$report" 2>/dev/null
	fi
	leak_after "$unit" "$DATA" "$db" 2>>"$report" || { rc=1; echo "not ok - leaks memory or resources" >>"$report"; }
	(( rc == 0 )) || return 1
	pats=$(IFS='|'; echo "$*")
	now=$(db_left "$db")
	left=$(grep -vEf <(sed -En "s@^($pats): (.*[^ ]) *# .*@\2@p" "${SIFT_LEFTOVERS_ALLOW:-$REPO/scripts/run/leftovers.allow}") <<<"$now" || true)
	[[ -z $left ]] && return 0
	{ sed "s/^/LEFTOVER: /" <<<"$left"; echo "not ok - leaves objects behind: end each test with the DROPs of what it creates (the extension last), or give the object and the reason in scripts/run/leftovers.allow"; } >>"$report"
	return 1
}

# batch_report KEY TEST: what the failed run of the single TEST (output KEY) found, named after it
batch_report() { sed "s@^LEFTOVER: @LEFTOVER $2: @; s@^not ok - @not ok - $2 @" "$TMP/regress/$1.report"; }

# the failing tests the cuts of one batch have named: a batch is red with 4 named as with 20, and the cuts of 20 reds ran past CI_JOB_TIMEOUT, so they stop at SIFT_BISECT_REDS (4)
BISECT_NAMED=0

# bisect_batch REPORT TEST...: REPORT is what the batch of TEST... found. Runs each half alone; 1 as soon as a half fails (the tests that fail alone are reported by name),
# else the tests only fail together: REPORT is all there is to say. 2 when the server is gone: no half can run
bisect_batch() {
	local report=$1 half rc1 rc2
	shift
	half=$(( $# / 2 ))
	cut_batch "${@:1:half}" && rc1=0 || rc1=$?
	(( rc1 != 2 )) || return 2
	cut_batch "${@:half+1}" && rc2=0 || rc2=$?
	(( rc2 != 2 )) || return 2
	(( rc1 || rc2 )) || { echo "pgtest: regress: no half of the batch fails alone, so it is the tests together; what the batch found:" >&2; echo "$report"; }
	return 1
}
cut_batch() {
	local REGRESS_CUT=1
	(( BISECT_NAMED < ${SIFT_BISECT_REDS:-4} )) || { echo "pgtest: regress: $BISECT_NAMED failing tests are named (SIFT_BISECT_REDS), not cutting further; not run alone: $*" >&2; return 1; }
	ready || { echo "pgtest: regress: the server is gone, so the batch of $# tests starting at $1 was not run" >&2; return 2; }
	batch_run "$@" && return 0
	if (( $# == 1 )); then BISECT_NAMED=$(( BISECT_NAMED + 1 )); batch_report "$(batch_key "$@")" "$1"; return 1; fi
	bisect_batch "$(<"$TMP/regress/$(batch_key "$@").report")" "$@"
}

# db_left DB: what scripts/run/leftovers.sql finds in DB (the objects of the database, not those of the cluster)
db_left() {
	local pre=off
	[[ -z ${REGRESS_PREINSTALL:-} ]] || pre=on
	psql -U postgres -d "$1" -X -qAt -v cluster=off -v preinstalled="$pre" -f "$REPO/scripts/run/leftovers.sql"
}

# test_of_format2 TEST: a test of Format 2 in a Format 1 cluster too: one of a directory f2, or one that creates a scope index, which needs a base of Format 2
test_of_format2() { [[ $1 == */f2/* ]] || grep -iE 'USING[[:space:]]+sift_scope' "${SIFT_REGRESS_DIR:-$REPO/test}/sql/$1.sql" >/dev/null; }

# pg_regress OUTDIR DB TEST...: pg_regress in a database it creates (or uses when REGRESS_PREINSTALL=1), the output in a fresh OUTDIR
pg_regress() {
	local out=$1 db=$2 t extra=()
	shift 2
	[[ -z ${REGRESS_PREINSTALL:-} ]] || extra=(--use-existing)
	rm -rf "$out" && mkdir -p "$out"
	for t; do [[ $t != */* ]] || mkdir -p "$out/results/${t%/*}"; done
	# SIFT_FRESH: a psql that connects anew before every statement outside a transaction (scripts/run/fresh-psql.py) stands first in PATH, in this subshell only
	# (FRESH_PSQL is the real psql, found before PATH changes: the shim refuses to run as its own psql or inside itself)
	(
		if [[ -n ${SIFT_FRESH:-} ]]; then
			mkdir -p "$TMP/fresh-bin" && ln -sf "$REPO/scripts/run/fresh-psql.py" "$TMP/fresh-bin/psql"
			FRESH_PSQL=$(command -v psql)
			export FRESH_PSQL FRESH_STATS=$out/fresh-stats PATH=$TMP/fresh-bin:$PATH
		fi
		[[ $SIFT_FORMAT == 2 ]] || ! test_of_format2 "$1" || export PGOPTIONS="${PGOPTIONS:-} -c sift.test_create_format1=off"
		PGUSER=postgres "$(dirname "$(pg_config --pgxs)")/../test/regress/pg_regress" --inputdir="${SIFT_REGRESS_DIR:-$REPO/test}" --outputdir="$out" --bindir= --dbname="$db" ${extra[@]+"${extra[@]}"} "$@"
	)
}

# leftovers [TEST...]: each test alone in a database of its own (all of test/sql without names); prints "TEST: object" for what it left behind
# (scripts/run/leftovers.sql: relations, functions, types, schemas, extensions, roles, ALTER SYSTEM...) and exits 1 when any test left something
leftovers() {
	local t safe db bad=0 before now left REGRESS_PREINSTALL=
	(( $# )) || set -- $(cd "$REPO/test/sql" && find . -name '*.sql' | sed 's|^\./||; s|\.sql$||' | LC_ALL=C sort)
	cluster_left() { psql -U postgres -d postgres -X -qAt -v cluster=on -v preinstalled=off -f "$REPO/scripts/run/leftovers.sql" | { grep -E '^(role|ALTER SYSTEM) ' || true; }; }
	before=$(cluster_left)
	ensure_tpl_sift || return 1
	for t in "$@"; do
		safe=$(safe_id "$t") db=contrib_regression_$safe
		if test_needs_preinstall "$t"; then
			REGRESS_PREINSTALL=1
			create_preinstalled_db "$db" >/dev/null 2>&1 || echo "$t: FAILED to prepare preinstalled database"
		else
			REGRESS_PREINSTALL=
		fi
		pg_regress "$TMP/regress/$safe" "$db" "$t" >/dev/null 2>&1 || echo "$t: FAILED, what it left may come from that (diffs in $TMP/regress/$safe)"
		now=$(cluster_left)
		left=$(db_left "$db"; grep -vxFf <(echo "$before") <<<"$now" || true)
		[[ -z ${left//$'\n'/} ]] || { bad=1; echo "$left" >"$TMP/regress/$safe/leftovers"; sed "s@^@$t: @" <<<"$left" | head -12; (( $(wc -l <<<"$left") <= 12 )) || echo "$t: ... all $(wc -l <<<"$left") in $TMP/regress/$safe/leftovers"; }
		before=$now
		dropdb -U postgres --force "$db"
	done
	return $bad
}

# par_jobs JOBS MB: JOBS when it is set, else every core (nproc), and fewer only when free memory or free space in $TMP (a tmpfs is both) holds less than MB for each; at least 1
par_jobs() {
	[[ -z $1 ]] || { echo "$1"; return; }
	local mem disk
	mem=$(awk '/^MemAvailable:/ { print int($2 / 1024) }' /proc/meminfo 2>/dev/null || true)
	[[ -n $mem ]] || mem=$(( $(sysctl -n hw.memsize) / 1048576 ))
	disk=$(df -Pm "$TMP" 2>/dev/null | awk 'NR == 2 { print $4 }')
	awk -v c="$(nproc 2>/dev/null || sysctl -n hw.ncpu)" -v m="$mem" -v d="${disk:-$mem}" -v mb="$2" \
		'BEGIN { n = c; if (m / mb < n) n = int(m / mb); if (d / mb < n) n = int(d / mb); print (n < 1 ? 1 : n) }'
}

# port_slots JOBS SPAN: JOBS, fewer when slot K (1 to JOBS) of SPAN ports from PORT + SPAN K would pass PORT_MAX; at least 1, which runs serially on PORT
port_slots() {
	local n=$(( (PORT_MAX - PORT - $2 + 1) / $2 ))
	(( n >= 1 )) || n=1
	echo $(( $1 < n ? $1 : n ))
}

# regress_par JOBS TEST...: the tests packed into batches by their measured seconds (regress_pack of scripts/ci/weights.sh, as the lanes of scripts/ci.sh cut them; regress_solo tests
# alone), about two batches for each job, the heaviest first, JOBS at a time. A batch is one `regress` (one pg_regress run, its leak and leftover checks and its cuts) on a cluster of its own,
# started from one initdb (SIFT_INITDB_TEMPLATE) and stopped through the leak gate of stop: no batch sees the xmin, the locks or the shared buffers of another, as on a lane of scripts/ci.sh.
# The output of each batch is printed whole when it ends. A batch that passed leaves its logs in $TMP/par/<n>, one that failed its cluster too; INT and TERM stop every cluster
regress_par() {
	local jobs=$1 dir=$TMP/par t line slot n=0 tests solo=() sel=() batches=() free=() failed=()
	local -A slot_of=() batch_of=()
	shift
	(( BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 501 )) || { echo "pgtest: regress: SIFT_REGRESS_JOBS > 1 needs bash 5.1 (wait -p)" >&2; return 1; }
	tests=$#
	for t; do if regress_solo "$t"; then solo+=("0 $t"); else sel+=("$t"); fi; done
	mapfile -t batches < <(REGRESS_BATCH_SECS=$(regress_part_secs $(( 2 * jobs )) ${sel[@]+"${sel[@]}"}) regress_pack ${sel[@]+"${sel[@]}"}; (( ! ${#solo[@]} )) || printf '%s\n' ${solo[@]+"${solo[@]}"})
	(( jobs <= ${#batches[@]} )) || jobs=${#batches[@]}
	rm -rf "$dir" && mkdir -p "$dir"
	. "$REPO/scripts/ci/procs.sh"
	trap par_abort EXIT
	trap 'exit 130' INT TERM
	[[ -n ${SIFT_INITDB_TEMPLATE:-} ]] || { initdb_template "$dir/template"; export SIFT_INITDB_TEMPLATE=$dir/template; }
	echo "pgtest: regress: $tests tests in ${#batches[@]} batches, $jobs at a time, each on a cluster of its own in $dir (SIFT_REGRESS_JOBS)" >&2
	for ((slot = jobs; slot >= 1; slot--)); do free+=("$slot"); done
	for line in ${batches[@]+"${batches[@]}"}; do
		(( ${#free[@]} )) || par_reap
		slot=${free[-1]}
		unset 'free[-1]'
		n=$((n + 1))
		par_batch "$n" "$slot" ${line#* } &
		slot_of[$!]=$slot batch_of[$!]=$n
	done
	while (( ${#slot_of[@]} )); do par_reap; done
	trap - EXIT INT TERM
	[[ -n ${SIFT_KEEP_DB:-} ]] || rm -rf "$dir/template"
	(( ! ${#failed[@]} )) || { echo "pgtest: regress: ${#failed[@]} of ${#batches[@]} batches failed (their clusters and output: ${failed[*]-})" >&2; return 1; }
	echo "pgtest: regress: all $tests tests passed in ${#batches[@]} batches" >&2
}

# par_abort: a regress_par that did not finish (INT, TERM, an error) stops its batches and their clusters
par_abort() {
	local pid
	for pid in "${!slot_of[@]}"; do kill $(descendants "$pid") "$pid" 2>/dev/null || true; done   # a batch that already ended leaves its postmaster to stop_postmasters
	wait || true
	stop_postmasters "$dir"
}

# par_reap: waits for a batch of regress_par, prints its output and frees its slot
par_reap() {
	local done_pid brc=0
	wait -n -p done_pid || brc=$?
	free+=("${slot_of[$done_pid]}")
	cat "$dir/${batch_of[$done_pid]}.log"
	(( ! brc )) || failed+=("$dir/${batch_of[$done_pid]}")
	unset "slot_of[$done_pid]" "batch_of[$done_pid]"
}

# par_batch N SLOT TEST...: the batch N on a cluster of its own in $TMP/par/N (port PORT + SLOT, run as SIFT_REGRESS_JOBS=1); its data goes when it passed and SIFT_KEEP_DB is unset
par_batch() {
	local w=$TMP/par/$1 port=$((PORT + $2)) rc=0
	shift 2
	( export SIFT_TMP=$w SIFT_PORT=$port SIFT_PORT_MAX=$port SIFT_REGRESS_JOBS=1
	  "$0" start && "$0" regress "$@" || rc=1
	  "$0" stop || rc=1
	  exit $rc ) >"$w.log" 2>&1 || rc=1
	(( rc )) || [[ -n ${SIFT_KEEP_DB:-} ]] || rm -rf "$w/data"
	return $rc
}

# tap [TEST...]: test/t/TEST.sh (every one without names) under prove. Several run SIFT_TAP_JOBS at a time (default SIFT_JOBS, else every core while free memory holds BATCH_MB for each),
# each in a slot of its own (tap-slot): its SIFT_TMP and a block of 10 ports (the mock object stores listen on TCP at SIFT_PORT + 8), as the lanes of scripts/ci.sh
tap() (
	local tests=() t jobs=1 scratch short exec=("$REPO/scripts/run/budget.sh" tap)
	cd "$REPO"
	mkdir -p "$TMP"
	scratch=$(cd "$TMP" && pwd -P)
	# The kernel counts the socket address before resolving symlinks. Keep all files in the caller's scratch directory.
	. "$REPO/scripts/ci/procs.sh"
	short=$(mktemp -d /tmp/sift-tap.XXXXXX)
	trap 'stop_postmasters "$scratch/tap" >/dev/null 2>&1 || true; rm -rf "$short"' EXIT
	ln -s "$scratch" "$short/work"
	TMP=$short/work
	for t; do tests+=("test/t/$t.sh"); done
	(( ${#tests[@]} )) || tests=($(find test/t -name '*.sh' | LC_ALL=C sort))
	if (( ${#tests[@]} > 1 )); then
		jobs=$(port_slots "$(par_jobs "${SIFT_TAP_JOBS:-${SIFT_JOBS:-}}" "$BATCH_MB")" 10)
		(( jobs > 1 )) && exec=("$0" tap-slot "$jobs") && rm -rf "$TMP/tap-slot" && mkdir -p "$TMP/tap-slot"
	fi
	tree_build || return 1
	# the sanitizer runtime goes into the servers (SIFT_PRELOAD) and not into prove, bash or psql
	sanitizer_env; SIFT_PRELOAD=${LD_PRELOAD:-}; unset LD_PRELOAD; export SIFT_PRELOAD
	# standalone TAP tests configure their own clusters; do not leak lane-level SIFT_PG_PRELOAD into them
	[[ -n ${SIFT_POOLED_CLUSTER:-} ]] || unset SIFT_PG_PRELOAD
	SIFT_REPO=$REPO SIFT_TMP=$TMP SIFT_ROOT=$ROOT SIFT_PORT=$PORT prove -j "$jobs" ${PROVE_FLAGS:---failures --comments} --exec "${exec[*]-}" ${tests[@]+"${tests[@]}"}
)

# tap_slot JOBS FILE: FILE (prove --exec of tap) in the first free of JOBS slots: SIFT_TMP $TMP/tap-slot/K, ports SIFT_PORT + 10 K and up. prove runs at most JOBS at once, so one is free
tap_slot() {
	for ((SLOT = 1; SLOT <= $1; SLOT++)); do mkdir "$TMP/tap-slot/$SLOT.lock" 2>/dev/null && break; done
	(( SLOT <= $1 )) || { echo "pgtest: tap: no free slot of $1 in $TMP/tap-slot" >&2; return 1; }
	trap 'rm -rf "$TMP/tap-slot/$SLOT.lock"' EXIT
	SIFT_TMP=$TMP/tap-slot/$SLOT SIFT_PORT=$((PORT + 10 * SLOT)) SIFT_PORT_MAX=$((PORT + 10 * SLOT + 9)) "$REPO/scripts/run/budget.sh" tap "$2"
}

# behavior: the fast end-to-end tests of scripts/ci/behavior.txt in one run; Format 1 has none of col/f2 (scripts/ci/format1-skip.txt)
behavior() {
	local tests
	mapfile -t tests < <(if [[ $SIFT_FORMAT == 1 ]]; then grep -v '^col/f2/'; else cat; fi <"$REPO/scripts/ci/behavior.txt")
	regress ${tests[@]+"${tests[@]}"}
}

smoke_sql() {
	local t tests
	mapfile -t tests <"$REPO/scripts/ci/smoke.txt" || return 1
	for t in ${tests[@]+"${tests[@]}"}; do
		regress "$t" || return 1
	done
	behavior
}

case ${1:-} in
	behavior) run behavior ;;
	smoke) run smoke_sql && "$0" tap col/f2/standby_par_slab ;;
	install) install ;;
	tree-build) tree_build ;;
	start) start ;;
	stop) stop ;;
	run) shift; run "$@" ;;
	conf) conf ;;
	psql) shift; exec psql -U postgres -d "$DB" -X "$@" ;;
	env)
		echo "export PGHOST=$SOCK PGPORT=$PORT PGUSER=postgres SIFT_ROOT=$ROOT"
		sanitizer_env
		[[ -z ${ASAN_OPTIONS:-} ]] || echo "export SIFT_SANITIZER='LD_PRELOAD=$LD_PRELOAD ASAN_OPTIONS=$ASAN_OPTIONS LSAN_OPTIONS=$LSAN_OPTIONS UBSAN_OPTIONS=$UBSAN_OPTIONS'"
		;;
	regress) shift; regress "$@" ;;
	fresh)
		shift
		# at most SIFT_FRESH_RUNS (default 1, at most 4) fresh runs on a host (every statement is a connection), and never inside one (the shim stands first in PATH of the pg_regress subshell only)
		[[ -z ${FRESH_PSQL:-}${FRESH_ACTIVE:-} ]] || { echo "pgtest: fresh runs do not nest" >&2; exit 1; }
		slot=0 got=
		for ((slot = 0; slot < ${SIFT_FRESH_RUNS:-1} && slot < 4; slot++)); do
			exec 9>"${XDG_RUNTIME_DIR:-/tmp}/sift-fresh.$slot.lock"
			if flock -n 9; then got=1; break; fi
		done
		[[ -n $got ]] || { echo "pgtest: ${SIFT_FRESH_RUNS:-1} fresh run(s) are at work (SIFT_FRESH_RUNS, at most 4)" >&2; exit 1; }
		# one run: SIFT_FRESH_RUNS counts runs, and each batch of a parallel one would be another
		SIFT_REGRESS_JOBS=${SIFT_REGRESS_JOBS:-1} SIFT_FRESH=1 regress "$@" ;;
	leftovers) shift; leftovers "$@" ;;
	reset-auto-conf) reset_auto_conf "$2" ;;
	initdb-template) initdb_template "$2" ;;
	new-data) new_data "$2" "${3:-}" ;;
	tap) shift; tap "$@" ;;
	tap-slot) tap_slot "$2" "$3" ;;
	ready) ready ;;
	clean) clean ;;
	destroy) stop && rm -rf "$TMP" ;;
	clean-build) clean_build ;;
	sanitizer-report) leak_scan "$SANDIR" ;;
	*) sed -n "2,38p" "$0"; exit 1 ;;
esac

# The shared part of the pg_upgrade tests (pg_upgrade.sh, col_track_revouch.sh), sourced after common.bash: psql helpers, the server of a PG_CONFIG copied to its own
# absolute paths with pg_sift next to it (overlay), the build of pg_sift for another major (build_old: REPO, TAPDIR, OLD_REF), and the cluster both sides start from.
q() { local n=$1 db=$2; shift 2; PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(dir "$n")/sock" -p "$(port "$n")" -U postgres -d "$db" "${@/#/--command=}"; }
# qs NODE DB: the script on stdin, one statement at a time (CREATE TABLESPACE cannot share a transaction)
qs() { PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(dir "$1")/sock" -p "$(port "$1")" -U postgres -d "$2" -f -; }
quiet() { "$@" >/dev/null; }
# publish TMP DEST: TMP renamed to DEST unless another lane published DEST first (rename(2) keeps a populated DEST; BSD mv has no -T)
publish() { perl -e 'rename $ARGV[0], $ARGV[1] or exit 1' "$1" "$2" || rm -rf "$1"; }
PG_BINS="postgres initdb pg_ctl pg_upgrade vacuumdb pg_resetwal pg_controldata pg_dump pg_dumpall pg_restore pg_checksums pg_config psql"

# overlay PG_CONFIG DEST ROOT: the server of PG_CONFIG at its absolute paths under DEST, pg_sift of the install ROOT in it
overlay() {
	local bin lib share f
	bin=$("$1" --bindir); lib=$("$1" --pkglibdir); share=$("$1" --sharedir)
	mkdir -p "$2$bin" "$2$lib" "$2$share/extension"
	for f in $PG_BINS; do cp "$bin/$f" "$2$bin/"; done
	for f in "$lib"/*; do ln -s "$f" "$2$lib/"; done
	for f in "$share"/*; do [[ $f == */extension ]] || ln -s "$f" "$2$share/"; done
	for f in "$share"/extension/*; do ln -s "$f" "$2$share/extension/"; done
	[[ -f $3$lib/pg_sift$DLSUFFIX ]] || return 0   # PostgreSQL 17 has no staged root: sift is in the server's own directories
	rm -f "$2$lib/pg_sift$DLSUFFIX" "$2$share"/extension/pg_sift*
	cp "$3$lib/pg_sift$DLSUFFIX" "$2$lib/"
	cp "$3$share"/extension/pg_sift* "$2$share/extension/"
}

# build_old PG_CONFIG ROOT: pg_sift for another major, built in a copy of this tree (the tree under test keeps its objects); OLD_MAJOR names that major.
# The copy of this tree is the testing library like the staged one (the SQL of the test sets sift.test_* settings on both sides); a release is the release library.
# Returns 77 after the SKIP line when the compile of a tagged release (OLD_REF) fails: a release cannot follow a newer major; any other failure is 1
build_old() (
	local src=$TAPDIR/old-src testing=1 cache= tmp rev abi pkglib pg_bin dlsuf
	[[ -z $OLD_REF ]] || testing=
	if [[ -z $OLD_REF && -n ${SIFT_PREBUILT_OLD_ROOT:-} && -f $SIFT_PREBUILT_OLD_ROOT/.flavor ]]; then
		mkdir -p "$2" && cp -a "$SIFT_PREBUILT_OLD_ROOT/." "$2/"
		return
	fi
	# shellcheck source=scripts/compat/old-cache.sh
	source "$REPO/scripts/compat/old-cache.sh"
	sift_lto_sanitize_env "$1"
	local build_inputs=() line
	if [[ -z $OLD_REF ]]; then
		while IFS= read -r line; do
			[[ -z $line ]] || build_inputs+=("$line")
		done < <(make -s -C "$REPO" build-inputs)
	fi
	if [[ -n $OLD_REF ]] || [[ -z $(git -C "$REPO" status --porcelain -- '*.control' ${build_inputs[@]+"${build_inputs[@]}"}) ]]; then
		rev=$(git -C "$REPO" rev-parse "${OLD_REF:-HEAD}^{commit}") || return 1
		abi=$(SIFT_TESTING="$testing" SIFT_FAST_DEBUG=1 sift_old_abi_key "$REPO" "$1") || return 1
		cache=${SIFT_OLD_BUILD_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/sift/upgrade}/$rev-pg$OLD_MAJOR-$abi-$([[ -n $testing ]] && echo testing || echo release)
		mkdir -p "${cache%/*}" || return 1
		exec 9>"$cache.lock"
		perl -e 'flock(STDIN, 2) or die "lock: $!"' <&9 || return 1
		[[ ! -d $cache ]] || { mkdir -p "$2" && cp -a "$cache/." "$2/"; return; }
	fi
	mkdir -p "$src"
	if [[ -n $OLD_REF || -n $cache ]]; then git -C "$REPO" archive "${OLD_REF:-HEAD}" | tar -x -C "$src"
	else tar -C "$REPO" --exclude=.git --exclude='*.o' --exclude='*.d' --exclude='*.so' --exclude='*.dylib' --exclude='*.bc' --exclude=.build-flavor --exclude=bench/out -cf - . | tar -x -C "$src"; fi
	(
		unset SIFT_BUILD_DIR SIFT_BUILD_ROOT
		export CCACHE_BASEDIR=$src CCACHE_NOHASHDIR=1
		source "$REPO/scripts/build/ccache-env.sh"
		sift_make 4 "$REPO" -C "$src" USE_PGXS=1 PG_CONFIG="$1" SIFT_TESTING="$testing" SIFT_FAST_DEBUG=1
	) >"$TAPDIR/old-build.log" 2>&1 || {
		[[ -n $OLD_REF ]] || return 1
		echo "1..0 # SKIP the release $OLD_REF cannot be built for PostgreSQL $OLD_MAJOR"; return 77
	}
	nice -n 10 env -u SIFT_BUILD_DIR -u SIFT_BUILD_ROOT CCACHE_BASEDIR="$src" CCACHE_NOHASHDIR=1 make -C "$src" USE_PGXS=1 PG_CONFIG="$1" SIFT_TESTING="$testing" SIFT_FAST_DEBUG=1 DESTDIR="$2" install >>"$TAPDIR/old-build.log" 2>&1 || return 1
	dlsuf=${DLSUFFIX:-.so}; [[ $(uname -s) != Darwin ]] || dlsuf=${DLSUFFIX:-.dylib}
	pkglib=$("$1" --pkglibdir) || return 1
	pg_bin=$("$1" --bindir) || return 1
	sift_check_loadable "$REPO" "$2$pkglib/pg_sift$dlsuf" "$pg_bin/postgres" >>"$TAPDIR/old-build.log" 2>&1 || return 1
	if [[ -n $cache ]]; then
		tmp=$(mktemp -d "${cache%/*}/.tmp.XXXXXX") || return 1
		trap 'rm -rf "$tmp"' EXIT
		cp -a "$2/." "$tmp/" && mv "$tmp" "$cache"
	fi
)

# checksum_template BINDIR: the data directory initdb of BINDIR makes, with data checksums: made once for the binaries of BINDIR under $SIFT_TMP/initdb-k, copied from then on
checksum_template() {
	local t=$SIFT_TMP/initdb-k/$(cat "$1/initdb" "$1/postgres" | cksum | cut -d' ' -f1) tmp
	[[ -d $t ]] && { echo "$t"; return; }
	mkdir -p "${t%/*}" && tmp=$(mktemp -d "$t.XXXXXX") || return 1
	"$1/initdb" -k --no-sync -D "$tmp" -A trust -U postgres -E UTF8 --no-locale --no-instructions --wal-segsize=1 >"$TAPDIR/initdb-k.log" 2>&1 || { rm -rf "$tmp"; return 1; }
	publish "$tmp" "$t"
	echo "$t"
}

# initdb_node NAME OFFSET BINDIR: the cluster every test starts from, with data checksums on both sides
initdb_node() {
	local d t
	d=$(dir "$1")
	mkdir -p "$d/sock"
	echo "$2" >"$d/offset"
	t=$(checksum_template "$3") && cp -a "$t" "$d/data" || bail "initdb $1 failed"
	node_conf "$1" "port = $(port "$1")
listen_addresses = ''
unix_socket_directories = '$d/sock'
fsync = off
shared_buffers = 32MB
max_connections = 30"
}

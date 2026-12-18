#!/usr/bin/env bash
# A parallel worker loads pg_sift from its file again: when the file is replaced under a running server (a package upgrade without a restart), the worker of a session that
# holds the previous build runs another build, whose shared structs need not match the ones its leader laid out. The worker must stop with an ERROR that says to restart the
# server, before it reads that state, and the server must not crash and restart. The replacement is the same library with another build identity, renamed over the old file
# the way a package manager installs one.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

((PG_MAJOR >= 18)) || { echo '1..0 # SKIP PostgreSQL 17 has no dynamic_library_path search for $libdir/pg_sift'; exit 0; }
plan 6
D=$(dir a)
LIB="$TAPDIR/mixed-build-lib"
rm -rf "$LIB"
mkdir -p "$LIB"
cp "$PKGLIBDIR/pg_sift$DLSUFFIX" "$LIB/pg_sift$DLSUFFIX"
node_init a 41 "autovacuum = off
dynamic_library_path = '$LIB:$PKGLIBDIR:\$libdir'
max_parallel_workers = 4
max_parallel_workers_per_gather = 2
max_parallel_maintenance_workers = 2"
node_start a || bail "start failed"
pid=$(head -1 "$D/data/postmaster.pid")
sql a "CREATE EXTENSION pg_sift" "CREATE TABLE h (id int, v int)" "INSERT INTO h SELECT g, g % 7 FROM generate_series(1, 20000) g" \
	"CREATE TABLE c (id int, v int)" "INSERT INTO c SELECT g, g % 7 FROM generate_series(1, 20000) g" "ALTER TABLE c SET (parallel_workers = 2)" \
	"ANALYZE h" "ANALYZE c" >/dev/null || bail "setup failed"
PAR=("SET debug_parallel_query = on" "SET parallel_setup_cost = 0" "SET min_parallel_table_scan_size = 0")
id=$(sql a "LOAD 'pg_sift'" "SHOW sift.session_build")
check "the library holds the build identity its sessions report once" test "$(strings -a "$LIB/pg_sift$DLSUFFIX" | grep -cx "$id")" == 1
other=$(tr '0-9a-f' '1-9a-f0' <<<"$id")
perl -pe "s/$id/$other/g" "$LIB/pg_sift$DLSUFFIX" >"$LIB/next$DLSUFFIX" && chmod 755 "$LIB/next$DLSUFFIX"

# swap SQL...: one session that loads the current build, then finds the file replaced by the other build, then runs SQL...
swap() {
	cp "$LIB/pg_sift$DLSUFFIX" "$LIB/current$DLSUFFIX"
	sql a "SELECT sift.version() IS NOT NULL" "\\! mv '$LIB/next$DLSUFFIX' '$LIB/pg_sift$DLSUFFIX'" "${PAR[@]}" "$@" 2>&1
	mv "$LIB/pg_sift$DLSUFFIX" "$LIB/next$DLSUFFIX"
	mv "$LIB/current$DLSUFFIX" "$LIB/pg_sift$DLSUFFIX"
}
MSG='differs from build .* of the process that started it'
out=$(swap "SELECT count(*) FROM h WHERE v = 3")
check "a parallel query whose worker loads another build fails with an ERROR naming both builds" test "$(grep -c "ERROR: .*$MSG" <<<"$out")" == 1
check "the ERROR says to restart the server" test "$(grep -c 'HINT:  Restart PostgreSQL after installing or upgrading pg_sift' <<<"$out")" == 1
out=$(swap "CREATE INDEX c_idx ON c USING sift_col (id, v)")
check "a parallel index build whose worker loads another build fails with that ERROR" test "$(grep -c "ERROR: .*$MSG" <<<"$out")" == 1
out=$(sql a "SELECT count(*) FROM h WHERE v = 3" 2>&1; sql a "${PAR[@]}" "SELECT count(*) FROM h WHERE v = 3" 2>&1)
check "a new session reads, serial and parallel" test "$out" == $'2857\n2857'
check "the server did not restart" test "$(head -1 "$D/data/postmaster.pid")" == "$pid" -a "$(grep -c 'terminated by signal\|all server processes terminated' "$D/postgres.log")" == 0
rm -rf "$LIB"
finish

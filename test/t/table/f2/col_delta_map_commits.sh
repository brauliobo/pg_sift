#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# An UPDATE of every row reads each old row with the latest snapshot, over the column delta map of its partition (table/f2/col_delta/scan.c). Transactions of other sessions that
# end meanwhile cannot change a settled map: the update keeps it, and reads the shared buffers it reads without them, instead of reading the chain again at every commit while
# the executor still holds the old map (twice the memory of the map, the RSS slope of write_f2_update_all in the viability gate when the other lanes commit).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 2
node_init cm 0 "autovacuum = off
sift.async_maintenance = off
sift.backend_cache_kb = '1MB'
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start cm || bail "start failed"
sql cm "CREATE EXTENSION pg_sift_test CASCADE" "CREATE EXTENSION dblink" "CREATE TABLE side (x int)" \
	"CREATE FUNCTION hits(q text) RETURNS bigint LANGUAGE plpgsql AS \$\$
	DECLARE j json;
	BEGIN
		EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
		RETURN (j->0->'Plan'->>'Shared Hit Blocks')::bigint;
	END \$\$" >/dev/null || bail "setup failed"

COMMITS=64
# update_hits WHERE: the shared buffers an UPDATE of every row of a fresh table reads
update_hits() {
	sql cm "DROP TABLE IF EXISTS t" "CREATE TABLE t USING sift_table AS SELECT g AS id, repeat('p', 200) || g AS payload, 0 AS n FROM generate_series(1, $((COMMITS * 512))) g" \
		"SELECT dblink_connect('side', '$(conninfo cm)')" "SELECT hits(\$q\$UPDATE t SET n = n + 1, payload = payload || 'u' $1\$q\$)" "SELECT dblink_disconnect('side')" | sed -n 2p
}
plain=$(update_hits "") || bail "the update failed"
commits=$(update_hits "WHERE id % 512 <> 0 OR dblink_exec('side', 'INSERT INTO side VALUES (1)') IS NOT NULL") || bail "the update with commits failed"
out="the update reads $plain shared buffers, $commits while another session commits $COMMITS times"
diag "$out"
check "another session committed during the update" test "$(sql cm "SELECT count(*) FROM side")" -eq "$COMMITS"
check "commits of other sessions do not make the update read the column delta chain again" test "$commits" -le $((plain + COMMITS))
finish

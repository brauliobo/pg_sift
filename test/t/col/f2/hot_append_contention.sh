#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Writers of a hot partition append to their own shards without meeting on one page: WRITERS sessions that insert one row at a time into the hot directory of a sift_col index log
# records of the index that each name only the pages of their shard, so no block is in more than half of them (a directory page written by every append would be in all), and the index
# answers every committed row. The rate of the writers and the sessions that wait for a buffer lock are reported (diag) to compare builds: SIFT_HOT_APPEND_SECS and SIFT_HOT_APPEND_WRITERS.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP needs Format 2 and pg_sift_test'
	exit 0
fi

plan 3
SECS=$(knob SIFT_HOT_APPEND_SECS 3 2)
WRITERS=$(knob SIFT_HOT_APPEND_WRITERS 8 4)
node_init ha 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
max_connections = 40"
node_start ha || bail "start failed"
D=$(dir ha)
sql ha "CREATE EXTENSION pg_sift_test CASCADE" "CREATE EXTENSION pg_walinspect" \
	"CREATE TABLE hc (id bigserial, v int) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX hc_idx ON hc USING sift_col (id, v)" "INSERT INTO hc (v) VALUES (0)" >/dev/null || bail "setup failed"
check "the index has a hot directory" test "$(sql ha "SELECT sift._test_f2_l0_hot_promote('hc_idx', true)")" = t

echo "INSERT INTO hc (v) VALUES (1);" >"$D/ins.sql"
lsn0=$(sql ha "SELECT pg_current_wal_insert_lsn()")
pgbench_bg ha "$WRITERS" "$SECS" -f "$D/ins.sql"
samples=0 waiting=0
while kill -0 "$PGBENCH_PID" 2>/dev/null; do
	w=$(sql ha "SELECT count(*) FROM pg_stat_activity WHERE wait_event = 'BufferContent' AND query LIKE 'INSERT INTO hc%'" 2>/dev/null) || continue
	samples=$((samples + 1)) waiting=$((waiting + w))
done
wait "$PGBENCH_PID"
lsn1=$(sql ha "SELECT pg_current_wal_insert_lsn()")
ROWS=$(awk '/transactions actually processed/{print $NF}' "$D/pgbench.log")
read -r records hottest <<<"$(sql ha "WITH r AS (SELECT DISTINCT start_lsn, relblocknumber FROM pg_get_wal_block_info('$lsn0', '$lsn1')
	WHERE relfilenode = pg_relation_filenode('hc_idx') AND relforknumber = 0)
	SELECT (SELECT count(DISTINCT start_lsn) FROM r) || ' ' || (SELECT coalesce(max(c), 0) FROM (SELECT count(*) c FROM r GROUP BY relblocknumber) x)")"
diag "$WRITERS writers, $SECS s: $ROWS rows, $(grep -E '^tps' "$D/pgbench.log" | awk '{print $3}') tps; $records index records, the hottest block in $hottest;" \
	"$(awk -v w="$waiting" -v s="$samples" 'BEGIN { printf "%.2f", s ? w / s : 0 }') writers waiting for a buffer lock on average ($samples samples)"
check "no block is in more than half of the $records index records of the writers ($hottest)" test "$records" -gt 0 -a "$((2 * hottest))" -le "$records"
THROUGH=("SET enable_seqscan = off" "SET enable_indexscan = off" "SET sift.enable_agg = off")
plan_through=$(sql ha "${THROUGH[@]}" "EXPLAIN (COSTS OFF) SELECT count(*) FROM hc WHERE id > 0")
check "the index answers every committed row ($ROWS)" test "$plan_through" != "${plan_through/Bitmap Index Scan on hc_idx/}" -a \
	"$(sql ha "${THROUGH[@]}" "SELECT count(*) - 1 FROM hc WHERE id > 0")" = "$ROWS" -a "$(sql ha "SELECT count(*) - 1 FROM hc")" = "$ROWS"
finish

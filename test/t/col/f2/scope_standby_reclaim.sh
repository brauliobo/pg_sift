#!/usr/bin/env bash
# Production-readiness TAP regression test covering:
#   1. Streaming hot-standby replay of Format 2.0 scoped summaries (with DUAL_EXCL on excl_col IS NULL),
#      pair-journal edits, L0 slab live overlay, and compaction: Sift Scope Summary fires on standby with
#      bit-exact parity vs primary (SeqScan + Sift Scope Summary) and zero WAL-entry errors. Repeated reads of a standby with pending
#      deletes and dirty delete vectors answer from the exclusion and delete-vector caches of their session, as on the primary.
#   2. Space reclamation under active REPEATABLE READ readers on primary: both a sift_table and a scoped
#      sift_col index preserve exact REPEATABLE READ snapshots across 70% deletes + VACUUM + maintain/merge,
#      then reclaim retired extents (shrinking pg_relation_size) once the reader commits, with 0 sift.check problems.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 23
p=ssr_primary
s=ssr_standby

node_init "$p" 4 "wal_level = replica
max_wal_senders = 4
wal_keep_size = 256MB
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start "$p" || bail "primary start failed"
DP=$(dir "$p")

sql "$p" "CREATE EXTENSION pg_sift" \
	"CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO entity_groups SELECT e, 1 + ((e - 1) % 10) FROM generate_series(1, 200) e UNION SELECT e, 1 + (e % 10) FROM generate_series(1, 200) e WHERE e % 5 = 0" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, excl_col timestamptz, dims text NOT NULL, metrics int NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, 1 + ((i - 1) % 200), timestamptz '2025-01-01 00:00:00+00' + (i % 90) * interval '1 day', CASE WHEN i % 20 = 0 THEN timestamptz '2025-05-01 00:00:00+00' ELSE NULL END, 'd_' || (i % 12), (i % 500) + 1 FROM generate_series(1, 12000) i" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, excl_col, dims, metrics) WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid')" \
	"VACUUM ANALYZE facts, entity_groups" >/dev/null || bail "primary setup failed"

node_clone "$p" "$s" 5 "hot_standby_feedback = on"
node_start "$s" || bail "standby start failed"
check "standby catches up after initial scoped summary build" catchup "$p" "$s"

Q_LIVE="SELECT count(*) AS n, coalesce(sum(f.metrics), 0) AS s FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL"
Q_ALL="SELECT count(*) AS n, coalesce(sum(f.metrics), 0) AS s FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1"
Q_LIVE_2="SELECT count(*) AS n, coalesce(sum(f.metrics), 0) AS s FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 2 AND f.excl_col IS NULL"
Q_ALL_2="SELECT count(*) AS n, coalesce(sum(f.metrics), 0) AS s FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 2"
Q_MONTH_LIVE="SELECT date_trunc('month', f.event_date) AS mo, count(*) AS n, coalesce(sum(f.metrics), 0) AS s FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1"
Q_MONTH_ALL="SELECT date_trunc('month', f.event_date) AS mo, count(*) AS n, coalesce(sum(f.metrics), 0) AS s FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1 ORDER BY 1"

run_scope_plan_ok() {
	local node=$1 q=$2
	sql "$node" "SET TimeZone = 'UTC'; SET max_parallel_workers_per_gather = 0; SET jit = off; SET sift.enable_agg = on;" \
		"DO \$\$ DECLARE j jsonb; BEGIN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || \$q\$${q}\$q\$ INTO j; IF NOT (jsonb_path_exists(j, '\$.**.\"Custom Plan Provider\" ? (@ == \"Sift Scope Summary\")') AND NOT jsonb_path_exists(j, '\$.**.\"Scope Fallback\"')) THEN RAISE EXCEPTION 'unexpected plan: %', j; END IF; END \$\$;"
}

run_scope_rows() {
	local node=$1 q=$2
	sql "$node" "SET TimeZone = 'UTC'; SET max_parallel_workers_per_gather = 0; SET jit = off; SET sift.enable_agg = on;" "$q"
}

run_seq_rows() {
	local node=$1 q=$2
	sql "$node" "SET TimeZone = 'UTC'; SET max_parallel_workers_per_gather = 0; SET jit = off; SET sift.enable_agg = off; SET sift.enable_col_scan = off; SET enable_indexscan = off; SET enable_bitmapscan = off; SET enable_indexonlyscan = off;" "$q"
}

check_standby_stage() {
	local stage=$1
	local plan_ok=1 parity_ok=1
	local q sp pp seq
	for q in "$Q_LIVE" "$Q_ALL" "$Q_LIVE_2" "$Q_ALL_2" "$Q_MONTH_LIVE" "$Q_MONTH_ALL"; do
		if ! out=$(run_scope_plan_ok "$s" "$q" 2>&1); then
			plan_ok=0
			diag "$stage standby plan failed for [$q]: $out"
		fi
		sp=$(run_scope_rows "$s" "$q" 2>&1)
		pp=$(run_scope_rows "$p" "$q" 2>&1)
		seq=$(run_seq_rows "$p" "$q" 2>&1)
		if [[ $sp != "$pp" || $sp != "$seq" ]]; then
			parity_ok=0
			diag "$stage mismatch for [$q]: standby=[$sp] primary=[$pp] seq=[$seq]"
		fi
	done
	check "$stage: Sift Scope Summary fires on hot standby without fallback" test "$plan_ok" -eq 1
	check "$stage: hot standby matches primary Sift Scope Summary and SeqScan (excl_col IS NULL and unfiltered)" test "$parity_ok" -eq 1
}

# ============================================================================
# Part 1: Streaming Hot Standby of Format 2.0 Scoped Summaries
# ============================================================================
check_standby_stage "initial build"

# Pair-journal edits + L0 slab live overlay (inserts with live + excluded rows and deletes)
sql "$p" \
	"INSERT INTO entity_groups VALUES (201, 1), (202, 2)" \
	"DELETE FROM entity_groups WHERE entity_id = 10 AND group_id = 1" \
	"INSERT INTO facts SELECT 20000 + i, 1 + (i % 202), timestamptz '2025-04-01 00:00:00+00' + (i % 20) * interval '1 day', CASE WHEN i % 10 = 0 THEN timestamptz '2025-05-02 00:00:00+00' ELSE NULL END, 'd_new_' || (i % 4), 100 + (i % 50) FROM generate_series(1, 200) i" \
	"DELETE FROM facts WHERE id BETWEEN 1 AND 150" >/dev/null || bail "pair edit + overlay DML failed"
check "standby catches up after pair-journal edits and L0 slab live overlay" catchup "$p" "$s"
check_standby_stage "pair edits + L0 slab live overlay"

# Compaction on primary (VACUUM + maintain + merge) replayed to standby
sql "$p" \
	"VACUUM facts" \
	"SELECT sift.maintain('facts_col')" \
	"SELECT sift.merge('facts_col', force => true)" >/dev/null || bail "primary compaction failed"
check "standby catches up after primary compaction" catchup "$p" "$s"
check_standby_stage "post-compaction"

Q_ALL_3="SELECT count(*) AS n, coalesce(sum(f.metrics), 0) AS s FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3"
Q_LIVE_3="$Q_ALL_3 AND f.excl_col IS NULL"

# The blocks of two reads of q in one session of node: the second one answers from the caches of the first
twice_blocks() {
	local node=$1 q=$2
	sql "$node" "SET max_parallel_workers_per_gather = 0; SET jit = off; SET sift.enable_agg = on;" \
		"DO \$\$ DECLARE j jsonb; b bigint[]; BEGIN FOR i IN 1..2 LOOP EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || \$q\$${q}\$q\$ INTO j; b := b || ((j->0->'Plan'->>'Shared Hit Blocks')::bigint + (j->0->'Plan'->>'Shared Read Blocks')::bigint); END LOOP; RAISE WARNING 'blocks % %', b[1], b[2]; END \$\$;" 2>&1 |
		sed -n 's/.*blocks \([0-9]*\) \([0-9]*\).*/\1 \2/p'
}

check_standby_cache() {
	local stage=$1 q sb pb parity_ok=1 cache_ok=1
	for q in "$Q_ALL_3" "$Q_LIVE_3"; do
		if [[ $(run_scope_rows "$s" "$q" 2>&1) != "$(run_seq_rows "$p" "$q" 2>&1)" ]]; then
			parity_ok=0
			diag "$stage mismatch for [$q]"
		fi
		read -r -a sb <<<"$(twice_blocks "$s" "$q")"
		read -r -a pb <<<"$(twice_blocks "$p" "$q")"
		diag "$stage blocks of two reads: standby ${sb[*]}, primary ${pb[*]}"
		if ((${#sb[@]} != 2 || ${#pb[@]} != 2)) || ((sb[0] - sb[1] < pb[0] - pb[1])); then
			cache_ok=0
		fi
	done
	check "$stage: hot standby matches the primary SeqScan" test "$parity_ok" -eq 1
	check "$stage: a second standby read saves as many blocks from the caches of the first as on the primary" test "$cache_ok" -eq 1
}

sql "$p" "DELETE FROM facts WHERE id % 53 = 0 AND id > 150" >/dev/null || bail "pending deletes failed"
check "standby catches up after pending deletes" catchup "$p" "$s"
check_standby_cache "pending deletes"
sql "$p" "VACUUM facts" >/dev/null || bail "VACUUM into delete vectors failed"
check "standby catches up after the deletes move into delete vectors" catchup "$p" "$s"
check_standby_cache "dirty delete vectors"

wal_errs=$(grep -c 'cannot make new WAL entries' "$(dir "$s")/postgres.log" || true)
check "zero WAL-entry errors in standby log after scoped summary replay (got $wal_errs)" test "$wal_errs" -eq 0

# Stop standby and drop its replication slot before Part 2 so primary tail-rehome/shrink is not deferred
node_stop "$s"
wait_for "test \"\$(sql '$p' 'SELECT count(*) FROM pg_stat_replication')\" -eq 0" 30 || bail "standby walsender did not exit"
sql "$p" "SELECT pg_drop_replication_slot('$s')" >/dev/null || bail "failed to drop standby replication slot"

# ============================================================================
# Part 2: Space Reclamation Under Active REPEATABLE READ Readers
# ============================================================================
sql "$p" \
	"CREATE TABLE facts_tbl (id int NOT NULL, entity_id int NOT NULL, event_date timestamptz NOT NULL, dims text NOT NULL, metrics int NOT NULL) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts_tbl SELECT i, 1 + ((i - 1) % 200), timestamptz '2025-01-01 00:00:00+00' + (i % 60) * interval '1 day', md5(i::text) || md5((i * 7)::text) || md5((i * 13)::text), (i % 500) + 1 FROM generate_series(1, 40000) i" \
	"VACUUM facts_tbl" \
	"SELECT sift.table_maintain('facts_tbl')" \
	"CREATE TABLE facts_reclaim (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, dims text NOT NULL, metrics int NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts_reclaim SELECT i, 1 + ((i - 1) % 200), timestamptz '2025-01-01 00:00:00+00' + (i % 60) * interval '1 day', md5(i::text) || md5((i * 7)::text) || md5((i * 13)::text), (i % 500) + 1 FROM generate_series(1, 40000) i" \
	"CREATE INDEX facts_reclaim_col ON facts_reclaim USING sift_col (id, entity_id, event_date, dims, metrics) WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid')" \
	"VACUUM ANALYZE facts_reclaim" >/dev/null || bail "reclaim fixture setup failed"

tbl_init=$(sql "$p" "SELECT pg_relation_size('facts_tbl')")
col_init=$(sql "$p" "SELECT pg_relation_size('facts_reclaim_col')")

# Session A opens REPEATABLE READ and captures baseline snapshot totals
sess_open "$p" reader_a
sess_say reader_a "SET max_parallel_workers_per_gather = 0; SET jit = off;" \
	"BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;" \
	"SELECT 'TBL1:' || count(*) || '|' || sum(metrics) FROM facts_tbl;" \
	"SET LOCAL sift.enable_agg = on; SET LOCAL sift.agg_force = on;" \
	"SELECT 'COL1:' || count(*) || '|' || sum(f.metrics) FROM facts_reclaim f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1;" \
	"SELECT 'snap_a_1_done';"
wait_for "grep -qx snap_a_1_done '$DP/reader_a.out'" 30 || bail "reader_a first snapshot read failed: $(cat "$DP/reader_a.out")"

# Session B deletes 70% of rows and compacts while Session A holds its REPEATABLE READ snapshot
sql "$p" \
	"DELETE FROM facts_tbl WHERE id % 10 < 7" \
	"DELETE FROM facts_reclaim WHERE id % 10 < 7" \
	"VACUUM facts_tbl" \
	"SELECT sift.table_maintain('facts_tbl')" \
	"VACUUM facts_reclaim" \
	"SELECT sift.maintain('facts_reclaim_col')" \
	"SELECT sift.merge('facts_reclaim_col', force => true)" >/dev/null || bail "session B delete + compact failed"

tbl_peak=$(sql "$p" "SELECT pg_relation_size('facts_tbl')")
col_peak=$(sql "$p" "SELECT pg_relation_size('facts_reclaim_col')")
(( tbl_peak = tbl_peak > tbl_init ? tbl_peak : tbl_init ))
(( col_peak = col_peak > col_init ? col_peak : col_init ))

# Session A re-reads its old REPEATABLE READ snapshot (must match byte-for-byte with 0 errors)
sess_say reader_a \
	"SELECT 'TBL2:' || count(*) || '|' || sum(metrics) FROM facts_tbl;" \
	"SELECT 'COL2:' || count(*) || '|' || sum(f.metrics) FROM facts_reclaim f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1;" \
	"SELECT 'snap_a_2_done';"
wait_for "grep -qx snap_a_2_done '$DP/reader_a.out'" 30 || bail "reader_a second snapshot read failed: $(cat "$DP/reader_a.out")"

sess_say reader_a "COMMIT; SELECT 'snap_a_committed';"
wait_for "grep -qx snap_a_committed '$DP/reader_a.out'" 30 || bail "reader_a commit failed"
sess_close reader_a

tbl1=$(sed -n 's/^TBL1://p' "$DP/reader_a.out" | tail -n 1)
tbl2=$(sed -n 's/^TBL2://p' "$DP/reader_a.out" | tail -n 1)
col1=$(sed -n 's/^COL1://p' "$DP/reader_a.out" | tail -n 1)
col2=$(sed -n 's/^COL2://p' "$DP/reader_a.out" | tail -n 1)
err_a=$(grep -c 'ERROR:' "$DP/reader_a.out" || true)

check "Session A experienced zero errors under concurrent 70% delete + compaction" test "$err_a" -eq 0
check "Session A REPEATABLE READ sift_table snapshot preserved identically ($tbl1 == $tbl2)" test -n "$tbl1" -a "$tbl1" = "$tbl2"
check "Session A REPEATABLE READ scoped sift_col snapshot preserved identically ($col1 == $col2)" test -n "$col1" -a "$col1" = "$col2"

# Session B runs follow-up VACUUM + maintain/merge after Session A commits to reclaim retired extents
for _ in 1 2; do
	sql "$p" \
		"VACUUM facts_tbl" \
		"SELECT sift.table_maintain('facts_tbl')" \
		"VACUUM facts_reclaim" \
		"SELECT sift.maintain('facts_reclaim_col')" \
		"SELECT sift.merge('facts_reclaim_col', force => true)" >/dev/null || bail "follow-up reclaim failed"
done

tbl_after=$(sql "$p" "SELECT pg_relation_size('facts_tbl')")
col_after=$(sql "$p" "SELECT pg_relation_size('facts_reclaim_col')")
diag "reclaim sizes: sift_table init=$tbl_init peak=$tbl_peak after=$tbl_after; sift_col init=$col_init peak=$col_peak after=$col_after"

check "sift_table pg_relation_size shrunk significantly after reader commit ($tbl_after < $tbl_peak * 70%)" \
	test "$tbl_after" -lt $((tbl_peak * 70 / 100))
check "scoped sift_col pg_relation_size shrunk significantly after reader commit ($col_after < $col_peak * 70%)" \
	test "$col_after" -lt $((col_peak * 70 / 100))
check "sift.check('facts_tbl', true) reports 0 problems after reclaim" \
	test "$(sql "$p" "SELECT count(*) FROM sift.check('facts_tbl', true)")" -eq 0
check "sift.check('facts_reclaim_col', true) reports 0 problems after reclaim" \
	test "$(sql "$p" "SELECT count(*) FROM sift.check('facts_reclaim_col', true)")" -eq 0

finish

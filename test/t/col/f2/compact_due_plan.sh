#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# A flush queues a compact_l1 job exactly when that job, run next, changes the parts of the partition.
plan 7
p=due
node_init "$p" 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.max_maint_workers = 1
sift.test_limits = 'f2_granule_rows=64'"
node_start "$p" || bail "start failed"

sql "$p" 'CREATE EXTENSION pg_sift_test CASCADE' 'CREATE TABLE events (id int NOT NULL, v int NOT NULL)' \
	'INSERT INTO events SELECT i, i % 17 FROM generate_series(1, 256) g(i)' \
	"CREATE INDEX events_col ON events USING sift_col (id, v) WITH (key_order = 'id')" \
	'CREATE TABLE days (day date NOT NULL, id int NOT NULL, v int NOT NULL)' \
	"INSERT INTO days SELECT DATE '2025-01-01', i, i % 17 FROM generate_series(1, 256) g(i)" \
	"CREATE INDEX days_col ON days USING sift_col (day, id, v) WITH (key_order = 'day, id', time_slice = '1 day')" >/dev/null || bail "setup failed"
sess_open "$p" worker
sess_say worker 'SELECT sift._test_maint_workers_hold(1) = 1;'
wait_for 'grep -qx t "$(dir "$p")/worker.out"' 15 || bail "maintenance slot was not held"

gens() { sql "$p" "SELECT string_agg(part_gen::text, ',' ORDER BY part_gen) FROM sift.parts('$1')"; }
queue() { sql "$p" "SELECT (count(*) > 0)::int FROM sift_internal.maint_queue() WHERE relation = '$1'::regclass AND job = 'compact_l1'"; }
drained() { sql "$p" "SELECT sift.maintain('$1') IS NOT NULL" >/dev/null && [[ $(queue "$1") == 0 ]]; }

# name, index, limits of the flush and the job, rows to insert, expected: queued and changed (1) or neither (0)
flush_due() {
	local name=$1 idx=$2 limits=$3 rows=$4 want=$5 queued flushed changed
	sql "$p" "INSERT INTO ${idx%_col} $rows" >/dev/null || bail "$name: insert failed"
	queued=$(sql "$p" "SET sift.test_limits = 'f2_granule_rows=64$limits'" 'BEGIN' 'SET LOCAL sift.async_maintenance = on' \
		"SELECT sift._test_f2_slab_flush('$idx', 1, NULL)" 'COMMIT') && [[ $queued == t ]] || bail "$name: flush failed"
	queued=$(queue "$idx") && flushed=$(gens "$idx") || bail "$name: read the queue failed"
	sql "$p" "SET sift.test_limits = 'f2_granule_rows=64$limits'" "SELECT sift._test_f2_compact_step('$idx', 1, 1)" >/dev/null ||
		bail "$name: compact_l1 step failed"
	changed=0
	[[ $(gens "$idx") == "$flushed" ]] || changed=1
	check "$name: queued $queued, the job changed the parts: $changed" test "$queued|$changed" = "$want|$want"
	wait_for "drained $idx" 15 || bail "$name: the queue did not drain"
}

flush_due 'one L0 beside settled parts at the compact_l0_max limit' events_col ',compact_l0_max=1' 'SELECT i, i % 17 FROM generate_series(257, 320) g(i)' 1
flush_due 'one L0 beside settled parts' events_col '' 'SELECT i, i % 17 FROM generate_series(321, 384) g(i)' 0
day_rows() { echo "SELECT DATE '2025-01-01' + $1, i, i % 17 FROM generate_series($2, $3) g(i)"; }
flush_due 'a small L1 part of one day' days_col '' "$(day_rows 1 1 1024)" 0
flush_due 'small L1 parts of two days' days_col '' "$(day_rows 2 1 1024)" 0
flush_due 'a second small L1 part of one day' days_col '' "$(day_rows 2 2001 3024)" 1
flush_due 'one L1 part across two days' days_col '' "SELECT DATE '2025-01-04' + i % 2, i, i % 17 FROM generate_series(1, 1024) g(i)" 1

sess_close worker
out=$(sql "$p" "SELECT count(*) FROM sift.check('events_col', true)" "SELECT count(*) FROM sift.check('days_col', true)")
check "sift.check finds no problems" test "$out" = $'0\n0'
finish

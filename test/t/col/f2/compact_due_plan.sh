#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# A flush queues a compaction job exactly when that job, run next, changes the parts of the partition: compact_l1 for groups of level 0, compact_l2 for those above.
plan 11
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
queue() { sql "$p" "SELECT coalesce(string_agg(job, ',' ORDER BY job), '-') FROM sift_internal.maint_queue() WHERE relation = '$1'::regclass AND job IN ('compact_l1', 'compact_l2')"; }
drained() { sql "$p" "SELECT sift.maintain('$1') IS NOT NULL" >/dev/null && [[ $(queue "$1") == - ]]; }

# name, index, limits of the flush and the job, rows to insert, expected: the job queued (compact_l1, compact_l2), run at its tier, changed the parts, or none (-) and nothing changed
flush_due() {
	local name=$1 idx=$2 limits=$3 rows=$4 want=$5 queued flushed changed tier=1
	sql "$p" "INSERT INTO ${idx%_col} $rows" >/dev/null || bail "$name: insert failed"
	queued=$(sql "$p" "SET sift.test_limits = 'f2_granule_rows=64$limits'" 'BEGIN' 'SET LOCAL sift.async_maintenance = on' \
		"SELECT sift._test_f2_slab_flush('$idx', 1, NULL)" 'COMMIT') && [[ $queued == t ]] || bail "$name: flush failed"
	queued=$(queue "$idx") && flushed=$(gens "$idx") || bail "$name: read the queue failed"
	[[ $queued == compact_l2 ]] && tier=2
	sql "$p" "SET sift.test_limits = 'f2_granule_rows=64$limits'" "SELECT sift._test_f2_compact_step('$idx', 1, $tier)" >/dev/null ||
		bail "$name: compaction step failed"
	changed=0
	[[ $(gens "$idx") == "$flushed" ]] || changed=1
	check "$name: queued $queued, the job changed the parts: $changed" test "$queued|$changed" = "$want|$([[ $want == - ]] && echo 0 || echo 1)"
	wait_for "drained $idx" 15 || bail "$name: the queue did not drain"
}

flush_due 'one L0 beside settled parts at the compact_l0_max limit' events_col ',compact_l0_max=1' 'SELECT i, i % 17 FROM generate_series(257, 320) g(i)' compact_l1
flush_due 'one L0 beside settled parts' events_col '' 'SELECT i, i % 17 FROM generate_series(321, 384) g(i)' -
day_rows() { echo "SELECT DATE '2025-01-01' + $1, i, i % 17 FROM generate_series($2, $3) g(i)"; }
flush_due 'a small L1 part of one day' days_col '' "$(day_rows 1 1 1024)" -
# a6acc40089 promotes closed-epoch L1 parts to L2, so a second day closes the first day's L1 part.
flush_due 'small L1 parts of two days' days_col '' "$(day_rows 2 1 1024)" compact_l2
flush_due 'a second small L1 part of one day' days_col '' "$(day_rows 2 2001 3024)" compact_l2
flush_due 'one L1 part across two days' days_col '' "SELECT DATE '2025-01-04' + i % 2, i, i % 17 FROM generate_series(1, 1024) g(i)" compact_l2

stage_reads() {
	local mode=$1 tbl="spread_$1" round
	local cmds=("CREATE TABLE $tbl (id bigint NOT NULL, v int NOT NULL) USING sift_table"
		"CREATE INDEX ${tbl}_col ON $tbl USING sift_col (id, v) WITH (key_order = 'id', track_changes = 'off')"
		"SELECT sift._test_f2_split_many('${tbl}_col', 1, NULL, 63, 1024)" "SET sift.async_maintenance = $mode"
		'SELECT sift._test_stage_flushes(), sift._test_f2_partlist_reads()')
	for round in 0 1 2; do
		cmds+=("INSERT INTO $tbl SELECT part * 1024 + $round * 256 + i, i % 17
			FROM generate_series(0, 63) part CROSS JOIN generate_series(0, 255) i"
			'SELECT sift._test_stage_flushes(), sift._test_f2_partlist_reads()')
	done
	cmds+=("SELECT count(*), min(l0_parts), max(l0_parts) FROM sift._test_f2_partitions('${tbl}_col')")
	sql "$p" "${cmds[@]}"
}

off=$(stage_reads off) && on=$(stage_reads on) || bail "many-partition inserts failed"
mapfile -t off <<<"$off"
mapfile -t on <<<"$on"
check "the stage inserts leave three L0 parts in each of 64 partitions" test "${off[5]}|${on[5]}" = '64|3|3|64|3|3'
for round in 1 2 3; do
	IFS='|' read -r prev_flushes prev_reads <<<"${off[round]}"
	IFS='|' read -r flushes reads <<<"${off[round + 1]}"
	off_cost=$((reads - prev_reads))
	IFS='|' read -r prev_on_flushes prev_on_reads <<<"${on[round]}"
	IFS='|' read -r on_flushes on_reads <<<"${on[round + 1]}"
	on_cost=$((on_reads - prev_on_reads))
	want=65
	if ((round == 1)); then want=0; fi
	flush_count=$((on_flushes - prev_on_flushes))
	check "round $round: $flush_count stage flushes read $on_cost part lists with scheduling ($off_cost without)" test \
		"$((flushes - prev_flushes))|$flush_count|$((on_cost - off_cost))" = "2|2|$want"
done

sess_close worker
out=$(sql "$p" "SELECT count(*) FROM sift.check('events_col', true)" "SELECT count(*) FROM sift.check('days_col', true)")
check "sift.check finds no problems" test "$out" = $'0\n0'
finish

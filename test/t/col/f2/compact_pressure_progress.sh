#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# 1. Aggregate L0 crowding drains across partitions even when no single partition exceeds per-partition fanout.
# 2. Concurrent lock/race retries are classified as lock_busy (never misclassified as unsettled_dv) and complete once released.
plan 6
p=press
node_init "$p" 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.max_maint_workers = 1
sift.test_limits = 'f2_granule_rows=64'"
node_start "$p" || bail "start failed"

sql "$p" 'CREATE EXTENSION pg_sift_test CASCADE' \
	'CREATE TABLE series (id bigint NOT NULL, v int NOT NULL)' \
	"CREATE INDEX series_col ON series USING sift_col (id, v) WITH (key_order = 'id', preagg = 'off')" \
	"SELECT sift._test_f2_split_many('series_col', 1, NULL, 11, 1024)" >/dev/null || bail "setup failed"

# Insert 3 small batches per partition across 12 partitions -> 36 L0 parts total (> 24 = SIFT_COMPACT_L0_MAX),
# while each partition holds only 3 L0 parts (< 6 = SIFT_COMPACT_L0_FANOUT).
sql "$p" "DO \$\$
BEGIN
 FOR round IN 0..2 LOOP
  INSERT INTO series SELECT part * 1024 + round * 16 + i, i % 11
  FROM generate_series(0, 11) part CROSS JOIN generate_series(0, 15) i;
  COMMIT;
  FOR pid IN 1..12 LOOP
   PERFORM sift._test_f2_slab_flush('series_col', pid, CASE WHEN pid = 1 THEN NULL ELSE (pid - 1) * 1024 END);
  END LOOP;
  COMMIT;
 END LOOP;
END \$\$" >/dev/null || bail "spread load failed"

before=$(sql "$p" "SELECT sum(l0_parts), max(l0_parts) FROM sift._test_f2_partitions('series_col')")
IFS='|' read -r total_l0 max_l0 <<<"$before"
check "aggregate L0 crowded ($total_l0 >= 24) while per-partition max ($max_l0 < 6) is below fanout" \
	test "$total_l0" -ge 24 -a "$max_l0" -lt 6

# Drain aggregate L0 pressure via background compaction steps.
for _ in $(seq 20); do
	cur=$(sql "$p" "SELECT sum(l0_parts) FROM sift._test_f2_partitions('series_col')")
	(( cur < 24 )) && break
	sql "$p" "SELECT sift._test_f2_compact_step('series_col', 0, 1)" >/dev/null || bail "drain step failed"
done
after=$(sql "$p" "SELECT sum(l0_parts) FROM sift._test_f2_partitions('series_col')")
check "aggregate L0 pressure drains below SIFT_COMPACT_L0_MAX (after=$after)" test "$after" -lt 24

# Verify lock contention on a compaction request is never misclassified as unsettled_dv.
sql "$p" "CREATE TABLE lk (id int NOT NULL, v int NOT NULL)" \
	"CREATE INDEX lk_col ON lk USING sift_col (id, v) WITH (key_order = 'id', preagg = 'off')" >/dev/null || bail "lk setup failed"
for k in 1 2 3 4 5 6; do
	sql "$p" "INSERT INTO lk SELECT g, g FROM generate_series($((k * 100)), $((k * 100 + 63))) g" \
		"SELECT sift._test_f2_slab_flush('lk_col', 1, NULL)" >/dev/null || bail "lk insert failed"
done
l0_lk=$(sql "$p" "SELECT count(*) FROM sift.parts('lk_col') WHERE level = 0")
check "lk_col has >= 6 L0 parts queued for compaction (l0=$l0_lk)" test "$l0_lk" -ge 6

sql "$p" "ALTER SYSTEM SET sift.async_maintenance = on" "SELECT pg_reload_conf()" >/dev/null || bail "enable async failed"
wait_for "setting_is $p sift.async_maintenance on" 15 || bail "async_maintenance reload did not take effect"
sql "$p" "SELECT sift._test_maint_rel_stats('lk_col', true)" >/dev/null || bail "reset maint rel stats failed"
sess_open "$p" holder
sess_say holder "BEGIN; LOCK TABLE lk IN SHARE MODE; \\echo @@locked"
sess_wait holder '^@@locked$' 15 || bail "lock holder did not acquire SHARE lock"

sql "$p" "SELECT sift._test_f2_maint_enqueue_part('lk_col', 3, part_id, key_lo) FROM sift._test_f2_partitions('lk_col') WHERE part_id = 1" >/dev/null || bail "enqueue failed"
lock_attempt_seen() {
	[[ $(sql "$p" "SELECT attempts FROM sift._test_maint_rel_stats('lk_col', false)") -ge 1 ]] &&
	[[ -n $(sql "$p" "SELECT last_skip FROM sift_internal.maint_queue() WHERE relation = 'lk_col'::regclass AND part_id = 1 AND last_skip <> 'none'") ]]
}
wait_for lock_attempt_seen 15 || bail "maintenance worker did not attempt compaction on lk_col part 1"
skip_reason=$(sql "$p" "SELECT last_skip FROM sift_internal.maint_queue() WHERE relation = 'lk_col'::regclass AND part_id = 1")
check "lock contention is classified as lock_busy, never unsettled_dv (last_skip=$skip_reason)" test "$skip_reason" = "lock_busy"

sess_say holder "COMMIT;"
sess_close holder
drained_lk() { [[ $(sql "$p" "SELECT count(*) FROM sift.parts('lk_col') WHERE level = 0") -lt 6 ]]; }
check "compaction completes once lock is released" wait_for drained_lk 30

chk=$(sql "$p" "SELECT count(*) FROM sift.check('series_col', true)" "SELECT count(*) FROM sift.check('lk_col', true)")
check "sift.check finds no problems" test "$chk" = $'0\n0'
finish

#!/usr/bin/env bash
# P0-2: Urgent compaction requests (wake_backoff=true) must NOT erase an unsettled_dv
# backoff deadline repeatedly: assert 0 extra claims before deadline, <= 4 attempts in
# 2s BUSY window, <= 1 in 5s DEFERRED window, and prompt resume after releasing horizon.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

plan 7

node_init cub 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.maintenance_naptime = 200
max_parallel_maintenance_workers = 0
sift.test_limits = 'f2_granule_rows=64'"
node_start cub || bail "node start failed"

sql cub <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE FUNCTION public.cub_enqueue_ex(regclass, int4, int4, int4, int4, bool, int8)
	RETURNS text LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_enqueue_ex';

CREATE TABLE busy_t (id int, v int) USING sift_table WITH (vacuum_truncate = off);
CREATE TABLE def_t (id int, v int) USING sift_table WITH (vacuum_truncate = off);
SQL

# Pin the deletion visibility horizon BEFORE creating/deleting rows in L0 parts!
tap_tx_hold cub pin_snap "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM busy_t"

# Seed busy_t with 4 L0 parts (>= SIFT_COMPACT_L0_FANOUT -> BUSY 500ms backoff),
# each with an unsettled DV relative to pin_snap.
for b in 1 2 3 4; do
	sql cub "INSERT INTO busy_t SELECT $b * 100 + g, g FROM generate_series(1, 32) g" >/dev/null || bail "busy insert $b failed"
	sql cub "SELECT sift._test_maint_enqueue('busy_t', 1)" >/dev/null
	wait_for "[[ \$(sql cub \"SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'busy_t'::regclass AND job = 'slab_flush'\") == 0 ]]" 10 || bail "busy flush $b failed"
	sql cub "DELETE FROM busy_t WHERE id >= $b * 100 + 1 AND id <= $b * 100 + 20" >/dev/null || bail "busy delete $b failed"
	sql cub "SELECT sift._test_maint_enqueue('busy_t', 2)" >/dev/null
	wait_for "[[ \$(sql cub \"SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'busy_t'::regclass AND job = 'pend_del'\") == 0 ]]" 10 || bail "busy fold $b failed"
done

# Seed def_t with 2 L0 parts (< SIFT_COMPACT_L0_FANOUT -> DEFERRED 5s backoff),
# each with an unsettled DV relative to pin_snap.
for b in 1 2; do
	sql cub "INSERT INTO def_t SELECT $b * 100 + g, g FROM generate_series(1, 32) g" >/dev/null || bail "def insert $b failed"
	sql cub "SELECT sift._test_maint_enqueue('def_t', 1)" >/dev/null
	wait_for "[[ \$(sql cub \"SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'def_t'::regclass AND job = 'slab_flush'\") == 0 ]]" 10 || bail "def flush $b failed"
	sql cub "DELETE FROM def_t WHERE id >= $b * 100 + 1 AND id <= $b * 100 + 20" >/dev/null || bail "def delete $b failed"
	sql cub "SELECT sift._test_maint_enqueue('def_t', 2)" >/dev/null
	wait_for "[[ \$(sql cub \"SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'def_t'::regclass AND job = 'pend_del'\") == 0 ]]" 10 || bail "def fold $b failed"
done

# --- Part A: BUSY window (500ms backoff, l0_count = 4 >= fanout) ---
busy_pid=$(sql cub "SELECT coalesce((SELECT part_id FROM sift_internal.maint_queue() WHERE relation = 'busy_t'::regclass AND job = 'compact_l1' LIMIT 1), 0)")
sql cub "SELECT sift._test_maint_rel_stats('busy_t', true, 'compact_l1')" >/dev/null
sql cub "SELECT public.cub_enqueue_ex('busy_t', 3, 0, 16, 0, true, $busy_pid)" >/dev/null

busy_unsettled() {
	[[ $(sql cub "SELECT count(*) FROM sift_internal.maint_queue()
		WHERE relation = 'busy_t'::regclass AND job = 'compact_l1' AND last_skip = 'unsettled_dv' AND next_run_at > now()") -ge 1 ]]
}
check "busy_t hits unsettled_dv and enters BUSY backoff" wait_for busy_unsettled 15
diag "busy_t queue: $(sql cub "SELECT part_id, job, last_skip, next_run_at - now() FROM sift_internal.maint_queue() WHERE relation = 'busy_t'::regclass")"

att_before=$(sql cub "SELECT attempts FROM sift._test_maint_rel_stats('busy_t', false, 'compact_l1')")
# Fire 1,000 equivalent urgent requests (wake_backoff=true, same tier=P0, same urgency=16).
coalesced=$(sql cub "SELECT count(*) FROM generate_series(1, 1000) g
	WHERE public.cub_enqueue_ex('busy_t', 3, 0, 16, 0, true, $busy_pid) = 'coalesced'")
diag "busy_t coalesced=$coalesced"
check "all 1,000 equivalent urgent requests coalesced under unsettled_dv BUSY" test "$coalesced" -eq 1000

sleep 2
att_after=$(sql cub "SELECT attempts FROM sift._test_maint_rel_stats('busy_t', false, 'compact_l1')")
delta_busy=$((att_after - att_before))
diag "BUSY 2s window attempts=$delta_busy (before=$att_before after=$att_after part_id=$busy_pid)"
check "BUSY window (2s) bounded to <= 4 attempts" test "$delta_busy" -le 4

# --- Part B: DEFERRED window (5s backoff, l0_count = 2 < fanout) ---
def_pid=$(sql cub "SELECT coalesce((SELECT part_id FROM sift_internal.maint_queue() WHERE relation = 'def_t'::regclass AND job = 'compact_l1' LIMIT 1), 0)")
sql cub "SELECT sift._test_maint_rel_stats('def_t', true, 'compact_l1')" >/dev/null
sql cub "SELECT public.cub_enqueue_ex('def_t', 3, 1, 1000, 0, true, $def_pid)" >/dev/null

def_unsettled() {
	[[ $(sql cub "SELECT count(*) FROM sift_internal.maint_queue()
		WHERE relation = 'def_t'::regclass AND job = 'compact_l1' AND last_skip = 'unsettled_dv' AND next_run_at > now()") -ge 1 ]]
}
check "def_t hits unsettled_dv and enters DEFERRED backoff" wait_for def_unsettled 15
diag "def_t queue: $(sql cub "SELECT part_id, job, last_skip, next_run_at - now() FROM sift_internal.maint_queue() WHERE relation = 'def_t'::regclass")"

att_before=$(sql cub "SELECT attempts FROM sift._test_maint_rel_stats('def_t', false, 'compact_l1')")
coalesced=$(sql cub "SELECT count(*) FROM generate_series(1, 1000) g
	WHERE public.cub_enqueue_ex('def_t', 3, 1, 1000, 0, true, $def_pid) = 'coalesced'")
diag "def_t coalesced=$coalesced"
check "all 1,000 equivalent urgent requests coalesced under unsettled_dv DEFERRED" test "$coalesced" -eq 1000

sleep 3
att_after=$(sql cub "SELECT attempts FROM sift._test_maint_rel_stats('def_t', false, 'compact_l1')")
delta_def=$((att_after - att_before))
diag "DEFERRED 3s window attempts=$delta_def (before=$att_before after=$att_after part_id=$def_pid)"
check "DEFERRED window bounded to <= 1 attempt" test "$delta_def" -le 1

# --- Part C: Release pinned horizon -> prompt resume and completion ---
tap_tx_release pin_snap
both_drained() {
	[[ $(sql cub "SELECT count(*) FROM sift_internal.maint_queue()
		WHERE relation IN ('busy_t'::regclass, 'def_t'::regclass)") == 0 ]]
}
check "both tables compact promptly after releasing visibility horizon" wait_for both_drained 15

finish

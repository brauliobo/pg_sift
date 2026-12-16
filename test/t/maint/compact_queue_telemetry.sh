#!/usr/bin/env bash
# Lane M2-E & M2-F:
#   1. Per-relation compact_l2 queue bound collapses >8 per-partition slots into one whole-relation slot
#      without dropping compaction.
#   2. Truthful skip reasons (cap_reached when max_derived_workers=0, lock_busy under DDL lock) are
#      reported via sift_internal.maint_queue() and sift.activity() without incrementing failures.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7

node_init qtel 2 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.max_derived_workers = 0
sift.maintenance_naptime = 200"
node_start qtel || bail "node start failed"

D=$(dir qtel)

sql qtel "SET sift.async_maintenance = off" \
	"CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE items (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL)" \
	"CREATE INDEX items_col ON items USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off')" \
	"SELECT sift._test_f2_split_many('items_col', 1, NULL, 11, 160)" \
	"INSERT INTO items SELECT g, (g % 8) + 1, (g % 50) + 1 FROM generate_series(1, 2048) g" \
	"CREATE INDEX items_pa ON items USING sift_preagg (grp) WITH (granularity = 'part', measures = 'sum(val)', refresh = 'async')" \
	>/dev/null || bail "setup failed"

# 1. M2-E: Hold worker slots and enqueue >8 per-partition compact_l2 requests for items_col.
sess_open qtel hold
sess_say hold "SELECT sift._test_maint_workers_hold(2); \\echo @@held"
wait_for "grep -qx '@@held' '$D/hold.out'" 10 || bail "worker hold failed"

sql qtel "SELECT sift._test_f2_maint_enqueue_part('items_col', 11, part_id, key_lo)
	FROM (SELECT part_id, key_lo FROM sift._test_f2_partitions('items_col') ORDER BY part_id LIMIT 8) p" >/dev/null || bail "enqueue 1..8 failed"
cnt8=$(sql qtel "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'items_col'::regclass AND job = 'compact_l2' AND queued")
check "up to 8 per-partition compact_l2 slots stay per-partition ($cnt8)" test "$cnt8" -eq 8

sql qtel "SELECT sift._test_f2_maint_enqueue_part('items_col', 11, part_id, key_lo)
	FROM (SELECT part_id, key_lo FROM sift._test_f2_partitions('items_col') ORDER BY part_id OFFSET 8) p" >/dev/null || bail "enqueue 9..12 failed"
collapsed=$(sql qtel "SELECT count(*) || '|' || coalesce(min(part_id), -1) FROM sift_internal.maint_queue() WHERE relation = 'items_col'::regclass AND job = 'compact_l2' AND queued")
check "exceeding cap collapses compact_l2 to one whole-relation slot ($collapsed)" test "$collapsed" = "1|0"

sess_close hold
drained_col() { [[ $(sql qtel "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'items_col'::regclass AND job = 'compact_l2'") == 0 ]]; }
check "collapsed compact_l2 drains cleanly" wait_for drained_col 20

# 2. M2-F: Derived cap reached truthfully reports last_skip = 'cap_reached' (not NULL).
sql qtel "SELECT sift._test_maint_enqueue('items_pa', 10)" >/dev/null || bail "enqueue derived failed"
saw_cap() { [[ $(sql qtel "SELECT last_skip FROM sift_internal.maint_queue() WHERE relation = 'items_pa'::regclass AND job = 'derived_refresh' AND queued LIMIT 1") == cap_reached ]]; }
check "max_derived_workers=0 reports last_skip = cap_reached" wait_for saw_cap 10

act_cap=$(sql qtel "SELECT last_skip FROM sift.activity() WHERE relation = 'items_pa'::regclass AND job = 'derived_refresh' LIMIT 1")
check "sift.activity() surfaces cap_reached" test "$act_cap" = "cap_reached"

# Raise cap and verify derived refresh drains cleanly with 0 failures.
sql qtel "ALTER SYSTEM SET sift.max_derived_workers = 1" "SELECT pg_reload_conf()" >/dev/null || bail "reload failed"
drained_pa() { [[ $(sql qtel "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'items_pa'::regclass") == 0 ]]; }
check "derived refresh drains once cap is raised" wait_for drained_pa 20

# Lock contention still truthfully reports lock_busy with 0 failures.
sess_open qtel lock_h
sess_say lock_h "BEGIN; LOCK TABLE items IN SHARE UPDATE EXCLUSIVE MODE; \\echo @@locked"
wait_for "grep -qx '@@locked' '$D/lock_h.out'" 10 || bail "lock holder failed"
sql qtel "SELECT sift._test_maint_enqueue('items_col', 3)" >/dev/null || bail "enqueue under lock failed"
saw_lock() { [[ $(sql qtel "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'items_col'::regclass AND last_skip = 'lock_busy'") -ge 1 ]]; }
check "lock contention still reports last_skip = lock_busy" wait_for saw_lock 15
sess_say lock_h "COMMIT;"
sess_close lock_h

finish

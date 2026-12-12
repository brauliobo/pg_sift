#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 6
node_init unwind 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off"
node_start unwind || bail "start failed"
d=$(dir unwind)

sql unwind > /dev/null <<'SQL' || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_legacy_part_tail = on;
CREATE TABLE events (id bigint NOT NULL, value_num int NOT NULL);
CREATE INDEX events_idx ON events USING sift_col (id, value_num) WITH (key_order = 'id');
SELECT sift._test_f2_split_many('events_idx', 1, NULL, 20, 1000);
INSERT INTO events SELECT base + i, i FROM (VALUES (0), (1000)) AS bounds(base), generate_series(1, 80) AS i;
SQL
version=$(sql unwind "SELECT manifest_version FROM sift._test_f2_plan_snapshot('events_idx')") || bail "snapshot failed"
check "the index has a cached snapshot to retire" test "$(sql unwind "SELECT sift._test_shm_manifest_served('events_idx')")" = t

flush="SELECT sift._test_f2_slab_flush('events_idx', p.part_id, p.key_lo)
       FROM sift._test_f2_partitions('events_idx') AS p WHERE p.key_lo IS NOT DISTINCT FROM"
gate=81000
tap_tx_hold unwind batch "SELECT pg_advisory_lock($((gate + $(phase SIFT_F2_GATE_COMBINE))))"
sql unwind "SET sift.test_phase_gate = $gate" "SET sift.test_dsm_fail = 'manifest_drop_snap'" \
	"$flush NULL" "SELECT 1" >"$d/leader.out" 2>&1 &
leader=$!
tap_tx_wait_blocked unwind || bail "the leader did not take the queue lock"

sql unwind "SET application_name = 'batch follower'" "$flush 1000" >"$d/follower.out" 2>&1 &
follower=$!
# PostgreSQL 18 names a tranche only in backends that registered it, so this session sees extension.
follower_waiting() {
	[[ $(sql unwind "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'batch follower'
	                  AND wait_event_type = 'LWLock' AND wait_event IN ('sift_shm_mc_2', 'extension')") == 1 ]]
}
wait_for follower_waiting 60 || bail "the follower did not enqueue its edit"
tap_tx_release batch

wait "$leader" "$follower"
out=$(cat "$d/leader.out" "$d/follower.out")
check "both edits commit and the leader continues after the publication error" test "$out" = $'t\n1\nt'
out=$(sql unwind "SELECT count(*) FROM sift._test_f2_partitions('events_idx') WHERE nparts = 1 AND NOT has_slab" \
	"SELECT manifest_version = $version + 1 FROM sift._test_f2_plan_snapshot('events_idx')")
check "one Block 0 commit names both parts" test "$out" = $'2\nt'
out=$(sql unwind "VACUUM events" "SELECT count(*) FROM sift.check('events_idx', true)")
check "the committed parts pass the ownership check" test "$out" = 0

sql unwind > /dev/null <<'SQL' || bail "hot partition setup failed"
CREATE TABLE items (id integer PRIMARY KEY, value_num integer);
CREATE INDEX items_idx ON items USING sift_col (id, value_num) WITH (track_changes = 'id');
INSERT INTO items VALUES (1, 1);
SELECT sift._test_f2_l0_hot_promote('items_idx', true);
SQL
tap_tx_hold unwind shard "SELECT pg_advisory_lock($((gate + $(phase SIFT_F2_GATE_COMBINE))))"
sql unwind "SET sift.test_phase_gate = $gate" "INSERT INTO items VALUES (2, 2)" >"$d/writer.out" 2>&1 &
writer=$!
tap_tx_wait_blocked unwind || bail "the writer did not take its stripe"

sql unwind "SET application_name = 'extent walker'" \
	"SELECT count(*) > 1 FROM sift.col_extents('items_idx') WHERE what = 'slab'" >"$d/extents.out" 2>&1 &
walker=$!
walker_observed() {
	[[ -s $d/extents.out ]] || [[ $(sql unwind "SELECT count(*) FROM pg_stat_activity
	    WHERE application_name = 'extent walker' AND wait_event_type = 'LWLock' AND wait_event = 'sift_part_lock'") == 1 ]]
}
wait_for walker_observed 60 || bail "the extent walker did not finish or wait for the stripe"
out=$(cat "$d/extents.out")
check "the extent walk finishes with a writer holding its shard stripe" test "$out" = t
tap_tx_release shard
wait "$writer" "$walker"
out=$(sql unwind "SELECT count(*) FROM items" "VACUUM items" "SELECT count(*) FROM sift.check('items_idx', true)")
check "the resumed writer and the ownership check succeed" test "$out" = $'2\n0'
finish

#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init locks 4 "autovacuum = off
sift.async_maintenance = off"
node_start locks || bail "start failed"
D=$(dir locks)
sql locks "CREATE EXTENSION pg_sift_test CASCADE" \
	"SET sift.test_create_format1 = on" \
	"CREATE TABLE a (k int PRIMARY KEY)" "CREATE TABLE b (k int PRIMARY KEY)" \
	"CREATE INDEX a_idx ON a USING sift_col (k)" "CREATE INDEX b_idx ON b USING sift_col (k)" \
	"CREATE TABLE items (x int, y int)" "CREATE TABLE other_items (x int)" \
	"CREATE INDEX items_idx ON items USING sift_col (x, y)" \
	"CREATE INDEX other_idx ON other_items USING sift_col (x)" \
	"SET sift.test_create_format1 = off" \
	"CREATE TABLE pairs (member_id int, group_id int, PRIMARY KEY (member_id, group_id))" \
	"INSERT INTO pairs VALUES (1, 1)" \
	"CREATE TABLE events (member_id int, day date, amount int) USING sift_table" \
	"INSERT INTO events VALUES (1, current_date, 7)" "VACUUM (FREEZE, ANALYZE) events, pairs" \
	"CREATE INDEX totals ON events USING sift_scope (member_id, day) WITH (pairs = 'pairs(member_id, group_id)', measures = 'amount')" \
	>/dev/null || bail "setup failed"
sess_open locks holder
sess_say holder "BEGIN; ALTER INDEX other_idx SET (connect = 'x -> a(k)'); LOCK TABLE pairs IN ACCESS EXCLUSIVE MODE; \\echo held"
wait_for "grep -qx held '$D/holder.out'" 20 || bail "holder did not start"
sess_open locks writer
sess_say writer "SET application_name = 'connect_writer'; ALTER INDEX items_idx SET (connect = 'y -> b(k); x -> a(k)'); \\echo done"
parent_lock() {
	sql locks "SELECT count(*) FROM pg_locks JOIN pg_stat_activity USING (pid)
		WHERE application_name = 'connect_writer' AND relation = '$1'::regclass
		AND mode = 'ShareUpdateExclusiveLock' AND granted = $2"
}
wait_for '[[ $(parent_lock a_idx false) == 1 ]] || [[ -s $D/writer.out ]]' 20
check "writer waits for the first parent" test "$(parent_lock a_idx false)" = 1
check "writer has not yet locked the second parent" test "$(parent_lock b_idx true)" = 0
sess_open locks refresh
sess_say refresh "SET application_name = 'scope_refresh'; SELECT busy FROM sift.maintain('totals'); \\echo finished"
waiting() {
	sql locks "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'scope_refresh' AND wait_event_type = 'Lock'"
}
wait_for 'grep -qx finished "$D/refresh.out" || [[ $(waiting) == 1 ]]' 20
check "refresh returns busy while the pair table is locked" grep -qx t "$D/refresh.out"
sess_say holder "COMMIT;"
sess_close holder
sess_close writer
sess_close refresh
check "refresh succeeds after release" test "$(sql locks "SELECT busy FROM sift.maintain('totals')")" = f
finish

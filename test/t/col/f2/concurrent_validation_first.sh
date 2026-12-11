#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ ${SIFT_FORMAT:-2} != 1 && -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs Format 2 and pg_sift_test'; exit 0; }
done_testing
node_init first 0 "shared_preload_libraries = ''
autovacuum = off
client_min_messages = debug2
max_parallel_maintenance_workers = 0
statement_timeout = '60s'"
node_start first || bail "start"
D=$(dir first)

sql first <<'SQL' >/dev/null || bail "fixtures"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION amcheck;
CREATE TABLE members (id int, category int, PRIMARY KEY (id, category));
INSERT INTO members SELECT i, i % 8 FROM generate_series(0, 63) i;
CREATE INDEX members_col ON members USING sift_col (id, category) WITH (track_changes = 'ctid');
CREATE TABLE events (id int PRIMARY KEY, member int, amount int);
INSERT INTO events SELECT i, i % 64, i % 97 FROM generate_series(1, 8192) i;
CREATE INDEX events_col ON events USING sift_col (id, member, amount)
  WITH (key_order = 'id', track_changes = 'ctid', preagg = 'off');
VACUUM (FREEZE, ANALYZE) members, events;
SQL

first_command() {
	sess_open first build
	sess_say build '\set ON_ERROR_STOP on'
	sess_say build "$1; SELECT 'finished';"
	sess_close build
	grep -qx finished "$D/build.out" || bail "first command failed: $(tail -20 "$D/build.out")"
}

validation_counts() {
	sed -n 's/^.*validate_index found \([0-9]*\) heap tuples, \([0-9]*\) index tuples;.*$/\1|\2/p' "$D/build.out"
}

fact_blocks() { sql first "SELECT pg_stat_get_blocks_fetched('events'::regclass)"; }

for using in \
	"sift_proj (amount DESC NULLS LAST, id)" \
	"sift_preagg (member) INCLUDE (amount) WITH (granularity = 'granule')" \
	"sift_scope (member) WITH (pairs = 'members(id, category)', measures = 'amount')"; do
	am=${using%% *}
	before=$(fact_blocks) || bail "fact heap stats"
	first_command "CREATE INDEX CONCURRENTLY events_$am ON events USING $using"
	counts=$(validation_counts | tail -1)
	blocks=$(sed -n 's/^.*sift validation counters: blocks=\([0-9]*\) leader_scans=.*$/\1/p' "$D/build.out")
	after=$(fact_blocks) || bail "fact heap stats"
	diag "$am first CIC fact_validation_heap_blks=${blocks:-core} fact_heap_blks=$((after - before)) heap_tuples|core_tids_offered=$counts"
	check "$am first CIC validates without a fact heap scan" test "$blocks|$counts" = '0|0|0'
done

first_command "CREATE INDEX CONCURRENTLY events_amount ON events USING sift_col (amount) WITH (preagg = 'off')"
counts=$(validation_counts | tail -1)
diag "Format 2 first CIC heap_tuples|core_tids_offered=$counts"
check "Format 2 first CIC offers zero TIDs to core" test "${counts#*|}" = 0

first_command "REINDEX TABLE CONCURRENTLY events"
counts=$(validation_counts | sort)
diag "mixed first RIC heap_tuples|core_tids_offered: $counts"
check "mixed first RIC validates five Sift indexes and a btree independently" \
	test "$(cut -d'|' -f2 <<<"$counts")" = $'0\n0\n0\n0\n0\n8192'
check "mixed first RIC leaves the btree correct" sql first "SELECT bt_index_check('events_pkey', true)"

sess_open first gate
sess_say gate "SELECT pg_advisory_lock(20983, 8); SELECT 'locked';"
wait_for "grep -qx locked '$D/gate.out'" 20 || bail "build gate"
PGOPTIONS="-c sift.test_build_gate=on" sess_open first build
sess_say build "CREATE INDEX CONCURRENTLY events_cancel ON events USING sift_col (amount) WITH (preagg = 'off');"
waiting="SELECT pid FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND wait_event = 'advisory'
	AND query LIKE 'CREATE INDEX CONCURRENTLY events_cancel%'"
wait_for '[[ -n $(sql first "$waiting") ]]' 20 || bail "build did not reach the gate"
check "cancel first CIC after its build state is recorded" test "$(sql first "SELECT pg_cancel_backend(pid) FROM ($waiting) w")" = t
wait_for "grep -q 'canceling statement due to user request' '$D/build.out'" 20 || bail "cancel was not delivered"
sess_close gate
sess_say build '\set ON_ERROR_STOP on'
sess_say build "CREATE INDEX CONCURRENTLY events_after_cancel ON events USING sift_col (amount) WITH (preagg = 'off');"
sess_say build "CREATE INDEX CONCURRENTLY events_btree_after_cancel ON events (amount);"
sess_close build || bail "btree CIC after cancel: $(tail -20 "$D/build.out")"
check "the canceled portal leaves the next validation on the same backend intact" \
	test "$(validation_counts | cut -d'|' -f2)" = $'0\n8192'
finish

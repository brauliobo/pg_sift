#!/usr/bin/env bash
# tap: pooled
# Two sessions that hold ShareLock on one table (what two CREATE INDEX statements, or a parallel pg_restore, hold while they build) each create a sift_col index with a scope on it. A build sets the
# options it decides (key_columns, key_cut, point_tid_columns, ...) with a catalog update of its index, which must not ask for a stronger lock on the table than the other session's ShareLock allows:
# the two builds were a deadlock (the restore of two indexes of one table in parallel ran into it). The indexes do not track changes: the triggers that tracking installs ask the table for ShareRowExclusiveLock,
# which two builds that hold ShareLock cannot both get (PostgreSQL takes that lock for CREATE TRIGGER). Both indexes are made, verify, and read as the join does.
# The same under writers on the three relations of a scope of two paths (lib/twohop.bash): REINDEX CONCURRENTLY and CREATE INDEX CONCURRENTLY of the scope index and REINDEX CONCURRENTLY of each of its three
# journal indexes run in a loop while grants, memberships and facts change in transactions. No statement of the writers fails, no deadlock is detected, no invalid index is left, the scope index still depends on
# the three btrees and the three journals, and its reads are the join over the union (after the writers: from the summary once the scope index is rebuilt).
# The indexes are of Format 2.0 on both runs: a Format 1 index has no scope read of its own.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/twohop.bash"

plan 14
node_init scb 52 "autovacuum = off
sift.test_create_format1 = off"
node_start scb || bail "start failed"
D=$(dir scb)
S=(-X -q -h "$(node_sock scb)" -p "$(port scb)" -U postgres -d "$(node_db scb)" -v ON_ERROR_STOP=1)
sql scb "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id))" \
	"INSERT INTO tenant_scope SELECT m, 1 + (m * 31 + j * 13) % 12 FROM generate_series(1, 400) m, generate_series(0, 3) j ON CONFLICT DO NOTHING" \
	"CREATE INDEX tenant_scope_journal ON tenant_scope USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid')" \
	"CREATE TABLE events (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, v int)" \
	"INSERT INTO events SELECT i, 1 + i % 400, timestamptz '2026-01-01' + i * interval '1 minute', i % 10 FROM generate_series(1, 20000) i" >/dev/null || bail "setup failed"

# the event trigger that takes the stronger lock at the start (below) cannot help a session that holds ShareLock before the statement: it is off for this part
sql scb "ALTER EVENT TRIGGER sift_col_build_lock DISABLE" >/dev/null
sess_open scb events_a
sess_open scb events_b
sess_say events_a "\\set ON_ERROR_STOP 1"
sess_say events_b "\\set ON_ERROR_STOP 1"
sess_say events_a "SET application_name = 'events_a'; BEGIN; LOCK TABLE events IN SHARE MODE; \\echo @@locked"
sess_say events_b "SET application_name = 'events_b'; BEGIN; LOCK TABLE events IN SHARE MODE; \\echo @@locked"
sess_wait events_a '^@@locked$' 30 || bail "events_a did not acquire ShareLock"
sess_wait events_b '^@@locked$' 30 || bail "events_b did not acquire ShareLock"
[[ $(sql scb "SELECT count(DISTINCT a.pid) FROM pg_locks l JOIN pg_stat_activity a USING (pid)
	WHERE a.datname = current_database() AND a.application_name IN ('events_a', 'events_b')
	AND l.relation = 'events'::regclass AND l.mode = 'ShareLock' AND l.granted") == 2 ]] ||
	bail "both events_a and events_b must hold ShareLock on events before CREATE INDEX"
sess_say events_a "CREATE INDEX events_a ON events USING sift_col (id, dim_a_id, created_at, v) WITH (track_changes = 'off', scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id) max_multiplicity(8)'); COMMIT;"
sess_say events_b "CREATE INDEX events_b ON events USING sift_col (id, dim_a_id, created_at, v) WITH (track_changes = 'off', scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id) max_multiplicity(8)'); COMMIT;"
sess_close events_a; RA=$?
sess_close events_b; RB=$?
check "two concurrent builds on one table: no error, no deadlock" test "$RA" == 0 -a "$RB" == 0
diag "$(cat "$D/events_a.out" "$D/events_b.out" | head -6)"
check "both indexes exist" test "$(sql scb "SELECT count(*) FROM pg_class WHERE relname IN ('events_a', 'events_b')")" == 2
check "both verify" test -z "$(sql scb "SELECT sift.col_verify('events_a', true)" "SELECT sift.col_verify('events_b', true)" 2>&1)"
sql scb "REINDEX INDEX events_a" "SET sift.agg_force = on" >/dev/null
ONE="SELECT count(*), sum(v) FROM events e JOIN tenant_scope p ON p.dim_a_id = e.dim_a_id WHERE p.tenant_id = 5"
check "a read through the scope is the join" test "$(sql scb "$ONE")" == "$(sql scb "SET sift.enable_agg = off" "$ONE")"

sql scb "ALTER EVENT TRIGGER sift_col_build_lock ENABLE" >/dev/null
# the same without the barrier, with the default change tracking: the log of each index installs two triggers on the table at the end of its build (CREATE TRIGGER takes ShareRowExclusiveLock),
# so two builds that run at the same time were each waiting for the other's ShareLock. The statement takes the lock first now (an event trigger before CREATE INDEX of a sift_col index).
race() { # NAME
	psql "${S[@]}" -c "CREATE INDEX $1 ON events USING sift_col (id, dim_a_id, created_at, v) WITH (scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id) max_multiplicity(8)')" >"$D/$1.out" 2>&1
}
race events_c &
A=$!
race events_d &
B=$!
wait "$A"; RA=$?
wait "$B"; RB=$?
check "two concurrent builds that track changes: no error, no deadlock" test "$RA" == 0 -a "$RB" == 0
diag "$(cat "$D/events_c.out" "$D/events_d.out" | grep -i "error\|deadlock\|waits" | head -4)"
check "both verify, and each tracks its changes" test -z "$(sql scb "SELECT sift.col_verify('events_c', true)" "SELECT sift.col_verify('events_d', true)" 2>&1)" -a \
	"$(sql scb "SELECT count(DISTINCT i.relname) FROM pg_trigger t, pg_class i WHERE t.tgrelid = 'events'::regclass AND i.relname IN ('events_c', 'events_d') AND t.tgname LIKE 'sift_track_' || i.relname || '_%'")" == 2

# the scope of two paths under concurrent writers
SECS=$(knob SIFT_SCB_SECS 12 6)
twohop_setup scb || bail "the fixtures of the scope of two paths failed"
check "two paths: built, the read is from the summary and the reads are the join ($(twohop_read scb))" test "$(twohop_read scb)|$(twohop_joins scb)" == "Stored summary|same"
FILES=($(twohop_files scb))
d0=$(node_log scb | grep -c 'deadlock detected')
pgbench_bg scb 6 "$((SECS + 2))" "${FILES[@]}"
ROUNDS=0 FAILED=0
ops=("REINDEX INDEX CONCURRENTLY hop_col" "CREATE INDEX CONCURRENTLY hop_col2 ON hop_events USING sift_col (id, dim_a_id, created_at, v) WITH (scope = '$TWOHOP_SCOPE')" "DROP INDEX hop_col2"
	"REINDEX INDEX CONCURRENTLY grants_by_member" "REINDEX INDEX CONCURRENTLY grants_by_group" "REINDEX INDEX CONCURRENTLY memberships_by_member")
end=$((SECONDS + SECS))
while ((SECONDS < end)); do
	for op in "${ops[@]}"; do
		if sql scb "$op" >"$D/op.out" 2>&1; then ROUNDS=$((ROUNDS + 1)); else FAILED=$((FAILED + 1)); diag "$op: $(head -n 2 "$D/op.out")"; fi
	done
done
wait "$PGBENCH_PID"; PRC=$?
check "two paths: the writers had no failed transaction ($ROUNDS statements of the loop done)" test "$PRC" == 0 -a "$ROUNDS" -ge 12
check "two paths: no statement of the loop failed and no deadlock was detected" test "$FAILED" == 0 -a "$(($(node_log scb | grep -c 'deadlock detected') - d0))" == 0
sql scb "DROP INDEX IF EXISTS hop_col2" >/dev/null
check "two paths: no invalid index is left, and the scope index depends on the three btrees and the three journals" \
	test "$(sql scb "SELECT count(*) FROM pg_index WHERE NOT indisvalid")" == 0 \
	-a "$(sql scb "SELECT count(*) FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = 'hop_col'::regclass AND refclassid = 'pg_class'::regclass AND deptype = 'n' AND (SELECT relkind FROM pg_class WHERE oid = refobjid) = 'i'")" == 6
check "two paths: the reads after the writers are the join, whatever the verdict ($(twohop_read scb))" test "$(twohop_joins scb)" == same
check "two paths: the four indexes verify" test -z "$(sql scb "SELECT sift.col_verify('hop_col', true)" "SELECT sift.col_verify('grants_by_member', true)" "SELECT sift.col_verify('grants_by_group', true)" "SELECT sift.col_verify('memberships_by_member', true)" 2>&1)"
sql scb "VACUUM grants, memberships" "REINDEX INDEX hop_col" >/dev/null   # the log of an index made by REINDEX CONCURRENTLY is complete after the next VACUUM
diag "after the REINDEX: $(twohop_read scb) | reads $(twohop_joins scb)"
check "two paths: after a VACUUM and a REINDEX of the scope index the read is from the summary and is the join" test "$(twohop_read scb)|$(twohop_joins scb)" == "Stored summary|same"
sql scb "REINDEX INDEX CONCURRENTLY grants_by_group" "VACUUM grants" >/dev/null
check "two paths: after REINDEX CONCURRENTLY of a journal the reads are the join, and after the REINDEX of the scope index they are from the summary" test "$(twohop_joins scb)" == same \
	-a "$(sql scb "REINDEX INDEX hop_col" >/dev/null; twohop_read scb)|$(twohop_joins scb)" == "Stored summary|same"
finish

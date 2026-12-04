#!/usr/bin/env bash
# tap: pooled
# An index made on an empty table leaves its key_order to the rows (AUTO_PENDING, no key); the copy a REINDEX CONCURRENTLY builds of it once the table has rows chooses its key from them.
# A version a writer ends while the copy waits for the swap reaches the copy by the copy's own key columns: read by those of the index (none), the delete read attribute 0 of the tuple
# ("invalid attnum") after a write below the array of its values, and the copy kept the row.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 6
node_init ak 63 "autovacuum = off
sift.test_create_format1 = off"
node_start ak || bail "start failed"
D=$(dir ak)
sql ak "CREATE EXTENSION pg_sift" \
	"CREATE TABLE ev (tenant_id int NOT NULL, ts timestamptz NOT NULL, v int NOT NULL)" \
	"CREATE INDEX ev_col ON ev USING sift_col (tenant_id, ts, v) WITH (key_order = 'auto')" \
	"INSERT INTO ev SELECT i % 10, timestamptz '2026-01-01' + i * interval '1 minute', i FROM generate_series(1, 5000) i" \
	"VACUUM (FREEZE, ANALYZE) ev" >/dev/null || bail "setup failed"
key_order() { sql ak "SELECT coalesce((SELECT option_value FROM pg_options_to_table((SELECT reloptions FROM pg_class WHERE relname = 'ev_col')) WHERE option_name = 'key_order'), '')"; }
READ="SELECT count(*), sum(v) FROM ev WHERE tenant_id IN (1, 2, 3)"
by_index() { test "$(sql ak "$READ")" == "$(sql ak "SET sift.enable_agg = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off" "$READ")"; }

check "the index made on the empty table has no key yet ($(key_order))" test "$(key_order)" == auto
mkfifo "$D/s.in"
psql -X -At -q -h "$(node_sock ak)" -p "$(port ak)" -U postgres -d "$(node_db ak)" <"$D/s.in" >"$D/s.out" 2>&1 &
exec {FDS}>"$D/s.in"
echo "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 'snap', count(*) FROM ev;" >&$FDS
wait_for "grep -q '^snap' '$D/s.out'" 30 || bail "the snapshot holder did not start"
sql ak "REINDEX INDEX CONCURRENTLY ev_col" >"$D/reindex.out" 2>&1 &
REINDEX=$!
waiting() { sql ak "SELECT count(*) FROM pg_stat_activity WHERE query LIKE 'REINDEX INDEX CONCURRENTLY%' AND wait_event_type = 'Lock' AND pid <> pg_backend_pid()" | grep -qx 1; }
ready_copy() { sql ak "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relname = 'ev_col_ccnew' AND i.indisready" | grep -qx 1; }
wait_for "ready_copy && waiting" 60 || bail "the REINDEX did not wait with its copy ready"
out=$(sql ak "DELETE FROM ev WHERE tenant_id = 1" "UPDATE ev SET tenant_id = 4 WHERE tenant_id = 2 AND v % 3 = 0" 2>&1)
check "the writers end versions while the copy waits" test $? == 0
echo "COMMIT;" >&$FDS
wait "$REINDEX"
check "the REINDEX ends once the old snapshot does" test $? == 0
exec {FDS}>&-
check "the copy chose its key from the rows ($(key_order))" test "$(key_order)" == "auto: tenant_id, ts"
check "the index reads as the heap, the rows ended while the copy waited taken out" by_index
check "the index verifies" test -z "$(sql ak "SELECT sift.col_verify('ev_col', true)" 2>&1 | grep -v '^$')"
finish

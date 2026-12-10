#!/usr/bin/env bash
# A temporary sift_col index keeps its values in the record: the shared arena is for every backend, and opening another session's temp index crashes or reports a corrupt index.
# An insert that needs a slot seals the oldest buffer only when that table's lock is free, so it does not queue behind ACCESS EXCLUSIVE on an unrelated table.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init arena 33 "sift.test_create_format1 = on
autovacuum = off
sift.async_maintenance = off
sift.test_col_wbuf_ref = on
sift.on_corruption = error"
node_start arena || bail "start failed"
sql arena "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE events (id int PRIMARY KEY, amount int)" \
	"CREATE INDEX events_amount ON events USING sift_col (id, amount) WITH (track_changes = 'id')" \
	"CREATE TABLE orders (id int PRIMARY KEY, amount int)" \
	"CREATE INDEX orders_amount ON orders USING sift_col (id, amount) WITH (track_changes = 'id')" \
	"SELECT sift._test_arena_slots(1)" >/dev/null || bail "setup failed"

tap_tx_hold arena temp "CREATE TEMP TABLE items (id int PRIMARY KEY, amount int); CREATE INDEX items_amount ON items USING sift_col (id, amount) WITH (track_changes = 'id'); INSERT INTO items VALUES (1, 10)"
check "a temporary index uses no shared arena slot" test "$(sql arena 'SELECT slots_in_use FROM sift._test_col_arena_status()')" = 0
check "an insert and arena collection beside the temporary index succeed" sql arena "INSERT INTO events VALUES (1, 20)" "SELECT sift._test_arena_gc()"
tap_tx_release temp
sql arena "INSERT INTO events VALUES (2, 40)" >/dev/null || bail "permanent arena setup failed"

tap_tx_hold arena lock "BEGIN; LOCK TABLE events IN ACCESS EXCLUSIVE MODE"
check "an insert under arena pressure takes no lock on the unrelated index" sql arena "SET lock_timeout = '5s'" "INSERT INTO orders VALUES (1, 30)" # timeout-ok: the lock holder stays open through the insert
tap_tx_release lock
check "the permanent tables contain both inserts" test "$(sql arena 'SELECT sum(amount) FROM (SELECT amount FROM events UNION ALL SELECT amount FROM orders) AS amounts')" = 90
finish

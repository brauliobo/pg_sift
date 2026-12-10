#!/usr/bin/env bash
# Parallel VACUUM cleanup runs on the leader with no snapshot. A sift_scope must not
# abort on a missing active snapshot, a sift_preagg and a list_lookup compaction must
# not take a query snapshot in that mode, and an unsettled deletion vector must not
# make sift_preagg rebuild the same part on every maintenance step.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init a6 86 "autovacuum = off
max_parallel_workers = 8
max_parallel_maintenance_workers = 2
min_parallel_index_scan_size = 0"
node_start a6 || bail "start failed"
sql a6 "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"

vac() {
	PGOPTIONS="-c min_parallel_index_scan_size=0 -c client_min_messages=info" \
		psql -X -v ON_ERROR_STOP=1 -h "$(node_sock a6)" -p "$(port a6)" -U postgres -d "$(node_db a6)" -c "$1" 2>&1
}
parallel_ok() {
	local out=$1
	[[ $(grep -c 'ERROR' <<<"$out") -eq 0 && $(grep -c 'launched [0-9]* parallel vacuum workers' <<<"$out") -ge 1 ]]
}

sql a6 "CREATE TABLE pairs (k int NOT NULL, grp int NOT NULL, PRIMARY KEY (k, grp)) WITH (autovacuum_enabled = off)" \
	"INSERT INTO pairs SELECT i, i % 3 FROM generate_series(0, 9) i" \
	"CREATE INDEX pairs_col ON pairs USING sift_col (k, grp) WITH (track_changes = 'ctid')" \
	"CREATE TABLE events (id int, k int, amount int) WITH (autovacuum_enabled = off)" \
	"INSERT INTO events SELECT i, i % 10, i FROM generate_series(1, 600) i" \
	"CREATE INDEX events_id ON events (id)" \
	"CREATE INDEX events_k ON events (k)" \
	"CREATE INDEX events_col ON events USING sift_col (id, k, amount) WITH (key_order = 'k')" \
	"CREATE INDEX events_scope ON events USING sift_scope (k) WITH (base = 'events_col', pairs = 'pairs(k, grp)', measures = 'amount', refresh = 'vacuum')" \
	"DELETE FROM events WHERE id % 5 = 0" >/dev/null || bail "scope setup failed"
out=$(vac "VACUUM (PARALLEL 2, VERBOSE) events") || bail "scope vacuum failed: $out"
check "parallel VACUUM of sift_scope completes" parallel_ok "$out"
check "the scope index is ready" test "$(sql a6 "SELECT state = 'ready' FROM sift.status('events_scope')")" = t

sql a6 "CREATE TABLE orders (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = off)" \
	"INSERT INTO orders SELECT i, i % 8, i FROM generate_series(1, 600) i" \
	"CREATE INDEX orders_k ON orders (k)" \
	"CREATE INDEX orders_col ON orders USING sift_col (id, k, v)" \
	"CREATE INDEX orders_pa ON orders USING sift_preagg (k) WITH (measures = 'count(*), sum(v)', refresh = 'vacuum', base = 'orders_col')" \
	"DELETE FROM orders WHERE id % 4 = 0" >/dev/null || bail "preagg setup failed"
out=$(vac "VACUUM (PARALLEL 2, VERBOSE) orders") || bail "preagg vacuum failed: $out"
check "parallel VACUUM of sift_preagg completes" parallel_ok "$out"
sum_on=$(sql a6 "SET sift.enable_agg = on" "SELECT coalesce(sum(v), 0) FROM orders")
sum_off=$(sql a6 "SET sift.enable_agg = off" "SELECT coalesce(sum(v), 0) FROM orders")
check "the preagg sum matches the table" test "$sum_on" = "$sum_off"

LOOKUP="doc.items: kind_id -> kinds(id, name) | labels(name, cat=cat) -> (label)"
sql a6 "CREATE TABLE kinds (id int PRIMARY KEY, name text) WITH (autovacuum_enabled = off)" \
	"CREATE TABLE labels (id int PRIMARY KEY, name text, cat text, label text) WITH (autovacuum_enabled = off)" \
	"CREATE UNIQUE INDEX labels_key ON labels (name, cat)" \
	"INSERT INTO kinds VALUES (1, 'a'), (2, 'b')" \
	"INSERT INTO labels VALUES (1, 'a', 'x', 'ax'), (2, 'b', 'y', 'by')" \
	"CREATE INDEX kinds_j ON kinds USING sift_col (id) WITH (track_changes = 'id')" \
	"CREATE INDEX labels_j ON labels USING sift_col (id) WITH (track_changes = 'id')" \
	"CREATE TABLE items (id int PRIMARY KEY, kind_id int, doc jsonb) WITH (autovacuum_enabled = off)" \
	"INSERT INTO items SELECT i, 1 + i % 2, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', CASE WHEN i % 2 = 0 THEN 'x' ELSE 'y' END))) FROM generate_series(1, 800) i" \
	"CREATE INDEX items_k ON items (kind_id)" \
	"CREATE INDEX items_c ON items USING sift_col (id, kind_id, doc) WITH (paths = 'doc.items[]{cat astext, score float8}', preagg = 'basic', list_lookup = '$LOOKUP')" \
	"CREATE INDEX items_pa ON items USING sift_preagg (kind_id) WITH (unnest = 'doc.items', dims = 'cat', measures = 'count(*), sum(score)', list_lookup = '$LOOKUP', refresh = 'vacuum', base = 'items_c')" \
	"DELETE FROM items WHERE id % 3 = 0" >/dev/null || bail "lookup setup failed"
out=$(vac "VACUUM (PARALLEL 2, VERBOSE) items") || bail "lookup vacuum failed: $out"
check "parallel VACUUM of list_lookup preagg and compaction completes" parallel_ok "$out"
n_on=$(sql a6 "SET sift.enable_agg = on" "SELECT count(*) FROM items")
n_off=$(sql a6 "SET sift.enable_agg = off" "SELECT count(*) FROM items")
check "the compacted table keeps every live row" test "$n_on" = "$n_off"

sess_open a6 rd
sess_say rd "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM orders; \\echo pinned"
wait_for "grep -q '^pinned$' $(dir a6)/rd.out" 15 || bail "the reader snapshot was not pinned"
sql a6 "DELETE FROM orders WHERE id % 7 = 0" >/dev/null || bail "the unsettled delete failed"
sql a6 "SELECT sift.maintain('orders_pa')" >/dev/null || bail "the first derived step failed"
sz1=$(sql a6 "SELECT pg_relation_size('orders_pa')")
sql a6 "SELECT NOT busy FROM sift.maintain('orders_pa')" >/dev/null || bail "the second derived step failed"
sz2=$(sql a6 "SELECT pg_relation_size('orders_pa')")
check "an unsettled deletion vector reuses the preagg part" test "$sz1" = "$sz2"
sess_say rd "COMMIT;"
sess_close rd
sql a6 "SELECT sift.maintain('orders_pa')" >/dev/null || bail "the step after the reader ended failed"
sum_on=$(sql a6 "SET sift.enable_agg = on" "SELECT coalesce(sum(v), 0) FROM orders")
sum_off=$(sql a6 "SET sift.enable_agg = off" "SELECT coalesce(sum(v), 0) FROM orders")
check "the preagg matches the table after the reader snapshot ends" test "$sum_on" = "$sum_off"
finish

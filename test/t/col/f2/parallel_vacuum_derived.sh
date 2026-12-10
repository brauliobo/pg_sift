#!/usr/bin/env bash
# Parallel VACUUM cleanup runs on the leader with no snapshot. A sift_scope must not
# abort on a missing active snapshot, a sift_preagg and a list_lookup compaction must
# not take a query snapshot in that mode, and an unsettled deletion vector must not
# make sift_preagg rebuild the same part on every maintenance step.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 13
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
	grep -Eq '^INFO: +launched [1-9][0-9]* parallel vacuum workers?([[:space:]]|$)' <<<"$1"
}

plan_ok() {
	grep -Fq "Custom Scan ($1)" <<<"$out" && grep -Eq "^[[:space:]]+$2$" <<<"$out"
}

check_query() {
	local desc=$1 query=$2 scan=$3 detail=$4 actual expected
	out=$(sql a6 "SET sift.enable_agg = on" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) $query") ||
		bail "EXPLAIN failed for $desc"
	check "$desc uses $scan" plan_ok "$scan" "$detail"
	actual=$(sql a6 "SET sift.enable_agg = on" "$query") || bail "$desc failed"
	expected=$(sql a6 "SET sift.enable_agg = off" "SET sift.enable_scan = off" "$query") || bail "$desc heap query failed"
	out=$(printf 'indexed:\n%s\nheap:\n%s' "$actual" "$expected")
	check "$desc matches the heap" test "$actual" = "$expected"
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
scope_query="SELECT count(*), sum(amount) FROM events WHERE k IN (SELECT k FROM pairs WHERE grp = 1)"
check_query "the scope query" "$scope_query" "Sift Scope Summary" "Stored Summaries Read: [1-9][0-9]*"

sql a6 "CREATE TABLE orders (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = off)" \
	"INSERT INTO orders SELECT i, i % 8, i FROM generate_series(1, 600) i" \
	"CREATE INDEX orders_k ON orders (k)" \
	"CREATE INDEX orders_col ON orders USING sift_col (id, k, v)" \
	"CREATE INDEX orders_pa ON orders USING sift_preagg (k) WITH (measures = 'count(*), sum(v)', refresh = 'vacuum', base = 'orders_col')" \
	"DELETE FROM orders WHERE id % 4 = 0" >/dev/null || bail "preagg setup failed"
out=$(vac "VACUUM (PARALLEL 2, VERBOSE) orders") || bail "preagg vacuum failed: $out"
check "parallel VACUUM of sift_preagg completes" parallel_ok "$out"
sum_query="SELECT coalesce(sum(v), 0) FROM orders"
check_query "the preagg sum" "$sum_query" "Sift Aggregate" "Derived Index: orders_pa"

LOOKUP="doc.items: kind_id -> kinds(id, name) | labels(name, cat=cat) -> (label) bypass doc.mapped"
sql a6 "CREATE TABLE kinds (id int PRIMARY KEY, name text) WITH (autovacuum_enabled = off)" \
	"CREATE TABLE labels (id int PRIMARY KEY, name text, cat text, label text) WITH (autovacuum_enabled = off)" \
	"CREATE UNIQUE INDEX labels_key ON labels (name, cat)" \
	"INSERT INTO kinds VALUES (1, 'a'), (2, 'b')" \
	"INSERT INTO labels VALUES (1, 'a', 'x', 'ax'), (2, 'b', 'y', 'by')" \
	"CREATE INDEX kinds_j ON kinds USING sift_col (id) WITH (track_changes = 'id')" \
	"CREATE INDEX labels_j ON labels USING sift_col (id) WITH (track_changes = 'id')" \
	"CREATE TABLE items (id int PRIMARY KEY, kind_id int, doc jsonb) WITH (autovacuum_enabled = off)" \
	"INSERT INTO items SELECT i, 1 + i % 2,
		jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', CASE WHEN i % 2 = 0 THEN 'x' ELSE 'y' END,
		'score', i % 13))) FROM generate_series(1, 800) i" \
	"CREATE INDEX items_k ON items (kind_id)" \
	"CREATE INDEX items_c ON items USING sift_col (id, kind_id, doc)
		WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, score float8}', preagg = 'basic', list_lookup = '$LOOKUP')" \
	"CREATE INDEX items_pa ON items USING sift_preagg (kind_id)
		WITH (unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact', granularity = 'granule',
			list_lookup = '$LOOKUP', refresh = 'vacuum', base = 'items_c')" \
	"DELETE FROM items WHERE id % 3 = 0" >/dev/null || bail "lookup setup failed"
out=$(vac "VACUUM (PARALLEL 2, VERBOSE) items") || bail "lookup vacuum failed: $out"
check "parallel VACUUM of list_lookup preagg and compaction completes" parallel_ok "$out"
lookup_query="SELECT label, count(DISTINCT id), round(avg(score)::numeric, 6)
FROM (
	SELECT i.id, i.kind_id, CASE WHEN jsonb_exists(i.doc, 'mapped') THEN it.cat ELSE l.label END AS label,
		avg(it.score) AS score
	FROM items i JOIN kinds k ON k.id = i.kind_id
	CROSS JOIN LATERAL jsonb_to_recordset(i.doc->'items') AS it(cat text, score float8)
	LEFT JOIN LATERAL (
		SELECT label FROM labels WHERE name = k.name AND cat = it.cat AND NOT jsonb_exists(i.doc, 'mapped') LIMIT 1
	) l ON true
	WHERE CASE WHEN jsonb_exists(i.doc, 'mapped') THEN it.cat ELSE l.label END IS NOT NULL
	GROUP BY 1, 2, 3
) f GROUP BY label ORDER BY label"
check_query "the list lookup query" "$lookup_query" "Sift Two-Level Aggregate" "Stored Preaggregate Arms: [1-9][0-9]*"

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
check_query "the sum after the reader ends" "$sum_query" "Sift Aggregate" "Index: orders_col"
finish

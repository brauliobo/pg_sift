#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 9
node_init restore 44 "autovacuum = off"
node_start restore || bail "start failed"
D=$(dir restore)
export PGHOST="$D/sock" PGPORT
PGPORT=$(port restore)
export PGUSER=postgres PGOPTIONS="-c client_min_messages=warning"

q() { psql -X -Atq -v ON_ERROR_STOP=1 -d "$1" "${@:2}"; }
q postgres <<'SQL' || bail "fixtures failed"
CREATE EXTENSION pg_sift;
CREATE SCHEMA events;
CREATE TABLE orders (id int, amount int) PARTITION BY RANGE (id);
CREATE TABLE events.orders_first PARTITION OF orders FOR VALUES FROM (0) TO (10) PARTITION BY RANGE (id);
CREATE TABLE events.orders_first_leaf PARTITION OF events.orders_first FOR VALUES FROM (0) TO (10);
INSERT INTO orders VALUES (1, 20), (2, 10);
CREATE INDEX orders_base ON orders USING sift_col (id, amount) WITH (preagg = 'off');
CREATE INDEX orders_sorted ON orders USING sift_proj (amount, id) WITH (base = 'orders_base', refresh = 'manual');

CREATE TABLE events.orders_second (id int, amount int);
INSERT INTO events.orders_second VALUES (11, 30), (12, 5);
CREATE INDEX orders_second_base ON events.orders_second USING sift_col (id, amount) WITH (preagg = 'off');
CREATE INDEX orders_second_other ON events.orders_second USING sift_col (amount, id) WITH (preagg = 'off');
CREATE INDEX orders_second_sorted ON events.orders_second USING sift_proj (amount, id)
	WITH (base = 'orders_second_other', refresh = 'async');
SQL
out=$(q postgres -c 'BEGIN; ALTER TABLE orders ATTACH PARTITION events.orders_second FOR VALUES FROM (10) TO (20); ROLLBACK' 2>&1)
check "table attach rejects a projection bound outside the parent base" test "$(grep -c 'must bind to' <<<"$out")" == 1
q postgres -c "ALTER INDEX events.orders_second_sorted SET (base = 'orders_second_base')" \
	-c 'ALTER TABLE orders ATTACH PARTITION events.orders_second FOR VALUES FROM (10) TO (20)' || bail "compatible attach failed"
check "table attach applies the refresh policy of the parent" test "$(q postgres -c \
	"SELECT 'refresh=manual' = ANY(reloptions) FROM pg_class WHERE oid = 'events.orders_second_sorted'::regclass")" == t

round_trip() {
	local label=$1 query=$2 expected
	expected=$(q postgres -c "$query") || bail "source query failed"
	createdb "$label" && pg_dump -Fc -f "$D/$label.dump" postgres || bail "dump of $label failed"
	out=$(pg_restore --exit-on-error -d "$label" "$D/$label.dump" 2>&1)
	check "$label partition restores without errors" test "$?|$out" == '0|'
	out=$(q "$label" -c "$query" -c "SELECT count(*) FROM sift.check()" 2>&1)
	check "$label partition preserves results and index integrity" test "$out" == "$expected"$'\n0'
}

round_trip attached 'SELECT id, amount FROM orders ORDER BY amount, id'
q postgres -c 'ALTER TABLE orders DETACH PARTITION events.orders_first' || bail "detach failed"
round_trip detached 'SELECT id, amount FROM events.orders_first ORDER BY amount, id'

q postgres <<'SQL' || bail "explicit attach fixtures failed"
CREATE TABLE events.orders_third PARTITION OF orders FOR VALUES FROM (20) TO (30);
CREATE INDEX orders_only_base ON ONLY orders USING sift_col (id, amount) WITH (preagg = 'off');
CREATE INDEX orders_only_sorted ON ONLY orders USING sift_proj (id, amount) WITH (base = 'orders_only_base');
CREATE INDEX orders_third_base ON events.orders_third USING sift_col (id, amount) WITH (preagg = 'off');
CREATE INDEX orders_third_other ON events.orders_third USING sift_col (amount, id) WITH (preagg = 'off');
ALTER INDEX orders_only_base ATTACH PARTITION events.orders_third_base;
CREATE INDEX orders_third_sorted ON events.orders_third USING sift_proj (id, amount) WITH (base = 'orders_third_other');
SQL
out=$(q postgres -c 'ALTER INDEX orders_only_sorted ATTACH PARTITION events.orders_third_sorted' 2>&1)
check "index attach rejects a projection bound outside the parent base" test "$(grep -c 'must bind to' <<<"$out")" == 1

q postgres <<'SQL' || bail "restore ordering fixtures failed"
CREATE TABLE items (id int, amount int) PARTITION BY RANGE (id);
CREATE TABLE events.items_first PARTITION OF items FOR VALUES FROM (0) TO (10);
CREATE INDEX items_base ON ONLY items USING sift_col (id, amount) WITH (preagg = 'off');
CREATE INDEX items_sorted ON ONLY items USING sift_proj (amount, id) WITH (base = 'items_base', refresh = 'manual');
CREATE INDEX items_first_base ON events.items_first USING sift_col (id, amount) WITH (preagg = 'off');
CREATE INDEX items_first_other ON events.items_first USING sift_col (amount, id) WITH (preagg = 'off');
SQL
out=$(q postgres -c "CREATE INDEX items_first_sorted ON events.items_first USING sift_proj (amount, id) WITH (base = 'items_base')" 2>&1)
check "restore can create a projection before the compatible base index is attached" test "$?|$out" == '0|'
out=$(q postgres -c 'ALTER INDEX items_sorted ATTACH PARTITION events.items_first_sorted' \
	-c 'ALTER INDEX items_base ATTACH PARTITION events.items_first_base' \
	-c "SELECT 'refresh=manual' = ANY(reloptions) FROM pg_class WHERE oid = 'events.items_first_sorted'::regclass" 2>&1)
check "index attach also attaches the bound base and applies the refresh policy" test "$out" == t

#!/usr/bin/env bash
# tap: pooled
# The predicates and projections of a sift_col index answer what the heap answers on the values at the edge of their types (Spec 105, WS-105-5): a timestamp column against a
# timestamptz constant and a date past the range of timestamps, a date column against a timestamptz at a fall-back that crosses midnight, the group keys of a projection of
# every key type (numeric, uuid, bytea; char(n) is grouped by the scan), numeric NaN in the measures and the included columns of a projection, date_trunc of +-infinity, a literal of a
# projection that a numeric(18,2) cannot hold. Every answer is the heap's, and no backend crashes.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 14
node_init r 1 "autovacuum = off
sift.test_create_format1 = off"
node_start r || bail "start failed"
q() { sql r "$@" 2>&1; }
# the rows of a statement through the index (sift on) and through the heap (sift off), as one text each
same() { [[ $(q "SELECT p_same(\$q\$$1\$q\$)") == same ]]; }
same_order() { [[ $(q "SELECT p_same_order(\$q\$$1\$q\$, \$q\$$1\$q\$)") == same ]]; }
uses() { [[ $(q "SELECT p_uses(\$q\$$1\$q\$, '$2')") == t ]]; }

sql r "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
psql -X -q -v ON_ERROR_STOP=1 -h "$(node_sock r)" -p "$(port r)" -U postgres -d "$(node_db r)" -f "$SIFT_REPO/test/common/sql/col/proj/base.sql" >/dev/null || bail "helpers failed"
q "ALTER DATABASE $(node_db r) SET TimeZone = 'UTC'" >/dev/null

# 1. temporal predicates across types: the index answers what the heap answers
q "CREATE TABLE xt (id int, ts timestamp, tstz timestamptz, d date)" "INSERT INTO xt VALUES (1, '2026-01-01 00:00:00', '2026-01-01 00:00:00+00', '2026-01-01')" \
	"CREATE INDEX xt_i ON xt USING sift_col (ts, tstz, d)" "VACUUM xt" >/dev/null
for p in "ts < TIMESTAMPTZ '2026-01-01 00:00:01+00'" "ts < DATE '500000-01-01'" "tstz < DATE '500000-01-01'"; do
	out=$(q "SELECT p_rows(\$q\$SELECT count(*) FROM xt WHERE $p\$q\$, true) || '/' || p_rows(\$q\$SELECT count(*) FROM xt WHERE $p\$q\$, false)")
	check "$p: the index counts what the heap counts (1)" test "$out" == "(1)/(1)"
done
# a fall-back at midnight (Havana, 2025-11-02 01:00 -04 -> 00:00 -05): 00:30 -04 is on the 2nd, before the midnight PostgreSQL takes for it (00:00 -05)
q "CREATE TABLE xt2 (d date)" "INSERT INTO xt2 VALUES ('2025-11-01'), ('2025-11-02'), ('2025-11-03')" "CREATE INDEX xt2_i ON xt2 USING sift_col (d)" "VACUUM xt2" >/dev/null
dst() { q "SET TimeZone = 'America/Havana'" "SELECT p_rows(\$q\$SELECT count(*) FROM xt2 WHERE d $1 TIMESTAMPTZ '2025-11-02 00:30:00-04'\$q\$, $2)"; }
out="$(dst '<' true) $(dst '>=' true) / $(dst '<' false) $(dst '>=' false)"
check "a date against a timestamptz in the fall-back hour before midnight: the index counts what the heap counts" test "$out" == "(1) (2) / (1) (2)"

# 2. Scalar group keys and ordered projections
q "CREATE TABLE g (id int, n numeric(10,2), u uuid, b bytea, c char(4), v int)" "CREATE INDEX g_idx ON g USING sift_col (id, n, u, b, c, v) WITH (key_order = 'id', preagg = 'off')" \
	"INSERT INTO g SELECT i, (i % 5) + 0.25, ('00000000-0000-0000-0000-00000000000' || (i % 3))::uuid,
	 decode((ARRAY['00ff', '01', 'ffff', 'ff'])[i % 4 + 1], 'hex'), (i % 3)::text, i
	 FROM generate_series(1, 4000) i" >/dev/null
q "VACUUM g" >/dev/null
for k in n u b; do
	q "CREATE INDEX g_sort_$k ON g USING sift_proj ($k, id) INCLUDE (v) WITH (base = 'g_idx')" >/dev/null || bail "g_sort_$k setup failed"
done
q "CREATE INDEX g_c ON g USING sift_preagg (c) WITH (measures = 'count(*)', base = 'g_idx')" >/dev/null
out=$(for k in n u b c; do q "SELECT p_same('SELECT $k, count(*), sum(v) FROM g GROUP BY $k')"; done | paste -sd, -)
check "GROUP BY numeric(10,2), uuid, bytea, char(4): the heap's groups" \
	test "$out" == "same,same,same,same"
check "sift_preagg on char(4) is not served (trailing blanks do not compare by bytes)" \
	test "$(q "SELECT p_uses('SELECT c, count(*), sum(v) FROM g GROUP BY c', 'g_c')")" == f
out=$(for k in n u; do
	query="SELECT id, v FROM g ORDER BY $k, id LIMIT 10"
	q "SELECT p_uses('$query', 'g_sort_$k') || '/' || p_same_order('$query', '$query')"
done | paste -sd, -)
check "sift_proj on numeric(10,2) and uuid serves ORDER BY LIMIT and matches the heap" test "$out" == "true/same,true/same"

q "CREATE TABLE gb (LIKE g) USING sift_table" "INSERT INTO gb SELECT * FROM g" "VACUUM gb" \
	"CREATE INDEX gb_sort_b ON gb USING sift_proj (b, id) INCLUDE (v)" >/dev/null || bail "bytea projection setup failed"
heap_order="SELECT id, b, v FROM g ORDER BY b, id LIMIT 10"
native_order="SELECT id, b, v FROM gb ORDER BY b, id LIMIT 10"
heap_rows=$(q "SELECT p_rows_ordered('$heap_order', false)")
out=$(q "SELECT p_uses('$heap_order', 'g_sort_b') || '/' || p_rows_ordered('$heap_order', true)")
check "bytea stored with headers uses the base scan and matches the heap" test "$out" == "false/$heap_rows"
out=$(q "SELECT p_uses('$native_order', 'gb_sort_b') || '/' || p_rows_ordered('$native_order', true)")
check "sift_proj on native bytea serves ORDER BY LIMIT and matches the heap" test "$out" == "true/$heap_rows"

# 3. numeric NaN in a sift_preagg index and in a column a sift_proj index includes; date_trunc of +-infinity
q "CREATE TABLE h (id bigint, n numeric(10,2), ts timestamp, x numeric(18,2), v int)" "CREATE INDEX h_idx ON h USING sift_col (id, n, ts, x, v) WITH (key_order = 'id', preagg = 'off')" \
	"INSERT INTO h SELECT i, CASE WHEN i % 50 = 0 THEN 'NaN' ELSE (i % 5) + 0.25 END,
	 CASE WHEN i % 70 = 0 THEN 'infinity' WHEN i % 71 = 0 THEN '-infinity' ELSE TIMESTAMP '2026-01-01' + i * interval '1 hour' END, i, i % 4 FROM generate_series(1, 20000) i" \
	"CREATE INDEX h_agg ON h USING sift_preagg (v) WITH (measures = 'count(*), sum(n), max(n), min(n)', granularity = 'granule', base = 'h_idx')" \
	"CREATE INDEX h_day ON h USING sift_preagg (date_trunc('day', ts)) WITH (measures = 'count(*)', granularity = 'granule', base = 'h_idx')" \
	"CREATE INDEX h_sort ON h USING sift_proj (v, id) INCLUDE (n) WITH (base = 'h_idx')" "VACUUM h" >/dev/null
check "sum, max, min of a numeric with NaN rows over sift_preagg: the heap's (NaN)" same "SELECT v, count(*), sum(n), max(n), min(n) FROM h GROUP BY v"
check "sift_proj keeps the NaN of a column it includes" eval 'uses "SELECT id, n FROM h WHERE v = 0 AND id > 96 ORDER BY id LIMIT 10" h_sort && same_order "SELECT id, n FROM h WHERE v = 0 AND id > 96 ORDER BY id LIMIT 10"'
check "ts >= '2026-02-01' over the date_trunc('day', ts) preagg: -infinity is its own bucket, not one past every date" \
	eval 'uses "SELECT count(*) FROM h WHERE ts >= TIMESTAMP '\''2026-02-01'\''" h_day && same "SELECT count(*) FROM h WHERE ts >= TIMESTAMP '\''2026-02-01'\''"'
# 4. a literal a numeric(18,2) cannot hold scaled
check "x = 100000000000000000 on a numeric(18,2): matches heap without wrapping" same "SELECT count(*) FROM h WHERE x = 100000000000000000"

out=$(q "SELECT 1")
check "the server is up after every statement" test "$out" == 1
finish

-- What a part keeps of all its rows (its count, the totals of its columns, its zones, the dictionaries of its leaves, its cubes) answers it only when no filter of the scan leaves a row out:
-- the members of a scope past the hash-filter threshold, a scope route, a key, a ctid range. An unnest whose WHERE keys the leaves cannot test exactly (a LIKE with no exact prefix, a NaN)
-- leaves them to the rows, so the cubes of the elements answer no granule for it; a cube answers the sum of a line of a measure (sum(x * k)) only from granules no column delta of that
-- measure changed. Each case prints whether the rows (or the error) with sift.enable_agg on and off agree, whether a Sift node ran it, and whether the cubes answered granules.
-- requires: build col
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.test_limits = 'f2_granule_rows=1024';
\ir test/common/sql/agg/base.sql
\ir test/common/sql/agg/same.sql

-- a scope of 6000 members, after the totals and the dictionaries of every part were read whole
CREATE TABLE tenant_scope (dim_id int NOT NULL, tenant_id int NOT NULL);
CREATE UNIQUE INDEX tenant_scope_key ON tenant_scope (tenant_id, dim_id);
INSERT INTO tenant_scope SELECT d, CASE WHEN d <= 6000 THEN 1 ELSE 2 END FROM generate_series(1, 12000) d;
CREATE TABLE facts (id int, dim_id int, metric int, label text) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i * 7919) % 12000, i % 1000, 'l' || (i % 500) FROM generate_series(1, 40000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_id, metric, label) WITH (scope = 'tenant_id: dim_id -> tenant_scope(dim_id, tenant_id) using tenant_scope_key');
VACUUM (FREEZE, ANALYZE) facts, tenant_scope;
SELECT same('SELECT sum(metric), min(metric), max(metric), count(*), count(DISTINCT label) FROM facts') AS whole;
SELECT k, same(q), runs_in_scan(q) FROM (VALUES
 (1, 'SELECT sum(metric), count(*) FROM facts WHERE dim_id IN (SELECT dim_id FROM tenant_scope WHERE tenant_id = 1)'),
 (2, 'SELECT min(metric), max(metric) FROM facts WHERE dim_id IN (SELECT dim_id FROM tenant_scope WHERE tenant_id = 1)'),
 (3, 'SELECT count(DISTINCT label) FROM facts WHERE dim_id IN (SELECT dim_id FROM tenant_scope WHERE tenant_id = 1)'),
 (4, 'SELECT sum(metric) FROM facts WHERE dim_id IN (SELECT dim_id FROM tenant_scope WHERE tenant_id = 1) AND dim_id < 3000'),
 (5, 'SELECT count(DISTINCT label), max(metric) FROM facts WHERE dim_id IN (SELECT dim_id FROM tenant_scope WHERE tenant_id = 2)')) v(k, q) ORDER BY k;

-- the granules the cubes answered (NULL: the query fails)
CREATE FUNCTION from_cubes(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text; n int := 0;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config(s, 'false', true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		n := n + coalesce(substring(l from ' (\d+) answered from stored aggregates')::int, 0);
	END LOOP;
	RETURN n;
EXCEPTION WHEN OTHERS THEN RETURN NULL;
END $$;

-- the unnest of an array under WHERE keys the leaves test exactly or not, and the cubes of the elements of a document array: a granule whose zones pass every key the leaves test
-- exactly is answered from them; a LIKE whose prefix is not exact (the first 4000 rows all start with it, none match it), with no prefix, or a NaN reads the rows
CREATE TABLE u (id int NOT NULL, score float8, tag text, arr int[], items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO u SELECT i, CASE WHEN i % 50 = 0 THEN 'NaN' ELSE (i % 40)::float8 END, CASE WHEN i <= 4000 THEN 't1x' || i % 2 || 'z' ELSE 't' || i % 4 || 'x' || i % 3 END, ARRAY[i % 5, i % 3, 100],
	jsonb_build_array(jsonb_build_object('kind', 'k' || i % 5, 'n', i % 9), jsonb_build_object('kind', 'k' || i % 3, 'n', 2)) FROM generate_series(1, 20000) i;
CREATE INDEX u_idx ON u USING sift_col (id, score, tag, arr, items) WITH (key_order = 'id', paths = 'arr[] int4, items[]{kind text, n int4}', preagg = 'rollup(items[].kind)', write_buffer_limit = 4096);
VACUUM (FREEZE, ANALYZE, DISABLE_PAGE_SKIPPING) u;
SELECT k, same(q), runs_in_scan(q), from_cubes(q) > 0 AS cubes FROM (VALUES
 (1, 'SELECT e, count(*) FROM u, unnest(arr) e WHERE tag LIKE ''%1x%'' GROUP BY e'),
 (2, 'SELECT e, count(*) FROM u, unnest(arr) e WHERE tag LIKE ''t1x_'' GROUP BY e'),
 (3, 'SELECT e, count(*) FROM u, unnest(arr) e WHERE score = ''NaN''::float8 GROUP BY e'),
 (4, 'SELECT e, count(*) FROM u, unnest(arr) e WHERE score > 30 GROUP BY e'),
 (5, 'SELECT e.kind, count(*), sum(e.n) FROM u CROSS JOIN LATERAL jsonb_to_recordset(u.items) e(kind text, n int) GROUP BY 1'),
 (6, 'SELECT e.kind, count(*), sum(e.n) FROM u CROSS JOIN LATERAL jsonb_to_recordset(u.items) e(kind text, n int) WHERE u.id > 0 GROUP BY 1'),
 (7, 'SELECT e.kind, count(*), sum(e.n) FROM u CROSS JOIN LATERAL jsonb_to_recordset(u.items) e(kind text, n int) WHERE u.tag LIKE ''%1x%'' GROUP BY 1'),
 (8, 'SELECT e.kind, count(*), sum(e.n) FROM u CROSS JOIN LATERAL jsonb_to_recordset(u.items) e(kind text, n int) WHERE u.tag LIKE ''%x%'' GROUP BY 1'),
 (9, 'SELECT e.kind, count(*), sum(e.n) FROM u CROSS JOIN LATERAL jsonb_to_recordset(u.items) e(kind text, n int) WHERE u.tag LIKE ''t1x_'' GROUP BY 1'),
 (10, 'SELECT e.kind, count(*), sum(e.n) FROM u CROSS JOIN LATERAL jsonb_to_recordset(u.items) e(kind text, n int) WHERE u.score = ''NaN''::float8 GROUP BY 1'),
 (11, 'SELECT e.kind, count(*), sum(e.n) FROM u CROSS JOIN LATERAL jsonb_to_recordset(u.items) e(kind text, n int) WHERE u.score >= 0 GROUP BY 1')) v(k, q) ORDER BY k;

-- a ctid range of the WHERE: no part answers from its count, totals, zones or cubes
CREATE TABLE pa (id int NOT NULL, g int, x int4, y int4) WITH (autovacuum_enabled = false);
INSERT INTO pa SELECT i, i % 8, i % 100, i % 7 FROM generate_series(1, 40000) i;
CREATE INDEX pa_col ON pa USING sift_col (id, g, x, y) WITH (key_order = 'id', preagg = 'cube(g: x, y)');
VACUUM (FREEZE, ANALYZE) pa;
SELECT k, same(q), runs_in_scan(q), from_cubes(q) AS cubes FROM (VALUES
 (1, 'SELECT g, sum(x), count(*) FROM pa GROUP BY g'),
 (2, 'SELECT g, sum(x), count(*) FROM pa WHERE ctid < ''(100,1)'' GROUP BY g'),
 (3, 'SELECT count(*) FROM pa WHERE ctid >= ''(10,1)'''),
 (4, 'SELECT min(x), max(x) FROM pa WHERE ctid < ''(100,1)''')) v(k, q) ORDER BY k;

-- the sum of a line of a measure from the cubes of a sift_table, before and after column deltas: of another column, then of the measure (a value whose line overflows int4)
CREATE TABLE pt (id int PRIMARY KEY, g int, x int4, y int4) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('pt', 'preagg', 'cube(g: x)') IS NOT NULL AS option_set;
INSERT INTO pt SELECT i, i % 8, i % 100, i % 7 FROM generate_series(1, 40000) i;
SELECT sift.maintain('pt') IS NOT NULL AS maintained;
VACUUM (FREEZE, ANALYZE) pt;
CREATE TABLE lines (k int, q text);
INSERT INTO lines VALUES (1, 'SELECT g, sum(x * 1000), sum(x) FROM pt GROUP BY g'), (2, 'SELECT g, sum(x * 2) FROM pt GROUP BY g'), (3, 'SELECT g, sum(x) FROM pt GROUP BY g');
SELECT 'fresh' AS churn, k, same(q), from_cubes(q) > 0 AS cubes FROM lines ORDER BY k;
UPDATE pt SET y = 3 WHERE id BETWEEN 100 AND 110;
SELECT 'patched y' AS churn, k, same(q), from_cubes(q) > 0 AS cubes FROM lines ORDER BY k;
UPDATE pt SET x = 3000000 WHERE id = 5;
SELECT 'patched x' AS churn, k, same(q), from_cubes(q) > 0 AS cubes FROM lines ORDER BY k;
SELECT same('SELECT g, sum(x * 1000) FROM pt GROUP BY g') AS overflow, left(runq('SELECT g, sum(x * 1000) FROM pt GROUP BY g', true), 9) AS outcome;
SELECT reason, scans > 0 AS missed FROM sift.col_rollup_misses() WHERE rel = 'pt'::regclass AND reason = 'col_delta_patch';

DROP TABLE facts, tenant_scope, u, pa, pt, lines;
DROP FUNCTION from_cubes(text), same(text), runq(text, bool), outcome(text, bool), runs_in_scan(text), pushed(text);

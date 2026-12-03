-- What a part keeps of all its rows (its count, the totals of its columns, its zones, the dictionaries of its leaves) answers it only when no filter of the scan leaves a row out: the members
-- of a scope past the hash-filter threshold, a scope route, a key. An unnest whose WHERE keys the leaves cannot test exactly (a LIKE with no exact prefix, a NaN) leaves them to the rows, and
-- a cube answers the sum of a line of a measure (sum(x * k)) only from granules no column delta changed. Each case prints whether the rows (or the error) with sift.enable_agg on and off
-- agree, and whether a Sift node ran it.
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

-- the unnest of an array under WHERE keys the leaves test exactly or not
CREATE TABLE u (id int NOT NULL, score float8, tag text, arr int[]) WITH (autovacuum_enabled = false);
INSERT INTO u SELECT i, CASE WHEN i % 50 = 0 THEN 'NaN' ELSE (i % 40)::float8 END, 't' || i % 4 || 'x' || i % 3, ARRAY[i % 5, i % 3, 100] FROM generate_series(1, 20000) i;
CREATE INDEX u_idx ON u USING sift_col (id, score, tag, arr) WITH (key_order = 'id', paths = 'arr[] int4');
VACUUM (FREEZE, ANALYZE) u;
SELECT k, same(q), runs_in_scan(q) FROM (VALUES
 (1, 'SELECT e, count(*) FROM u, unnest(arr) e WHERE tag LIKE ''%1x%'' GROUP BY e'),
 (2, 'SELECT e, count(*) FROM u, unnest(arr) e WHERE tag LIKE ''t1x_'' GROUP BY e'),
 (3, 'SELECT e, count(*) FROM u, unnest(arr) e WHERE score = ''NaN''::float8 GROUP BY e'),
 (4, 'SELECT e, count(*) FROM u, unnest(arr) e WHERE score > 30 GROUP BY e')) v(k, q) ORDER BY k;

-- the sum of a line of a measure, before and after updates the cubes of their granules cannot follow
CREATE TABLE pa (id int NOT NULL, g int, x int4, y int4) WITH (autovacuum_enabled = false);
INSERT INTO pa SELECT i, i % 8, i % 100, i % 7 FROM generate_series(1, 40000) i;
CREATE INDEX pa_col ON pa USING sift_col (id, g, x, y) WITH (key_order = 'id');
VACUUM (FREEZE, ANALYZE) pa;
SELECT same('SELECT g, sum(x * 1000), sum(x) FROM pa GROUP BY g') AS fresh, runs_in_scan('SELECT g, sum(x * 1000), sum(x) FROM pa GROUP BY g');
UPDATE pa SET y = 3 WHERE id BETWEEN 100 AND 110;
SELECT same('SELECT g, sum(x * 1000), sum(x) FROM pa GROUP BY g') AS patched;
UPDATE pa SET x = 3000000 WHERE id = 5;
SELECT same('SELECT g, sum(x * 1000) FROM pa GROUP BY g') AS overflow, left(runq('SELECT g, sum(x * 1000) FROM pa GROUP BY g', true), 9) AS outcome;

DROP TABLE facts, tenant_scope, u, pa;
DROP FUNCTION same(text), runq(text, bool), outcome(text, bool), runs_in_scan(text), pushed(text);

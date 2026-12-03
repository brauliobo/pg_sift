-- The sparse part scan (col/f2/scan/sparse_part.c) reads only the granules a scope routes to, of a part no scan of the backend pinned yet: it loads the column-delta map of each part
-- before it judges a granule, so a part whose rows an UPDATE patched is read with its new values (the zones of the part still hold the old ones) and the part after it, which no delta
-- touched, is not read through the map of the one before (R2-B4-01), with a time stride and the zones of the patched column pruning granules. Each scoped query runs first in a new
-- backend (\c), so that no part is pinned and the sparse scan reads it; the twin heap table without the index gives the answer.
-- requires: build col
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
CREATE TABLE sp_scope (dim_id int NOT NULL, tenant_id int NOT NULL);
CREATE UNIQUE INDEX sp_scope_key ON sp_scope (tenant_id, dim_id);
INSERT INTO sp_scope SELECT d, CASE WHEN d <= 3 THEN 1 ELSE 2 END FROM generate_series(1, 200) d;
CREATE TABLE sp (id int NOT NULL, dim_id int, day date, metric int) WITH (autovacuum_enabled = false);
CREATE TABLE sp_h (id int NOT NULL, dim_id int, day date, metric int);
INSERT INTO sp SELECT i, 1 + (i / 50) % 200, date '2024-01-01' + (i / 10000) * 40, i % 1000 FROM generate_series(1, 40000) i;
INSERT INTO sp_h SELECT * FROM sp;
SET sift.test_limits = 'f2_granule_rows=1024';
CREATE INDEX sp_col ON sp USING sift_col (id, dim_id, day, metric) WITH (key_order = 'id', time_slice = '1 month', scope = 'tenant_id: dim_id -> sp_scope(dim_id, tenant_id) using sp_scope_key');
VACUUM (FREEZE, ANALYZE) sp, sp_scope;
-- the rows of tenant 1 are in every part (one a month): the update patches those of the first only
UPDATE sp SET metric = metric + 5000 WHERE id < 10000 AND dim_id <= 3;
UPDATE sp_h SET metric = metric + 5000 WHERE id < 10000 AND dim_id <= 3;
CREATE FUNCTION sp_q(pred text, tbl text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config(s, (tbl = 'sp_h')::text, true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan']) s;
	EXECUTE format('SELECT format(''%%s rows, sum %%s'', count(*), sum(metric)) FROM %I WHERE dim_id IN (SELECT dim_id FROM sp_scope WHERE tenant_id = 1) %s', tbl, pred) INTO r;
	RETURN r;
END $$;

\c -
SET sift.test_limits = 'f2_granule_rows=1024';
SELECT sp_q('', 'sp') AS sift, sp_q('', 'sp_h') AS heap;
\c -
SET sift.test_limits = 'f2_granule_rows=1024';
SELECT sp_q('AND metric > 4000', 'sp') AS sift, sp_q('AND metric > 4000', 'sp_h') AS heap;
\c -
SET sift.test_limits = 'f2_granule_rows=1024';
SELECT sp_q('AND metric < 1000', 'sp') AS sift, sp_q('AND metric < 1000', 'sp_h') AS heap;
\c -
SET sift.test_limits = 'f2_granule_rows=1024';
SELECT sp_q('AND day >= date ''2024-02-01'' AND metric < 1000', 'sp') AS sift, sp_q('AND day >= date ''2024-02-01'' AND metric < 1000', 'sp_h') AS heap;
\c -
SET sift.test_limits = 'f2_granule_rows=1024';
SELECT sp_q('AND day < date ''2024-02-01'' AND metric > 4000', 'sp') AS sift, sp_q('AND day < date ''2024-02-01'' AND metric > 4000', 'sp_h') AS heap;

DROP FUNCTION sp_q(text, text);
DROP TABLE sp, sp_h, sp_scope;

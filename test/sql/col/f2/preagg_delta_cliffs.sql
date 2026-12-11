-- Delta-subtraction preagg unlocks on Format 2.0:
--   1. Finite float_sum compensated subtraction (and NaN/Inf and agg_exact_float fallbacks)
--   2. map_dim >= 0 JSONB map-key / dimension-grouped delta subtraction
--   3. 2-bit saturating multiplicity in SIFT_PDIST_I64_LIST (<= 64 distinct values)
--   4. SIFT_GVIS_PER_ROW (unsettled inserter XIDs alongside dead rows) delta subtraction
CREATE EXTENSION dblink;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.agg_force = on;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION check_delta(q text, OUT stored bool, OUT delta bool, OUT parity bool)
LANGUAGE plpgsql AS $$
DECLARE
	l text;
	n_pre int := 0;
	n_del int := 0;
	a text;
	b text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		n_pre := n_pre + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
		n_del := n_del + coalesce(substring(l from '(\d+) corrected for dead rows')::int, 0);
	END LOOP;
	stored := n_pre > 0;
	delta := n_del > 0;
	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO b;
	SET LOCAL sift.enable_agg = on;
	parity := a IS NOT DISTINCT FROM b;
END $$;

-- 1. Finite float_sum delta-subtraction + NaN/Inf and agg_exact_float fallbacks
CREATE TABLE facts_f (id int, dim1_id int, val_f float8, pad text) WITH (autovacuum_enabled = false);
INSERT INTO facts_f
SELECT i, i % 5,
       CASE WHEN i = 8249 THEN 'NaN'::float8
            WHEN i = 8299 THEN 'Infinity'::float8
            WHEN i = 8349 THEN '-Infinity'::float8
            ELSE (i % 64) * 0.25 - 4.0 END,
       repeat('x', 80)
FROM generate_series(1, 9000) i;
CREATE INDEX facts_f_idx ON facts_f USING sift_col (id, dim1_id, val_f, pad) WITH (key_order = 'id', preagg = 'cube(dim1_id)');
VACUUM (FREEZE, ANALYZE) facts_f;

-- Granule 0 (id 1..8192) has only finite floats; granule 1 (id 8193..9000) has NaN/+-Inf in dim1_id=4
DELETE FROM facts_f WHERE id IN (5, 6, 7, 15, 16, 17, 8199);
VACUUM (INDEX_CLEANUP ON) facts_f;
SELECT 'float_grouped_finite' AS label, * FROM check_delta('SELECT dim1_id, count(*), sum(val_f), avg(val_f) FROM facts_f WHERE id <= 8192 GROUP BY dim1_id');
SELECT 'float_global_finite' AS label, * FROM check_delta('SELECT count(*), sum(val_f), avg(val_f) FROM facts_f WHERE id <= 8192 AND dim1_id = 0');
SELECT 'float_nonfinite_cell' AS label, * FROM check_delta('SELECT dim1_id, count(*), sum(val_f), avg(val_f) FROM facts_f WHERE id > 8192 AND dim1_id = 4 GROUP BY dim1_id');

DELETE FROM facts_f WHERE id = 8299;
VACUUM (INDEX_CLEANUP ON) facts_f;
SELECT 'float_nonfinite_deleted' AS label, * FROM check_delta('SELECT dim1_id, count(*), sum(val_f) FROM facts_f WHERE id > 8192 AND dim1_id = 4 GROUP BY dim1_id');

SET sift.agg_exact_float = on;
SELECT 'float_exact_guc_fallback' AS label, * FROM check_delta('SELECT count(*), sum(val_f) FROM facts_f WHERE id <= 8192 AND dim1_id = 0');
RESET sift.agg_exact_float;

-- 2. map_dim >= 0 JSONB dimension grouping with ndead > 0
CREATE TABLE events_map (id int, dim1_id int, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO events_map
SELECT i, i % 5,
       CASE WHEN i % 13 = 0 THEN NULL
            WHEN i % 11 = 0 THEN '{}'::jsonb
            WHEN i % 7 = 0 THEN '{"k1":null}'::jsonb
            ELSE jsonb_build_object('k1', (i % 8) * 0.5, 'k2', (i % 16) * 0.25) END
FROM generate_series(1, 4000) i;
CREATE INDEX events_map_idx ON events_map USING sift_col (id, dim1_id, metrics)
WITH (key_order = 'id', paths = 'metrics.* float8', preagg = 'cube(dim1_id); rollup(metrics.*)');
VACUUM (FREEZE, ANALYZE) events_map;

DELETE FROM events_map WHERE id IN (10, 12, 30, 42, 50);
VACUUM (INDEX_CLEANUP ON) events_map;
SELECT 'map_dim0_global' AS label, * FROM check_delta($q$SELECT count(*), sum((metrics->>'k1')::float8), avg((metrics->>'k1')::float8), sum((metrics->>'k2')::float8) FROM events_map$q$);
SELECT 'map_dim1_grouped' AS label, * FROM check_delta($q$SELECT dim1_id, count(*), sum((metrics->>'k1')::float8), avg((metrics->>'k2')::float8) FROM events_map GROUP BY dim1_id$q$);
SELECT 'map_dim1_minmax_nonextreme' AS label, * FROM check_delta($q$SELECT dim1_id, min((metrics->>'k1')::float8), max((metrics->>'k1')::float8), count(*) FROM events_map WHERE dim1_id = 1 GROUP BY dim1_id$q$);

DELETE FROM events_map WHERE id = 16;
VACUUM (INDEX_CLEANUP ON) events_map;
SELECT 'map_dim1_minmax_repeated_extreme' AS label, * FROM check_delta($q$SELECT dim1_id, min((metrics->>'k1')::float8), max((metrics->>'k1')::float8), count(*) FROM events_map WHERE dim1_id = 1 GROUP BY dim1_id$q$);

-- 3. 2-bit saturating multiplicity in small SIFT_PDIST_I64_LIST cells
CREATE TABLE entities (id int, dim1_id int, entity_id int) WITH (autovacuum_enabled = false);
INSERT INTO entities
SELECT i, i % 4,
       CASE WHEN i = 4 THEN 10
            WHEN i IN (8, 12) THEN 20
            WHEN i IN (16, 20, 24, 28) THEN 30
            ELSE (i % 5) + 1 END
FROM generate_series(1, 4000) i;
CREATE INDEX entities_idx ON entities USING sift_col (id, dim1_id, entity_id) WITH (key_order = 'id', preagg = 'cube(dim1_id; distinct(entity_id))');
VACUUM (FREEZE, ANALYZE) entities;

DELETE FROM entities WHERE id = 4;
VACUUM (INDEX_CLEANUP ON) entities;
SELECT 'dist_mult1_removed' AS label, * FROM check_delta('SELECT dim1_id, count(DISTINCT entity_id), count(*) FROM entities GROUP BY dim1_id');

DELETE FROM entities WHERE id IN (8, 16);
VACUUM (INDEX_CLEANUP ON) entities;
SELECT 'dist_mult2_and_sat_retained' AS label, * FROM check_delta('SELECT dim1_id, count(DISTINCT entity_id), count(*) FROM entities GROUP BY dim1_id');

DELETE FROM entities WHERE id = 12;
VACUUM (INDEX_CLEANUP ON) entities;
SELECT 'dist_mult2_exhausted' AS label, * FROM check_delta('SELECT dim1_id, count(DISTINCT entity_id), count(*) FROM entities GROUP BY dim1_id');

DELETE FROM entities WHERE id IN (20, 24);
VACUUM (INDEX_CLEANUP ON) entities;
SELECT 'dist_sat_multi_delete_fallback' AS label, * FROM check_delta('SELECT dim1_id, count(DISTINCT entity_id), count(*) FROM entities GROUP BY dim1_id');

-- 4. SIFT_GVIS_PER_ROW (unsettled inserter XIDs alongside dead rows) on sift_table
CREATE TABLE facts_tbl (id int PRIMARY KEY, dim1_id int, entity_id int, val_i int8, val_f float8)
USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts_tbl', 'preagg', 'cube(dim1_id; distinct(entity_id))') IS NOT NULL AS option_set;
INSERT INTO facts_tbl
SELECT i, i % 5, i % 12, i % 100, (i % 32) * 0.5
FROM generate_series(1, 2000) i;

SELECT dblink_connect('holder', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('holder', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT cnt FROM dblink('holder', 'SELECT count(*) FROM facts_tbl') AS h(cnt bigint);

DELETE FROM facts_tbl WHERE id BETWEEN 101 AND 120;

SELECT dblink_connect('reader', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT cnt FROM dblink('reader', 'SELECT count(*) FROM facts_tbl') AS r(cnt bigint);

INSERT INTO facts_tbl
SELECT i, i % 5, i % 12, i % 100, (i % 32) * 0.5
FROM generate_series(2001, 2050) i;
SELECT sift.table_maintain('facts_tbl') IS NOT NULL AS maintained;

SELECT dblink_exec('reader', 'SET max_parallel_workers_per_gather = 0');
SELECT dblink_exec('reader', 'SET sift.agg_force = on');
SELECT q.label, p.stored, p.delta, p.parity
FROM (VALUES
	('gvis_global', 'SELECT count(*), sum(val_i), sum(val_f) FROM facts_tbl'),
	('gvis_grouped', 'SELECT dim1_id, count(*), sum(val_i), sum(val_f) FROM facts_tbl GROUP BY dim1_id'),
	('gvis_distinct', 'SELECT dim1_id, count(DISTINCT entity_id), count(*) FROM facts_tbl GROUP BY dim1_id')
) q(label, sql_q),
LATERAL dblink('reader', format('SELECT * FROM check_delta(%L)', q.sql_q)) AS p(stored bool, delta bool, parity bool)
ORDER BY q.label;

SELECT dblink_exec('reader', 'COMMIT');
SELECT dblink_exec('holder', 'COMMIT');
SELECT dblink_disconnect('holder');

-- Verify > 15% unseen fallback and SERIALIZABLE fallback
CREATE TABLE facts_tbl2 (id int PRIMARY KEY, dim1_id int, val_i int8)
USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts_tbl2', 'preagg', 'cube(dim1_id)') IS NOT NULL AS option_set;
INSERT INTO facts_tbl2 SELECT i, i % 5, i % 100 FROM generate_series(1, 2000) i;

SELECT dblink_exec('reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT cnt FROM dblink('reader', 'SELECT count(*) FROM facts_tbl2') AS r(cnt bigint);
INSERT INTO facts_tbl2 SELECT i, i % 5, i % 100 FROM generate_series(2001, 2500) i;
SELECT sift.table_maintain('facts_tbl2') IS NOT NULL AS maintained_over15;

SELECT dblink_exec('reader', 'SET max_parallel_workers_per_gather = 0');
SELECT dblink_exec('reader', 'SET sift.agg_force = on');
SELECT 'gvis_over15_fallback' AS label, stored, delta, parity
FROM dblink('reader', 'SELECT * FROM check_delta(''SELECT dim1_id, count(*), sum(val_i) FROM facts_tbl2 GROUP BY dim1_id'')')
AS p(stored bool, delta bool, parity bool);
SELECT dblink_exec('reader', 'COMMIT');

SELECT dblink_exec('reader', 'BEGIN ISOLATION LEVEL SERIALIZABLE');
SELECT dblink_exec('reader', 'SET max_parallel_workers_per_gather = 0');
SELECT dblink_exec('reader', 'SET sift.agg_force = on');
SELECT 'gvis_serializable_fallback' AS label, stored, delta, parity
FROM dblink('reader', 'SELECT * FROM check_delta(''SELECT dim1_id, count(*), sum(val_i) FROM facts_tbl2 GROUP BY dim1_id'')')
AS p(stored bool, delta bool, parity bool);
SELECT dblink_exec('reader', 'COMMIT');
SELECT dblink_disconnect('reader');

-- 5. Signed zeros: -0.0 and +0.0 compare equal, but an extreme counts only the rows with its bits
CREATE TABLE facts_z (id int, dim1_id int, f float8) WITH (autovacuum_enabled = false);
INSERT INTO facts_z VALUES (1, 1, '-0'), (2, 1, '0'), (3, 1, '0'), (4, 2, '0'), (5, 2, '-0'), (6, 2, '-0'),
	(7, 3, '-0'), (8, 3, '0'), (9, 3, '0'), (10, 4, '-0'), (11, 4, '0'), (12, 5, '0'), (13, 5, '-0');
INSERT INTO facts_z SELECT i, 0, i FROM generate_series(14, 1000) i;
CREATE INDEX facts_z_idx ON facts_z USING sift_col (id, dim1_id, f) WITH (key_order = 'id', preagg = 'cube(dim1_id)');
VACUUM (FREEZE, ANALYZE) facts_z;
DELETE FROM facts_z WHERE id IN (1, 4, 8, 9, 10, 12);
VACUUM (INDEX_CLEANUP ON) facts_z;
\pset format unaligned
SELECT 'signed_zero_extremes' AS label, * FROM check_delta('SELECT dim1_id, float8send(min(f)) AS min_bits, float8send(max(f)) AS max_bits FROM facts_z WHERE dim1_id > 0 GROUP BY dim1_id');
SELECT dim1_id, float8send(min(f)) AS min_bits, float8send(max(f)) AS max_bits FROM facts_z WHERE dim1_id > 0 GROUP BY dim1_id ORDER BY 1;
\pset format aligned

-- a zero extreme that other rows with its bits still hold is corrected without a rescan
CREATE TABLE facts_z2 (LIKE facts_z) WITH (autovacuum_enabled = false);
INSERT INTO facts_z2 VALUES (1, 1, '-0'), (2, 1, '-0'), (3, 1, '-0');
INSERT INTO facts_z2 SELECT i, 0, i FROM generate_series(4, 1000) i;
CREATE INDEX facts_z2_idx ON facts_z2 USING sift_col (id, dim1_id, f) WITH (key_order = 'id', preagg = 'cube(dim1_id)');
VACUUM (FREEZE, ANALYZE) facts_z2;
DELETE FROM facts_z2 WHERE id = 1;
VACUUM (INDEX_CLEANUP ON) facts_z2;
\pset format unaligned
SELECT 'signed_zero_repeated_extreme' AS label, * FROM check_delta('SELECT dim1_id, float8send(min(f)) AS min_bits, float8send(max(f)) AS max_bits FROM facts_z2 GROUP BY dim1_id');
\pset format aligned

DROP TABLE facts_f, events_map, entities, facts_tbl, facts_tbl2, facts_z, facts_z2;
DROP FUNCTION check_delta(text);
DROP EXTENSION dblink;

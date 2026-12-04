-- A number of a jsonb document that an int4 leaf cannot hold (3.5, 2.5: not integral) is an overflow slot the scan rechecks as the query reads it: a cast of the member to an
-- integer rounds as numeric_int4 and numeric_int8 do, and 1e2 is 100. The node answers what the heap answers. It reads the cast from PostgreSQL 18 on, where a JSON null
-- casts to NULL: before, it raises, which the leaf does not tell, and the heap answers (jsonb_int_recheck_1.out).
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
\set VERBOSITY terse

CREATE TABLE t (id int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO t SELECT i, jsonb_build_object('k', i % 10) FROM generate_series(1, 20000) i;
INSERT INTO t VALUES (20001, '{"k": 3.5}'), (20002, '{"k": 1e2}'), (20003, '{"k": 2.5}'), (20004, '{"k": -2.5}');
CREATE INDEX t_idx ON t USING sift_col (id, doc) WITH (key_order = 'id', paths = 'doc.k int4');
VACUUM ANALYZE t;

SELECT sift_helpers.plan_label($$SELECT sum((doc->'k')::int4), sum((doc->'k')::int8) FROM t$$) AS plan;
SELECT sum((doc->'k')::int4) AS int4_sum, sum((doc->'k')::int8) AS int8_sum FROM t;
SELECT id, (doc->'k')::int4 AS int4, (doc->'k')::int8 AS int8 FROM t WHERE id > 20000 ORDER BY id;
SET sift.enable_agg = off;
SELECT sum((doc->'k')::int4) AS int4_sum, sum((doc->'k')::int8) AS int8_sum FROM t;
RESET sift.enable_agg;

DROP TABLE t;
DROP EXTENSION pg_sift_helpers;

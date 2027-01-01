-- Short text values (up to 12 bytes) of a shredded jsonb member leaf are stored inline inside SiftStrView.
-- Grouping by doc->'flag' or doc['flag'] must read the view while it is alive, returning the same groups as heap execution
-- for 2-, 4- and 12-byte inline strings as well as 13-byte out-of-line strings, JSON null and missing keys.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
\set VERBOSITY terse

CREATE TABLE t (id int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO t
SELECT i,
       CASE i % 6
           WHEN 0 THEN '{"flag": "no"}'::jsonb
           WHEN 1 THEN '{"flag": "ok"}'::jsonb
           WHEN 2 THEN '{"flag": "four"}'::jsonb
           WHEN 3 THEN '{"flag": "twelve_bytes"}'::jsonb
           WHEN 4 THEN '{"flag": "thirteen_byte"}'::jsonb
           ELSE '{}'::jsonb
       END
FROM generate_series(1, 1200) i;
INSERT INTO t VALUES (1201, '{"flag": null}'), (1202, '{"flag": ""}');
CREATE INDEX t_idx ON t USING sift_col (id, doc) WITH (key_order = 'id', paths = 'doc.flag text');
VACUUM ANALYZE t;

SELECT sift_helpers.plan_label($$SELECT doc -> 'flag' AS flag, count(*) AS n FROM t GROUP BY 1 ORDER BY 1$$) AS plan_arrow;
SELECT doc -> 'flag' AS flag, count(*) AS n FROM t GROUP BY 1 ORDER BY 1;

SELECT sift_helpers.plan_label($$SELECT doc['flag'] AS flag, count(*) AS n FROM t GROUP BY 1 ORDER BY 1$$) AS plan_subscript;
SELECT doc['flag'] AS flag, count(*) AS n FROM t GROUP BY 1 ORDER BY 1;

SET sift.enable_agg = off;
SELECT doc -> 'flag' AS flag, count(*) AS n FROM t GROUP BY 1 ORDER BY 1;
RESET sift.enable_agg;

DROP TABLE t;
DROP EXTENSION pg_sift_helpers;

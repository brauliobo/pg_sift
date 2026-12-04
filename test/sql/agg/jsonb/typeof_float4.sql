-- The float4 cast of a key next to a test of its JSON type (`FILTER (WHERE jsonb_typeof(doc->'v') = 'number')`, `CASE WHEN jsonb_typeof(...)`): the rows the test leaves out hold a
-- string the cast raises for, which PostgreSQL never casts, so the aggregate scan reads both or keeps the normal plan (src/agg/qual/jsonb.c, src/agg/jsonb_order.c). Over one table and
-- over a star join with a lookup dimension, on a Format 2 and a Format 1 index: each case prints whether the rows (or the error) with sift.enable_agg on and off agree, and whether a
-- Sift node ran it.
-- requires: build col
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
\ir test/common/sql/agg/base.sql
\ir test/common/sql/agg/same.sql

CREATE TABLE jf (id int, g int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO jf SELECT i, i % 5, CASE i % 10 WHEN 0 THEN jsonb_build_object('v', 'x') WHEN 1 THEN '{}' ELSE jsonb_build_object('v', (i % 13) / 4.0) END
FROM generate_series(1, 3000) i;
CREATE TABLE jf1 (LIKE jf) WITH (autovacuum_enabled = false);
INSERT INTO jf1 SELECT * FROM jf;
SET sift.test_create_format1 = off;
CREATE INDEX jf_col ON jf USING sift_col (id, g, doc) WITH (paths = 'doc.v float4');
SET sift.test_create_format1 = on;
CREATE INDEX jf1_col ON jf1 USING sift_col (id, g, doc) WITH (paths = 'doc.v float4');
RESET sift.test_create_format1;
CREATE TABLE dd (g int PRIMARY KEY, name text);
INSERT INTO dd SELECT g, 'n' || g FROM generate_series(0, 4) g;
VACUUM (FREEZE, ANALYZE) jf, jf1, dd;

SELECT t, k, same(replace(q, '@T', t)), runs_in_scan(replace(q, '@T', t)) FROM (VALUES ('jf'), ('jf1')) f(t), (VALUES
 (1, 'SELECT g, sum((doc->>''v'')::float4) FILTER (WHERE jsonb_typeof(doc->''v'') = ''number'') FROM @T GROUP BY g'),
 (2, 'SELECT g, sum(CASE WHEN jsonb_typeof(doc->''v'') = ''number'' THEN (doc->>''v'')::float4 END) FROM @T GROUP BY g'),
 (3, 'SELECT dd.name, sum((doc->>''v'')::float4) FILTER (WHERE jsonb_typeof(doc->''v'') = ''number'') FROM @T JOIN dd ON @T.g = dd.g GROUP BY 1'),
 (4, 'SELECT dd.name, sum(CASE WHEN jsonb_typeof(doc->''v'') = ''number'' THEN (doc->>''v'')::float4 END) FROM @T JOIN dd ON @T.g = dd.g GROUP BY 1'),
 (5, 'SELECT dd.name, max((doc->>''v'')::float4) FILTER (WHERE jsonb_typeof(doc->''v'') IN (''number'', ''null'')), count(*) FROM @T JOIN dd ON @T.g = dd.g GROUP BY 1'),
 (6, 'SELECT dd.name, sum((doc->>''v'')::float4) FROM @T JOIN dd ON @T.g = dd.g WHERE jsonb_typeof(doc->''v'') = ''number'' GROUP BY 1'),
 (7, 'SELECT dd.name, sum((doc->>''v'')::float4) FROM @T JOIN dd ON @T.g = dd.g GROUP BY 1')) v(k, q) ORDER BY t, k;

DROP TABLE jf, jf1, dd;
DROP FUNCTION same(text), runq(text, bool), outcome(text, bool), runs_in_scan(text), pushed(text);

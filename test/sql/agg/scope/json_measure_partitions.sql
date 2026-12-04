-- A JSON measure whose path is an integer leaf in one partition and a float leaf in the other: the cubes of the two keep its values as int64 and as float8 bits,
-- so the partitions are not merged as one summary. MIN, MAX, SUM and AVG of the float8 cast and MIN and MAX of the numeric cast of the path equal the heap's,
-- over the table and over each partition, with -0.0, NaN and the infinities among the float values.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE jm_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO jm_pairs SELECT m, 1 + m % 4 FROM generate_series(1, 40) m;
CREATE TABLE jm (id int NOT NULL, member_id int NOT NULL, at date NOT NULL, doc jsonb NOT NULL) PARTITION BY RANGE (id);
CREATE TABLE jm_1 PARTITION OF jm FOR VALUES FROM (0) TO (100000) WITH (autovacuum_enabled = false);
CREATE TABLE jm_2 PARTITION OF jm FOR VALUES FROM (100000) TO (200000) WITH (autovacuum_enabled = false);
INSERT INTO jm SELECT g, 1 + g % 40, DATE '2025-01-01' + g % 90, jsonb_build_object('v', 3000000000 - g * 7) FROM generate_series(1, 3000) g;
INSERT INTO jm SELECT 100000 + g, 1 + g % 40, DATE '2025-01-01' + g % 90, jsonb_build_object('v', -1.25 - (g % 9) * 0.5) FROM generate_series(1, 3000) g;
INSERT INTO jm VALUES (110001, 2, '2025-01-05', '{"v": -0.0}'), (110002, 3, '2025-01-06', '{"v": 0.0}');
CREATE INDEX ON jm_1 USING sift_col (id, member_id, at, doc) WITH (paths = 'doc.v int8', scope = 'key_id: member_id -> jm_pairs(member_id, key_id)');
CREATE INDEX ON jm_2 USING sift_col (id, member_id, at, doc) WITH (paths = 'doc.v float8', scope = 'key_id: member_id -> jm_pairs(member_id, key_id)');
VACUUM ANALYZE jm, jm_pairs;

CREATE FUNCTION pg_temp.same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; l text; read text := '-';
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		read := coalesce(substring(l from 'Custom Scan \((Sift Scope [A-Za-z]+)\)'), read);
	END LOOP;
	EXECUTE 'SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (' || q || ') r' INTO b;
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' || read;
END $$;

CREATE TABLE jm_q (n int PRIMARY KEY, q text);
INSERT INTO jm_q VALUES
	(1, 'SELECT p.key_id, date_trunc(''month'', f.at::timestamp) m, count(*), min((f.doc->>''v'')::float8), max((f.doc->>''v'')::float8), sum((f.doc->>''v'')::float8), avg((f.doc->>''v'')::float8) FROM %s f JOIN jm_pairs p ON p.member_id = f.member_id WHERE p.key_id IN (2, 3) GROUP BY 1, 2'),
	(2, 'SELECT min((f.doc->>''v'')::numeric), max((f.doc->>''v'')::numeric) FROM %s f JOIN jm_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2'),
	(3, 'SELECT p.key_id, count(*), min((f.doc->>''v'')::float8), max((f.doc->>''v'')::float8), sum((f.doc->>''v'')::float8), avg((f.doc->>''v'')::float8) FROM %s f JOIN jm_pairs p ON p.member_id = f.member_id WHERE p.key_id IN (2, 3) GROUP BY 1');
\set check 'SELECT t, n, pg_temp.same(format(q, t)) FROM jm_q, unnest(ARRAY[''jm'', ''jm_1'', ''jm_2'']) t ORDER BY 1, 2'
:check;

-- the float partition holds NaN and the infinities (text values of the path that its float8 cast reads)
INSERT INTO jm VALUES (120001, 2, '2025-02-01', '{"v": "NaN"}'), (120002, 3, '2025-02-02', '{"v": "Infinity"}'), (120003, 3, '2025-02-03', '{"v": "-Infinity"}');
VACUUM ANALYZE jm;
DELETE FROM jm_q WHERE n <> 3;
:check;

DROP TABLE jm_q, jm, jm_pairs;

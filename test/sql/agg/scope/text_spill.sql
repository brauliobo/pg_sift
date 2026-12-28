\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
SET timezone = 'UTC';
CREATE TABLE labels (member int, label text, PRIMARY KEY(member, label));
INSERT INTO labels SELECT i, repeat(md5(i::text), 7) FROM generate_series(1,128) i;
CREATE TABLE readings (id int, member int, day date, amount int) PARTITION BY RANGE(id);
CREATE TABLE readings_a PARTITION OF readings FOR VALUES FROM (0) TO (2048);
CREATE TABLE readings_b PARTITION OF readings FOR VALUES FROM (2048) TO (4096);
INSERT INTO readings SELECT i, 1 + i % 128, DATE '2024-01-01' + i / 128, i FROM generate_series(0,4095) i;
CREATE INDEX ON readings_a USING sift_col(member,day,amount) WITH (scope = 'label: member -> labels(member, label)');
CREATE INDEX ON readings_b USING sift_col(member,day,amount) WITH (scope = 'label: member -> labels(member, label)');
VACUUM ANALYZE readings, labels;
SET work_mem = '64kB';
SELECT string_agg(quote_literal(label), ',') AS keys FROM labels \gset
CREATE TEMP VIEW grouped AS SELECT label, sum(amount) AS total FROM readings JOIN labels USING(member)
WHERE label IN (:keys) GROUP BY label;
DO $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, FORMAT JSON) SELECT * FROM grouped' INTO j;
    IF j #>> '{0,Plan,Scope Source}' IS DISTINCT FROM 'Stored summary' OR
       coalesce((j #>> '{0,Plan,Temp Written Blocks}')::int, 0) = 0 THEN
        RAISE EXCEPTION 'expected a stored summary spill';
    END IF;
END $$;
CREATE TEMP TABLE actual AS TABLE grouped;
DROP VIEW grouped;
SET sift.enable_agg = off;
SELECT count(*) = 128 AND bool_and(a.total = b.total) AS exact FROM actual a
JOIN (SELECT label, sum(amount) AS total FROM readings JOIN labels USING(member) GROUP BY label) b USING(label);
DROP TABLE actual, readings, labels;
SELECT count(*) = 1 AND bool_and(backend_visits > 0) AS visited FROM sift._test_phases()
WHERE phase_id = 'agg.scope.buffer' AND unit = 'count' AND resource_id IN ('merge_sort_begin.visits');
DROP EXTENSION pg_sift_test, pg_sift;

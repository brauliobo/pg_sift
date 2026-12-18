-- A parallel CREATE INDEX or REINDEX writes granules as full as a serial build, and queries read as few of them
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET min_parallel_table_scan_size = 0;

CREATE TABLE ev (id bigint, ent int, ts int, v int) WITH (autovacuum_enabled = false, parallel_workers = 4);
-- 10 granules of the default size: at 4MB a parallel build splits these keys by its memory budget
INSERT INTO ev SELECT i, hashint4(i) & 255, i, hashint4(i * 7) % 1000 FROM generate_series(1, 81920) i;
VACUUM (FREEZE, ANALYZE) ev;

CREATE FUNCTION granules_read(q text) RETURNS int LANGUAGE sql AS $$ SELECT sift_helpers.plan_granules_read(sift_helpers.plan_text(q, true)) $$;
CREATE TABLE shape (idx text, mem text, workers int, how text, granules int8, rel_bytes int8, entity_reads int, window_reads int, entity_sum int8, window_sum int8, launched int);

CREATE PROCEDURE measure(idx text, mem text, workers int, how text) LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE format('SET maintenance_work_mem = %L', mem);
	EXECUTE format('SET max_parallel_maintenance_workers = %s', workers);
	IF how = 'create' THEN
		EXECUTE format('DROP INDEX IF EXISTS %I', idx);
		EXECUTE format('CREATE INDEX %I ON ev USING sift_col (id, ent, ts, v)%s', idx,
					   CASE idx WHEN 'ev_keyed' THEN ' WITH (key_order = ''ent, ts'')' ELSE '' END);
	ELSE
		EXECUTE format('REINDEX INDEX %I', idx);
	END IF;
	INSERT INTO shape SELECT idx, mem, workers, how, (SELECT sum(granules) FROM sift.parts(idx::regclass)), pg_relation_size(idx),
		granules_read('SELECT sum(v) FROM ev WHERE ent = 7'), granules_read('SELECT sum(v) FROM ev WHERE ts BETWEEN 20000 AND 30000'),
		(SELECT sum(v) FROM ev WHERE ent = 7), (SELECT sum(v) FROM ev WHERE ts BETWEEN 20000 AND 30000),
		(SELECT workers_launched FROM sift._test_build_stats());
END $$;

DO $$
DECLARE
	idx text;
	mem text;
BEGIN
	FOREACH idx IN ARRAY ARRAY['ev_keyed', 'ev_plain'] LOOP
		FOREACH mem IN ARRAY ARRAY['4MB', '64MB'] LOOP
			CALL measure(idx, mem, 0, 'create');
			CALL measure(idx, mem, 2, 'create');
			CALL measure(idx, mem, 4, 'reindex');
		END LOOP;
	END LOOP;
END $$;

-- every parallel build against the serial build of the same index and memory
SELECT p.idx, p.mem, p.how, p.workers,
	   p.granules <= ceil(s.granules * 1.1) AS granules_near_serial,
	   p.rel_bytes <= ceil(s.rel_bytes * 1.1) AS size_near_serial,
	   p.entity_reads <= ceil(s.entity_reads * 1.1) AS entity_reads_near_serial,
	   p.window_reads <= ceil(s.window_reads * 1.1) AS window_reads_near_serial,
	   (p.entity_sum, p.window_sum) = (s.entity_sum, s.window_sum) AS same_answers
FROM shape p JOIN shape s USING (idx, mem)
WHERE s.workers = 0 AND p.workers > 0
ORDER BY 1, 2, 3, 4;

-- a granule of a column of elements holds as many elements as a granule holds rows, whatever the rows of a granule
CREATE TABLE docs (id int, doc jsonb) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO docs SELECT i, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('tag', i % 7), jsonb_build_object('tag', i % 11)))
FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) docs;
SET sift.test_limits = 'f2_granule_rows=256';
SET maintenance_work_mem = '64MB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX docs_serial ON docs USING sift_col (id, doc) WITH (key_order = 'id', paths = 'doc.items[]{tag int4}');
SET max_parallel_maintenance_workers = 2;
CREATE INDEX docs_parallel ON docs USING sift_col (id, doc) WITH (key_order = 'id', paths = 'doc.items[]{tag int4}');
SELECT (SELECT sum(granules) FROM sift.parts('docs_parallel')) <= ceil((SELECT sum(granules) FROM sift.parts('docs_serial')) * 1.1)
	AS element_granules_near_serial;
RESET sift.test_limits;

SELECT (SELECT sum(v) FROM ev WHERE ent = 7) = (SELECT DISTINCT entity_sum FROM shape) AS entity_sum_matches_heap,
	   (SELECT bool_or(launched > 0) FROM shape WHERE workers > 0) AS workers_launched;

DROP TABLE docs;
DROP TABLE ev, shape;
DROP PROCEDURE measure;
DROP FUNCTION granules_read;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

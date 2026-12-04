-- The hybrid reads of a BM25 index on a Format 2 sift_table whose sealed parts carry column deltas, with up to four workers: the top K by sift.score() (ORDER BY sift.score(ctid) DESC
-- LIMIT K, ties by id) and the hybrid aggregate of the hits read the values the deltas wrote, and an UPDATE of the text column is found by its new words and not by its old ones.
-- Every answer with sift.enable_agg on is the answer with it off (the plain plans of PostgreSQL); the nodes and the workers are read from EXPLAIN.
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET jit = off;
CREATE TABLE htp (id int PRIMARY KEY, dim_id int, metric int, body text NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO htp SELECT g, g % 23, (g * 37) % 1000,
	concat_ws(' ', CASE WHEN g % 2 = 0 THEN 'common' END, CASE WHEN g % 19 = 0 THEN 'alpha' END, CASE WHEN g % 47 = 0 THEN 'beta' END, 'doc' || (g % 31), 'w' || (g % 13))
FROM generate_series(1, 30000) g;
CREATE INDEX htp_bm25 ON htp USING sift (body);
SELECT busy FROM sift.table_maintain('htp');
VACUUM (ANALYZE) htp;
CREATE TABLE htp_addr AS SELECT id, ctid AS addr FROM htp WHERE id % 100 = 0;

-- column deltas of sealed parts: a measure and a key of the groups, then the text of a few rows
UPDATE htp SET metric = metric + 5000 WHERE id % 3 = 0;
UPDATE htp SET dim_id = 99 WHERE id % 17 = 0;
UPDATE htp SET body = body || ' fresh' WHERE id % 500 = 0;
UPDATE htp SET body = 'replaced common' WHERE id % 700 = 0;
SELECT count(*) AS moved FROM htp t JOIN htp_addr a USING (id) WHERE t.ctid <> a.addr AND t.id % 500 <> 0 AND t.id % 700 <> 0;

CREATE FUNCTION htp_par() RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('max_parallel_workers_per_gather', '4', true);
	PERFORM set_config('parallel_setup_cost', '0', true);
	PERFORM set_config('parallel_tuple_cost', '0', true);
	PERFORM set_config('min_parallel_table_scan_size', '0', true);
	PERFORM set_config('min_parallel_index_scan_size', '0', true);
END $$;
-- the first Sift node of q with sift.enable_agg on, whether a Gather started workers, and whether the rows are those with it off
CREATE FUNCTION htp_same(q text, OUT node text, OUT workers bool, OUT rows bigint, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE l text; a text[]; b text[];
BEGIN
	PERFORM htp_par();
	PERFORM set_config('sift.enable_agg', 'on', true);
	node := 'none';
	workers := false;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF node = 'none' AND l ~ 'Custom Scan \(Sift ' THEN node := substring(l from 'Custom Scan \((Sift [^)]+)\)'); END IF;
		IF l ~ 'Workers Launched: [1-9]' THEN workers := true; END IF;
	END LOOP;
	EXECUTE 'SELECT coalesce(array_agg(r::text ORDER BY r::text), ''{}'') FROM (' || q || ') r' INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT coalesce(array_agg(r::text ORDER BY r::text), ''{}'') FROM (' || q || ') r' INTO b;
	rows := cardinality(a);
	same := a = b;
END $$;

SELECT name, s.*
FROM (VALUES
	('top common',    'SELECT id, round(sift.score(ctid)::numeric, 5) AS s, metric, dim_id FROM htp WHERE body @@> ''common'' ORDER BY sift.score(ctid) DESC, id LIMIT 20'),
	('top filtered',  'SELECT id, round(sift.score(ctid)::numeric, 5) AS s, metric FROM htp WHERE metric > 5000 AND body @@> ''alpha OR beta'' ORDER BY sift.score(ctid) DESC, id LIMIT 15'),
	('top fresh',     'SELECT id, round(sift.score(ctid)::numeric, 5) AS s FROM htp WHERE body @@> ''fresh'' ORDER BY sift.score(ctid) DESC, id LIMIT 100'),
	('top replaced',  'SELECT id, round(sift.score(ctid)::numeric, 5) AS s FROM htp WHERE body @@> ''replaced'' ORDER BY sift.score(ctid) DESC, id LIMIT 100'),
	('old words',     'SELECT count(*) FROM htp WHERE id % 700 = 0 AND body @@> ''doc0 OR doc1 OR doc2 OR w0 OR w1'''),
	('groups common', 'SELECT dim_id, count(*), sum(metric), max(metric) FROM htp WHERE body @@> ''common'' GROUP BY dim_id'),
	('groups alpha',  'SELECT dim_id, count(*), sum(metric), round(avg(sift.score(ctid))::numeric, 4) FROM htp WHERE body @@> ''alpha'' GROUP BY dim_id')
) q(name, q), LATERAL htp_same(q.q) s
ORDER BY name;

-- the same after a VACUUM folds the deltas
VACUUM htp;
SELECT name, s.rows, s.same
FROM (VALUES
	('top common',    'SELECT id, round(sift.score(ctid)::numeric, 5) AS s, metric, dim_id FROM htp WHERE body @@> ''common'' ORDER BY sift.score(ctid) DESC, id LIMIT 20'),
	('groups common', 'SELECT dim_id, count(*), sum(metric), max(metric) FROM htp WHERE body @@> ''common'' GROUP BY dim_id')
) q(name, q), LATERAL htp_same(q.q) s
ORDER BY name;

DROP TABLE htp, htp_addr;
DROP FUNCTION htp_same(text), htp_par();

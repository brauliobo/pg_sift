-- Parallel ranked complement queries (alpha OR NOT missing) must not double-score units or emit duplicate rows.
CREATE EXTENSION pg_sift;
\ir test/common/sql/bm25/plan.sql

CREATE TABLE docs (id int PRIMARY KEY, body text, pad text)
	WITH (autovacuum_enabled = off, fillfactor = 70, parallel_workers = 3);
ALTER TABLE docs ALTER COLUMN pad SET STORAGE PLAIN;

INSERT INTO docs
SELECT i,
	CASE
		WHEN i <= 10 THEN 'rare ' || repeat('filler ', i % 3)
		WHEN i <= 600 THEN 'alpha ' || repeat('filler ', i % 5)
		ELSE 'beta ' || repeat('filler ', i % 4)
	END,
	repeat('x', 1500)
FROM generate_series(1, 3200) i;

CREATE INDEX docs_idx ON docs USING sift (body) WITH (write_buffer_limit = 64);

INSERT INTO docs
SELECT 3200 + i, 'alpha ' || repeat('filler ', i % 5), repeat('x', 1500)
FROM generate_series(1, 200) i;
SELECT sift.promote('docs_idx') IS NOT NULL AS promoted;

INSERT INTO docs
SELECT 3400 + i, 'alpha tail ' || repeat('filler ', i % 3), repeat('x', 1500)
FROM generate_series(1, 50) i;
DELETE FROM docs WHERE id % 23 = 0;
VACUUM ANALYZE docs;

CREATE FUNCTION run_mode(sql_text text, mode text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.parallel_scan', 'on', true);
	PERFORM set_config('max_parallel_workers_per_gather', CASE WHEN mode LIKE 'par%' THEN '3' ELSE '0' END, true);
	PERFORM set_config('parallel_setup_cost', '0', true);
	PERFORM set_config('parallel_tuple_cost', '0', true);
	PERFORM set_config('min_parallel_index_scan_size', '0', true);
	PERFORM set_config('parallel_leader_participation', (mode <> 'par_workers')::text, true);
	EXECUTE sql_text INTO r;
	RETURN r;
END $$;

SELECT run_mode('SELECT sift_plan(''SELECT id FROM docs WHERE body @@> ''''alpha OR NOT missing'''' ORDER BY sift.score(ctid) DESC, id LIMIT 25'')', 'par')
	LIKE '%Parallel Custom Scan (Sift BM25 Search)%' AS parallel_search;

WITH par AS (
	SELECT id
	FROM (
		SELECT unnest(string_to_array(run_mode(
			'SELECT string_agg(id::text, '','') FROM (SELECT id FROM docs WHERE body @@> ''alpha OR NOT missing'' ORDER BY sift.score(ctid) DESC, id LIMIT 25) t',
			'par'), ','))::int AS id
	) x
),
ser AS (
	SELECT unnest(string_to_array(run_mode(
		'SELECT string_agg(id::text, '','') FROM (SELECT id FROM docs WHERE body @@> ''alpha OR NOT missing'' ORDER BY sift.score(ctid) DESC, id LIMIT 25) t',
		'ser'), ','))::int AS id
),
par_w AS (
	SELECT unnest(string_to_array(run_mode(
		'SELECT string_agg(id::text, '','') FROM (SELECT id FROM docs WHERE body @@> ''alpha OR NOT missing'' ORDER BY sift.score(ctid) DESC, id LIMIT 25) t',
		'par_workers'), ','))::int AS id
)
SELECT (SELECT count(*) FROM par) = 25 AS got_25,
	(SELECT count(DISTINCT id) FROM par) = 25 AS distinct_25,
	(SELECT array_agg(id) FROM par) = (SELECT array_agg(id) FROM ser) AS same_par_ser,
	(SELECT array_agg(id) FROM par_w) = (SELECT array_agg(id) FROM ser) AS same_parw_ser;

SELECT q,
	run_mode(format('SELECT string_agg(id::text || '':'' || round(s::numeric, 4)::text, '','') FROM (SELECT id, sift.score(ctid) AS s FROM docs WHERE body @@> %L ORDER BY sift.score(ctid) DESC, id LIMIT 25) t', q), 'par')
		IS NOT DISTINCT FROM
	run_mode(format('SELECT string_agg(id::text || '':'' || round(s::numeric, 4)::text, '','') FROM (SELECT id, sift.score(ctid) AS s FROM docs WHERE body @@> %L ORDER BY sift.score(ctid) DESC, id LIMIT 25) t', q), 'ser') AS same_limit,
	run_mode(format('SELECT string_agg(id::text || '':'' || round(s::numeric, 4)::text, '','' ORDER BY s DESC, id) FROM (SELECT id, sift.score(ctid) AS s FROM docs WHERE body @@> %L ORDER BY sift.score(ctid) DESC FETCH FIRST 25 ROWS WITH TIES) t', q), 'par')
		IS NOT DISTINCT FROM
	run_mode(format('SELECT string_agg(id::text || '':'' || round(s::numeric, 4)::text, '','' ORDER BY s DESC, id) FROM (SELECT id, sift.score(ctid) AS s FROM docs WHERE body @@> %L ORDER BY sift.score(ctid) DESC FETCH FIRST 25 ROWS WITH TIES) t', q), 'ser') AS same_ties
FROM unnest(ARRAY['alpha OR NOT missing', 'rare OR NOT missing', 'NOT missing']) q
ORDER BY q;

DROP FUNCTION run_mode(text, text), sift_plan(text);
DROP TABLE docs;
DROP EXTENSION pg_sift;

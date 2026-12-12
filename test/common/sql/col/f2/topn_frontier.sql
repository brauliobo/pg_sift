\pset format unaligned
\pset tuples_only on
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET work_mem = '1MB';
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET enable_seqscan = off;
SET enable_sort = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;

CREATE FUNCTION pg_temp.check_ranked(ordering text, g int, cap int DEFAULT 64) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	q text := 'SELECT id, score FROM ranked ORDER BY ' || ordering;
	plan jsonb;
	node jsonb;
	pushed jsonb;
	native jsonb;
	scanned int;
	pushes int;
	pops int;
	cmp int;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, BUFFERS, WAL, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	node := jsonb_path_query_first(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Top-N")');
	scanned := (node->>'Granules Scanned')::int;
	pushes := (node->>'Frontier Pushes')::int;
	pops := (node->>'Frontier Pops')::int;
	cmp := (node->>'Frontier Comparisons')::int;
	IF NOT ((node->>'Actual Rows')::numeric > 0 AND (node->>'Top-N Candidate Rows')::int >= 5
			AND scanned BETWEEN 1 AND g AND (node->>'Actual Loops')::int = 1
			AND (node->>'Frontier Tokens')::int BETWEEN 1 AND cap
			AND (node->>'Frontier Capacity')::int = cap
			AND (node->>'Frontier Bytes')::int BETWEEN 1 AND 32768
			AND (node->>'Source Metadata Bytes')::int BETWEEN 1 AND 131072
			AND (node->>'Tie Buffer Bytes')::int BETWEEN 0 AND 262144
			AND (node->>'Source Live Bytes')::int + (node->>'Frontier Bytes')::int
				+ (node->>'Tie Buffer Bytes')::int BETWEEN 1 AND 1048576
			AND pushes BETWEEN 1 AND g + 2 + (g + 31) / 32 AND pops BETWEEN 1 AND pushes
			AND cmp BETWEEN 0 AND 13 * (pushes + pops)
			AND (node->>'Temp Read Blocks')::int = 0
			AND (node->>'Temp Written Blocks')::int = 0 AND (node->>'WAL Bytes')::bigint = 0) IS TRUE THEN
		RAISE EXCEPTION 'unexpected Top-N at % granules for %: %', g, ordering, plan;
	END IF;
	IF ordering = 'score DESC, id LIMIT 5' AND NOT (scanned = 5 AND cmp > 0
			AND node->>'Phase ID' = 'agg.topn.f2.expand' AND node->>'Resource ID' = 'frontier.tokens'
			AND (node->>'Unsorted Granules')::int = g AND (node->>'Key Rows')::int = scanned * 64
			AND scanned + (node->>'Granules Pruned')::int = g) IS TRUE THEN
		RAISE EXCEPTION 'unexpected unsorted scan: %', node;
	END IF;
	IF ordering = 'id LIMIT 5' AND scanned <> 1 THEN
		RAISE EXCEPTION 'ordered scan lost pruning: %', node;
	END IF;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO pushed;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL enable_seqscan = on;
	SET LOCAL enable_sort = on;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO native;
	IF ordering LIKE '%WITH TIES' THEN
		IF (node->>'Tie Buffer Bytes')::int = 0 THEN
			RAISE EXCEPTION 'missing ties: %', node;
		END IF;
		SELECT jsonb_agg(x ORDER BY x) INTO pushed FROM jsonb_array_elements(pushed) x;
		SELECT jsonb_agg(x ORDER BY x) INTO native FROM jsonb_array_elements(native) x;
	END IF;
	IF pushed IS DISTINCT FROM native OR EXISTS (
		(SELECT * FROM jsonb_array_elements(pushed) EXCEPT ALL SELECT * FROM jsonb_array_elements(native))
		UNION ALL
		(SELECT * FROM jsonb_array_elements(native) EXCEPT ALL SELECT * FROM jsonb_array_elements(pushed))
	) THEN
		RAISE EXCEPTION 'Top-N mismatch for %: % vs %', ordering, pushed, native;
	END IF;
	RETURN true;
END $$;

CREATE TABLE ranked (id int, score int) WITH (autovacuum_enabled = false);
SELECT 'DROP INDEX IF EXISTS ranked_idx', 'TRUNCATE ranked',
	format('INSERT INTO ranked SELECT i, i %% 64 FROM generate_series(1, %s) i', n),
	'CREATE INDEX ranked_idx ON ranked USING sift_col (id, score) WITH (key_order = ''id'')',
	'VACUUM (FREEZE, ANALYZE) ranked',
	format('SELECT count(*) = 1 AND min(level) > 0 AND sum(rows) = %s AND sum(granules) = %s FROM sift.parts(''ranked_idx'')', n, n/64),
	format('SELECT pg_temp.check_ranked(''score DESC, id LIMIT 5'', %s)', n/64)
FROM (VALUES (2048), (8192), (32768)) sizes(n) ORDER BY n = 8192, n \gexec

SELECT pg_temp.check_ranked('id LIMIT 5', 128);
SELECT pg_temp.check_ranked('score DESC, id DESC LIMIT 5 OFFSET 7', 128);
SELECT pg_temp.check_ranked('score DESC FETCH FIRST 5 ROWS WITH TIES', 128);
SET sift.test_limits = 'f2_granule_rows=64,topn_frontier=16';
SELECT pg_temp.check_ranked('score DESC, id LIMIT 5', 128, 16);

DELETE FROM ranked WHERE id = 63;
UPDATE ranked SET score = NULL WHERE id = 8192;
VACUUM (FREEZE, ANALYZE) ranked;
SELECT pg_temp.check_ranked('score DESC NULLS FIRST, id LIMIT 5', 128, 16);
SELECT pg_temp.check_ranked('score DESC NULLS LAST, id LIMIT 5', 128, 16);

DROP INDEX ranked_idx;
UPDATE ranked SET score = CASE WHEN id = 8191 THEN 100 WHEN id <= 64 THEN 80 ELSE 0 END;
CREATE INDEX ranked_idx ON ranked USING sift_col (id, score) WITH (key_order = 'id');
VACUUM (FREEZE, ANALYZE) ranked;
SELECT pg_temp.check_ranked('score DESC, id ASC LIMIT 5', 128, 16);
DROP TABLE ranked;

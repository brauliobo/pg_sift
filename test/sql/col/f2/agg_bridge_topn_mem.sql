-- Test #28: bridge.c bounded per-run memory on cursor FETCH 5 and topn.c part release + pre-theta key_leaf[0]-first decode.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;

CREATE TABLE items (id int, tag text, score int, k1 float8, body text) WITH (autovacuum_enabled = false);
CREATE INDEX items_idx ON items USING sift_col (id, tag, body, score, k1)
	WITH (key_order = 'id');

-- 40 uncompacted parts in one partition:
-- Batch 0 holds the top-5 scores (21000..21004, so theta = 21000).
-- Batches 1..39 each hold one score=21001 row (deleted below so zone.max > theta) and 2499 rows with score < 21000.
CREATE PROCEDURE fill_parts() LANGUAGE plpgsql AS $$
DECLARE pad text;
BEGIN
	SELECT string_agg(md5(k::text), '') INTO pad FROM generate_series(1, 30) k;
	FOR b IN 0 .. 39 LOOP
		INSERT INTO items
		SELECT i,
			   't' || (i % 10),
			   CASE
				   WHEN b = 0 AND i <= 5 THEN 20999 + i
				   WHEN b > 0 AND i = 1 THEN 21001
				   ELSE i
			   END,
			   (b * 37 + i) * 1.1234567,
			   md5(b::text || ':' || i::text) || ':' || pad
		FROM generate_series(1, 2500) i;
		COMMIT;
	END LOOP;
END $$;
CALL fill_parts();
DROP PROCEDURE fill_parts();

DELETE FROM items WHERE score = 21001 AND id = 1;
CREATE TABLE probe (id int, tag text) WITH (autovacuum_enabled = false);
INSERT INTO probe SELECT g, CASE WHEN g <= 10 THEN 'hot' ELSE 'cold' END FROM generate_series(1, 200) g;
ANALYZE items, probe;

-- 1. Unsorted bridge (Sift Join Filter) cursor FETCH 5 across 40 uncompacted parts must keep bridge memory < 2 MB.
SET sift.enable_agg = on;
SET enable_seqscan = off;
SET enable_nestloop = off;
SET enable_mergejoin = off;

BEGIN;
DECLARE c1 CURSOR FOR
	SELECT f.id, f.score, f.body
	FROM items f
	JOIN probe d ON f.id = d.id
	WHERE d.tag = 'hot';
DO $$
DECLARE
	c refcursor := 'c1';
	r record;
	n int := 0;
BEGIN
	FOR i IN 1..5 LOOP
		FETCH c INTO r;
		EXIT WHEN NOT FOUND;
		IF r.id < 1 OR r.id > 10 OR r.score <= 0 OR octet_length(r.body) <> 993 THEN
			RAISE EXCEPTION 'unexpected row from c1: id=%, score=%, len=%', r.id, r.score, octet_length(r.body);
		END IF;
		n := n + 1;
	END LOOP;
	IF n <> 5 THEN
		RAISE EXCEPTION 'expected 5 rows from c1, got %', n;
	END IF;
END $$;
SELECT count(*) > 0 AND coalesce(sum(used_bytes), 0) < 2 * 1024 * 1024 AS unsorted_bridge_mem_under_2mb
FROM pg_backend_memory_contexts
WHERE name LIKE 'sift f2 agg%' OR name = 'sift f2 run';
CLOSE c1;
COMMIT;

RESET enable_nestloop;
RESET enable_mergejoin;

-- 2. Sorted bridge (Sift Streaming Aggregate) cursor FETCH 5 across 40 uncompacted parts must keep bridge memory < 2 MB.
SET sift.agg_force = on;
BEGIN;
DECLARE c2 CURSOR FOR
	SELECT id, count(body), sum(score)
	FROM items
	GROUP BY id
	ORDER BY id;
FETCH 5 FROM c2;
SELECT coalesce(sum(used_bytes), 0) < 2 * 1024 * 1024 AS sorted_bridge_mem_under_2mb
FROM pg_backend_memory_contexts
WHERE name LIKE 'sift f2 agg%' OR name = 'sift f2 run';
CLOSE c2;
COMMIT;

-- 3. Top-N ORDER BY score DESC, k1 LIMIT 5 decodes key_leaf[0] first when theta is active and skips non-key decode on pruned rows.
SET enable_sort = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;

CREATE FUNCTION topn_blocks(q text, OUT blocks bigint, OUT is_topn bool)
LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	is_topn := j::text ~ '"Custom Plan Provider": "Sift Top-N"';
	blocks := (
		SELECT coalesce(sum(coalesce((n->>'Shared Hit Blocks')::bigint, 0) + coalesce((n->>'Shared Read Blocks')::bigint, 0)), -1)
		FROM jsonb_path_query(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Top-N")') n
	);
END $$;

SELECT a.is_topn AS key_only_topn,
	   b.is_topn AS with_tie_key_topn,
	   b.blocks <= a.blocks + 8 AS topn_skips_nonkey_blocks
FROM topn_blocks('SELECT id, score FROM items ORDER BY score DESC LIMIT 5') a,
	 topn_blocks('SELECT id, score, k1 FROM items ORDER BY score DESC, k1 LIMIT 5') b;

SELECT id, score FROM items ORDER BY score DESC, k1 LIMIT 5;
SET sift.enable_agg = off;
RESET enable_seqscan;
RESET enable_sort;
RESET enable_indexscan;
RESET enable_bitmapscan;
RESET enable_indexonlyscan;
SELECT id, score FROM items ORDER BY score DESC, k1 LIMIT 5;
RESET sift.agg_force;
RESET sift.enable_agg;

DROP FUNCTION topn_blocks(text);
DROP TABLE probe, items;

\set ECHO none
\ir test/common/sql/col/f2/topn_frontier.sql

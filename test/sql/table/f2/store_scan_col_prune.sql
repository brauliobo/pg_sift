-- Test #25: sift_f2_store_scan column-pruned granule load, two-phase view load, and live|maybe wide blob pruning.
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;

CREATE TABLE items (
	id int,
	tag text,
	score int,
	c1 int,
	c2 int,
	c3 int,
	c4 int,
	c5 int,
	c6 int,
	c7 int,
	c8 int,
	body text
) USING sift_table WITH (autovacuum_enabled = false);

-- Build one ~19 KB incompressible payload and insert 2,500 rows (each body spills to out-of-line blob pages).
WITH base AS (
	SELECT string_agg(md5(k::text), '') AS s FROM generate_series(1, 600) k
)
INSERT INTO items
SELECT g,
	   't' || (g % 10),
	   (g * 7919) % 1000,
	   g, g + 1, g + 2, g + 3, g + 4, g + 5, g + 6, g + 7,
	   g::text || ':' || base.s
FROM generate_series(1, 2500) g, base;

VACUUM (FREEZE, ANALYZE) items;

CREATE FUNCTION scan_blocks(q text, OUT blocks bigint, OUT is_sift bool)
LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	is_sift := j::text ~ '"Custom Plan Provider": "Sift ';
	blocks := (
		SELECT coalesce(sum(coalesce((n->>'Shared Hit Blocks')::bigint, 0) + coalesce((n->>'Shared Read Blocks')::bigint, 0)), -1)
		FROM jsonb_path_query(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift ")') n
	);
END $$;

CREATE FUNCTION agg_matches(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	RETURN a = b;
END $$;

SELECT (pg_table_size('items') / current_setting('block_size')::bigint) AS total_blocks \gset
SELECT :total_blocks > 5000 AS table_has_wide_blobs;

-- Selective aggregate on tag/score must prune body & unused columns and read < 25% of table blocks.
SELECT is_sift, blocks < :total_blocks / 4 AS reads_under_25_pct,
	   agg_matches('SELECT tag, count(*), sum(score) FROM items WHERE tag = ''t3'' GROUP BY tag') AS agg_exact
FROM scan_blocks('SELECT tag, count(*), sum(score) FROM items WHERE tag = ''t3'' GROUP BY tag');

-- Point-filtered aggregate reading body must only fetch the surviving row's wide blob (< 50 blocks).
SELECT is_sift, blocks < 50 AS point_reads_under_50,
	   agg_matches('SELECT count(*), sum(octet_length(body)) FROM items WHERE id = 500') AS point_exact
FROM scan_blocks('SELECT count(*), sum(octet_length(body)) FROM items WHERE id = 500');

-- Same after a delete and a column-delta update.
DELETE FROM items WHERE id = 501;
UPDATE items SET tag = 't9' WHERE id = 502;
SELECT is_sift, blocks < 50 AS dml_reads_under_50,
	   agg_matches('SELECT count(*), sum(octet_length(body)) FROM items WHERE id = 500') AS dml_exact
FROM scan_blocks('SELECT count(*), sum(octet_length(body)) FROM items WHERE id = 500');

DROP FUNCTION scan_blocks(text), agg_matches(text);
DROP TABLE items;
DROP EXTENSION pg_sift;

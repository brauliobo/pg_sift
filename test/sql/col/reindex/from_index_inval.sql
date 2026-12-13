-- Format 1 REINDEX from the replaced index under relcache invalidation:
-- colb_old_open must hold a private SiftColRel across old_state's segment opens,
-- and sift_col_rel_file_view must own its copy of rd_options. Also exercises
-- col_costestimate's single-lookup leaf_stats+zones path after REINDEX.
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET sift.test_create_format1 = on;
SET sift.col_build_source = auto;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE ri_inv (id int PRIMARY KEY, g int NOT NULL, v int NOT NULL, pad text NOT NULL)
	WITH (autovacuum_enabled = false, fillfactor = 70);
INSERT INTO ri_inv SELECT i, i % 10, i, repeat('x', 60) FROM generate_series(1, 200) i;
CREATE INDEX ri_inv_x ON ri_inv USING sift_col (id, g, v) WITH (key_cut = 'id');
VACUUM (FREEZE, ANALYZE) ri_inv;
UPDATE ri_inv SET v = v + 1 WHERE id <= 10;

DO $$
BEGIN
	IF coalesce((SELECT max_val::int > 0 FROM pg_settings WHERE name = 'debug_discard_caches'), false) THEN
		EXECUTE 'SET debug_discard_caches = 1';
	END IF;
END $$;
SET sift.test_col_rel_inval = on;
SET sift.test_col_from_index_forced = on;
REINDEX INDEX ri_inv_x;
SHOW sift.test_col_from_index_used;
RESET sift.test_col_from_index_forced;
RESET sift.test_col_rel_inval;
DO $$
BEGIN
	IF coalesce((SELECT max_val::int > 0 FROM pg_settings WHERE name = 'debug_discard_caches'), false) THEN
		EXECUTE 'RESET debug_discard_caches';
	END IF;
END $$;

SELECT sift.col_verify('ri_inv_x', true)::text = '' AS verified;

SET sift.enable_agg = on;
SELECT string_agg(g || ':' || n || ':' || s, ' ' ORDER BY g) AS idx_ans
FROM (SELECT g, count(*) n, sum(v) s FROM ri_inv GROUP BY g) q \gset
SET sift.enable_agg = off;
SELECT string_agg(g || ':' || n || ':' || s, ' ' ORDER BY g) AS heap_ans
FROM (SELECT g, count(*) n, sum(v) s FROM ri_inv GROUP BY g) q \gset
SELECT :'idx_ans' = :'heap_ans' AS agg_matches;

SET sift.enable_agg = on;
SET enable_seqscan = off;
SELECT id, g, v FROM ri_inv WHERE id = 5;
RESET enable_seqscan;

DROP TABLE ri_inv;
DROP EXTENSION pg_sift_test;

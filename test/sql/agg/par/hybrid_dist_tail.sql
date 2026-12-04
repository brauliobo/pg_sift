-- A parallel Sift Hybrid Aggregate (a text search with columns of sift_col) of no keys that counts DISTINCT values beside an aggregate that keeps its values (percentile_cont, mode,
-- array_agg) runs in one process, as the parallel Sift Aggregate does: the answers are the heap's.
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE docs (id int NOT NULL, tenant_id int NOT NULL, category_id int, body text NOT NULL, counter_a int) WITH (autovacuum_enabled = false);
INSERT INTO docs SELECT g, (g - 1) / 25 + 1, g % 23, concat_ws(' ', CASE WHEN g % 2 = 0 THEN 'common' END, 'doc' || g % 31), (g * 37) % 1000 FROM generate_series(1, 36000) g;
CREATE INDEX docs_bm25 ON docs USING sift (body);
CREATE INDEX docs_col ON docs USING sift_col (id, tenant_id, category_id, counter_a) WITH (key_order = 'tenant_id, id');
VACUUM (FREEZE, ANALYZE) docs;

CREATE FUNCTION same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a text; b text; BEGIN
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT row(r.*)::text FROM (' || q || ') r' INTO a;
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'SELECT row(r.*)::text FROM (' || q || ') r' INTO b;
	RETURN a = b;
END $$;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET sift.test_agg_par_min_rows = 0;
SELECT agg, same(format('SELECT count(DISTINCT category_id), %s FROM docs WHERE body @@> ''common''', agg))
FROM (VALUES ('percentile_cont(0.5) WITHIN GROUP (ORDER BY counter_a)'), ('mode() WITHIN GROUP (ORDER BY counter_a % 7)'), ('array_length(array_agg(counter_a), 1)')) v(agg)
ORDER BY agg;

DROP FUNCTION same(text);
DROP TABLE docs;

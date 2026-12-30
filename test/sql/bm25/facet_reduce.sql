-- Identical ordered counts through covering doc-values and the keyword dictionary.
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET sift.format_version = '2.1';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '2MB';
CREATE TABLE facet_rows (body text, v32 text, v128 text, v512 text, v2048 text, pad text STORAGE PLAIN);
INSERT INTO facet_rows
SELECT CASE WHEN i >= 4094 THEN 'common missing' ELSE 'common' END,
	CASE WHEN i = 4095 THEN '' WHEN i < 4094 THEN 'v' || lpad((i % 32)::text, 4, '0') END,
	'v' || lpad((i % 128)::text, 4, '0'), 'v' || lpad((i % 512)::text, 4, '0'),
	'v' || lpad((i % 2048)::text, 4, '0'), repeat('p', 4100)
FROM generate_series(0, 4095) i;
CREATE INDEX facet_body ON facet_rows USING sift (body);
CREATE INDEX facet_col ON facet_rows USING sift_col (v32, v128, v512, v2048);
CREATE INDEX facet_v32 ON facet_rows USING sift (v32) WITH (analyzer = keyword);
CREATE INDEX facet_v128 ON facet_rows USING sift (v128) WITH (analyzer = keyword);
CREATE INDEX facet_v512 ON facet_rows USING sift (v512) WITH (analyzer = keyword);
CREATE INDEX facet_v2048 ON facet_rows USING sift (v2048) WITH (analyzer = keyword);
VACUUM FREEZE ANALYZE facet_rows;
SET sift.enable_scan = off;
SET sift.enable_agg = off;
CREATE FUNCTION facet_check(k int, chunks int, q text, lim int, show_nulls bool) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	kw regclass := ('facet_v' || k)::regclass;
	version text;
	stats jsonb;
BEGIN
	PERFORM set_config('sift.test_limits', 'bm25_facet_chunk_sbs=' || 16 / chunks || ',bm25_facet_sort_kb=64', true);
	EXECUTE format($sql$
		CREATE TEMP TABLE wanted ON COMMIT DROP AS
		SELECT v, count(*), row_number() OVER (ORDER BY count(*) DESC, v COLLATE "C") AS pos
		FROM (SELECT nullif(%I, '') AS v FROM facet_rows WHERE body @@> $1) s
		WHERE $2 OR v IS NOT NULL GROUP BY v ORDER BY pos LIMIT $3
	$sql$, 'v' || k) USING q, show_nulls, lim;
	FOREACH version IN ARRAY ARRAY['2.1','2.0'] LOOP
		PERFORM set_config('sift.format_version', version, true);
		PERFORM sift._test_read_stats(true);
		CREATE TEMP TABLE got ON COMMIT DROP AS
			SELECT * FROM sift.facets('facet_body', kw, q, lim, show_nulls) WITH ORDINALITY;
		SELECT jsonb_object_agg(key, value) INTO stats FROM sift._test_read_stats();
		IF (stats @> CASE WHEN version = '2.1' THEN
				jsonb_build_object('f2_facets', 1, 'f2_facet_fallbacks', 0, 'facet_f2_chunks', chunks,
					'facet_f2_sbs', CASE WHEN q = 'missing' THEN 1 ELSE 16 END)
			ELSE jsonb_build_object('f2_facets', 0, 'f2_facet_fallbacks', 1, 'facet_dict_chunks', chunks)
			END) IS NOT TRUE
		OR (stats->>'facet_sort_kb')::int IS DISTINCT FROM 64
		OR (version = '2.0' AND chunks = 1 AND NOT stats @> jsonb_build_object(
			'facet_partials', 0, 'facet_handoff_bytes', 0, 'facet_partial_disk_kb', 0))
		OR ((stats->>'facet_partials')::int > 0 AND (stats->>'facet_handoff_bytes')::int IS DISTINCT FROM 17 * k)
		OR (stats->>'facet_partials')::int <> (stats->>'facet_visits')::int
		OR (stats->>'facet_comparisons')::int > (stats->>'facet_visits')::int
		OR NOT stats @> jsonb_build_object('facet_emitted', CASE WHEN q = 'missing' THEN 0 ELSE k END,
			'facet_nulls', (k = 32 AND show_nulls)::int)
		OR (k = 2048 AND ((stats->>'facet_visits')::int <> 4096 OR
			(stats->>'facet_partial_disk_kb')::int <= 0 OR (stats->>'facet_final_disk_kb')::int <= 0))
		OR EXISTS ((TABLE got EXCEPT ALL TABLE wanted) UNION ALL (TABLE wanted EXCEPT ALL TABLE got)) THEN
			RAISE EXCEPTION 'facet mismatch for % chunks % format % query %: %', k, chunks, version, q, stats;
		END IF;
		DROP TABLE got;
	END LOOP;
	DROP TABLE wanted;
END $$;
DO $$
BEGIN
	PERFORM facet_check(k, chunks, 'common', NULL, true)
	FROM (VALUES (32,1), (32,4), (32,16), (128,4), (512,4), (2048,4)) t(k, chunks);
	PERFORM facet_check(32, 4, 'common', 5, false);
	PERFORM facet_check(32, 1, 'missing', NULL, true);
	PERFORM facet_check(32, 1, 'missing', NULL, false);
END $$;
INSERT INTO facet_rows (body, v32) VALUES ('other', 'v0000');
DO $$
BEGIN
	PERFORM sift.promote('facet_v32');
	PERFORM facet_check(32, 1, 'common', NULL, true);
	IF (SELECT value FROM sift._test_read_stats() WHERE key = 'facet_opens') IS DISTINCT FROM 1 THEN
		RAISE EXCEPTION 'expected an empty keyword buffer';
	END IF;
END $$;
SET work_mem = '64kB';
DO $$
BEGIN
	IF (SELECT count(*) = 2048 AND sum(count) = 4096
		FROM sift.facets('facet_body', 'facet_v2048', 'common', NULL, true)) IS NOT TRUE THEN
		RAISE EXCEPTION 'incomplete spilled facet counts';
	END IF;
END $$;
DROP FUNCTION facet_check(int, int, text, int, bool);
DROP TABLE facet_rows;
RESET sift.enable_scan;
RESET sift.enable_agg;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
DROP EXTENSION pg_sift_test;

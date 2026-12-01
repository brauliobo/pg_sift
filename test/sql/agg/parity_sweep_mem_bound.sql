\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET work_mem = '64kB';
SET enable_seqscan = off;
SET enable_hashagg = off;
SET enable_sort = off;

-- 400k sorted rows across ~49 granules plus 50 L0 rows spanning every granule.
CREATE TABLE facts (id int, k int, payload text) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i, (i - 1) / 5, repeat('p', 32) || (i % 97)
-- 400k rows (~49 granules) force sweep across ~50 bands exceeding hash memory.
FROM generate_series(1, 400000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, k, payload);
VACUUM (FREEZE, ANALYZE) facts;

INSERT INTO facts
SELECT 400000 + i, (i - 1) * 1600 + 2, 'l0-' || i
FROM generate_series(1, 50) i;

SELECT count(*) * 0 AS reset_mem FROM sift._test_mem_highwater(true) \gset

CREATE FUNCTION pg_temp.sweep_check() RETURNS TABLE (matching boolean, bounded boolean, nonempty boolean) LANGUAGE plpgsql AS $$
DECLARE
	q text := 'SELECT * FROM (SELECT k, payload, count(*) FROM facts GROUP BY k, payload ORDER BY k) q LIMIT 10';
	q_top text := 'SELECT k, payload, count(*) FROM facts GROUP BY k, payload ORDER BY k LIMIT 10';
	want text;
	got text;
	want_top text;
	got_top text;
	hw_peak bigint;
	ctx_peak bigint;
BEGIN
	SET LOCAL sift.enable_agg = off;
	SET LOCAL enable_seqscan = on;
	SET LOCAL enable_hashagg = on;
	SET LOCAL enable_sort = on;
	EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY k, payload) FROM (%s) r', q) INTO want;
	EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY k, payload) FROM (%s) r', q_top) INTO want_top;

	SET LOCAL sift.enable_agg = on;
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_hashagg = off;
	SET LOCAL enable_sort = off;
	PERFORM count(*) FROM sift._test_mem_highwater(true);
	EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY k, payload) FROM (%s) r', q) INTO got;
	EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY k, payload) FROM (%s) r', q_top) INTO got_top;
	SELECT coalesce(max(peak), 0) INTO hw_peak FROM sift._test_mem_highwater(false);

	DECLARE
		c CURSOR FOR SELECT k, payload, count(*) FROM facts GROUP BY k, payload ORDER BY k;
		r record;
	BEGIN
		OPEN c;
		FETCH c INTO r;
		SELECT coalesce(sum(total_bytes), 0) INTO ctx_peak
		FROM pg_backend_memory_contexts
		WHERE name LIKE 'sift agg%';
		CLOSE c;
	END;

	RETURN QUERY SELECT
		(got IS NOT DISTINCT FROM want) AND (got_top IS NOT DISTINCT FROM want_top),
		greatest(hw_peak, ctx_peak) < 16 * 1024 * 1024,
		want IS NOT NULL AND want <> '';
END $$;

SELECT * FROM pg_temp.sweep_check();

DROP TABLE facts;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;

-- Parallel COUNT(DISTINCT) with 2,048 rows and 600 KB text keys: o->recs flushes mid-batch at 32 MiB instead of growing SiftBytes past 1 GiB.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers = 8;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SET seq_page_cost = 10000;
SET sift.test_agg_par_min_rows = 0;
SET sift.test_limits = 'f2_granule_rows=2048';
SET work_mem = '256MB';

CREATE TABLE events (i int, k text, v int, pad text);
ALTER TABLE events ALTER COLUMN pad SET STORAGE PLAIN;
INSERT INTO events
WITH base AS (
	SELECT g, repeat('x', 600000) || lpad(g::text, 4, '0') AS k, repeat('p', 2500) AS pad
	FROM generate_series(0, 7) AS g
)
SELECT i, base.k, (i * 31) % 5003 AS v, base.pad
FROM generate_series(1, 2048) AS i
JOIN base ON base.g = i % 8;

CREATE INDEX events_col ON events USING sift_col (k, v);
VACUUM (ANALYZE, FREEZE) events;

CREATE FUNCTION check_wide_dist(q text, OUT parallel boolean, OUT same boolean) LANGUAGE plpgsql AS $f$
DECLARE
	pl text := '';
	ln text;
	par text;
	ref text;
BEGIN
	FOR ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		pl := pl || ln || E'\n';
	END LOOP;
	parallel := pl LIKE '%Gather%' AND pl LIKE '%Parallel Custom Scan (Sift Aggregate)%';
	EXECUTE 'SELECT string_agg(t::text, E''\n'') FROM (' || q || ') AS t' INTO par;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL max_parallel_workers_per_gather = 0;
	EXECUTE 'SELECT string_agg(t::text, E''\n'') FROM (' || q || ') AS t' INTO ref;
	same := par IS NOT DISTINCT FROM ref;
END $f$;

SELECT * FROM check_wide_dist('SELECT length(k) AS kl, dv, cnt FROM (SELECT k, count(DISTINCT v) AS dv, count(*) AS cnt FROM events GROUP BY k) s ORDER BY dv, cnt');

DROP FUNCTION check_wide_dist(text);
DROP TABLE events;
DROP EXTENSION pg_sift;

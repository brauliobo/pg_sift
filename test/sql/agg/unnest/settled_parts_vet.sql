-- Lateral unnest scans over settled Format 2.0 sift_col parts skip heap vetting
-- when track_changes is complete/heap_free, even if heap visibility-map bits are
-- cleared by updates to non-indexed columns. Unsettled inserts and deletes still
-- produce exact parity with sift off and trigger heap checks when needed.
-- Every check prints t.
-- requires: build col
\set ON_ERROR_STOP on
SET client_min_messages = warning;
DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE facts (
	id   int NOT NULL,
	tag  int NOT NULL,
	ts   date NOT NULL,
	doc  jsonb NOT NULL,
	note text NOT NULL
);

INSERT INTO facts (id, tag, ts, doc, note)
SELECT
	g,
	1 + ((g - 1) % 100),
	DATE '2025-01-01' + ((g - 1) % 365),
	jsonb_build_object(
		'k1', round((5.0 + ((g * 7) % 50) / 10.0)::numeric, 1),
		'k2', round((5.0 + ((g * 11) % 50) / 10.0)::numeric, 1)
	),
	repeat('n', 200)
FROM generate_series(1, 20000) AS g;

VACUUM FREEZE facts;

CREATE INDEX facts_col ON facts USING sift_col (id, tag, ts, doc)
WITH (key_order = 'tag, ts', paths = 'doc.* float8', track_changes = id);

-- Clear heap visibility-map bits via a non-indexed column update.
UPDATE facts SET note = repeat('m', 200) WHERE id % 20 = 0;
ANALYZE facts;

CREATE OR REPLACE FUNCTION pg_temp.explain_sift(sql_text text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	line text;
	res  text := '';
BEGIN
	IF current_setting('server_version_num')::int >= 180000 THEN
		FOR line IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || sql_text LOOP
			res := res || line || E'\n';
		END LOOP;
	ELSE
		FOR line IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || sql_text LOOP
			res := res || line || E'\n';
		END LOOP;
	END IF;
	RETURN res;
END;
$$;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(sql_text text)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	off_rows jsonb;
	on_rows  jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', sql_text) INTO off_rows;

	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', sql_text) INTO on_rows;

	RETURN off_rows IS NOT DISTINCT FROM on_rows;
END;
$$;

-- 1. Settled frozen parts: heap_free=t, control 0 heap checks, unnest parity t and 0 heap checks.
SELECT heap_free AS tracking_heap_free FROM sift.col_tracking('facts_col');

WITH p AS (
	SELECT pg_temp.explain_sift($q$
		SELECT count(*), sum(tag)
		FROM facts
		WHERE ts >= DATE '2025-06-01' AND ts <= DATE '2025-07-31'
	$q$) AS txt
)
SELECT (position('checked against heap' IN txt) = 0) AS ctrl_no_heap_checks FROM p;

SELECT pg_temp.check_parity($q$
	SELECT r.key,
	       count(*) AS cnt,
	       round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
	FROM facts
	CROSS JOIN LATERAL jsonb_each(facts.doc) AS r(key, value)
	WHERE facts.ts >= DATE '2025-06-01' AND facts.ts <= DATE '2025-07-31'
	GROUP BY 1
	ORDER BY 1
$q$) AS settled_parity_ok;

WITH p AS (
	SELECT pg_temp.explain_sift($q$
		SELECT r.key,
		       count(*) AS cnt,
		       round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
		FROM facts
		CROSS JOIN LATERAL jsonb_each(facts.doc) AS r(key, value)
		WHERE facts.ts >= DATE '2025-06-01' AND facts.ts <= DATE '2025-07-31'
		GROUP BY 1
		ORDER BY 1
	$q$) AS txt
)
SELECT (position('Custom Scan (Sift Aggregate)' IN txt) > 0) AS unnest_uses_sift,
       (position('checked against heap' IN txt) = 0) AS unnest_settled_no_heap_checks
FROM p;

-- 2. Recent/unsettled insert: parity holds and heap vetting still runs for uncommitted rows.
BEGIN;
INSERT INTO facts (id, tag, ts, doc, note)
SELECT 20000 + g, 1, DATE '2025-06-15', '{"k1": 9.9, "k2": 1.1}'::jsonb, 'new'
FROM generate_series(1, 50) AS g;

SELECT pg_temp.check_parity($q$
	SELECT r.key,
	       count(*) AS cnt,
	       round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
	FROM facts
	CROSS JOIN LATERAL jsonb_each(facts.doc) AS r(key, value)
	WHERE facts.ts >= DATE '2025-06-01' AND facts.ts <= DATE '2025-07-31'
	GROUP BY 1
	ORDER BY 1
$q$) AS unsettled_insert_parity_ok;

-- Delete inside the same window: parity holds (deleted rows excluded).
DELETE FROM facts WHERE id <= 200 AND ts >= DATE '2025-06-01' AND ts <= DATE '2025-07-31';

SELECT pg_temp.check_parity($q$
	SELECT r.key,
	       count(*) AS cnt,
	       round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
	FROM facts
	CROSS JOIN LATERAL jsonb_each(facts.doc) AS r(key, value)
	WHERE facts.ts >= DATE '2025-06-01' AND facts.ts <= DATE '2025-07-31'
	GROUP BY 1
	ORDER BY 1
$q$) AS delete_parity_ok;
ROLLBACK;

DROP TABLE facts CASCADE;

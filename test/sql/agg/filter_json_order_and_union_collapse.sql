-- FILTER conjunct order with JSONB casts (after jsonb_path_exists or another quiet conjunct)
-- and UNION ALL collapse with identical raising targetList expressions.
-- Verifies both Sift Aggregate plan selection and exact result/error parity against PostgreSQL.
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SET sift.agg_force = on;

CREATE TABLE fju_dim (
	id int PRIMARY KEY,
	flag_a boolean NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO fju_dim SELECT i, (i % 2 = 0) FROM generate_series(1, 20) i;

CREATE TABLE fju_facts (
	id bigint PRIMARY KEY,
	entity_id int NOT NULL,
	channel_id int NOT NULL,
	event_date date NOT NULL,
	inactive timestamp,
	metrics jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO fju_facts
SELECT
	i,
	1 + (i % 20),
	1 + (i % 20),
	(date '2025-01-01' + ((i * 3) % 700))::date,
	NULL,
	jsonb_build_object('v1', ((i % 10) + 1)::float8, 'v2', ((i % 5) + 1)::float8),
	CASE
		WHEN i % 3 = 0 THEN jsonb_build_array(jsonb_build_object('kind', 'a'), jsonb_build_object('kind', 'b'))
		WHEN i % 3 = 1 THEN jsonb_build_array(jsonb_build_object('kind', 'a'))
		ELSE '[]'::jsonb
	END
FROM generate_series(1, 4000) i;

CREATE INDEX fju_facts_col ON fju_facts USING sift_col (id, entity_id, channel_id, event_date, inactive, metrics, items)
	WITH (key_order = 'entity_id, event_date', paths = 'metrics.* float8, items[]{kind text}');

-- Variant with a malformed metrics.v1 on rows that should be skipped by preceding FILTER conjunct,
-- by the INNER JOIN, or by the UNION ALL arm WHERE range.
CREATE TABLE fju_guarded (LIKE fju_facts INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO fju_guarded SELECT * FROM fju_facts;
-- Row skipped by jsonb_path_exists (items has only kind='a', no kind='b')
INSERT INTO fju_guarded VALUES
	(10001, 1, 2, date '2026-03-15', NULL, '{"v1": "bad", "v2": 2.0}'::jsonb, '[{"kind": "a"}]'::jsonb),
-- Row skipped by INNER JOIN (channel_id=99 not in fju_dim) even though items has kind='b'
	(10002, 1, 99, date '2026-03-15', NULL, '{"v1": "bad", "v2": 2.0}'::jsonb, '[{"kind": "b"}]'::jsonb),
-- Row skipped by dim flag_a=false (channel_id=1 has flag_a=false)
	(10003, 1, 1, date '2026-03-15', NULL, '{"v1": "bad", "v2": 2.0}'::jsonb, '[{"kind": "a"}]'::jsonb),
-- Row outside UNION ALL arm date windows (2024-06-01)
	(10004, 1, 2, date '2024-06-01', NULL, '{"v1": "bad", "v2": 2.0}'::jsonb, '[{"kind": "b"}]'::jsonb);

CREATE INDEX fju_guarded_col ON fju_guarded USING sift_col (id, entity_id, channel_id, event_date, inactive, metrics, items)
	WITH (key_order = 'entity_id, event_date', paths = 'metrics.* float8, items[]{kind text}');

-- Variant with a malformed metrics.v1 on a row that matches join, date range, and kind='b' (must raise).
CREATE TABLE fju_raising (LIKE fju_facts INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO fju_raising SELECT * FROM fju_facts;
INSERT INTO fju_raising VALUES
	(20001, 1, 2, date '2026-03-15', NULL, '{"v1": "bad", "v2": 2.0}'::jsonb, '[{"kind": "b"}]'::jsonb);

CREATE INDEX fju_raising_col ON fju_raising USING sift_col (id, entity_id, channel_id, event_date, inactive, metrics, items)
	WITH (key_order = 'entity_id, event_date', paths = 'metrics.* float8, items[]{kind text}');

VACUUM ANALYZE fju_dim, fju_facts, fju_guarded, fju_raising;

CREATE FUNCTION fju_check(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	l text;
	aggs int := 0;
	a text;
	b text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		aggs := aggs + (l ~ 'Custom Scan \(Sift Aggregate\)')::int;
	END LOOP;
	BEGIN
		EXECUTE 'SELECT coalesce(md5(string_agg(r::text, ''|'' ORDER BY r::text)), ''empty'') FROM (' || q || ') r' INTO a;
	EXCEPTION WHEN OTHERS THEN
		a := 'ERR:' || SQLSTATE;
	END;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	BEGIN
		EXECUTE 'SELECT coalesce(md5(string_agg(r::text, ''|'' ORDER BY r::text)), ''empty'') FROM (' || q || ') r' INTO b;
	EXCEPTION WHEN OTHERS THEN
		b := 'ERR:' || SQLSTATE;
	END;
	RESET sift.enable_agg;
	RESET sift.enable_scan;
	RETURN format('aggs=%s %s%s',
		aggs,
		CASE WHEN a = b THEN 'same' ELSE format('DIFF(%s vs %s)', a, b) END,
		CASE WHEN a LIKE 'ERR:%' THEN ' ' || a ELSE '' END);
END $$;

CREATE TABLE fju_cases (n int PRIMARY KEY, label text NOT NULL, q text NOT NULL);
INSERT INTO fju_cases VALUES
	(1, 'filter: jsonb_path_exists then cast (join, clean)', $q$
		SELECT date_trunc('month', f.event_date)::date AS bucket,
		       count(*) FILTER (WHERE c.flag_a) AS eligible_n,
		       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "b")') IS TRUE) AS matched_n,
		       count(*) FILTER (
		         WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "b")') IS TRUE
		           AND (f.metrics->>'v1')::float8 > 6.0
		       ) AS matched_hi_n
		FROM fju_facts f
		INNER JOIN fju_dim c ON c.id = f.channel_id
		WHERE f.inactive IS NULL
		  AND f.event_date BETWEEN date '2026-01-01' AND date '2026-11-30'
		GROUP BY 1
		ORDER BY 1
	$q$),
	(2, 'filter: jsonb_path_exists then cast (single table, guarded bad row)', $q$
		SELECT date_trunc('month', f.event_date)::date AS bucket,
		       count(*) FILTER (
		         WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "b")') IS TRUE
		           AND (f.metrics->>'v1')::float8 > 6.0
		       ) AS matched_hi_n
		FROM fju_guarded f
		WHERE f.inactive IS NULL
		  AND f.event_date BETWEEN date '2026-01-01' AND date '2026-11-30'
		  AND f.id <> 10002
		GROUP BY 1
		ORDER BY 1
	$q$),
	(3, 'filter: jsonb_path_exists then cast (join, guarded bad rows)', $q$
		SELECT date_trunc('month', f.event_date)::date AS bucket,
		       count(*) FILTER (WHERE c.flag_a) AS eligible_n,
		       count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "b")') IS TRUE) AS matched_n,
		       count(*) FILTER (
		         WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "b")') IS TRUE
		           AND (f.metrics->>'v1')::float8 > 6.0
		       ) AS matched_hi_n
		FROM fju_guarded f
		INNER JOIN fju_dim c ON c.id = f.channel_id
		WHERE f.inactive IS NULL
		  AND f.event_date BETWEEN date '2026-01-01' AND date '2026-11-30'
		GROUP BY 1
		ORDER BY 1
	$q$),
	(4, 'filter: jsonb_path_exists then cast (join, raising row)', $q$
		SELECT date_trunc('month', f.event_date)::date AS bucket,
		       count(*) FILTER (
		         WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "b")') IS TRUE
		           AND (f.metrics->>'v1')::float8 > 6.0
		       ) AS matched_hi_n
		FROM fju_raising f
		INNER JOIN fju_dim c ON c.id = f.channel_id
		WHERE f.inactive IS NULL
		  AND f.event_date BETWEEN date '2026-01-01' AND date '2026-11-30'
		GROUP BY 1
		ORDER BY 1
	$q$),
	(5, 'filter: cast then jsonb_path_exists (guarded bad row still raises)', $q$
		SELECT date_trunc('month', f.event_date)::date AS bucket,
		       count(*) FILTER (
		         WHERE (f.metrics->>'v1')::float8 > 6.0
		           AND jsonb_path_exists(f.items, '$[*] ? (@.kind == "b")') IS TRUE
		       ) AS matched_hi_n
		FROM fju_guarded f
		INNER JOIN fju_dim c ON c.id = f.channel_id
		WHERE f.inactive IS NULL
		  AND f.event_date BETWEEN date '2026-01-01' AND date '2026-11-30'
		GROUP BY 1
		ORDER BY 1
	$q$),
	(6, 'filter: sum(cast) under jsonb_path_exists (join, guarded bad rows)', $q$
		SELECT date_trunc('month', f.event_date)::date AS bucket,
		       sum((f.metrics->>'v1')::float8) FILTER (
		         WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "b")') IS TRUE
		       ) AS matched_sum
		FROM fju_guarded f
		INNER JOIN fju_dim c ON c.id = f.channel_id
		WHERE f.inactive IS NULL
		  AND f.event_date BETWEEN date '2026-01-01' AND date '2026-11-30'
		GROUP BY 1
		ORDER BY 1
	$q$),
	(7, 'filter: dim flag then cast (join, guarded bad row)', $q$
		SELECT date_trunc('month', f.event_date)::date AS bucket,
		       count(*) FILTER (WHERE c.flag_a AND (f.metrics->>'v1')::float8 > 6.0) AS hi_n
		FROM fju_guarded f
		INNER JOIN fju_dim c ON c.id = f.channel_id
		WHERE f.inactive IS NULL
		  AND f.event_date BETWEEN date '2026-01-01' AND date '2026-11-30'
		  AND f.id <> 10001
		GROUP BY 1
		ORDER BY 1
	$q$),
	(8, 'union: 2-period raising targetList (clean)', $q$
		WITH merged AS (
		  SELECT 'p'::text AS slot,
		         date_trunc('month', f.event_date)::date AS bucket,
		         c.flag_a,
		         CASE WHEN (f.metrics->>'v1')::float8 > 6.0 THEN 'hi' ELSE 'lo' END AS tier,
		         jsonb_array_length(f.items) AS item_n,
		         f.items
		  FROM fju_facts f
		  INNER JOIN fju_dim c ON c.id = f.channel_id
		  WHERE f.inactive IS NULL
		    AND f.event_date BETWEEN date '2026-01-01' AND date '2026-06-30'
		  UNION ALL
		  SELECT 'q'::text AS slot,
		         date_trunc('month', f.event_date)::date AS bucket,
		         c.flag_a,
		         CASE WHEN (f.metrics->>'v1')::float8 > 6.0 THEN 'hi' ELSE 'lo' END AS tier,
		         jsonb_array_length(f.items) AS item_n,
		         f.items
		  FROM fju_facts f
		  INNER JOIN fju_dim c ON c.id = f.channel_id
		  WHERE f.inactive IS NULL
		    AND f.event_date BETWEEN date '2025-01-01' AND date '2025-06-30'
		)
		SELECT slot, bucket,
		       count(*) FILTER (WHERE flag_a) AS eligible_n,
		       count(*) FILTER (WHERE item_n > 0 AND tier = 'hi') AS hi_n,
		       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "b")') IS TRUE) AS matched_n
		FROM merged
		GROUP BY 1, 2
		ORDER BY 1, 2
	$q$),
	(9, 'union: 2-period raising targetList (bad row outside windows)', $q$
		WITH merged AS (
		  SELECT 'p'::text AS slot,
		         date_trunc('month', f.event_date)::date AS bucket,
		         c.flag_a,
		         CASE WHEN (f.metrics->>'v1')::float8 > 6.0 THEN 'hi' ELSE 'lo' END AS tier,
		         jsonb_array_length(f.items) AS item_n,
		         f.items
		  FROM fju_guarded f
		  INNER JOIN fju_dim c ON c.id = f.channel_id
		  WHERE f.inactive IS NULL
		    AND f.event_date BETWEEN date '2026-01-01' AND date '2026-06-30'
		    AND f.id NOT IN (10001, 10003)
		  UNION ALL
		  SELECT 'q'::text AS slot,
		         date_trunc('month', f.event_date)::date AS bucket,
		         c.flag_a,
		         CASE WHEN (f.metrics->>'v1')::float8 > 6.0 THEN 'hi' ELSE 'lo' END AS tier,
		         jsonb_array_length(f.items) AS item_n,
		         f.items
		  FROM fju_guarded f
		  INNER JOIN fju_dim c ON c.id = f.channel_id
		  WHERE f.inactive IS NULL
		    AND f.event_date BETWEEN date '2025-01-01' AND date '2025-06-30'
		    AND f.id NOT IN (10001, 10003)
		)
		SELECT slot, bucket,
		       count(*) FILTER (WHERE flag_a) AS eligible_n,
		       count(*) FILTER (WHERE item_n > 0 AND tier = 'hi') AS hi_n,
		       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "b")') IS TRUE) AS matched_n
		FROM merged
		GROUP BY 1, 2
		ORDER BY 1, 2
	$q$),
	(10, 'union: 2-period raising targetList (bad row inside window raises)', $q$
		WITH merged AS (
		  SELECT 'p'::text AS slot,
		         date_trunc('month', f.event_date)::date AS bucket,
		         c.flag_a,
		         CASE WHEN (f.metrics->>'v1')::float8 > 6.0 THEN 'hi' ELSE 'lo' END AS tier,
		         jsonb_array_length(f.items) AS item_n,
		         f.items
		  FROM fju_raising f
		  INNER JOIN fju_dim c ON c.id = f.channel_id
		  WHERE f.inactive IS NULL
		    AND f.event_date BETWEEN date '2026-01-01' AND date '2026-06-30'
		  UNION ALL
		  SELECT 'q'::text AS slot,
		         date_trunc('month', f.event_date)::date AS bucket,
		         c.flag_a,
		         CASE WHEN (f.metrics->>'v1')::float8 > 6.0 THEN 'hi' ELSE 'lo' END AS tier,
		         jsonb_array_length(f.items) AS item_n,
		         f.items
		  FROM fju_raising f
		  INNER JOIN fju_dim c ON c.id = f.channel_id
		  WHERE f.inactive IS NULL
		    AND f.event_date BETWEEN date '2025-01-01' AND date '2025-06-30'
		)
		SELECT slot, bucket,
		       count(*) FILTER (WHERE flag_a) AS eligible_n,
		       count(*) FILTER (WHERE item_n > 0 AND tier = 'hi') AS hi_n,
		       count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "b")') IS TRUE) AS matched_n
		FROM merged
		GROUP BY 1, 2
		ORDER BY 1, 2
	$q$),
	(11, 'union: non-identical raising arms stay uncollapsed with parity', $q$
		WITH merged AS (
		  SELECT 'p'::text AS slot,
		         date_trunc('month', f.event_date)::date AS bucket,
		         (f.metrics->>'v1')::float8 AS score
		  FROM fju_facts f
		  WHERE f.inactive IS NULL
		    AND f.event_date BETWEEN date '2026-01-01' AND date '2026-06-30'
		  UNION ALL
		  SELECT 'q'::text AS slot,
		         date_trunc('month', f.event_date)::date AS bucket,
		         (f.metrics->>'v2')::float8 AS score
		  FROM fju_facts f
		  WHERE f.inactive IS NULL
		    AND f.event_date BETWEEN date '2025-01-01' AND date '2025-06-30'
		)
		SELECT slot, bucket, sum(score) AS total
		FROM merged
		GROUP BY 1, 2
		ORDER BY 1, 2
	$q$);

SELECT n, label, fju_check(q) AS outcome FROM fju_cases ORDER BY n;

DROP FUNCTION fju_check(text);
DROP TABLE fju_cases, fju_raising, fju_guarded, fju_facts, fju_dim;

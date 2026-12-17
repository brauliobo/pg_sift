-- Single-entity IN (id) folds with a semi/anti join into a const EquivalenceClass, leaving a 0-key
-- JOIN_SEMI / JOIN_ANTI. Verify Sift Aggregate serves both SEMI and ANTI (with and without ON quals,
-- duplicates, empty dims, NULL keys, preagg, and ordered scan) with exact PostgreSQL parity.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET jit = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE dim_access (
	id int PRIMARY KEY,
	tenant_id int NOT NULL,
	entity_id int,
	min_val int,
	inactive timestamp
) WITH (autovacuum_enabled = false);

INSERT INTO dim_access
SELECT i, 1 + (i % 10), i, (i % 5) + 1, NULL
FROM generate_series(1, 40) i;
-- Duplicate rows for entity 17 under tenant 8 (SEMI must not fan out, ANTI must drop all)
INSERT INTO dim_access VALUES (1001, 8, 17, 4, NULL), (1002, 8, 17, 1, NULL);
-- NULL entity_id row under tenant 999 (must not match entity_id = 17 in SEMI or NOT EXISTS,
-- and must make nullable NOT IN return 0 rows)
INSERT INTO dim_access VALUES (1003, 999, NULL, 1, NULL);

CREATE INDEX dim_access_tenant_entity_idx ON dim_access (tenant_id, entity_id) WHERE inactive IS NULL;

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	entity_id int,
	event_date date NOT NULL,
	val int NOT NULL,
	inactive timestamp,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	i,
	CASE WHEN i % 97 = 0 THEN NULL ELSE 1 + (i % 40) END,
	(date '2025-01-01' + ((i * 7) % 365))::date,
	(i % 7) + 1,
	NULL,
	jsonb_build_object('v1', ((i % 10) + 1)::float8, 'v2', ((i % 5) + 1)::float8)
FROM generate_series(1, 24000) i;

CREATE INDEX facts_entity_date_idx ON facts (entity_id, event_date) WHERE inactive IS NULL;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, val, inactive, metrics)
	WITH (key_order = 'entity_id, event_date', paths = 'metrics.* float8');
CREATE INDEX facts_metrics_preagg ON facts
	USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
	WITH (base = facts_col, unnest = 'metrics.*', measures = 'avg(value), count(value)', granularity = granule)
	WHERE inactive IS NULL;

VACUUM (FREEZE, ANALYZE) dim_access, facts;

CREATE FUNCTION has_sift_agg(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift (Aggregate|Join Key Aggregate|Ordered Scan)\)' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

CREATE FUNCTION check_case(label text, q text) RETURNS TABLE (name text, sift bool, nrows bigint, differences bigint) LANGUAGE plpgsql AS $$
BEGIN
	name := label;
	sift := has_sift_agg(q);
	differences := sift_helpers.agg_check(q);
	EXECUTE format('SELECT count(*) FROM (%s) x', q) INTO nrows;
	RETURN NEXT;
END $$;

-- 1. Single-entity SEMI (non-empty dim with duplicates, preagg-eligible)
SELECT * FROM check_case('semi_one_nonempty', $q$
SELECT date_trunc('month', f.event_date)::date AS bucket,
       count(*) AS n,
       round(avg((f.metrics->>'v1')::float8)::numeric, 6) AS avg_v1
FROM facts f
WHERE f.inactive IS NULL
  AND f.entity_id IN (17)
  AND f.entity_id IN (SELECT entity_id FROM dim_access WHERE inactive IS NULL AND tenant_id = 8)
  AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
GROUP BY 1 ORDER BY 1
$q$);

-- 2. Single-entity SEMI (empty dim for entity 17; tenant 999 only has entity_id IS NULL)
SELECT * FROM check_case('semi_one_empty_and_null', $q$
SELECT date_trunc('month', f.event_date)::date AS bucket,
       count(*) AS n,
       round(avg((f.metrics->>'v1')::float8)::numeric, 6) AS avg_v1
FROM facts f
WHERE f.inactive IS NULL
  AND f.entity_id IN (17)
  AND f.entity_id IN (SELECT entity_id FROM dim_access WHERE inactive IS NULL AND tenant_id = 999)
  AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
GROUP BY 1 ORDER BY 1
$q$);

-- 3. Two-entity SEMI control
SELECT * FROM check_case('semi_two_control', $q$
SELECT date_trunc('month', f.event_date)::date AS bucket,
       count(*) AS n,
       round(avg((f.metrics->>'v1')::float8)::numeric, 6) AS avg_v1
FROM facts f
WHERE f.inactive IS NULL
  AND f.entity_id IN (17, 27)
  AND f.entity_id IN (SELECT entity_id FROM dim_access WHERE inactive IS NULL AND tenant_id = 8)
  AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
GROUP BY 1 ORDER BY 1
$q$);

-- 4. Single-entity ANTI (NOT EXISTS, non-empty dim -> drops all fact rows)
SELECT * FROM check_case('anti_one_nonempty', $q$
SELECT date_trunc('month', f.event_date)::date AS bucket,
       count(*) AS n,
       sum(f.val) AS s
FROM facts f
WHERE f.inactive IS NULL
  AND f.entity_id IN (17)
  AND NOT EXISTS (
    SELECT 1 FROM dim_access d
    WHERE d.inactive IS NULL AND d.tenant_id = 8 AND d.entity_id = f.entity_id
  )
GROUP BY 1 ORDER BY 1
$q$);

-- 5. Single-entity ANTI (NOT EXISTS, dim has only NULL entity_id for tenant 999 -> keeps all fact rows)
SELECT * FROM check_case('anti_one_empty_and_null', $q$
SELECT date_trunc('month', f.event_date)::date AS bucket,
       count(*) AS n,
       sum(f.val) AS s
FROM facts f
WHERE f.inactive IS NULL
  AND f.entity_id IN (17)
  AND NOT EXISTS (
    SELECT 1 FROM dim_access d
    WHERE d.inactive IS NULL AND d.tenant_id = 999 AND d.entity_id = f.entity_id
  )
GROUP BY 1 ORDER BY 1
$q$);

-- 6. Single-entity NOT IN with nullable dim column containing NULL (3-valued logic -> 0 rows)
SELECT * FROM check_case('not_in_nullable_with_null', $q$
SELECT date_trunc('month', f.event_date)::date AS bucket, count(*) AS n
FROM facts f
WHERE f.inactive IS NULL
  AND f.entity_id IN (17)
  AND f.entity_id NOT IN (SELECT entity_id FROM dim_access WHERE inactive IS NULL AND tenant_id = 999)
GROUP BY 1 ORDER BY 1
$q$);

-- 7. Single-entity SEMI with extra non-equi ON predicate (0-key SEMI with on != NIL)
SELECT * FROM check_case('semi_one_with_on', $q$
SELECT date_trunc('month', f.event_date)::date AS bucket, count(*) AS n, sum(f.val) AS s
FROM facts f
WHERE f.inactive IS NULL
  AND f.entity_id IN (17)
  AND EXISTS (
    SELECT 1 FROM dim_access d
    WHERE d.inactive IS NULL AND d.tenant_id = 8 AND d.entity_id = f.entity_id AND d.min_val > f.val
  )
GROUP BY 1 ORDER BY 1
$q$);

-- 8. Single-entity ANTI with extra non-equi ON predicate (0-key ANTI with on != NIL)
SELECT * FROM check_case('anti_one_with_on', $q$
SELECT date_trunc('month', f.event_date)::date AS bucket, count(*) AS n, sum(f.val) AS s
FROM facts f
WHERE f.inactive IS NULL
  AND f.entity_id IN (17)
  AND NOT EXISTS (
    SELECT 1 FROM dim_access d
    WHERE d.inactive IS NULL AND d.tenant_id = 8 AND d.entity_id = f.entity_id AND d.min_val > f.val
  )
GROUP BY 1 ORDER BY 1
$q$);

-- 9. Single-entity SEMI with Sift Ordered Scan (Top-K)
SELECT * FROM check_case('semi_one_ordered_scan', $q$
SELECT f.id, f.event_date, f.val
FROM facts f
WHERE f.inactive IS NULL
  AND f.entity_id IN (17)
  AND f.entity_id IN (SELECT entity_id FROM dim_access WHERE inactive IS NULL AND tenant_id = 8)
ORDER BY f.event_date DESC, f.id DESC
LIMIT 10
$q$);

DROP FUNCTION check_case(text, text);
DROP FUNCTION has_sift_agg(text);
DROP TABLE dim_access, facts;
DROP EXTENSION pg_sift_helpers;

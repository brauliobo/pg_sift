-- Format 2 Scope Summary: rolling-day (non-month-aligned) jsonb_each(m) with
-- count(DISTINCT ent_id) across multiple map slots using SEC_SCOPE_ENTITY_MONTH
-- per-day presence bitmasks. Verifies Stored Summary hit (GranulesScanned = 0)
-- and exact PG seqscan parity including multi-day entities, sparse map keys,
-- boundary-day exclusion, interior whole months, and merged multi-scope reads.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET TimeZone = 'UTC';

CREATE TABLE mem1 (
    scope_id int NOT NULL,
    ent_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (scope_id, ent_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id bigint NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    c1 int NOT NULL,
    m jsonb NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO mem1 SELECT 1, g, NULL FROM generate_series(1, 20) g;
INSERT INTO mem1 SELECT 2, g, NULL FROM generate_series(21, 40) g;

-- Multi-day entities with all 4 keys (ent 1..10, 21..40)
INSERT INTO facts
SELECT
    g,
    CASE WHEN g % 3 = 0 THEN 21 + ((g / 3) % 20) ELSE 1 + ((g - 1) % 10) END,
    DATE '2025-01-01' + ((g - 1) % 90),
    (g % 2),
    jsonb_build_object(
        'k1', ((g % 10) + 1)::float8,
        'k2', (((g + 3) % 10) + 1)::float8,
        'k3', (((g + 5) % 10) + 1)::float8,
        'k4', (((g + 7) % 10) + 1)::float8
    ),
    NULL
FROM generate_series(1, 9000) g;

-- Sparse-key entities (ent 11..15): only k1 and k2 across multiple days
INSERT INTO facts
SELECT
    10000 + g,
    11 + ((g - 1) % 5),
    DATE '2025-01-01' + ((g - 1) % 90),
    (g % 2),
    jsonb_build_object('k1', 7.0::float8, 'k2', 8.5::float8),
    NULL
FROM generate_series(1, 900) g;

-- Boundary-precision entities (ent 16..18): k3 only on Jan 5 (outside Jan 15..Feb 15),
-- k1 only on Jan 20 (inside Jan 15..Feb 15)
INSERT INTO facts
SELECT 20000 + g, 16 + ((g - 1) % 3), DATE '2025-01-05', 0, jsonb_build_object('k3', 9.0::float8), NULL
FROM generate_series(1, 60) g;

INSERT INTO facts
SELECT 21000 + g, 16 + ((g - 1) % 3), DATE '2025-01-20', 0, jsonb_build_object('k1', 6.5::float8), NULL
FROM generate_series(1, 60) g;

-- Outside-window entities (ent 19..20): only on Feb 20 (outside Jan 15..Feb 15, inside Jan 20..Mar 10)
INSERT INTO facts
SELECT 22000 + g, 19 + ((g - 1) % 2), DATE '2025-02-20', 1, jsonb_build_object('k1', 5.0::float8, 'k4', 9.5::float8), NULL
FROM generate_series(1, 60) g;

VACUUM (FREEZE, ANALYZE) mem1, facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, c1, m, deleted_at)
    WITH (key_order = 'dt, ent_id', paths = 'm.* float8', preagg = 'off')
    WHERE deleted_at IS NULL;

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
    WITH (base = col_idx, pairs = 'mem1(ent_id, scope_id) using mem1_active_pairs', dims = 'c1', measures = 'm.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;

CREATE FUNCTION pg_temp.check_rolling(label text, q text)
RETURNS TABLE(test_name text, parity_ok boolean, summary_hit boolean, zero_granules boolean)
LANGUAGE plpgsql AS $$
DECLARE
    plan_json jsonb;
    sift_rows jsonb;
    pg_rows   jsonb;
    n_summary int;
    n_stored  int;
    n_gran    int;
BEGIN
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan_json;

    WITH RECURSIVE nodes(n) AS (
        SELECT plan_json->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*) FILTER (WHERE n->>'Custom Plan Provider' = 'Sift Scope Summary'),
        COALESCE(sum((n->>'Stored Summaries Read')::int), 0),
        COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Scanned')::int, (n->'Granules'->>'Scanned')::int, 0)), 0)
    INTO n_summary, n_stored, n_gran
    FROM nodes;

    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO sift_rows;

    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO pg_rows;
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    IF sift_rows IS DISTINCT FROM pg_rows THEN
        RAISE EXCEPTION '% parity mismatch: sift=% pg=%', label, sift_rows, pg_rows;
    END IF;
    IF n_summary < 1 OR n_stored < 1 OR n_gran <> 0 THEN
        RAISE EXCEPTION '% missed zero-granule summary: summary=%, stored=%, granules=%',
            label, n_summary, n_stored, n_gran;
    END IF;
    RETURN QUERY SELECT label, true, (n_summary >= 1 AND n_stored >= 1), (n_gran = 0);
END $$;

SELECT * FROM pg_temp.check_rolling('whole_months_ctrl',
$$SELECT r.key,
         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
         count(DISTINCT facts.ent_id) AS d_ent
  FROM facts
  CROSS JOIN LATERAL jsonb_each(facts.m) AS r(key, value)
  WHERE facts.deleted_at IS NULL
    AND facts.dt >= DATE '2025-01-01' AND facts.dt < DATE '2025-03-01'
    AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
  GROUP BY r.key
  ORDER BY 1$$);

SELECT * FROM pg_temp.check_rolling('rolling_32d_cross_month',
$$SELECT r.key,
         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
         count(DISTINCT facts.ent_id) AS d_ent
  FROM facts
  CROSS JOIN LATERAL jsonb_each(facts.m) AS r(key, value)
  WHERE facts.deleted_at IS NULL
    AND facts.dt >= DATE '2025-01-15' AND facts.dt <= DATE '2025-02-15'
    AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
  GROUP BY r.key
  ORDER BY 1$$);

SELECT * FROM pg_temp.check_rolling('rolling_10d_in_month',
$$SELECT r.key,
         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
         count(DISTINCT facts.ent_id) AS d_ent
  FROM facts
  CROSS JOIN LATERAL jsonb_each(facts.m) AS r(key, value)
  WHERE facts.deleted_at IS NULL
    AND facts.dt >= DATE '2025-01-15' AND facts.dt <= DATE '2025-01-25'
    AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
  GROUP BY r.key
  ORDER BY 1$$);

SELECT * FROM pg_temp.check_rolling('rolling_with_interior_month',
$$SELECT r.key,
         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
         count(DISTINCT facts.ent_id) AS d_ent
  FROM facts
  CROSS JOIN LATERAL jsonb_each(facts.m) AS r(key, value)
  WHERE facts.deleted_at IS NULL
    AND facts.dt >= DATE '2025-01-20' AND facts.dt <= DATE '2025-03-10'
    AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
  GROUP BY r.key
  ORDER BY 1$$);

SELECT * FROM pg_temp.check_rolling('rolling_scope_2',
$$SELECT r.key,
         round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
         count(DISTINCT facts.ent_id) AS d_ent
  FROM facts
  CROSS JOIN LATERAL jsonb_each(facts.m) AS r(key, value)
  WHERE facts.deleted_at IS NULL
    AND facts.dt >= DATE '2025-01-15' AND facts.dt <= DATE '2025-02-15'
    AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 2)
  GROUP BY r.key
  ORDER BY 1$$);

-- Verify exact per-key distinct entity counts on rolling_32d_cross_month:
-- k1: ent 1..10 (10) + ent 11..15 (5) + ent 16..18 on Jan 20 (3) = 18
-- k2: ent 1..10 (10) + ent 11..15 (5) = 15
-- k3: ent 1..10 (10) only (ent 16..18 had k3 on Jan 5, outside window!) = 10
-- k4: ent 1..10 (10) only (ent 19..20 had k4 on Feb 20, outside window!) = 10
SELECT r.key, count(DISTINCT facts.ent_id) AS d_ent
FROM facts
CROSS JOIN LATERAL jsonb_each(facts.m) AS r(key, value)
WHERE facts.deleted_at IS NULL
  AND facts.dt >= DATE '2025-01-15' AND facts.dt <= DATE '2025-02-15'
  AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
GROUP BY r.key
ORDER BY 1;

DROP TABLE facts, mem1 CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;

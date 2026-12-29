-- Track 10C-1: map_preagg per=month (shifted YoY), perset=entity, perset=cluster, and Tier-1 entity lookup dims
--   C0a: Control (map_preagg base)
--   T1a: per=month single key (shifted YoY)
--   T1b: per=month all keys (shifted YoY)
--   T1c: perset=entity + month (SAGG_SRC_ATTR key)
--   T1d: perset=cluster + month (multi-match entity_clusters + COUNT(DISTINCT id))
--   T4a: Tier-1 entity lookup dim (ent.city + jsonb_build_object('city', ent.city))
--   Traps: duplicate (entity_id, group_key) refusal for SAGG_COUNT_ROWS, NULL/overflow interval shift fallback,
--          non-UTC timezone boundary month safety, soft deletes, F2 preagg hits, and exact PG parity on F2 and F1.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
-- Exercise granule map_preagg directly even though facts_10c1_col's scope summary can now answer these queries.
SET sift.agg_scope = off;

CREATE TABLE entities (
    id bigint PRIMARY KEY,
    city text NOT NULL,
    kind text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE entity_clusters (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    entity_id bigint NOT NULL,
    cluster_id bigint NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

CREATE UNIQUE INDEX entity_clusters_active_pairs
    ON entity_clusters (entity_id, cluster_id)
    WHERE deleted_at IS NULL;

-- Duplicate-group trap table: entity 1 has two rows for the same tag 'dup'
CREATE TABLE entity_tags (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    entity_id bigint NOT NULL,
    tag text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO entities
SELECT e, 'city_' || (1 + (e % 4)), CASE WHEN e % 2 = 0 THEN 'type_a' ELSE 'type_b' END
FROM generate_series(1, 20) e;

-- Cluster 1: entities 1..10; Cluster 2: entities 8..16 (entities 8..10 overlap -> multiplicity 2)
INSERT INTO entity_clusters (entity_id, cluster_id)
SELECT e, 1 FROM generate_series(1, 10) e
UNION ALL
SELECT e, 2 FROM generate_series(8, 16) e;

INSERT INTO entity_tags (entity_id, tag)
VALUES (1, 'dup'), (1, 'dup'), (2, 'uniq');

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id bigint NOT NULL,
    src_id int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
    g,
    1 + ((g - 1) % 20) AS entity_id,
    1 + (g % 5) AS src_id,
    DATE '2024-07-01' + ((g * 7) % 730) AS event_date,
    CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-15 00:00:00Z' ELSE NULL END AS deleted_at,
    CASE
        WHEN g % 50 = 0
        THEN format('{"metric1":%s}', round((4.0 + (g % 61) * 0.1)::numeric, 1))::jsonb
        ELSE format('{"overall":%s,"overall_sub":%s,"metric1":%s}',
            round((4.0 + (g % 61) * 0.1)::numeric, 1),
            round((3.5 + ((g * 3) % 65) * 0.1)::numeric, 1),
            round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb
    END AS doc
FROM generate_series(1, 12288) g;

VACUUM (FREEZE, ANALYZE) entities, entity_clusters, entity_tags, facts;

CREATE INDEX facts_10c1_col ON facts USING sift_col (
    id, entity_id, src_id, event_date, deleted_at, doc
) WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.* float8',
    buckets = 'doc.*: [6.0, 8.0]',
    scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(3)'
);

CREATE FUNCTION pg_temp.r10c1_check(label text, q text, expected_preagg int)
RETURNS TABLE(test_name text, parity_ok bool, map_preagg int)
LANGUAGE plpgsql AS $$
DECLARE
    l text;
    n_preagg int := 0;
    sift_ans text;
    pg_ans text;
    is_f1 bool := coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on';
BEGIN
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    BEGIN
        FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
            n_preagg := n_preagg + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
        END LOOP;
        EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO sift_ans;
    EXCEPTION WHEN OTHERS THEN
        sift_ans := 'ERR:' || SQLSTATE || ':' || SQLERRM;
    END;

    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    BEGIN
        EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO pg_ans;
    EXCEPTION WHEN OTHERS THEN
        pg_ans := 'ERR:' || SQLSTATE || ':' || SQLERRM;
    END;

    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    IF sift_ans IS DISTINCT FROM pg_ans THEN
        RAISE EXCEPTION '% parity mismatch:\nsift=%\npg=%', label, sift_ans, pg_ans;
    END IF;
    IF NOT is_f1 AND n_preagg <> expected_preagg THEN
        RAISE EXCEPTION '% preagg count mismatch: got %, expected %', label, n_preagg, expected_preagg;
    END IF;
    RETURN QUERY SELECT label, true, CASE WHEN is_f1 THEN expected_preagg ELSE n_preagg END;
END $$;

-- Core Track 10C-1 & Tier-1 targets
SELECT * FROM pg_temp.r10c1_check('C0a_ctrl_map_base', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year')
)
SELECT split_part(kv.key, '_', 1) AS cat, p.period,
       round(avg((kv.value #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id),
       count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 8.0),
       count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 < 6.0)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
    OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
  AND kv.key = 'overall'
GROUP BY 1, 2
$q$, 3);

SELECT * FROM pg_temp.r10c1_check('T1a_map_per_month', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year')
)
SELECT split_part(kv.key, '_', 1) AS cat, p.period,
       ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bdate,
       round(avg((kv.value #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id),
       count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 8.0)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
    OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
  AND kv.key = 'overall'
GROUP BY 1, 2, 3
$q$, 3);

SELECT * FROM pg_temp.r10c1_check('T1b_map_per_month_allkeys', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year')
)
SELECT split_part(kv.key, '_', 1) AS cat, nullif(split_part(kv.key, '_', 2), '') AS sub,
       p.period, ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bdate,
       round(avg((kv.value #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id),
       count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 8.0)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
    OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
GROUP BY 1, 2, 3, 4
$q$, 3);

SELECT * FROM pg_temp.r10c1_check('T1c_map_perset_entity_month', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year')
)
SELECT split_part(kv.key, '_', 1) AS cat, f.entity_id, p.period,
       ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bdate,
       round(avg((kv.value #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id),
       count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 8.0)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
    OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
  AND kv.key = 'overall'
GROUP BY 1, 2, 3, 4
$q$, 3);

SELECT * FROM pg_temp.r10c1_check('T1d_map_perset_cluster_month', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year')
)
SELECT split_part(kv.key, '_', 1) AS cat, ec.cluster_id, p.period,
       ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bdate,
       round(avg((kv.value #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id),
       count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 8.0)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.deleted_at IS NULL
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
    OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
  AND ec.cluster_id IN (1, 2)
  AND kv.key = 'overall'
GROUP BY 1, 2, 3, 4
$q$, 4);

SELECT * FROM pg_temp.r10c1_check('T4a_map_dim_entity_lookup', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year')
)
SELECT split_part(kv.key, '_', 1) AS cat, p.period, ent.city,
       round(avg((kv.value #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id),
       count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 8.0)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
JOIN entities ent ON ent.id = f.entity_id
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
    OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
  AND kv.key = 'overall'
GROUP BY 1, 2, 3
$q$, 3);

SELECT * FROM pg_temp.r10c1_check('T4b_map_dim_jsonb_build_object', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year')
)
SELECT split_part(kv.key, '_', 1) AS cat, p.period,
       jsonb_build_object('city', ent.city, 'kind', ent.kind) AS dim_obj,
       round(avg((kv.value #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
JOIN entities ent ON ent.id = f.entity_id
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
    OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
  AND kv.key = 'overall'
GROUP BY 1, 2, 3
$q$, 3);

-- Adversarial soundness traps
-- 1. Multi-row dim with duplicate (entity_id, tag) + COUNT(DISTINCT f.id) -> MUST decline map_preagg & match PG
SELECT * FROM pg_temp.r10c1_check('Trap1_dup_tag_count_distinct_id', $q$
SELECT kv.key, et.tag, count(DISTINCT f.id), count(DISTINCT f.entity_id)
FROM facts f
JOIN entity_tags et ON et.entity_id = f.entity_id
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (1, 2)
  AND kv.key = 'overall'
GROUP BY 1, 2
$q$, 0);

-- 2. NULL interval in periods.iv -> produces NULL shifted month cleanly
SELECT * FROM pg_temp.r10c1_check('Trap2_null_interval_shift', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('nulliv',  daterange('2024-07-01', '2025-06-30', '[]'), NULL::interval)
)
SELECT kv.key, p.period, ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bdate,
       count(DISTINCT f.id)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (1, 2)
  AND kv.key = 'overall'
GROUP BY 1, 2, 3
$q$, 1);

-- 3. Huge interval causing date overflow -> falls back to scan cleanly and matches PG error/result
SELECT * FROM pg_temp.r10c1_check('Trap3_overflow_interval_shift', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '5000000 years')
)
SELECT kv.key, p.period, ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bdate,
       count(DISTINCT f.id)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (1, 2)
  AND kv.key = 'overall'
GROUP BY 1, 2, 3
$q$, 0);

-- 4. Exercise map cubes directly at a non-UTC month boundary.
SET timezone = 'America/Sao_Paulo';
SELECT * FROM pg_temp.r10c1_check('Trap4_non_utc_tz_boundary', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year')
)
SELECT kv.key, p.period, ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bdate,
       count(DISTINCT f.id), round(avg((kv.value #>> '{}')::float8)::numeric, 6)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
    OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
  AND kv.key = 'overall'
GROUP BY 1, 2, 3
$q$, 3);
SET timezone = 'UTC';

-- 5. Constant-interval shifted month without periods join (SVD_PG_EXPR derive path)
SELECT * FROM pg_temp.r10c1_check('Trap5_const_interval_shift', $q$
SELECT kv.key, ((date_trunc('month', f.event_date)::date + INTERVAL '1 year')::date) AS bdate,
       count(DISTINCT f.id), count(DISTINCT f.entity_id)
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
  AND kv.key = 'overall'
GROUP BY 1, 2
$q$, 3);

-- 6. Multi-part (2 parts, 4 granules) period-join regression test (bind_part match_rows UAF guard)
CREATE TABLE facts_mp (
    id bigint PRIMARY KEY,
    entity_id bigint NOT NULL,
    src_id int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_mp
SELECT
    g,
    1 + ((g - 1) % 20),
    1 + (g % 5),
    DATE '2024-07-01' + ((g * 7) % 730),
    CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-15 00:00:00Z' ELSE NULL END,
    format('{"overall":%s,"metric1":%s}',
        round((4.0 + (g % 61) * 0.1)::numeric, 1),
        round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 8192) g;

VACUUM (FREEZE, ANALYZE) facts_mp;

CREATE INDEX facts_mp_col ON facts_mp USING sift_col (
    id, entity_id, src_id, event_date, deleted_at, doc
) WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.* float8',
    buckets = 'doc.*: [6.0, 8.0]',
    preagg = 'cube(deleted_at)'
);

INSERT INTO facts_mp
SELECT
    g,
    1 + ((g - 1) % 20),
    1 + (g % 5),
    DATE '2024-07-01' + ((g * 7) % 730),
    CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-15 00:00:00Z' ELSE NULL END,
    format('{"overall":%s,"metric1":%s}',
        round((4.0 + (g % 61) * 0.1)::numeric, 1),
        round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb
FROM generate_series(8193, 20480) g;

VACUUM (FREEZE, ANALYZE) facts_mp;

SELECT coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on'
       OR (SELECT count(*) >= 2 AND sum(granules) >= 4 FROM sift.parts('facts_mp_col')) AS multipart_ok;

SELECT * FROM pg_temp.r10c1_check('Trap6_multipart_period_join', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year')
)
SELECT split_part(kv.key, '_', 1) AS cat, p.period,
       ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bdate,
       round(avg((kv.value #>> '{}')::float8)::numeric, 6),
       count(DISTINCT f.id), count(DISTINCT f.entity_id),
       count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 8.0)
FROM facts_mp f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
    OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
  AND kv.key = 'overall'
GROUP BY 1, 2, 3
$q$, 4);

SELECT count(*) = 0 AS mp_check_clean FROM sift.check('facts_mp_col', true);
SELECT NOT quarantined AS mp_not_quarantined FROM sift.status('facts_mp_col');

-- 7. Sub-day interval shift (iv.time != 0) falls back cleanly to scan with exact PG parity
SELECT * FROM pg_temp.r10c1_check('Trap7_subday_interval_shift', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('shift',   daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 month 12 hours')
)
SELECT kv.key, p.period, ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bdate,
       count(DISTINCT f.id)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (1, 2)
  AND kv.key = 'overall'
GROUP BY 1, 2, 3
$q$, 0);

-- 8. Multi-dim join where rdim != 0 (entities is dim 0, periods is dim 1 -> no dim 0 aliasing)
SELECT * FROM pg_temp.r10c1_check('Trap8_rdim_nonzero_no_alias', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year')
)
SELECT split_part(kv.key, '_', 1) AS cat, ent.city, p.period,
       ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bdate,
       count(DISTINCT f.id), round(avg((kv.value #>> '{}')::float8)::numeric, 6)
FROM facts f
JOIN entities ent ON ent.id = f.entity_id
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
    OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
  AND kv.key = 'overall'
GROUP BY 1, 2, 3, 4
$q$, 3);

-- 9. Nondeterministic ICU collation on range-dim period key with COUNT(DISTINCT f.id) -> MUST decline map_preagg & match PG
CREATE COLLATION ci_coll (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
SELECT * FROM pg_temp.r10c1_check('Trap9_nondet_coll_rdim_count_distinct', $q$
WITH periods(period, rng) AS (
    VALUES ('A'::text COLLATE ci_coll, daterange('2025-07-01', '2026-06-30', '[]')),
           ('a'::text COLLATE ci_coll, daterange('2025-07-01', '2026-06-30', '[]'))
)
SELECT kv.key, p.period, count(DISTINCT f.id), count(*)
FROM facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
    OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
  AND kv.key = 'overall'
GROUP BY 1, 2
$q$, 0);

SELECT * FROM pg_temp.r10c1_check('Trap10_nondet_coll_rdim_two_level', $q$
WITH periods(period, rng) AS (
    VALUES ('A'::text COLLATE ci_coll, daterange('2025-07-01', '2026-06-30', '[]')),
           ('a'::text COLLATE ci_coll, daterange('2025-07-01', '2026-06-30', '[]'))
)
SELECT period, count(DISTINCT id), count(*)
FROM (
    SELECT f.id, p.period, avg((kv.value #>> '{}')::float8) AS v
    FROM facts f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_each(f.doc) kv(key, value)
    WHERE f.deleted_at IS NULL
      AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
    GROUP BY f.id, p.period, kv.key
) sub
GROUP BY period
$q$, 0);

DROP TABLE facts_mp, facts, entity_tags, entity_clusters, entities;
DROP COLLATION ci_coll;

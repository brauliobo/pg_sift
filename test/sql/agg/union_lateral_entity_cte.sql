-- Target / regression test for 3-arm UNION ALL lateral lookup + UNION ALL entity-set CTE
-- F2-focused, <1s wall time, 100% anonymized.
BEGIN;
SET LOCAL client_min_messages = warning;
SET LOCAL max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE entities (
    id int PRIMARY KEY,
    kind text NOT NULL,
    name text NOT NULL
);
INSERT INTO entities
SELECT i, 'k' || (i % 3), 'ent_' || i
FROM generate_series(1, 30) i;
-- Small dimension table also indexed by sift_col (triggers Root Cause 1 in cte.c)
CREATE INDEX entities_col ON entities USING sift_col (id, kind, name);

CREATE TEMP TABLE entities_plain (
    id int PRIMARY KEY,
    kind text NOT NULL,
    name text NOT NULL
);
INSERT INTO entities_plain SELECT * FROM entities;

CREATE TEMP TABLE entity_clusters (cluster_id int NOT NULL, entity_id int NOT NULL);
INSERT INTO entity_clusters SELECT 1, i FROM generate_series(1, 6) i;

CREATE TEMP TABLE peer_links (entity_id int NOT NULL, peer_id int NOT NULL);
INSERT INTO peer_links SELECT 1 + (i % 6), 10 + i FROM generate_series(1, 4) i;

CREATE TEMP TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);
INSERT INTO facts
SELECT i,
       CASE WHEN i % 10 < 7 THEN 1 + (i % 6) ELSE 11 + (i % 4) END,
       date '2025-01-01' + (i % 360),
       CASE WHEN i % 50 = 0 THEN timestamptz '2025-06-01 00:00:00+00' ELSE NULL END,
       CASE WHEN i % 5 = 0 THEN '{"mapped": true}'::jsonb ELSE '{}'::jsonb END ||
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('cat', 'c' || (i % 8), 'sub', 's' || (i % 5), 'val', (i % 10)::float8),
           jsonb_build_object('cat', 'c' || ((i + 3) % 8), 'sub', 's' || ((i + 2) % 5), 'val', ((i + 4) % 10)::float8)
       ))
FROM generate_series(1, 800) i;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, deleted_at, doc)
    WITH (paths = 'doc.items[]{cat text, sub text, val float8}, doc.mapped bool');

-- 10,120 rows (~1.1 MB hash bytes) exceeds work_mem=1MB star dim budget (~256 KB),
-- forcing keyed_dim() index-probe path instead of full-table scan (triggers Root Cause 2)
CREATE TEMP TABLE label_maps (
    kind text NOT NULL,
    raw_cat text NOT NULL,
    raw_sub text NOT NULL,
    cat text,
    sub text
);
INSERT INTO label_maps
SELECT 'k' || (g % 3), 'c' || ((g / 3) % 8), 's' || ((g / 24) % 5),
       'M_c' || ((g / 3) % 8), 'M_s' || ((g / 24) % 5)
FROM generate_series(0, 119) g;
INSERT INTO label_maps
SELECT 'k' || (g % 3), 'pad_c' || g, 'pad_s' || g, 'P_c', 'P_s'
FROM generate_series(1, 10000) g;
CREATE UNIQUE INDEX label_maps_key ON label_maps (kind, raw_cat, raw_sub);

ANALYZE entities, entities_plain, entity_clusters, peer_links, facts, label_maps;

CREATE FUNCTION pg_temp.t3_plan_check(q text, wm text)
RETURNS TABLE(
    sift_aggs int,
    fact_seq_scans int,
    fact_cte_scans int,
    lm_seq_scans int,
    lm_idx_scans int
) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    two_arms int := 0;
    f_seq0 bigint := 0;
    l_seq0 bigint := 0;
    l_idx0 bigint := 0;
    f_seq_d int := 0;
    l_seq_d int := 0;
    l_idx_d int := 0;
BEGIN
    PERFORM set_config('work_mem', wm, true);
    PERFORM set_config('sift.enable_agg', 'on', true);
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
    p := j -> 0 -> 'Plan';
    SELECT coalesce(sum((n->>'Input Aggregate Count')::int)::int, 0)
    INTO two_arms
    FROM jsonb_path_query(p, 'strict $.** ? (exists (@."Node Type"))') n
    WHERE n->>'Custom Plan Provider' = 'Sift Two-Level Aggregate';
    IF two_arms > 0 THEN
        f_seq0 := pg_stat_get_xact_numscans('facts'::regclass);
        l_seq0 := pg_stat_get_xact_numscans('label_maps'::regclass);
        l_idx0 := pg_stat_get_xact_numscans('label_maps_key'::regclass);
        EXECUTE q;
        f_seq_d := (pg_stat_get_xact_numscans('facts'::regclass) - f_seq0)::int;
        l_seq_d := (pg_stat_get_xact_numscans('label_maps'::regclass) - l_seq0)::int;
        l_idx_d := (pg_stat_get_xact_numscans('label_maps_key'::regclass) - l_idx0)::int;
    END IF;
    RETURN QUERY
    WITH nodes AS (
        SELECT n FROM jsonb_path_query(p, 'strict $.** ? (exists (@."Node Type"))') n
    )
    SELECT
        (SELECT count(*)::int FROM nodes WHERE n->>'Custom Plan Provider' = 'Sift Aggregate') + two_arms,
        (SELECT count(*)::int FROM nodes WHERE n->>'Node Type' = 'Seq Scan' AND n->>'Relation Name' = 'facts') + f_seq_d,
        (SELECT count(*)::int FROM nodes WHERE n->>'Node Type' = 'CTE Scan' AND n->>'CTE Name' IN ('base_facts', 'mapped_items')),
        (SELECT count(*)::int FROM nodes WHERE n->>'Node Type' = 'Seq Scan' AND n->>'Relation Name' = 'label_maps') + l_seq_d,
        (SELECT count(*)::int FROM nodes WHERE n->>'Index Name' = 'label_maps_key') + l_idx_d;
END $$;

CREATE FUNCTION pg_temp.t3_parity_ok(q text, wm text)
RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
    a jsonb;
    b jsonb;
BEGIN
    PERFORM set_config('work_mem', wm, true);
    PERFORM set_config('sift.enable_agg', 'on', true);
    EXECUTE format('SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text) FROM (%s) t', q) INTO a;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE format('SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text) FROM (%s) t', q) INTO b;
    RETURN a IS NOT DISTINCT FROM b AND jsonb_array_length(a) > 0;
END $$;

CREATE TEMP TABLE q_target AS
SELECT $q$
WITH base_entities AS (
    SELECT e.*, jsonb_build_object('id', e.id, 'name', e.name) AS ent_obj
    FROM entities e
    WHERE e.id IN (SELECT entity_id FROM entity_clusters WHERE cluster_id = 1)
),
peer_entities AS (
    SELECT e.*, jsonb_build_object('id', e.id, 'name', e.name) AS ent_obj
    FROM entities e
    WHERE e.id IN (SELECT pl.peer_id FROM peer_links pl JOIN base_entities be ON be.id = pl.entity_id)
),
all_entities AS NOT MATERIALIZED (
    SELECT *, 'base'::text AS set_tag FROM base_entities
    UNION ALL
    SELECT *, 'peer'::text AS set_tag FROM peer_entities
),
periods(p, rng) AS (
    VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]'))
),
base_facts AS (
    SELECT f.*, periods.p AS bucket_p, ae.set_tag, ae.kind
    FROM facts f
    JOIN periods ON f.event_date <@ periods.rng
    JOIN all_entities ae ON ae.id = f.entity_id
    WHERE f.deleted_at IS NULL
),
mapped_items AS MATERIALIZED (
    SELECT bf.id, bf.entity_id, bf.bucket_p, bf.set_tag,
           CASE WHEN bf.doc ? 'mapped' THEN it.cat ELSE lm.cat END AS cat,
           CASE WHEN bf.doc ? 'mapped' THEN it.sub ELSE lm.sub END AS sub,
           it.val
    FROM base_facts bf
    CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(cat text, sub text, val float8)
    LEFT JOIN LATERAL (
        SELECT m.cat, m.sub
        FROM label_maps m
        WHERE m.kind = bf.kind
          AND m.raw_cat = it.cat
          AND m.raw_sub = it.sub
          AND NOT (bf.doc ? 'mapped')
        LIMIT 1
    ) lm ON true
    WHERE it.val IS NOT NULL
),
arms AS (
    SELECT id, entity_id, bucket_p, set_tag, cat, sub, avg(val) AS v
    FROM mapped_items
    GROUP BY 1, 2, 3, 4, 5, 6
    UNION ALL
    SELECT id, entity_id, bucket_p, set_tag, cat, NULL::text AS sub, avg(val) AS v
    FROM mapped_items
    GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT bf.id, bf.entity_id, bf.bucket_p, bf.set_tag, 'overall'::text AS cat, NULL::text AS sub, avg(it.val) AS v
    FROM base_facts bf
    CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(cat text, sub text, val float8)
    WHERE it.val IS NOT NULL
    GROUP BY 1, 2, 3, 4
),
grouped AS (
    SELECT COALESCE(cat, 'overall') AS cat, sub, bucket_p, set_tag, entity_id,
           count(DISTINCT id) AS facts_cnt, avg(v) AS avg_val
    FROM arms
    GROUP BY GROUPING SETS (
        (cat, sub, bucket_p, set_tag),
        (cat, sub, bucket_p, set_tag, entity_id)
    )
),
peer_agg AS (
    SELECT g.cat, g.sub, g.bucket_p, count(*) AS peer_rows
    FROM grouped g
    LEFT JOIN all_entities ae ON ae.id = g.entity_id AND ae.set_tag = g.set_tag
    WHERE g.set_tag = 'peer' AND g.entity_id IS NOT NULL
    GROUP BY 1, 2, 3
)
SELECT g.cat, g.sub, g.bucket_p, g.set_tag, ae.ent_obj, g.facts_cnt, round(g.avg_val::numeric, 6) AS avg_val, pa.peer_rows
FROM grouped g
LEFT JOIN peer_agg pa ON pa.cat = g.cat AND pa.sub IS NOT DISTINCT FROM g.sub AND pa.bucket_p = g.bucket_p
LEFT JOIN (SELECT DISTINCT id, set_tag, ent_obj FROM all_entities) ae ON ae.id = g.entity_id AND ae.set_tag = g.set_tag
ORDER BY 1, 2 NULLS FIRST, 3, 4, 5 NULLS FIRST
$q$ AS q;

-- Target Assertions (all columns MUST be true after Fix #1 + Fix #2):
-- Case A: Full unmodified query at 1MB (both fixes required)
SELECT 'A_full_1MB' AS tc,
       sift_aggs >= 3 AS all_arms_sift,
       fact_seq_scans = 0 AS no_fact_seq,
       fact_cte_scans = 0 AS no_fact_cte,
       lm_seq_scans = 0 AS no_lm_seq,
       lm_idx_scans >= 2 AS lm_probed,
       pg_temp.t3_parity_ok((SELECT q FROM q_target), '1MB') AS parity
FROM pg_temp.t3_plan_check((SELECT q FROM q_target), '1MB');

-- Case B: Full unmodified query at 64MB (isolates Fix #1: cte.c copies accounting)
SELECT 'B_full_64MB' AS tc,
       sift_aggs >= 3 AS all_arms_sift,
       fact_seq_scans = 0 AS no_fact_seq,
       fact_cte_scans = 0 AS no_fact_cte,
       pg_temp.t3_parity_ok((SELECT q FROM q_target), '64MB') AS parity
FROM pg_temp.t3_plan_check((SELECT q FROM q_target), '64MB');

-- Case C: Manual NOT MATERIALIZED at 1MB (isolates Fix #2: lateral_plan.c keyed_dim over RTE_SUBQUERY)
SELECT 'C_nm_1MB' AS tc,
       sift_aggs >= 3 AS all_arms_sift,
       fact_seq_scans = 0 AS no_fact_seq,
       fact_cte_scans = 0 AS no_fact_cte,
       lm_seq_scans = 0 AS no_lm_seq,
       lm_idx_scans >= 2 AS lm_probed,
       pg_temp.t3_parity_ok(
           (SELECT replace(replace(q, 'base_facts AS (', 'base_facts AS NOT MATERIALIZED ('),
                           'mapped_items AS MATERIALIZED (', 'mapped_items AS NOT MATERIALIZED (')
            FROM q_target), '1MB') AS parity
FROM pg_temp.t3_plan_check(
    (SELECT replace(replace(q, 'base_facts AS (', 'base_facts AS NOT MATERIALIZED ('),
                    'mapped_items AS MATERIALIZED (', 'mapped_items AS NOT MATERIALIZED (')
     FROM q_target), '1MB');

-- Case D1: Materialized non-scannable CTE referenced INSIDE RTE_SUBQUERY (verifies IncrementVarSublevelsUp(..., 2, 1))
WITH q_d1 AS (
    SELECT replace(
        replace((SELECT q FROM q_target), 'FROM entities e', 'FROM entities_plain e'),
        'base_entities AS (', 'base_entities AS MATERIALIZED ('
    ) AS q
)
SELECT 'D1_cte_in_subq_1MB' AS tc,
       sift_aggs >= 3 AS all_arms_sift,
       fact_seq_scans = 0 AS no_fact_seq,
       fact_cte_scans = 0 AS no_fact_cte,
       lm_seq_scans = 0 AS no_lm_seq,
       lm_idx_scans >= 2 AS lm_probed,
       pg_temp.t3_parity_ok(q, '1MB') AS parity
FROM q_d1, LATERAL pg_temp.t3_plan_check(q, '1MB');

-- Case D2: Direct materialized RTE_CTE earlier dimension (verifies rte->ctelevelsup += 2 in keys_rte)
WITH q_d2 AS (
    SELECT $q$
    WITH mat_ent AS MATERIALIZED (SELECT id, kind FROM entities_plain WHERE id <= 10)
    SELECT e.kind, COALESCE(lm.cat, it.cat) AS cat, count(*) AS n, round(avg(it.val)::numeric, 6) AS avg_val
    FROM facts f
    JOIN mat_ent e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(cat text, sub text, val float8)
    LEFT JOIN LATERAL (
        SELECT m.cat FROM label_maps m
        WHERE m.kind = e.kind AND m.raw_cat = it.cat AND m.raw_sub = it.sub AND NOT (f.doc ? 'mapped')
        LIMIT 1
    ) lm ON true
    WHERE f.deleted_at IS NULL
    GROUP BY 1, 2
    $q$ AS q
)
SELECT 'D2_direct_cte_1MB' AS tc,
       sift_aggs >= 1 AS pushed,
       fact_seq_scans = 0 AS no_fact_seq,
       lm_seq_scans = 0 AS no_lm_seq,
       lm_idx_scans >= 1 AS lm_probed,
       pg_temp.t3_parity_ok(q, '1MB') AS parity
FROM q_d2, LATERAL pg_temp.t3_plan_check(q, '1MB');

-- Case E: Safety guard — 4-level 2^4=16 exponential CTE chain MUST keep c4 materialized (CTE_MAX_NESTED_COPIES = 8)
CREATE FUNCTION pg_temp.has_cte_scan(q text, cte_name text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    PERFORM set_config('sift.enable_agg', 'on', true);
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
    RETURN EXISTS (
        SELECT 1
        FROM jsonb_path_query(j -> 0 -> 'Plan', 'strict $.** ? (exists (@."Node Type"))') n
        WHERE n->>'Node Type' = 'CTE Scan' AND n->>'CTE Name' = cte_name
    );
END $$;

SELECT 'E_exp_bomb_guard' AS tc,
       pg_temp.has_cte_scan(
           $q$WITH c1 AS (SELECT id, entity_id FROM facts WHERE deleted_at IS NULL),
                   c2 AS (SELECT * FROM c1 UNION ALL SELECT * FROM c1),
                   c3 AS (SELECT * FROM c2 UNION ALL SELECT * FROM c2),
                   c4 AS (SELECT * FROM c3 UNION ALL SELECT * FROM c3)
              SELECT count(*) FROM c4 UNION ALL SELECT count(*) FROM c4$q$, 'c4'
       ) AS c4_kept_materialized;

-- Case F: Safety guard — volatile RTE_SUBQUERY dimension must NOT use keyed_dim (no double volatile eval)
WITH q_f AS (
    SELECT $q$
    SELECT e.kind, COALESCE(lm.cat, it.cat) AS cat, count(*) AS n
    FROM facts f
    JOIN (SELECT id, kind FROM entities_plain WHERE random() >= 0.0) e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(cat text, sub text, val float8)
    LEFT JOIN LATERAL (
        SELECT m.cat FROM label_maps m
        WHERE m.kind = e.kind AND m.raw_cat = it.cat AND m.raw_sub = it.sub AND NOT (f.doc ? 'mapped')
        LIMIT 1
    ) lm ON true
    WHERE f.deleted_at IS NULL
    GROUP BY 1, 2
    $q$ AS q
)
SELECT 'F_volatile_subq_guard' AS tc,
       sift_aggs = 0 AS keyed_dim_refused,
       pg_temp.t3_parity_ok(q, '1MB') AS parity
FROM q_f, LATERAL pg_temp.t3_plan_check(q, '1MB');

ROLLBACK;

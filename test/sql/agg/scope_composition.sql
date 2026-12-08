-- Scope composition: overlapping groups, soft-deleted pairs, dimension joins,
-- CTE/UNION ALL inlining, LATERAL JSONB unnest + key_mappings, and multi-tag two-level averages.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.async_maintenance = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE sc_dims (
    dim1_id int PRIMARY KEY,
    kind    text NOT NULL,
    label   text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO sc_dims SELECT d, 'd' || (1 + d % 4), 'dim_' || d FROM generate_series(1, 16) d;

CREATE TABLE sc_key_mappings (
    dim1_id int NOT NULL,
    code    text NOT NULL,
    label   text NOT NULL,
    PRIMARY KEY (dim1_id, code)
) WITH (autovacuum_enabled = false);
INSERT INTO sc_key_mappings
SELECT d, c, 'mapped_' || c || '_' || (1 + d % 3)
FROM generate_series(1, 16) d, unnest(ARRAY['k0', 'k1', 'k2', 't0', 't1', 't2']) c;

CREATE TABLE sc_groups (
    entity_id  int NOT NULL,
    group_id   int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX sc_groups_active ON sc_groups (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO sc_groups SELECT e, 1 + (e % 4), NULL FROM generate_series(1, 100) e;
-- Overlapping membership + soft-deleted pairs
INSERT INTO sc_groups SELECT e, 2, NULL FROM generate_series(1, 100, 5) e ON CONFLICT DO NOTHING;
INSERT INTO sc_groups SELECT e, 5, TIMESTAMPTZ '2025-01-01 00:00:00+00' FROM generate_series(80, 100) e ON CONFLICT DO NOTHING;

CREATE TABLE sc_facts (
    id         bigint PRIMARY KEY,
    entity_id  int NOT NULL,
    dim1_id    int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    kind       text NOT NULL,
    amount     numeric(12,2) NOT NULL,
    items      jsonb,
    analysis   jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO sc_facts
SELECT i,
       1 + (i % 100),
       1 + (i % 16),
       DATE '2024-01-01' + (i % 180),
       CASE WHEN i % 29 = 0 THEN TIMESTAMPTZ '2024-06-01 00:00:00+00' ELSE NULL END,
       'k' || (i % 4),
       (i % 200) * 0.5,
       CASE WHEN i % 11 = 0 THEN '[]'::jsonb
            ELSE jsonb_build_array(jsonb_build_object('kind', 'k' || (i % 3), 'weight', (i % 10) + 1.0)) END,
       jsonb_build_object(
           'flag', CASE WHEN i % 3 = 0 THEN 'ok' ELSE 'hold' END,
           'tags', jsonb_build_array(
               jsonb_build_object('kind', 't' || (i % 3), 'score', (i % 12) + 1.0),
               jsonb_build_object('kind', 't' || ((i + 1) % 3), 'score', ((i * 3) % 12) + 1.0)
           )
       )
FROM generate_series(1, 12000) i;

CREATE INDEX sc_facts_col ON sc_facts USING sift_col (id, entity_id, dim1_id, event_date, deleted_at, kind, amount, items, analysis)
WITH (
    key_order = 'entity_id, event_date',
    paths = 'items[]{kind text, weight float8}, analysis.flag text, analysis.tags[]{kind text, score float8}',
    scope = 'group_id: entity_id -> sc_groups(entity_id, group_id)',
    track_changes = 'ctid'
);
VACUUM (FREEZE, ANALYZE) sc_facts, sc_groups, sc_dims, sc_key_mappings;

CREATE FUNCTION pg_temp.check_comp(label text, q text)
RETURNS TABLE (case_name text, provider text, parity bool, temp_w bigint)
LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    node jsonb;
    a jsonb;
    b jsonb;
BEGIN
    case_name := label;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
    SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Custom Plan Provider"))') n LIMIT 1;
    provider := coalesce(node->>'Custom Plan Provider', 'PG');
    SELECT coalesce(sum((n->>'Temp Written Blocks')::bigint), 0) INTO temp_w
    FROM jsonb_path_query(plan, '$.** ? (exists(@."Temp Written Blocks"))') n;

    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
    RESET sift.enable_agg;
    parity := a IS NOT DISTINCT FROM b;
    RETURN NEXT;
END $$;

SELECT * FROM pg_temp.check_comp('overlapping_soft_del', $q$
    SELECT g.group_id, f.kind, count(*) AS n, sum(f.amount) AS total
    FROM sc_facts f JOIN sc_groups g ON g.entity_id = f.entity_id
    WHERE g.group_id IN (1, 2, 5) AND g.deleted_at IS NULL AND f.deleted_at IS NULL
    GROUP BY g.group_id, f.kind ORDER BY g.group_id, f.kind
$q$);

SELECT * FROM pg_temp.check_comp('star_dim_join', $q$
    SELECT d.kind, count(*) AS n, sum(f.amount) AS total
    FROM sc_facts f
    JOIN sc_groups g ON g.entity_id = f.entity_id
    JOIN sc_dims d ON d.dim1_id = f.dim1_id
    WHERE g.group_id = 2 AND g.deleted_at IS NULL AND d.kind IN ('d1', 'd2')
    GROUP BY d.kind ORDER BY d.kind
$q$);

SELECT * FROM pg_temp.check_comp('cte_union_all', $q$
    WITH base AS (
        SELECT f.event_date, f.kind, f.amount
        FROM sc_facts f JOIN sc_groups g ON g.entity_id = f.entity_id
        WHERE g.group_id IN (1, 2) AND g.deleted_at IS NULL AND f.deleted_at IS NULL
          AND f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2025-01-01'
    )
    SELECT 'month'::text AS grain, date_trunc('month', event_date)::text AS bucket, count(*) AS n, sum(amount) AS total FROM base GROUP BY 2
    UNION ALL
    SELECT 'kind'::text AS grain, kind AS bucket, count(*) AS n, sum(amount) AS total FROM base GROUP BY 2
    ORDER BY 1, 2
$q$);

SELECT * FROM pg_temp.check_comp('lateral_key_mappings', $q$
    SELECT coalesce(km.label, it.kind) AS item_label, count(*) AS n, round(sum(it.weight)::numeric, 2) AS total_w
    FROM sc_facts f
    CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS it(kind text, weight float8)
    LEFT JOIN sc_key_mappings km ON km.dim1_id = f.dim1_id AND km.code = it.kind
    WHERE f.entity_id IN (SELECT entity_id FROM sc_groups WHERE group_id = 2 AND deleted_at IS NULL)
      AND it.kind IS NOT NULL
    GROUP BY 1 ORDER BY 1
$q$);

SELECT * FROM pg_temp.check_comp('multitag_two_level_avg', $q$
    WITH per_fact AS (
        SELECT f.id, tg.kind AS tag_kind, avg(tg.score) AS fact_avg
        FROM sc_facts f
        CROSS JOIN LATERAL jsonb_to_recordset(f.analysis->'tags') AS tg(kind text, score float8)
        WHERE f.entity_id <= 60 AND f.analysis->>'flag' = 'ok' AND tg.kind IS NOT NULL
        GROUP BY f.id, tg.kind
    )
    SELECT tag_kind, count(DISTINCT id) AS n_facts, round(avg(fact_avg)::numeric, 4) AS mean_avg
    FROM per_fact GROUP BY tag_kind ORDER BY tag_kind
$q$);

DROP TABLE sc_facts, sc_groups, sc_dims, sc_key_mappings CASCADE;

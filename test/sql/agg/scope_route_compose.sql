-- Scope route: a scoped join of entity_groups composed with dimension joins, LATERAL JSONB unnests, key_mappings,
-- grouping sets, periodic filters and two-level aggregates prunes the fact granules by the scope summary while the
-- join keeps the exact multiplicity of overlapping groups (or once per member for a semi join).
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.async_maintenance = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE rc_dims (dim1_id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO rc_dims SELECT d, 'd' || (1 + d % 3) FROM generate_series(1, 12) d;

CREATE TABLE rc_key_mappings (
    dim1_id int NOT NULL,
    code    text NOT NULL,
    label   text NOT NULL,
    PRIMARY KEY (dim1_id, code)
) WITH (autovacuum_enabled = false);
INSERT INTO rc_key_mappings SELECT d, c, 'mapped_' || c FROM generate_series(1, 12) d, unnest(ARRAY['k0', 'k1', 't0']) c;

CREATE TABLE rc_groups (entity_id int NOT NULL, group_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX rc_groups_active ON rc_groups (entity_id, group_id) WHERE deleted_at IS NULL;
-- group 1: entities 1..40, group 2: entities 21..60 (21..40 in both), group 3: soft-deleted pairs only
INSERT INTO rc_groups SELECT e, 1, NULL FROM generate_series(1, 40) e;
INSERT INTO rc_groups SELECT e, 2, NULL FROM generate_series(21, 60) e;
INSERT INTO rc_groups SELECT e, 3, TIMESTAMPTZ '2025-01-01 00:00:00+00' FROM generate_series(300, 320) e;

CREATE TABLE rc_facts (
    id         bigint PRIMARY KEY,
    entity_id  int NOT NULL,
    dim1_id    int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    kind       text NOT NULL,
    amount     numeric(12,2) NOT NULL,
    items      jsonb,
    analysis   jsonb,
    metrics    jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO rc_facts
SELECT i, 1 + (i % 400), 1 + (i % 12), DATE '2024-01-01' + (i % 180),
       CASE WHEN i % 31 = 0 THEN TIMESTAMPTZ '2024-06-01 00:00:00+00' END,
       'k' || (i % 3), (i % 100) * 0.5,
       CASE WHEN i % 13 = 0 THEN '[]'::jsonb ELSE jsonb_build_array(jsonb_build_object('kind', 'k' || (i % 2), 'weight', (i % 7) + 1.0)) END,
       jsonb_build_object('flag', CASE WHEN i % 2 = 0 THEN 'ok' ELSE 'hold' END,
                          'tags', jsonb_build_array(jsonb_build_object('kind', 't' || (i % 2), 'score', (i % 9) + 1.0))),
       jsonb_build_object('k0', i % 5, 't0', i % 3, 'x' || (i % 2), 1.5)
FROM generate_series(1, 40000) i;
CREATE INDEX rc_facts_col ON rc_facts USING sift_col (id, entity_id, dim1_id, event_date, deleted_at, kind, amount, items, analysis, metrics)
WITH (
    key_order = 'entity_id, event_date',
    paths = 'items[]{kind text, weight float8}, analysis.flag text, analysis.tags[]{kind text, score float8}, metrics.* float8',
    scope = 'group_id: entity_id -> rc_groups(entity_id, group_id)',
    track_changes = 'ctid'
);
VACUUM (FREEZE, ANALYZE) rc_facts, rc_groups, rc_dims, rc_key_mappings;

-- routed: the plan prunes by a scope route; pruned: the router keeps fewer granules than the index has; refused: the arms sift.explain_why reports refused
CREATE FUNCTION pg_temp.check_route(label text, q text)
RETURNS TABLE (case_name text, provider text, routed bool, pruned bool, parity bool, refused text)
LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    node jsonb;
    a jsonb;
    b jsonb;
BEGIN
    case_name := label;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
    SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Custom Plan Provider"))') n LIMIT 1;
    provider := coalesce(node->>'Custom Plan Provider', 'PG');
    SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Scope Route"))') n LIMIT 1;
    routed := node IS NOT NULL;
    pruned := (node->>'Scope Granules Kept')::int < (node->>'Scope Granules Total')::int;
    SELECT coalesce(string_agg(w.arm || ':' || w.slug, ',' ORDER BY w.arm), '-') INTO refused FROM sift.explain_why(q) w WHERE NOT w.used;
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
    RESET sift.enable_agg;
    parity := a IS NOT DISTINCT FROM b;
    RETURN NEXT;
END $$;

-- an inner join counts a fact once for each of its groups: entities 21..40 are in both
SELECT * FROM pg_temp.check_route('star_dims_overlap', $q$
    SELECT g.group_id, d.kind, count(*) AS n, sum(f.amount) AS total
    FROM rc_facts f JOIN rc_groups g ON g.entity_id = f.entity_id JOIN rc_dims d ON d.dim1_id = f.dim1_id
    WHERE g.group_id IN (1, 2) AND g.deleted_at IS NULL AND d.kind <> 'd3'
    GROUP BY g.group_id, d.kind
$q$);

-- a semi join counts a fact once, beside a LATERAL recordset and its key_mappings
SELECT * FROM pg_temp.check_route('semi_lateral_key_mappings', $q$
    SELECT coalesce(km.label, it.kind) AS item_label, count(*) AS n, round(sum(it.weight)::numeric, 2) AS total_w
    FROM rc_facts f
    CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS it(kind text, weight float8)
    LEFT JOIN rc_key_mappings km ON km.dim1_id = f.dim1_id AND km.code = it.kind
    WHERE f.entity_id IN (SELECT entity_id FROM rc_groups WHERE group_id IN (1, 2) AND deleted_at IS NULL)
      AND it.kind IS NOT NULL
    GROUP BY 1
$q$);

SELECT * FROM pg_temp.check_route('left_lateral_recordset', $q$
    SELECT f.kind, count(*) AS n, count(it.kind) AS n_items, sum(it.weight) AS total_w
    FROM rc_facts f JOIN rc_groups g ON g.entity_id = f.entity_id
    LEFT JOIN LATERAL jsonb_to_recordset(f.items) AS it(kind text, weight float8) ON true
    WHERE g.group_id = 2 AND g.deleted_at IS NULL
    GROUP BY f.kind
$q$);

SELECT * FROM pg_temp.check_route('rollup_dims', $q$
    SELECT d.kind AS dim_kind, f.kind, count(*) AS n, sum(f.amount) AS total
    FROM rc_facts f JOIN rc_groups g ON g.entity_id = f.entity_id JOIN rc_dims d ON d.dim1_id = f.dim1_id
    WHERE g.group_id = 1 AND g.deleted_at IS NULL
    GROUP BY ROLLUP (d.kind, f.kind)
$q$);

SELECT * FROM pg_temp.check_route('periodic_month_dims', $q$
    SELECT d.kind, count(*) AS n, sum(f.amount) AS total
    FROM rc_facts f JOIN rc_groups g ON g.entity_id = f.entity_id JOIN rc_dims d ON d.dim1_id = f.dim1_id
    WHERE g.group_id = 2 AND g.deleted_at IS NULL AND extract(month FROM f.event_date) = 3
    GROUP BY d.kind
$q$);

-- the per-fact arm of a two-level aggregate is routed on its own (EXPLAIN shows the two-level node alone)
SELECT * FROM pg_temp.check_route('two_level_arm', $q$
    SELECT f.id, tg.kind AS tag_kind, avg(tg.score) AS fact_avg
    FROM rc_facts f
    JOIN rc_groups g ON g.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.analysis->'tags') AS tg(kind text, score float8)
    WHERE g.group_id = 1 AND g.deleted_at IS NULL AND tg.kind IS NOT NULL
    GROUP BY f.id, tg.kind
$q$);

SELECT * FROM pg_temp.check_route('two_level_avg', $q$
    WITH per_fact AS (
        SELECT f.id, tg.kind AS tag_kind, avg(tg.score) AS fact_avg
        FROM rc_facts f
        JOIN rc_groups g ON g.entity_id = f.entity_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.analysis->'tags') AS tg(kind text, score float8)
        WHERE g.group_id = 1 AND g.deleted_at IS NULL AND tg.kind IS NOT NULL
        GROUP BY f.id, tg.kind
    )
    SELECT tag_kind, count(*) AS n_facts, round(avg(fact_avg)::numeric, 4) AS mean_avg FROM per_fact GROUP BY tag_kind
$q$);

-- jsonb_each LEFT JOIN key_mappings inside a LATERAL sub-select, beside the scoped join and a dimension
SELECT * FROM pg_temp.check_route('each_key_mappings', $q$
    WITH parsed AS (
        SELECT f.id, d.kind AS dim_kind, s.label, s.value
        FROM rc_facts f JOIN rc_groups g ON g.entity_id = f.entity_id JOIN rc_dims d ON d.dim1_id = f.dim1_id
        INNER JOIN LATERAL (SELECT coalesce(km.label, r.key) AS label, r.value
                            FROM jsonb_each(f.metrics) r LEFT JOIN rc_key_mappings km ON km.dim1_id = f.dim1_id AND km.code = r.key) s ON true
        WHERE g.group_id = 2 AND g.deleted_at IS NULL
    )
    SELECT dim_kind, label, count(*) AS n FROM parsed GROUP BY 1, 2
$q$);

-- the scope declares soft-deleted pairs out: a join that reads them is not routed
SELECT * FROM pg_temp.check_route('deleted_pairs_unrouted', $q$
    SELECT f.kind, count(*) AS n
    FROM rc_facts f JOIN rc_groups g ON g.entity_id = f.entity_id
    JOIN rc_dims d ON d.dim1_id = f.dim1_id
    WHERE g.group_id = 3
    GROUP BY f.kind
$q$);

-- keys of a generic plan: the route evaluates the parameter when the node begins
SET plan_cache_mode = force_generic_plan;
PREPARE rc_keys(int[]) AS
    SELECT g.group_id, d.kind, count(*) AS n
    FROM rc_facts f JOIN rc_groups g ON g.entity_id = f.entity_id JOIN rc_dims d ON d.dim1_id = f.dim1_id
    WHERE g.group_id = ANY ($1) AND g.deleted_at IS NULL
    GROUP BY 1, 2 ORDER BY 1, 2;
CREATE FUNCTION pg_temp.explain_json(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
    RETURN plan;
END $$;
SELECT n->>'Scope Route' AS route, (n->>'Scope Granules Kept')::int < (n->>'Scope Granules Total')::int AS pruned
FROM jsonb_path_query(pg_temp.explain_json('EXECUTE rc_keys(ARRAY[2])'), '$.** ? (exists(@."Scope Route"))') n;
CREATE TEMP TABLE rc_routed AS EXECUTE rc_keys(ARRAY[2, 1]);
SET sift.enable_agg = off;
SELECT count(*) AS n_groups, (SELECT count(*) FROM (
    SELECT g.group_id, d.kind, count(*) AS n
    FROM rc_facts f JOIN rc_groups g ON g.entity_id = f.entity_id JOIN rc_dims d ON d.dim1_id = f.dim1_id
    WHERE g.group_id = ANY (ARRAY[2, 1]) AND g.deleted_at IS NULL
    GROUP BY 1, 2
    EXCEPT ALL SELECT * FROM rc_routed) x) AS n_missing
FROM rc_routed;
RESET sift.enable_agg;
DEALLOCATE rc_keys;
RESET plan_cache_mode;

DROP TABLE rc_routed, rc_facts, rc_groups, rc_dims, rc_key_mappings CASCADE;
DROP EXTENSION pg_sift;

-- OLAP JSONB + Scope suite: "10" vs "10.0" numeric/string ambiguity,
-- [{"kind":null}]/[{}]/[]/NULL arrays, multi-tag per-fact two-level avg,
-- non-ASCII lower(attr1), and key_mappings normalization under F2 scoped index.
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

CREATE TABLE oj_groups (
    entity_id  int NOT NULL,
    group_id   int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX oj_groups_active ON oj_groups (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO oj_groups SELECT e, 1 + (e % 3), NULL FROM generate_series(1, 90) e;

CREATE TABLE oj_key_mappings (
    dim1_id int NOT NULL,
    code    text NOT NULL,
    label   text NOT NULL,
    PRIMARY KEY (dim1_id, code)
) WITH (autovacuum_enabled = false);
INSERT INTO oj_key_mappings
SELECT d, c, 'norm_' || c || '_' || (1 + d % 3)
FROM generate_series(1, 12) d, unnest(ARRAY['k0', 'k1', 'k2', 't0', 't1', 't2']) c;

CREATE TABLE oj_facts (
    id         bigint PRIMARY KEY,
    entity_id  int NOT NULL,
    dim1_id    int NOT NULL,
    event_date date NOT NULL,
    kind       text NOT NULL,
    attr1      text NOT NULL,
    amount     numeric(12,2) NOT NULL,
    metrics    jsonb,
    items      jsonb,
    analysis   jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO oj_facts
SELECT i,
       1 + (i % 90),
       1 + (i % 12),
       DATE '2024-01-01' + (i % 180),
       'k' || (i % 4),
       (ARRAY['Café', 'CAFÉ', 'Über', 'über', 'Naïve', 'Résumé'])[1 + (i % 6)],
       (i % 100) * 1.25,
       CASE (i % 8)
           WHEN 0 THEN NULL
           WHEN 1 THEN '{}'::jsonb
           WHEN 2 THEN '{"latency": null, "val": null}'::jsonb
           WHEN 3 THEN '{"latency": 10, "val": "10"}'::jsonb
           WHEN 4 THEN '{"latency": 10.0, "val": "10.0"}'::jsonb
           WHEN 5 THEN '{"latency": "10", "val": 10.0}'::jsonb
           ELSE jsonb_build_object('latency', (i % 50) * 0.5, 'val', (i % 10) * 1.0)
       END,
       CASE (i % 7)
           WHEN 0 THEN NULL
           WHEN 1 THEN '[]'::jsonb
           WHEN 2 THEN '[{}]'::jsonb
           WHEN 3 THEN '[{"kind": null, "weight": 2.0}]'::jsonb
           ELSE jsonb_build_array(
               jsonb_build_object('kind', 'k' || (i % 3), 'weight', (i % 10) + 0.5),
               jsonb_build_object('kind', 'k' || ((i + 1) % 3), 'weight', ((i * 2) % 10) + 0.5)
           )
       END,
       CASE (i % 6)
           WHEN 0 THEN NULL
           WHEN 1 THEN '{"flag": "ok", "tags": []}'::jsonb
           WHEN 2 THEN '{"flag": "ok", "tags": [{"kind": null}]}'::jsonb
           ELSE jsonb_build_object(
               'flag', 'ok',
               'tags', jsonb_build_array(
                   jsonb_build_object('kind', 't' || (i % 3), 'score', (i % 15) + 1.0),
                   jsonb_build_object('kind', 't' || ((i + 1) % 3), 'score', ((i * 3) % 15) + 1.0)
               )
           )
       END
FROM generate_series(1, 10000) i;

CREATE INDEX oj_facts_col ON oj_facts USING sift_col (id, entity_id, dim1_id, event_date, kind, attr1, amount, metrics, items, analysis)
WITH (
    key_order = 'entity_id, event_date',
    paths = 'metrics.latency float8, metrics.val astext, items[]{kind text, weight float8}, analysis.flag text, analysis.tags[]{kind text, score float8}',
    scope = 'group_id: entity_id -> oj_groups(entity_id, group_id)',
    track_changes = 'ctid'
);
VACUUM (FREEZE, ANALYZE) oj_facts, oj_groups, oj_key_mappings;

CREATE FUNCTION pg_temp.check_oj(label text, q text)
RETURNS TABLE (case_name text, provider text, parity bool, unexpected_refusals bigint)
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
    SELECT count(*) INTO unexpected_refusals FROM sift.explain_why(q) WHERE NOT used AND slug NOT IN ('cost', 'scope');

    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
    RESET sift.enable_agg;
    parity := a IS NOT DISTINCT FROM b;
    RETURN NEXT;
END $$;

SELECT * FROM pg_temp.check_oj('num_str_ambiguity', $q$
    SELECT kind, count(*) AS n,
           count(*) FILTER (WHERE metrics->>'val' = '10') AS exact_10,
           round(avg((metrics->>'latency')::float8)::numeric, 4) AS avg_lat
    FROM oj_facts
    WHERE jsonb_typeof(metrics->'latency') = 'number'
    GROUP BY kind ORDER BY kind
$q$);

SELECT * FROM pg_temp.check_oj('array_edge_cases', $q$
    SELECT el->>'kind' AS item_kind, count(*) AS n, round(sum((el->>'weight')::float8)::numeric, 2) AS sum_w
    FROM oj_facts f CROSS JOIN LATERAL jsonb_array_elements(f.items) AS el
    GROUP BY 1 ORDER BY 1 NULLS LAST
$q$);

SELECT * FROM pg_temp.check_oj('left_lateral_empty_null', $q$
    SELECT f.kind, count(*) AS n_rows, count(it.kind) AS n_items
    FROM oj_facts f LEFT JOIN LATERAL jsonb_to_recordset(f.items) AS it(kind text, weight float8) ON true
    GROUP BY f.kind ORDER BY f.kind
$q$);

SELECT * FROM pg_temp.check_oj('multitag_two_level_avg', $q$
    WITH per_fact AS (
        SELECT f.id, tg.kind AS tag_kind, avg(tg.score) AS fact_avg
        FROM oj_facts f
        CROSS JOIN LATERAL jsonb_to_recordset(f.analysis->'tags') AS tg(kind text, score float8)
        WHERE f.analysis->>'flag' = 'ok' AND tg.kind IS NOT NULL
        GROUP BY f.id, tg.kind
    )
    SELECT tag_kind, count(DISTINCT id) AS n_facts, round(avg(fact_avg)::numeric, 4) AS mean_avg
    FROM per_fact GROUP BY tag_kind ORDER BY tag_kind
$q$);

SELECT * FROM pg_temp.check_oj('nonascii_lower_attr1', $q$
    SELECT lower(attr1) AS norm_attr, count(*) AS n, sum(amount) AS total
    FROM oj_facts GROUP BY 1 ORDER BY 1
$q$);

SELECT * FROM pg_temp.check_oj('scoped_key_mappings', $q$
    SELECT coalesce(km.label, tg.kind) AS tag_label, count(*) AS n, round(avg(tg.score)::numeric, 4) AS mean_score
    FROM oj_facts f
    CROSS JOIN LATERAL jsonb_to_recordset(f.analysis->'tags') AS tg(kind text, score float8)
    LEFT JOIN oj_key_mappings km ON km.dim1_id = f.dim1_id AND km.code = tg.kind
    WHERE f.entity_id IN (SELECT entity_id FROM oj_groups WHERE group_id = 1 AND deleted_at IS NULL)
      AND tg.kind IS NOT NULL
    GROUP BY 1 ORDER BY 1
$q$);

DROP TABLE oj_facts, oj_groups, oj_key_mappings CASCADE;
DROP EXTENSION pg_sift;

-- Family 3: JSONB Edge Cases, Distinct, Two-Level Avgs, Non-ASCII (7 cases)

-- name: 15_jsonb_num_str_ambiguity
SELECT f.kind,
       count(*) AS n,
       count(*) FILTER (WHERE f.metrics->>'val' = '10') AS exact_10,
       round(avg((f.metrics->>'latency')::float8)::numeric, 4) AS avg_num_lat
FROM facts f
WHERE jsonb_typeof(f.metrics->'latency') = 'number'
GROUP BY f.kind
ORDER BY f.kind;

-- name: 16_jsonb_array_null_empty
SELECT el->>'kind' AS item_kind, count(*) AS n, round(sum((el->>'weight')::float8)::numeric, 2) AS sum_w
FROM facts f
CROSS JOIN LATERAL jsonb_array_elements(f.items) AS el
WHERE f.entity_id <= 200
GROUP BY 1
ORDER BY 1 NULLS LAST;

-- name: 17_jsonb_left_lateral_empty
SELECT f.kind, count(*) AS rows_out, count(it.kind) AS nonnull_items, round(coalesce(sum(it.weight), 0)::numeric, 2) AS sum_w
FROM facts f
LEFT JOIN LATERAL jsonb_to_recordset(f.items) AS it(kind text, weight float8) ON true
WHERE f.entity_id <= 150
GROUP BY f.kind
ORDER BY f.kind;

-- name: 18_jsonb_multitag_two_level_avg
WITH per_fact AS (
    SELECT f.id, tg.kind AS tag_kind, avg(tg.score) AS fact_tag_avg
    FROM facts f
    CROSS JOIN LATERAL jsonb_to_recordset(f.analysis->'tags') AS tg(kind text, score float8)
    WHERE f.entity_id <= 200
      AND f.analysis->>'flag' = 'ok'
      AND tg.kind IS NOT NULL
    GROUP BY f.id, tg.kind
)
SELECT tag_kind, count(DISTINCT id) AS n_facts, round(avg(fact_tag_avg)::numeric, 4) AS mean_fact_avg
FROM per_fact
GROUP BY tag_kind
ORDER BY tag_kind;

-- name: 19_distinct_highcard_code
SELECT f.kind, count(DISTINCT f.code) AS distinct_codes, count(*) AS n
FROM facts f
WHERE f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2025-01-01'
GROUP BY f.kind
ORDER BY f.kind;

-- name: 20_nonascii_lower_attr1
SELECT lower(f.attr1) AS norm_attr, count(*) AS n, sum(f.amount) AS total_amount
FROM facts f
WHERE f.entity_id <= 150
GROUP BY 1
ORDER BY 1;

-- name: 21_jsonb_scoped_key_map
SELECT coalesce(km.label, tg.kind) AS tag_label, count(*) AS n,
       round(avg(tg.score)::numeric, 4) AS mean_score
FROM facts f
CROSS JOIN LATERAL jsonb_to_recordset(f.analysis->'tags') AS tg(kind text, score float8)
LEFT JOIN key_mappings km ON km.dim1_id = f.dim1_id AND km.code = tg.kind
WHERE f.entity_id IN (
    SELECT eg.entity_id FROM entity_groups eg
    WHERE eg.group_id = 3 AND eg.deleted_at IS NULL
)
  AND tg.kind IS NOT NULL
GROUP BY 1
ORDER BY 1;

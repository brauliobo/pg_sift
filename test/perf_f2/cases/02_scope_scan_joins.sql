-- Family 2: Scope Scan, Joins, Range-Joins, LATERAL, UNION ALL (7 cases)

-- name: 08_scan_group80_filtered
SELECT f.kind, count(*) AS n, sum(f.amount) AS total_amount
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
WHERE eg.group_id = 3 AND eg.deleted_at IS NULL
  AND f.kind = 'k2' AND f.qty >= 10
GROUP BY f.kind
ORDER BY f.kind;

-- name: 09_scan_group350_window
SELECT f.status, count(*) AS n, sum(f.amount) AS total_amount
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
WHERE eg.group_id = 4 AND eg.deleted_at IS NULL
  AND f.event_date >= DATE '2024-06-01' AND f.event_date < DATE '2024-09-01'
  AND f.status < 5
GROUP BY f.status
ORDER BY f.status;

-- name: 10_scan_star_dim_join
SELECT d.kind AS dim_kind, count(*) AS n, sum(f.amount) AS total_amount
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
JOIN dims d ON d.dim1_id = f.dim1_id
WHERE eg.group_id = 3 AND eg.deleted_at IS NULL
  AND d.kind IN ('d1', 'd2')
GROUP BY d.kind
ORDER BY d.kind;

-- name: 11_scan_entity_range_join
SELECT e.mgr, count(*) AS n, sum(f.amount) AS total_amount
FROM facts f
JOIN entities e ON e.entity_id = f.entity_id
WHERE e.active
  AND e.dim1_id BETWEEN 1 AND 12
  AND f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'
GROUP BY e.mgr
ORDER BY e.mgr;

-- name: 12_scan_lateral_key_mappings
SELECT coalesce(km.label, it.kind) AS item_label, count(*) AS n, round(sum(it.weight)::numeric, 2) AS total_weight
FROM facts f
CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS it(kind text, weight float8)
LEFT JOIN key_mappings km ON km.dim1_id = f.dim1_id AND km.code = it.kind
WHERE f.entity_id IN (
    SELECT eg.entity_id FROM entity_groups eg
    WHERE eg.group_id = 3 AND eg.deleted_at IS NULL
)
  AND it.kind IS NOT NULL
GROUP BY 1
ORDER BY 1;

-- name: 13_scan_cte_union_all
WITH base AS NOT MATERIALIZED (
    SELECT f.event_date, f.kind, f.amount
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id IN (2, 3) AND eg.deleted_at IS NULL
      AND f.deleted_at IS NULL
      AND f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2025-01-01'
)
SELECT 'month'::text AS grain, date_trunc('month', event_date)::text AS bucket, count(*) AS n, sum(amount) AS total_amount
FROM base GROUP BY 2
UNION ALL
SELECT 'kind'::text AS grain, kind AS bucket, count(*) AS n, sum(amount) AS total_amount
FROM base GROUP BY 2
ORDER BY 1, 2;

-- name: 14_scan_overlapping_soft_del
SELECT eg.group_id, f.kind, count(*) AS n, sum(f.amount) AS total_amount
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
WHERE eg.group_id IN (5, 6, 7) AND eg.deleted_at IS NULL
  AND f.deleted_at IS NULL
GROUP BY eg.group_id, f.kind
ORDER BY eg.group_id, f.kind;

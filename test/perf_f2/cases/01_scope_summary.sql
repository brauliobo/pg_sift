-- Family 1: Scope Summary & Top-K Rings (7 cases)

-- name: 01_summary_group1_whole
SELECT count(*) AS n, sum(f.amount) AS total_amount, round(avg(f.score)::numeric, 4) AS avg_score
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
WHERE eg.group_id = 1 AND eg.deleted_at IS NULL;

-- name: 02_summary_group12_month
SELECT count(*) AS n, sum(f.amount) AS total_amount, min(f.score) AS min_score, max(f.score) AS max_score
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
WHERE eg.group_id = 2 AND eg.deleted_at IS NULL
  AND f.event_date >= DATE '2024-06-01' AND f.event_date < DATE '2024-07-01';

-- name: 03_summary_group80_quarter
SELECT date_trunc('month', f.event_date)::date AS mo, count(*) AS n, sum(f.amount) AS total_amount
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
WHERE eg.group_id = 3 AND eg.deleted_at IS NULL
  AND f.event_date >= DATE '2024-04-01' AND f.event_date < DATE '2024-07-01'
GROUP BY 1
ORDER BY 1;

-- name: 04_summary_group350_bloom
SELECT count(*) AS n, sum(f.amount) AS total_amount, round(avg(f.score)::numeric, 4) AS avg_score,
       min(f.qty) AS min_qty, max(f.qty) AS max_qty
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
WHERE eg.group_id = 4 AND eg.deleted_at IS NULL;

-- name: 05_summary_groupby_group_id
SELECT eg.group_id, count(*) AS n, sum(f.amount) AS total_amount, round(avg(f.score)::numeric, 4) AS avg_score
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
WHERE eg.deleted_at IS NULL
GROUP BY eg.group_id
ORDER BY eg.group_id;

-- name: 06_summary_multi_group_in
SELECT count(*) AS n, sum(f.amount) AS total_amount, round(avg(f.score)::numeric, 4) AS avg_score
FROM facts f
WHERE f.entity_id IN (
    SELECT eg.entity_id FROM entity_groups eg
    WHERE eg.group_id IN (1, 2, 3, 4) AND eg.deleted_at IS NULL
);

-- name: 07_summary_topk_latest20
SELECT f.id, f.entity_id, f.updated_at, f.amount
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
WHERE eg.group_id = 3 AND eg.deleted_at IS NULL
ORDER BY f.updated_at DESC
LIMIT 20;

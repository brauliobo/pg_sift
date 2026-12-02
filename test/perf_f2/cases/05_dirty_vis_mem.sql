-- Family 5: Dirty DML, Visibility, heap_free, Memory (6 cases)

-- name: 27_dirty_facts_15pct_agg
SELECT f.kind, count(*) AS n, sum(f.amount) AS total_amount, round(avg(f.score)::numeric, 4) AS avg_score
FROM facts f
GROUP BY f.kind
ORDER BY f.kind;

-- name: 28_dirty_facts_scoped_scan
SELECT f.kind, count(*) AS n, sum(f.amount) AS total_amount
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
WHERE eg.group_id = 4 AND eg.deleted_at IS NULL
  AND f.status < 6
GROUP BY f.kind
ORDER BY f.kind;

-- name: 29_dirty_facts_l0_slabs
SELECT f.entity_id, count(*) AS n, sum(f.amount) AS total_amount
FROM facts f
WHERE f.event_date >= DATE '2026-01-01'
GROUP BY f.entity_id
ORDER BY f.entity_id;

-- name: 30_quotes_heapfree_sparse_dead
SELECT q.kind, count(*) AS n, round(sum(q.px)::numeric, 2) AS total_px, sum(q.qty) AS total_qty
FROM quotes q
WHERE q.deleted_at IS NULL
GROUP BY q.kind
ORDER BY q.kind;

-- name: 31_quotes_heapfree_filtered_scan
SELECT q.dim1_id, count(*) AS n, round(avg(q.px)::numeric, 4) AS avg_px
FROM quotes q
WHERE q.entity_id BETWEEN 50 AND 300
  AND q.kind IN ('k1', 'k2')
  AND q.deleted_at IS NULL
GROUP BY q.dim1_id
ORDER BY q.dim1_id;

-- name: 32_highcard_mem_bound
-- setup: SET work_mem = '8MB';
-- teardown: RESET work_mem;
SELECT f.code, f.event_date, count(*) AS n, sum(f.amount) AS total_amount
FROM facts f
WHERE f.entity_id <= 200
GROUP BY f.code, f.event_date
HAVING count(*) > 1
ORDER BY f.code, f.event_date;

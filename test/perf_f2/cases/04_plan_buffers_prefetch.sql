-- Family 4: Planning Buffers & Prefetch / Async Read Batches (5 cases)

-- name: 22_plan_cold_warm_summary
SELECT count(*) AS n, sum(f.amount) AS total_amount, round(avg(f.score)::numeric, 10) AS avg_score
FROM facts f
JOIN entity_groups eg ON eg.entity_id = f.entity_id
WHERE eg.group_id = 3 AND eg.deleted_at IS NULL
  AND f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2025-01-01';

-- name: 23_plan_6cte_probe
WITH
  c1 AS (
    SELECT entity_id, count(*) AS cnt, sum(amount) AS amt
    FROM facts WHERE status < 5 GROUP BY entity_id
  ),
  c2 AS (
    SELECT entity_id, avg(score) AS avg_s
    FROM facts WHERE event_date >= DATE '2024-06-01' GROUP BY entity_id
  ),
  c3 AS (
    SELECT c1.entity_id, c1.cnt, c1.amt, c2.avg_s
    FROM c1 JOIN c2 ON c1.entity_id = c2.entity_id
  ),
  c4 AS (
    SELECT eg.group_id, count(*) AS hi_cnt
    FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.deleted_at IS NULL AND f.score > 50 GROUP BY eg.group_id
  ),
  c5 AS (
    SELECT eg.group_id, sum(c3.amt) AS g_amt, avg(c3.avg_s) AS g_avg
    FROM c3 JOIN entity_groups eg ON eg.entity_id = c3.entity_id
    WHERE eg.deleted_at IS NULL GROUP BY eg.group_id
  ),
  c6 AS (
    SELECT f.kind, count(*) AS k_cnt, avg((f.metrics->>'latency')::float8) AS avg_lat
    FROM facts f WHERE jsonb_typeof(f.metrics->'latency') = 'number'
    GROUP BY 1
  )
SELECT
  (SELECT count(*) FROM c5 JOIN c4 ON c4.group_id = c5.group_id WHERE c5.g_amt > 1000) AS big_groups,
  (SELECT round(max(avg_lat)::numeric, 4) FROM c6) AS max_lat;

-- name: 24_plan_key_order_window
SELECT f.entity_id, count(*) AS n, sum(f.amount) AS total_amount
FROM facts f
WHERE f.entity_id BETWEEN 100 AND 160
  AND f.event_date >= DATE '2024-03-01' AND f.event_date < DATE '2024-06-01'
GROUP BY f.entity_id
ORDER BY f.entity_id;

-- name: 25_plan_wide_prefetch_scan
SELECT f.kind, f.attr1, count(*) AS n, sum(f.amount) AS total_amount,
       round(avg(f.score)::numeric, 4) AS avg_score, min(f.event_date) AS min_d, max(f.event_date) AS max_d
FROM facts f
WHERE f.status < 8
GROUP BY f.kind, f.attr1
ORDER BY f.kind, f.attr1;

-- name: 26_plan_prepared_generic_scope
-- setup: SET plan_cache_mode = force_generic_plan; PREPARE p_scope(int, date, date) AS SELECT count(*) AS n, sum(f.amount) AS total_amount FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = $1 AND eg.deleted_at IS NULL AND f.event_date >= $2 AND f.event_date < $3;
-- teardown: DEALLOCATE p_scope; RESET plan_cache_mode;
-- explain_why_skip: PREPARE
EXECUTE p_scope(3, DATE '2024-04-01', DATE '2024-10-01');

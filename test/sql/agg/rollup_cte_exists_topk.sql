-- RC9 Executor Lane 11: multiply-referenced NOT MATERIALIZED vs MATERIALIZED aggregate inputs,
-- mapped-list EXISTS / NOT EXISTS plus independent mapped scalar expansion (same-element semantics),
-- conditional threshold / Top-K branches across planner budget changes, and GROUPING SETS vs split UNION ALL.
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;

-- Synthetic telemetry schema: devices, channels, gauge_map, ticks, and frames.
CREATE TEMP TABLE devices (
    id int PRIMARY KEY,
    rev text NOT NULL,
    region text NOT NULL,
    active bool NOT NULL
);
CREATE TEMP TABLE channels (
    id int PRIMARY KEY,
    rev text NOT NULL,
    wire text NOT NULL,
    pin text NOT NULL,
    band text,
    lane text,
    UNIQUE (rev, wire, pin)
);
CREATE TEMP TABLE gauge_map (
    bus int NOT NULL,
    pin text NOT NULL,
    label text NOT NULL,
    PRIMARY KEY (bus, pin)
);
CREATE TEMP TABLE ticks (
    seq int PRIMARY KEY,
    device int NOT NULL,
    stamp date NOT NULL,
    band text NOT NULL,
    amp float8 NOT NULL,
    flag int NOT NULL,
    denom int NOT NULL
);
CREATE TEMP TABLE frames (
    seq int PRIMARY KEY,
    device int NOT NULL,
    stamp date NOT NULL,
    bus int NOT NULL,
    payload jsonb
);

INSERT INTO devices
SELECT i, 'r' || (i % 2), 'reg' || (i % 4), (i % 5 <> 0)
FROM generate_series(1, 200) i;

INSERT INTO channels VALUES
    (1, 'r0', 'w1', 'p1', 'b0', 'l1'),
    (2, 'r0', 'w2', 'p2', 'b1', 'l2'),
    (3, 'r0', 'w3', 'p3', NULL, 'l3'),
    (4, 'r1', 'w1', 'p1', 'b1', 'l1'),
    (5, 'r1', 'w2', 'p2', 'b0', 'l2'),
    (6, 'r1', 'w3', 'p3', 'b1', 'l2');

INSERT INTO gauge_map VALUES
    (0, 'g1', 'in'), (0, 'g2', 'out'),
    (1, 'g1', 'out'), (1, 'g2', 'in');

INSERT INTO ticks
SELECT i,
       1 + (i % 200),
       DATE '2025-01-01' + (i / 200) % 90,
       'b' || (i % 4),
       ((i * 37) % 100) / 2.0,
       i % 3,
       CASE WHEN i = 1000 THEN 0 ELSE (i % 5) + 1 END
FROM generate_series(1, 18000) i;

-- Frames include:
--  * cross-element trap rows (i % 3 = 0): elem1=(w1,p1 -> b0 on r0, amp=5), elem2=(w2,p2 -> b1 on r0, amp=15)
--    so same-element (band='b0' AND amp>=10) must be FALSE on r0 and TRUE on r1 (where w2,p2 -> b0, amp=15).
--  * same-element match rows (i % 3 = 1): elem1=(w1,p1 -> b0 on r0, amp=12), elem2=(w2,p2 -> b1 on r0, amp=3)
--  * unmatched wire/pin rows (i % 3 = 2): elem=(w3,p3 -> NULL/b1, amp=20)
--  * edge rows: empty ticks array, NULL ticks, NULL payload.
INSERT INTO frames
SELECT i,
       CASE WHEN i % 5 = 0 THEN 1 + (i % 6) ELSE 1 END,
       DATE '2025-01-01' + (CASE WHEN i % 7 = 0 THEN (i / 7) % 30 ELSE 0 END),
       i % 2,
       CASE
           WHEN i = 6001 THEN jsonb_build_object('ticks', '[]'::jsonb, 'gauges', jsonb_build_object('g1', 5))
           WHEN i = 6002 THEN jsonb_build_object('gauges', jsonb_build_object('g2', 9))
           WHEN i = 6003 THEN NULL
           WHEN i % 3 = 0 THEN
               jsonb_build_object(
                   'ticks', jsonb_build_array(
                       jsonb_build_object('w', 'w1', 'p', 'p1', 'amp', 5),
                       jsonb_build_object('w', 'w2', 'p', 'p2', 'amp', 15)
                   ),
                   'gauges', jsonb_build_object('g1', 10, 'g2', 20)
               )
           WHEN i % 3 = 1 THEN
               jsonb_build_object(
                   'ticks', jsonb_build_array(
                       jsonb_build_object('w', 'w1', 'p', 'p1', 'amp', 12),
                       jsonb_build_object('w', 'w2', 'p', 'p2', 'amp', 3)
                   ),
                   'gauges', jsonb_build_object('g1', 7, 'g2', 13)
               )
           ELSE
               jsonb_build_object(
                   'ticks', jsonb_build_array(
                       jsonb_build_object('w', 'w3', 'p', 'p3', 'amp', 20)
                   ),
                   'gauges', jsonb_build_object('g1', 4)
               )
       END || CASE WHEN i <= 6000 AND i % 11 = 0 THEN '{"direct":true}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(1, 6003) i;

CREATE INDEX devices_log ON devices USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX channels_log ON channels USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX ticks_col ON ticks USING sift_col (seq, device, stamp, band, amp, flag, denom)
    WITH (key_order = 'device, stamp', preagg = 'off');
CREATE INDEX ticks_day ON ticks USING sift_preagg (device, stamp, band)
    WITH (base = 'ticks_col', measures = 'avg(amp), count(amp), sum(amp), count(distinct seq)');
CREATE INDEX frames_col ON frames USING sift_col (seq, device, stamp, bus, payload)
    WITH (key_order = 'device, stamp',
          paths = 'payload.direct astext, payload.ticks[]{w astext, p astext, amp float8}, payload.gauges.* float8',
          buckets = 'payload.ticks[].amp: [6.0, 12.0]',
          preagg = 'off', track_changes = 'seq');
CREATE INDEX frames_day ON frames USING sift_preagg (device, stamp)
    WITH (base = 'frames_col', unnest = 'payload.ticks', dims = 'band, lane',
          measures = 'avg(amp), count(amp), buckets(amp, 6, 12), per_fact',
          granularity = 'part',
          list_lookup = 'device -> devices(id, rev) | channels(rev, wire=w, pin=p) -> (band, lane) where band IS NOT NULL bypass payload.direct');
VACUUM (FREEZE, ANALYZE) devices, channels, gauge_map, ticks, frames;

CREATE FUNCTION pg_temp.check_plan(label text, q text)
RETURNS TABLE(
    case_name text,
    parity_ok bool,
    provider text,
    sift_nodes int,
    cte_scans int,
    scanned int,
    stored int,
    stored_arms int
) LANGUAGE plpgsql AS $$
DECLARE
    rep jsonb;
    diff bigint;
BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _l11_ref AS ' || q;

    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE _l11_act AS ' || q INTO rep;

    SELECT count(*) INTO diff FROM (
        (SELECT * FROM _l11_act EXCEPT ALL SELECT * FROM _l11_ref)
        UNION ALL
        (SELECT * FROM _l11_ref EXCEPT ALL SELECT * FROM _l11_act)
    ) d;
    DROP TABLE _l11_act, _l11_ref;

    case_name := label;
    parity_ok := (diff = 0);
    SELECT coalesce(
               string_agg(DISTINCT n->>'Custom Plan Provider', ',' ORDER BY n->>'Custom Plan Provider'),
               'ORDINARY'
           ),
           count(*)::int,
           coalesce(sum((n->'Sift'->'Granules'->>'Scanned')::int), 0),
           coalesce(sum((n->'Sift'->'Granules'->>'Answered From Stored Aggregates')::int), 0),
           coalesce(sum((n->>'Stored Preaggregate Arms')::int), 0)
    INTO provider, sift_nodes, scanned, stored, stored_arms
    FROM jsonb_path_query(rep, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') n;

    SELECT count(*)::int INTO cte_scans
    FROM jsonb_path_query(rep, 'strict $.** ? (@."Node Type" == "CTE Scan")') n;

    RETURN NEXT;
END $$;

CREATE FUNCTION pg_temp.check_outcome(q text, enable_agg bool)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
    PERFORM set_config('sift.enable_agg', CASE WHEN enable_agg THEN 'on' ELSE 'off' END, true);
    EXECUTE q INTO r;
    RETURN 'OK:' || coalesce(r, 'null');
EXCEPTION WHEN OTHERS THEN
    RETURN 'ERR:' || SQLSTATE;
END $$;

-- ============================================================================
-- Part 1: Multiply-referenced NOT MATERIALIZED vs MATERIALIZED aggregate inputs
-- ============================================================================

-- 1a. Quiet MATERIALIZED agg CTE read by two UNION ALL branches must stay shared (1 Sift Aggregate, 0 scanned, stored > 0).
SELECT case_name, parity_ok, provider, sift_nodes, cte_scans >= 2 AS shared_cte, scanned = 0 AS zero_raw, stored > 0 AS used_stored
FROM pg_temp.check_plan('1a_mat_union_shared', $$
    WITH agg_in AS MATERIALIZED (
        SELECT device, stamp, band, count(*) AS c
        FROM ticks
        WHERE stamp BETWEEN DATE '2025-01-10' AND DATE '2025-03-20'
        GROUP BY device, stamp, band
    )
    SELECT 'dev' AS kind, device::text AS k, sum(c) AS v FROM agg_in GROUP BY device
    UNION ALL
    SELECT 'band' AS kind, band AS k, sum(c) AS v FROM agg_in GROUP BY band
$$);

-- 1b. Multiply-referenced NOT MATERIALIZED agg CTE in self-join/threshold shares 1 Sift Aggregate (not 2x stored hits).
WITH m AS (
    SELECT stored FROM pg_temp.check_plan('1b_mat_ref', $$
        WITH agg_in AS MATERIALIZED (
            SELECT device, band, count(*) AS c
            FROM ticks
            WHERE stamp BETWEEN DATE '2025-01-10' AND DATE '2025-03-20'
            GROUP BY device, band
        )
        SELECT a.device, a.band, a.c, b.tot
        FROM agg_in a
        JOIN (SELECT device, sum(c) AS tot FROM agg_in GROUP BY device) b ON b.device = a.device
    $$)
),
nm AS (
    SELECT * FROM pg_temp.check_plan('1b_notmat_selfjoin_shared', $$
        WITH agg_in AS NOT MATERIALIZED (
            SELECT device, band, count(*) AS c
            FROM ticks
            WHERE stamp BETWEEN DATE '2025-01-10' AND DATE '2025-03-20'
            GROUP BY device, band
        )
        SELECT a.device, a.band, a.c, b.tot
        FROM agg_in a
        JOIN (SELECT device, sum(c) AS tot FROM agg_in GROUP BY device) b ON b.device = a.device
    $$)
)
SELECT nm.case_name, nm.parity_ok, nm.provider, nm.sift_nodes, nm.cte_scans >= 2 AS shared_cte,
       nm.scanned = 0 AS zero_raw, nm.stored > 0 AND nm.stored = m.stored AS stored_hits_not_doubled
FROM nm, m;

-- 1c. Multiply-referenced NOT MATERIALIZED agg CTE feeding two Top-K threshold branches shares 1 Sift Aggregate.
SELECT case_name, parity_ok, provider, sift_nodes, cte_scans >= 2 AS shared_cte, scanned = 0 AS zero_raw, stored > 0 AS used_stored
FROM pg_temp.check_plan('1c_notmat_topk_shared', $$
    WITH per_dev AS NOT MATERIALIZED (
        SELECT device, count(*) AS cnt
        FROM ticks
        WHERE stamp BETWEEN DATE '2025-01-10' AND DATE '2025-03-20'
        GROUP BY device
        HAVING count(*) >= 40
    )
    (SELECT 'top' AS kind, device, cnt FROM per_dev ORDER BY cnt DESC, device LIMIT 5)
    UNION ALL
    (SELECT 'bot' AS kind, device, cnt FROM per_dev ORDER BY cnt ASC, device LIMIT 5)
$$);

-- 1d. Negative control: disjoint selective filters on NOT MATERIALIZED agg CTE preserve exact parity.
SELECT case_name, parity_ok, provider, scanned = 0 AS zero_raw, stored > 0 AS used_stored
FROM pg_temp.check_plan('1d_notmat_disjoint_filters', $$
    WITH agg_in AS NOT MATERIALIZED (
        SELECT device, band, count(*) AS c
        FROM ticks
        WHERE stamp BETWEEN DATE '2025-01-10' AND DATE '2025-03-20'
        GROUP BY device, band
    )
    SELECT 'd1' AS tag, device, band, c FROM agg_in WHERE device = 1
    UNION ALL
    SELECT 'd2' AS tag, device, band, c FROM agg_in WHERE device = 2
$$);

-- 1e. Negative control (error-order safety): raising NOT MATERIALIZED agg CTE with WHERE false must NOT eagerly raise.
SELECT pg_temp.check_outcome(q, true) = pg_temp.check_outcome(q, false) AS raise_parity,
       pg_temp.check_outcome(q, true) AS outcome
FROM (VALUES ($$
    WITH risky AS NOT MATERIALIZED (
        SELECT device, count(*) AS c
        FROM ticks
        WHERE 100 / denom > 0
        GROUP BY device
    )
    SELECT coalesce(
        (SELECT sum(c) FROM risky WHERE false),
        0
    )::text
$$)) AS t(q);

-- 1f. Combined GROUPING SETS vs split UNION ALL over NOT MATERIALIZED grouped input with skewed overlapping keys.
SELECT case_name, parity_ok, provider, stored_arms
FROM pg_temp.check_plan('1f_combined_gsets_count_star', $$
    WITH decoded AS NOT MATERIALIZED (
        SELECT f.seq, f.device, f.stamp, t.amp,
               CASE WHEN f.payload ? 'direct' THEN t.w ELSE c.band END AS band,
               CASE WHEN f.payload ? 'direct' THEN t.p ELSE c.lane END AS lane
        FROM frames f
        JOIN devices d ON d.id = f.device
        CROSS JOIN LATERAL jsonb_to_recordset(f.payload -> 'ticks') t(w text, p text, amp float8)
        LEFT JOIN LATERAL (
            SELECT band, lane FROM channels w
            WHERE w.rev = d.rev AND w.wire = t.w AND w.pin = t.p AND w.band IS NOT NULL AND NOT (f.payload ? 'direct')
            LIMIT 1
        ) c ON true
        WHERE f.stamp BETWEEN DATE '2025-01-01' AND DATE '2025-01-31'
          AND f.seq <= 6000
    ),
    strata AS NOT MATERIALIZED (
        SELECT seq, device, stamp, band, lane, avg(amp) AS v, count(*) AS n
        FROM decoded WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT seq, device, stamp, band, NULL::text, avg(amp), count(*)
        FROM decoded WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4
        UNION ALL
        SELECT seq, device, stamp, NULL::text, NULL::text, avg(amp), count(*)
        FROM decoded GROUP BY 1, 2, 3
    )
    SELECT device, stamp, band, lane,
           count(*) AS cells,
           count(*) FILTER (WHERE v < 6.0) AS lo,
           count(*) FILTER (WHERE v >= 12.0) AS hi
    FROM strata
    GROUP BY GROUPING SETS ((device, stamp, band, lane), (stamp, band, lane), (device, stamp))
$$);

SELECT case_name, parity_ok, provider, stored_arms
FROM pg_temp.check_plan('1f_split_union_distinct_seq', $$
    WITH decoded AS NOT MATERIALIZED (
        SELECT f.seq, f.device, f.stamp, t.amp,
               CASE WHEN f.payload ? 'direct' THEN t.w ELSE c.band END AS band,
               CASE WHEN f.payload ? 'direct' THEN t.p ELSE c.lane END AS lane
        FROM frames f
        JOIN devices d ON d.id = f.device
        CROSS JOIN LATERAL jsonb_to_recordset(f.payload -> 'ticks') t(w text, p text, amp float8)
        LEFT JOIN LATERAL (
            SELECT band, lane FROM channels w
            WHERE w.rev = d.rev AND w.wire = t.w AND w.pin = t.p AND w.band IS NOT NULL AND NOT (f.payload ? 'direct')
            LIMIT 1
        ) c ON true
        WHERE f.stamp BETWEEN DATE '2025-01-01' AND DATE '2025-01-31'
          AND f.seq <= 6000
    ),
    strata AS NOT MATERIALIZED (
        SELECT seq, device, stamp, band, lane, avg(amp) AS v, count(*) AS n
        FROM decoded WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT seq, device, stamp, band, NULL::text, avg(amp), count(*)
        FROM decoded WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4
        UNION ALL
        SELECT seq, device, stamp, NULL::text, NULL::text, avg(amp), count(*)
        FROM decoded GROUP BY 1, 2, 3
    )
    SELECT device, stamp, band, lane,
           count(*) AS cells, count(DISTINCT seq) AS frames,
           count(DISTINCT seq) FILTER (WHERE v < 6.0) AS lo,
           count(DISTINCT seq) FILTER (WHERE v >= 12.0) AS hi
    FROM strata
    GROUP BY device, stamp, band, lane
    UNION ALL
    SELECT NULL::int, stamp, band, lane,
           count(*), count(DISTINCT seq),
           count(DISTINCT seq) FILTER (WHERE v < 6.0),
           count(DISTINCT seq) FILTER (WHERE v >= 12.0)
    FROM strata
    GROUP BY stamp, band, lane
$$);

-- ============================================================================
-- Part 2: Mapped-list EXISTS / NOT EXISTS + independent mapped scalar expansion
-- ============================================================================

-- 2a. Mapped-list EXISTS (same-element band='b0' AND amp>=10) + independent jsonb_each(gauges) LEFT JOIN gauge_map.
SELECT case_name, parity_ok, provider, sift_nodes
FROM pg_temp.check_plan('2a_exists_mapped_plus_gauges', $$
    SELECT coalesce(gm.label, g.key) AS g_label, count(*) AS cnt, sum((g.value #>> '{}')::float8) AS s
    FROM frames f
    JOIN devices d ON d.id = f.device
    CROSS JOIN LATERAL jsonb_each(f.payload -> 'gauges') g
    LEFT JOIN gauge_map gm ON gm.bus = f.bus AND gm.pin = g.key
    WHERE EXISTS (
        SELECT 1
        FROM jsonb_to_recordset(f.payload -> 'ticks') e(w text, p text, amp float8)
        JOIN channels c ON c.rev = d.rev AND c.wire = e.w AND c.pin = e.p
        WHERE c.band = 'b0' AND e.amp >= 10
    )
    GROUP BY 1 ORDER BY 1
$$);

-- 2b. Mapped-list NOT EXISTS (same-element predicate, including empty/NULL ticks) + independent jsonb_each(gauges).
SELECT case_name, parity_ok, provider, sift_nodes
FROM pg_temp.check_plan('2b_not_exists_mapped_plus_gauges', $$
    SELECT coalesce(gm.label, g.key) AS g_label, count(*) AS cnt, sum((g.value #>> '{}')::float8) AS s
    FROM frames f
    JOIN devices d ON d.id = f.device
    CROSS JOIN LATERAL jsonb_each(f.payload -> 'gauges') g
    LEFT JOIN gauge_map gm ON gm.bus = f.bus AND gm.pin = g.key
    WHERE NOT EXISTS (
        SELECT 1
        FROM jsonb_to_recordset(f.payload -> 'ticks') e(w text, p text, amp float8)
        JOIN channels c ON c.rev = d.rev AND c.wire = e.w AND c.pin = e.p
        WHERE c.band = 'b0' AND e.amp >= 10
    )
    GROUP BY 1 ORDER BY 1
$$);

-- 2c. FILTER (WHERE EXISTS ...) with LEFT JOIN COALESCE + independent jsonb_each(gauges) LEFT JOIN gauge_map.
SELECT case_name, parity_ok, provider, sift_nodes
FROM pg_temp.check_plan('2c_filter_exists_coalesce_plus_gauges', $$
    SELECT coalesce(gm.label, g.key) AS g_label,
           count(*) AS cnt,
           count(*) FILTER (WHERE EXISTS (
               SELECT 1
               FROM jsonb_to_recordset(f.payload -> 'ticks') e(w text, p text, amp float8)
               LEFT JOIN channels c ON c.rev = d.rev AND c.wire = e.w AND c.pin = e.p
               WHERE coalesce(c.band, e.w) = 'b0' AND e.amp >= 10
           )) AS matched_cnt
    FROM frames f
    JOIN devices d ON d.id = f.device
    CROSS JOIN LATERAL jsonb_each(f.payload -> 'gauges') g
    LEFT JOIN gauge_map gm ON gm.bus = f.bus AND gm.pin = g.key
    GROUP BY 1 ORDER BY 1
$$);

-- 2d. Mapped-list EXISTS + independent outer jsonb_to_recordset(ticks) LEFT JOIN channels.
SELECT case_name, parity_ok, provider, sift_nodes
FROM pg_temp.check_plan('2d_exists_mapped_plus_outer_ticks', $$
    SELECT c2.band, count(*) AS cnt, sum(t.amp) AS s
    FROM frames f
    JOIN devices d ON d.id = f.device
    CROSS JOIN LATERAL jsonb_to_recordset(f.payload -> 'ticks') t(w text, p text, amp float8)
    LEFT JOIN channels c2 ON c2.rev = d.rev AND c2.wire = t.w AND c2.pin = t.p
    WHERE EXISTS (
        SELECT 1
        FROM jsonb_to_recordset(f.payload -> 'ticks') e(w text, p text, amp float8)
        JOIN channels c ON c.rev = d.rev AND c.wire = e.w AND c.pin = e.p
        WHERE c.band = 'b0' AND e.amp >= 10
    )
    GROUP BY 1 ORDER BY 1
$$);

-- 2e. Negative control: cross-element trap rows (rev='r0', seq % 3 = 0) must NOT match same-element EXISTS.
SELECT count(*) = 0 AS cross_element_rejected
FROM frames f
JOIN devices d ON d.id = f.device
WHERE d.rev = 'r0' AND f.seq <= 6000 AND f.seq % 3 = 0
  AND EXISTS (
      SELECT 1
      FROM jsonb_to_recordset(f.payload -> 'ticks') e(w text, p text, amp float8)
      JOIN channels c ON c.rev = d.rev AND c.wire = e.w AND c.pin = e.p
      WHERE c.band = 'b0' AND e.amp >= 10
  );

-- ============================================================================
-- Part 3: Conditional threshold / Top-K branches across planner budget changes
-- ============================================================================

CREATE FUNCTION pg_temp.check_topk_budgets(label text, q text)
RETURNS TABLE(budget text, case_name text, parity_ok bool, provider text, sift_nodes int)
LANGUAGE plpgsql AS $$
DECLARE
    r record;
BEGIN
    -- stock
    SET LOCAL seq_page_cost = 1; SET LOCAL random_page_cost = 4; SET LOCAL work_mem = '4MB'; SET LOCAL hash_mem_multiplier = 2;
    SELECT * INTO r FROM pg_temp.check_plan(label, q);
    budget := 'stock'; case_name := r.case_name; parity_ok := r.parity_ok; provider := r.provider; sift_nodes := r.sift_nodes;
    RETURN NEXT;

    -- low_mem
    SET LOCAL work_mem = '64kB';
    SELECT * INTO r FROM pg_temp.check_plan(label, q);
    budget := 'low_mem'; case_name := r.case_name; parity_ok := r.parity_ok; provider := r.provider; sift_nodes := r.sift_nodes;
    RETURN NEXT;

    -- ssd
    SET LOCAL random_page_cost = 1.1; SET LOCAL work_mem = '64MB';
    SELECT * INTO r FROM pg_temp.check_plan(label, q);
    budget := 'ssd'; case_name := r.case_name; parity_ok := r.parity_ok; provider := r.provider; sift_nodes := r.sift_nodes;
    RETURN NEXT;

    -- tuned
    SET LOCAL seq_page_cost = 100; SET LOCAL random_page_cost = 4; SET LOCAL work_mem = '4GB';
    SELECT * INTO r FROM pg_temp.check_plan(label, q);
    budget := 'tuned'; case_name := r.case_name; parity_ok := r.parity_ok; provider := r.provider; sift_nodes := r.sift_nodes;
    RETURN NEXT;
END $$;

-- 3a. Grouped HAVING conditional threshold + Top-K across all budget profiles.
SELECT * FROM pg_temp.check_topk_budgets('3a_grouped_having_topk', $$
    SELECT device, band, count(*) AS cnt, round(avg(amp)::numeric, 6) AS mean_amp
    FROM ticks
    WHERE stamp BETWEEN DATE '2025-01-10' AND DATE '2025-03-20'
    GROUP BY device, band
    HAVING count(*) >= 10 AND avg(amp) >= 20
    ORDER BY mean_amp DESC, device, band
    LIMIT 15
$$);

-- 3b. Row-level conditional CASE threshold + Top-K across all budget profiles.
SELECT * FROM pg_temp.check_topk_budgets('3b_row_cond_topk', $$
    SELECT seq, device, band, amp
    FROM ticks
    WHERE stamp BETWEEN DATE '2025-01-10' AND DATE '2025-03-20'
      AND CASE WHEN flag = 0 THEN amp >= 35 ELSE amp >= 42 END
    ORDER BY amp DESC, seq
    LIMIT 20
$$);

-- 3c. Two-branch conditional threshold Top-K over NOT MATERIALIZED agg CTE across all budget profiles (1 shared scan).
SELECT * FROM pg_temp.check_topk_budgets('3c_two_branch_cond_topk', $$
    WITH base AS NOT MATERIALIZED (
        SELECT device, band, count(*) AS cnt
        FROM ticks
        WHERE stamp BETWEEN DATE '2025-01-10' AND DATE '2025-03-20'
        GROUP BY device, band
    )
    (SELECT 'hi' AS tier, device, band, cnt FROM base WHERE cnt >= 10 ORDER BY cnt DESC, device, band LIMIT 8)
    UNION ALL
    (SELECT 'lo' AS tier, device, band, cnt FROM base WHERE cnt >= 10 ORDER BY cnt ASC, device, band LIMIT 8)
$$);

-- 3d. Negative control: point-order B-tree Top-K where ordinary Index Scan is legitimately cheaper under SSD budgets.
CREATE INDEX ticks_amp_btree ON ticks (amp DESC, seq);
VACUUM ANALYZE ticks;
SELECT budget, case_name, parity_ok, provider = 'ORDINARY' AS btree_chosen
FROM pg_temp.check_topk_budgets('3d_btree_topk_neg_ctrl', $$
    SELECT seq, device, band, amp
    FROM ticks
    WHERE stamp BETWEEN DATE '2025-01-10' AND DATE '2025-03-20'
      AND CASE WHEN flag = 0 THEN amp >= 40 ELSE amp >= 45 END
    ORDER BY amp DESC, seq
    LIMIT 20
$$)
WHERE budget IN ('stock', 'ssd');

-- Cleanup
DROP FUNCTION pg_temp.check_topk_budgets(text, text);
DROP FUNCTION pg_temp.check_outcome(text, bool);
DROP FUNCTION pg_temp.check_plan(text, text);
DROP TABLE frames, ticks, gauge_map, channels, devices;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET sift.async_maintenance;
RESET timezone;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;

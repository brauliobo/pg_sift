-- Composable SiftBatch pipeline, standalone parallel vectorized SiftHashJoin (INNER/LEFT/RIGHT/FULL/SEMI/ANTI,
-- multi-column & expression keys, residual ON quals, fact-to-fact joins), and single-pass radix-partitioned Grace
-- star spill (>1 spilling dimensions under tight work_mem, including preserved RIGHT/FULL dims, with 0 ExecReScan loops).
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE entity_groups (
    id int PRIMARY KEY,
    label text NOT NULL,
    tier int NOT NULL
);
CREATE TABLE entities (
    id int PRIMARY KEY,
    group_id int,
    label text NOT NULL,
    threshold int NOT NULL
);
CREATE TABLE dims (
    id int PRIMARY KEY,
    tag text NOT NULL,
    threshold int NOT NULL
);
CREATE TABLE items (
    id int PRIMARY KEY,
    dim_id int NOT NULL,
    weight int NOT NULL
);
CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int,
    group_id int,
    dim_id int,
    item_id int,
    event_date date NOT NULL,
    metrics numeric(10, 2),
    excl_col int NOT NULL
);
CREATE TABLE facts_peer (
    id int PRIMARY KEY,
    entity_id int,
    group_id int,
    metrics int NOT NULL
);

INSERT INTO entity_groups
SELECT g, repeat(md5(g::text), 5), g % 5
FROM generate_series(1, 1200) g;

INSERT INTO entities
SELECT g, CASE WHEN g % 37 = 0 THEN NULL ELSE 1 + (g % 1100) END, repeat(md5((g + 10000)::text), 5), (g % 9) * 10
FROM generate_series(1, 1200) g;

INSERT INTO dims
SELECT g, 'tag_' || (g % 7), (g % 5) * 15
FROM generate_series(1, 200) g;

INSERT INTO items
SELECT g, 1 + (g % 200), 1 + (g % 4)
FROM generate_series(1, 200) g;

INSERT INTO facts
SELECT g,
       CASE WHEN g % 29 = 0 THEN NULL ELSE 1 + (g % 60) END,
       CASE WHEN g % 31 = 0 THEN NULL ELSE 1 + (g % 55) END,
       1 + (g % 180),
       1 + (g % 180),
       date '2025-01-01' + (g % 90),
       ((g % 100) * 1.25)::numeric(10, 2),
       g % 11
FROM generate_series(1, 6000) g;

INSERT INTO facts_peer
SELECT g,
       CASE WHEN g % 23 = 0 THEN NULL ELSE 1 + (g % 65) END,
       CASE WHEN g % 19 = 0 THEN NULL ELSE 1 + (g % 55) END,
       (g % 80) + 1
FROM generate_series(1, 3000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, group_id, dim_id, item_id, event_date, metrics, excl_col);
CREATE INDEX facts_peer_col ON facts_peer USING sift_col (id, entity_id, group_id, metrics);
VACUUM (FREEZE, ANALYZE) facts, facts_peer, entities, entity_groups, dims, items;

CREATE FUNCTION pg_temp.check_parity(q text, expect_node text DEFAULT NULL)
RETURNS TABLE (matched_node bool, diff_rows bigint) LANGUAGE plpgsql AS $$
DECLARE
    p text;
BEGIN
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO diff_rows FROM ((TABLE r_off EXCEPT ALL TABLE r_on) UNION ALL (TABLE r_on EXCEPT ALL TABLE r_off)) d;
    SELECT string_agg(l, E'\n') INTO p FROM (SELECT l FROM pg_temp.explain_lines(q) l) s;
    matched_node := (expect_node IS NULL) OR (p LIKE '%' || expect_node || '%');
    DROP TABLE r_off, r_on;
    RETURN NEXT;
END $$;

CREATE FUNCTION pg_temp.explain_lines(q text)
RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    RETURN QUERY EXECUTE 'EXPLAIN (COSTS OFF) ' || q;
END $$;

-- 1. 5-table star/snowflake join staying vectorized with exact parity
SET sift.agg_force = on;
SELECT 'five_table_snowflake' AS case_name, (pg_temp.check_parity($q$
    SELECT d.tag, i.weight, g.tier, count(*) AS n, sum(f.metrics) AS total
    FROM facts f
    JOIN entities e ON e.id = f.entity_id
    JOIN entity_groups g ON g.id = e.group_id
    JOIN dims d ON d.id = f.dim_id
    JOIN items i ON i.id = f.item_id
    GROUP BY d.tag, i.weight, g.tier
$q$, 'Custom Scan (Sift ')).*;

-- 2. Standalone Sift Hash Join: INNER, LEFT, RIGHT, FULL, SEMI, ANTI + multi-key + expr-key + residual ON
SELECT 'join_inner' AS case_name, (pg_temp.check_parity($q$
    SELECT f.id, d.tag FROM facts f JOIN dims d ON f.dim_id = d.id WHERE f.id <= 400
$q$, 'Custom Scan (Sift Hash Join)')).*;

SELECT 'join_left' AS case_name, (pg_temp.check_parity($q$
    SELECT f.id, d.tag FROM facts f LEFT JOIN dims d ON f.dim_id = d.id AND d.id <= 90 WHERE f.id <= 400
$q$, 'Custom Scan (Sift Hash Join)')).*;

SELECT 'join_right' AS case_name, (pg_temp.check_parity($q$
    SELECT f.id, d.id AS did, d.tag FROM facts f RIGHT JOIN dims d ON f.dim_id = d.id AND f.id <= 200
$q$, 'Custom Scan (Sift Hash Join)')).*;

SELECT 'join_full' AS case_name, (pg_temp.check_parity($q$
    SELECT f.id, d.id AS did FROM (SELECT id, entity_id FROM facts WHERE id <= 300) f
    FULL JOIN (SELECT id FROM dims WHERE id <= 25) d ON f.entity_id = d.id
$q$, 'Custom Scan (Sift Hash Join)')).*;

SELECT 'join_semi' AS case_name, (pg_temp.check_parity($q$
    SELECT f.id, f.metrics FROM facts f WHERE EXISTS (SELECT 1 FROM dims d WHERE d.id = f.dim_id AND d.threshold >= 30) AND f.id <= 400
$q$, 'Custom Scan (Sift Hash Join)')).*;

SELECT 'join_anti' AS case_name, (pg_temp.check_parity($q$
    SELECT f.id, f.metrics FROM facts f WHERE NOT EXISTS (SELECT 1 FROM dims d WHERE d.id = f.dim_id AND d.threshold >= 30) AND f.id <= 400
$q$, 'Custom Scan (Sift Hash Join)')).*;

SELECT 'join_multi_key_and_resid' AS case_name, (pg_temp.check_parity($q$
    SELECT f.id, p.id AS pid FROM facts f
    JOIN facts_peer p ON f.entity_id = p.entity_id AND f.group_id = p.group_id AND f.excl_col < p.metrics
    WHERE f.id <= 250 AND p.id <= 250
$q$, 'Custom Scan (Sift Hash Join)')).*;

SELECT 'join_expr_key' AS case_name, (pg_temp.check_parity($q$
    SELECT f.id, d.tag FROM facts f JOIN dims d ON (f.dim_id % 37) = (d.id % 37) WHERE f.id <= 150 AND d.id <= 40
$q$, 'Custom Scan (Sift Hash Join)')).*;

-- 3. Multi-join feeding Sift Batch Aggregate directly over SiftBatch (verifying Batch Input: SiftHashJoin, Direct Batches > 0)
SET work_mem = '64kB';
SELECT 'siftbatch_agg_over_hash_join' AS case_name, (pg_temp.check_parity($q$
    SELECT e.label AS e_label, count(*) AS n, sum(f.metrics) AS total
    FROM facts f
    JOIN entities e ON e.id = f.entity_id
    JOIN entity_groups g ON g.id = f.group_id
    GROUP BY e.label
$q$, 'Custom Scan (Sift Batch Aggregate)')).*;

CREATE FUNCTION pg_temp.direct_batches(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    p text;
    m text[];
BEGIN
    SELECT string_agg(l, E'\n') INTO p FROM (SELECT l FROM pg_temp.explain_analyze_lines(q) l) s;
    m := regexp_match(p, 'Direct Batches: (\d+)');
    RETURN COALESCE(m[1]::bigint, 0);
END $$;

CREATE FUNCTION pg_temp.explain_analyze_lines(q text)
RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q;
END $$;

SELECT pg_temp.direct_batches($q$
    SELECT e.label AS e_label, count(*) AS n
    FROM facts f
    JOIN entities e ON e.id = f.entity_id
    JOIN entity_groups g ON g.id = f.group_id
    GROUP BY e.label
$q$) > 0 AS direct_siftbatch_exchange;
RESET work_mem;

-- 4. Parallel Sift Hash Join (disable PG joins + agg_force off so parallel cost beats serial cost)
RESET sift.agg_force;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_nestloop = off;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;

SELECT 'parallel_sift_hash_join' AS case_name, (pg_temp.check_parity($q$
    SELECT f.id, d.tag FROM facts f JOIN dims d ON f.dim_id = d.id WHERE f.excl_col < 5
$q$, 'Parallel Custom Scan (Sift Hash Join)')).*;

RESET min_parallel_index_scan_size;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
SET max_parallel_workers_per_gather = 0;
RESET enable_nestloop;
RESET enable_mergejoin;
RESET enable_hashjoin;
SET sift.agg_force = on;

-- 5. Single-pass radix-partitioned Grace spill: >1 spilling dimensions under tight work_mem = '64kB'
--    Verify 0 ERRORs, 0 ExecReScan loops (Actual Loops <= 1 on every Seq Scan), and exact heap parity.
SET work_mem = '64kB';

CREATE FUNCTION pg_temp.check_radix_spill(q text)
RETURNS TABLE (has_sift_node bool, spill_active bool, max_dim_loops int) LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
    WITH RECURSIVE nodes(n) AS (
        SELECT plan->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        bool_or(n->>'Custom Plan Provider' IN ('Sift Aggregate', 'Sift Hash Join', 'Sift Batch Aggregate')),
        bool_or(
            COALESCE((n->>'Lookup Passes')::int, 0) > 1
            OR COALESCE((n->>'Spill Bytes')::bigint, 0) > 0
            OR COALESCE((n->>'Hash Partitions')::int, 0) > 1
            OR COALESCE((n->'Sift'->'I/O and Memory'->>'Spill Bytes')::bigint, 0) > 0
        ),
        COALESCE(max((n->>'Actual Loops')::int) FILTER (WHERE n->>'Relation Name' IN ('entities', 'entity_groups')), 0)
    INTO has_sift_node, spill_active, max_dim_loops
    FROM nodes;
    RETURN NEXT;
END $$;

SELECT 'multi_dim_spill_inner' AS case_name,
       (pg_temp.check_parity($q$
           SELECT e.label AS e_label, g.label AS g_label, count(*) AS n, sum(f.metrics) AS total
           FROM facts f
           JOIN entities e ON e.id = f.entity_id
           JOIN entity_groups g ON g.id = f.group_id
           GROUP BY e.label, g.label
       $q$)).*,
       r.has_sift_node,
       r.spill_active,
       r.max_dim_loops <= 1 AS single_pass_no_rescan
FROM pg_temp.check_radix_spill($q$
    SELECT e.label AS e_label, g.label AS g_label, count(*) AS n, sum(f.metrics) AS total
    FROM facts f
    JOIN entities e ON e.id = f.entity_id
    JOIN entity_groups g ON g.id = f.group_id
    GROUP BY e.label, g.label
$q$) r;

-- >1 spilling dimensions WITH a preserved RIGHT/FULL dimension (previously errored before 61-B!)
SELECT 'multi_dim_spill_preserved' AS case_name,
       (pg_temp.check_parity($q$
           SELECT g.tier, count(f.id) AS matched, count(*) AS total_rows, sum(f.metrics) AS total
           FROM entity_groups g
           LEFT JOIN (
               facts f JOIN entities e ON e.id = f.entity_id
           ) ON g.id = f.group_id
           GROUP BY g.tier
       $q$)).*,
       r.has_sift_node,
       r.spill_active,
       r.max_dim_loops <= 1 AS single_pass_no_rescan
FROM pg_temp.check_radix_spill($q$
    SELECT g.tier, count(f.id) AS matched, count(*) AS total_rows, sum(f.metrics) AS total
    FROM entity_groups g
    LEFT JOIN (
        facts f JOIN entities e ON e.id = f.entity_id
    ) ON g.id = f.group_id
    GROUP BY g.tier
$q$) r;

-- RIGHT and FULL join spill under tight work_mem in standalone Sift Hash Join
SELECT 'sift_hash_join_right_spill' AS case_name,
       (pg_temp.check_parity($q$
           SELECT f.id, e.id AS eid FROM facts f RIGHT JOIN entities e ON f.entity_id = e.id AND f.id <= 100
       $q$, 'Custom Scan (Sift Hash Join)')).*,
       r.spill_active,
       r.max_dim_loops <= 1 AS single_pass_no_rescan
FROM pg_temp.check_radix_spill($q$
    SELECT f.id, e.id AS eid FROM facts f RIGHT JOIN entities e ON f.entity_id = e.id AND f.id <= 100
$q$) r;

SELECT 'sift_hash_join_full_spill' AS case_name,
       (pg_temp.check_parity($q$
           SELECT f.id, e.id AS eid FROM (SELECT id, entity_id FROM facts WHERE id <= 200) f
           FULL JOIN entities e ON f.entity_id = e.id
       $q$, 'Custom Scan (Sift Hash Join)')).*,
       r.spill_active,
       r.max_dim_loops <= 1 AS single_pass_no_rescan
FROM pg_temp.check_radix_spill($q$
    SELECT f.id, e.id AS eid FROM (SELECT id, entity_id FROM facts WHERE id <= 200) f
    FULL JOIN entities e ON f.entity_id = e.id
$q$) r;

RESET work_mem;

-- 6. Differential 3VL NULL tests (NOT IN, IS NULL, IS UNKNOWN, CASE WHEN x IN (...)) vs PG SeqScan
CREATE FUNCTION pg_temp.check_3vl_seqscan(q text)
RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    diff_rows bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_indexonlyscan = off;
    SET LOCAL enable_bitmapscan = off;
    EXECUTE 'CREATE TEMP TABLE r_seq ON COMMIT DROP AS ' || q;
    RESET enable_indexscan;
    RESET enable_indexonlyscan;
    RESET enable_bitmapscan;
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'CREATE TEMP TABLE r_sift ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO diff_rows FROM ((TABLE r_seq EXCEPT ALL TABLE r_sift) UNION ALL (TABLE r_sift EXCEPT ALL TABLE r_seq)) d;
    DROP TABLE r_seq, r_sift;
    RETURN diff_rows;
END $$;

SELECT '3vl_not_in_with_rhs_null' AS case_name, pg_temp.check_3vl_seqscan($q$
    SELECT f.id FROM facts f WHERE f.entity_id NOT IN (SELECT e.group_id FROM entities e) AND f.id <= 400
$q$) AS diff_rows
UNION ALL
SELECT '3vl_not_in_nonnull_rhs', pg_temp.check_3vl_seqscan($q$
    SELECT f.id FROM facts f WHERE f.entity_id NOT IN (SELECT e.group_id FROM entities e WHERE e.group_id IS NOT NULL AND e.id <= 50) AND f.id <= 400
$q$)
UNION ALL
SELECT '3vl_in_is_null', pg_temp.check_3vl_seqscan($q$
    SELECT f.id FROM facts f WHERE (f.entity_id IN (SELECT e.group_id FROM entities e WHERE e.id <= 80)) IS NULL AND f.id <= 400
$q$)
UNION ALL
SELECT '3vl_not_in_is_unknown', pg_temp.check_3vl_seqscan($q$
    SELECT f.id FROM facts f WHERE (f.entity_id NOT IN (SELECT e.group_id FROM entities e WHERE e.id <= 80)) IS UNKNOWN AND f.id <= 400
$q$)
UNION ALL
SELECT '3vl_case_when_in', pg_temp.check_3vl_seqscan($q$
    SELECT CASE
               WHEN f.entity_id IN (SELECT e.group_id FROM entities e WHERE e.id <= 80) THEN 'hit'
               WHEN (f.entity_id IN (SELECT e.group_id FROM entities e WHERE e.id <= 80)) IS UNKNOWN THEN 'unk'
               WHEN f.entity_id IS NULL THEN 'null_lhs'
               ELSE 'miss'
           END AS bucket,
           count(*) AS n
    FROM facts f
    WHERE f.id <= 600
    GROUP BY 1
$q$);

RESET sift.agg_force;

-- 7. Format 2.1 sift_table pass: Parallel Sift Hash Join (INNER/LEFT/SEMI/ANTI, Workers Launched >= 1,
--    EXPLAIN ANALYZE JSON covering join_par_shutdown DSM lifecycle) and multi-dim single-pass radix-grace
--    spill under tight work_mem with bounded high-water RSS and zero leftover temp files.
CREATE TABLE facts_tbl (
    id int,
    entity_id int,
    group_id int,
    dim_id int,
    item_id int,
    event_date date NOT NULL,
    metrics numeric(10, 2),
    excl_col int NOT NULL
) USING sift_table;

INSERT INTO facts_tbl SELECT id, entity_id, group_id, dim_id, item_id, event_date, metrics, excl_col FROM facts;
VACUUM ANALYZE facts_tbl;

CREATE FUNCTION pg_temp.check_par_join_tbl(q_tbl text, q_heap text)
RETURNS TABLE (has_par_hash_join bool, workers_launched_ok bool, diff_rows bigint) LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q_tbl INTO plan;
    WITH RECURSIVE nodes(n) AS (
        SELECT plan->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        bool_or(n->>'Custom Plan Provider' = 'Sift Hash Join' AND COALESCE((n->>'Parallel Aware')::bool, false)),
        COALESCE(max((n->>'Workers Launched')::int), 0) >= 1
    INTO has_par_hash_join, workers_launched_ok
    FROM nodes;

    EXECUTE 'CREATE TEMP TABLE r_tbl_on ON COMMIT DROP AS ' || q_tbl;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_indexonlyscan = off;
    SET LOCAL enable_bitmapscan = off;
    EXECUTE 'CREATE TEMP TABLE r_heap_seq ON COMMIT DROP AS ' || q_heap;
    RESET enable_indexscan;
    RESET enable_indexonlyscan;
    RESET enable_bitmapscan;
    SET LOCAL sift.enable_agg = on;
    SELECT count(*) INTO diff_rows FROM (
        (TABLE r_tbl_on EXCEPT ALL TABLE r_heap_seq)
        UNION ALL
        (TABLE r_heap_seq EXCEPT ALL TABLE r_tbl_on)
    ) d;
    DROP TABLE r_tbl_on, r_heap_seq;
    RETURN NEXT;
END $$;

SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_nestloop = off;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;

SELECT 'tbl_par_join_inner' AS case_name, (pg_temp.check_par_join_tbl(
    $q$SELECT f.id, d.tag FROM facts_tbl f JOIN dims d ON f.dim_id = d.id WHERE f.excl_col < 5$q$,
    $q$SELECT f.id, d.tag FROM facts f JOIN dims d ON f.dim_id = d.id WHERE f.excl_col < 5$q$
)).*;

SELECT 'tbl_par_join_left' AS case_name, (pg_temp.check_par_join_tbl(
    $q$SELECT f.id, d.tag FROM facts_tbl f LEFT JOIN dims d ON f.dim_id = d.id AND d.id <= 90 WHERE f.excl_col < 5$q$,
    $q$SELECT f.id, d.tag FROM facts f LEFT JOIN dims d ON f.dim_id = d.id AND d.id <= 90 WHERE f.excl_col < 5$q$
)).*;

SELECT 'tbl_par_join_semi' AS case_name, (pg_temp.check_par_join_tbl(
    $q$SELECT f.id, f.metrics FROM facts_tbl f WHERE EXISTS (SELECT 1 FROM dims d WHERE d.id = f.dim_id AND d.threshold >= 30) AND f.excl_col < 5$q$,
    $q$SELECT f.id, f.metrics FROM facts f WHERE EXISTS (SELECT 1 FROM dims d WHERE d.id = f.dim_id AND d.threshold >= 30) AND f.excl_col < 5$q$
)).*;

SELECT 'tbl_par_join_anti' AS case_name, (pg_temp.check_par_join_tbl(
    $q$SELECT f.id, f.metrics FROM facts_tbl f WHERE NOT EXISTS (SELECT 1 FROM dims d WHERE d.id = f.dim_id AND d.threshold >= 30) AND f.excl_col < 5$q$,
    $q$SELECT f.id, f.metrics FROM facts f WHERE NOT EXISTS (SELECT 1 FROM dims d WHERE d.id = f.dim_id AND d.threshold >= 30) AND f.excl_col < 5$q$
)).*;

RESET min_parallel_index_scan_size;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
SET max_parallel_workers_per_gather = 0;
RESET enable_nestloop;
RESET enable_mergejoin;
RESET enable_hashjoin;

-- Multi-dim single-pass radix-grace spill on Format 2.1 sift_table under tight work_mem = '64kB'
SET sift.agg_force = on;
SET work_mem = '64kB';

CREATE FUNCTION pg_temp.check_radix_spill_tbl(q_tbl text, q_heap text)
RETURNS TABLE (has_sift_node bool, spill_active bool, single_pass_no_rescan bool, rss_bounded bool, diff_rows bigint)
LANGUAGE plpgsql AS $$
DECLARE
    r record;
    rss_start bigint;
    rss_peak bigint;
    rss_delta bigint;
    is_cassert bool := current_setting('debug_assertions') = 'on';
BEGIN
    SET LOCAL sift.enable_agg = on;
    rss_start := sift._test_rss_peak_start();
    SELECT * INTO r FROM pg_temp.check_radix_spill(q_tbl);
    rss_peak := sift._test_rss_peak_stop();
    rss_delta := GREATEST(rss_peak - rss_start, 0);

    has_sift_node := r.has_sift_node;
    spill_active := r.spill_active;
    single_pass_no_rescan := r.max_dim_loops <= 1;
    rss_bounded := is_cassert OR rss_delta < 32768;

    EXECUTE 'CREATE TEMP TABLE r_tbl_on ON COMMIT DROP AS ' || q_tbl;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_indexonlyscan = off;
    SET LOCAL enable_bitmapscan = off;
    EXECUTE 'CREATE TEMP TABLE r_heap_seq ON COMMIT DROP AS ' || q_heap;
    RESET enable_indexscan;
    RESET enable_indexonlyscan;
    RESET enable_bitmapscan;
    SET LOCAL sift.enable_agg = on;
    SELECT count(*) INTO diff_rows FROM (
        (TABLE r_tbl_on EXCEPT ALL TABLE r_heap_seq)
        UNION ALL
        (TABLE r_heap_seq EXCEPT ALL TABLE r_tbl_on)
    ) d;
    DROP TABLE r_tbl_on, r_heap_seq;
    RETURN NEXT;
END $$;

SELECT 'tbl_multi_dim_spill_inner' AS case_name, (pg_temp.check_radix_spill_tbl(
    $q$SELECT e.label AS e_label, g.label AS g_label, count(*) AS n, sum(f.metrics) AS total
       FROM facts_tbl f JOIN entities e ON e.id = f.entity_id JOIN entity_groups g ON g.id = f.group_id
       GROUP BY e.label, g.label$q$,
    $q$SELECT e.label AS e_label, g.label AS g_label, count(*) AS n, sum(f.metrics) AS total
       FROM facts f JOIN entities e ON e.id = f.entity_id JOIN entity_groups g ON g.id = f.group_id
       GROUP BY e.label, g.label$q$
)).*;

SELECT 'tbl_multi_dim_spill_preserved' AS case_name, (pg_temp.check_radix_spill_tbl(
    $q$SELECT g.tier, count(f.id) AS matched, count(*) AS total_rows, sum(f.metrics) AS total
       FROM entity_groups g LEFT JOIN (facts_tbl f JOIN entities e ON e.id = f.entity_id) ON g.id = f.group_id
       GROUP BY g.tier$q$,
    $q$SELECT g.tier, count(f.id) AS matched, count(*) AS total_rows, sum(f.metrics) AS total
       FROM entity_groups g LEFT JOIN (facts f JOIN entities e ON e.id = f.entity_id) ON g.id = f.group_id
       GROUP BY g.tier$q$
)).*;

RESET work_mem;
RESET sift.agg_force;

SELECT count(*) = 0 AS no_temp_files FROM pg_ls_tmpdir();

DROP TABLE facts_tbl, facts, facts_peer, entities, entity_groups, dims, items;
DROP EXTENSION pg_sift_test;

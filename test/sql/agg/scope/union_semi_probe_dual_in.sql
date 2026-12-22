-- Regression test: dual-IN queries (2-leg UNION matching a sift_scope plus a
-- selective IN on the same key) must use Sift Scope Union Semi-Probe on
-- JOIN_UNIQUE_INNER/OUTER and chain semi dims in Sift Aggregate Lookup Joins,
-- while preserving deduplication on IN, multiplicity on INNER JOIN, and
-- TTSOpsVirtual safety when projecting the inner UNION key alongside text cols.
SET sift.test_create_format1 = off;
\pset format unaligned
SET client_min_messages = warning;
SET work_mem = '64MB';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;

CREATE SCHEMA union_semi_probe_dual_in;
SET search_path TO union_semi_probe_dual_in, public;

CREATE TABLE ents (
    id int PRIMARY KEY,
    c1 text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ents (id, c1)
SELECT g, 't' || (g % 5)
FROM generate_series(1, 3000) g;

CREATE TABLE mem2 (
    ent_id int NOT NULL,
    g_id int NOT NULL,
    tag text NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

-- Groups 1..200 have 150 ents each (30,000 rows); group 150 covers ents 2001..2010 (two-hop only)
INSERT INTO mem2 (ent_id, g_id, tag, deleted_at)
SELECT 1 + ((g * 31 + k) % 1900), g, 'g' || g, NULL
FROM generate_series(1, 200) g, generate_series(1, 150) k;

INSERT INTO mem2 (ent_id, g_id, tag, deleted_at)
SELECT g, 150, 'twohop_' || g, NULL
FROM generate_series(2001, 2010) g;

-- Selective group 1015: direct matches (1..10), two-hop matches (2001..2005),
-- non-matches (2501..2505), plus duplicate rows for ent_id 1..3 and 2001.
INSERT INTO mem2 (ent_id, g_id, tag, deleted_at)
SELECT g, 1015, 'dir_' || g, NULL::timestamptz FROM generate_series(1, 10) g
UNION ALL
SELECT g, 1015, 'dup_' || g, NULL::timestamptz FROM generate_series(1, 3) g
UNION ALL
SELECT g, 1015, 'hop_' || g, NULL::timestamptz FROM generate_series(2001, 2005) g
UNION ALL
SELECT 2001, 1015, 'dup_2001', NULL::timestamptz
UNION ALL
SELECT g, 1015, 'miss_' || g, NULL::timestamptz FROM generate_series(2501, 2505) g;

CREATE INDEX mem2_active_pairs ON mem2 (g_id, ent_id) WHERE deleted_at IS NULL;
CREATE INDEX mem2_ent_idx ON mem2 (ent_id, g_id) WHERE deleted_at IS NULL;

CREATE TABLE mem1 (
    id serial PRIMARY KEY,
    s_id int NOT NULL,
    ent_id int,
    g_id int,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

-- s_id = 105: direct ents 1..1500 + groups 1..150 (group 150 reaches 2001..2010 via mem2)
INSERT INTO mem1 (s_id, ent_id, g_id, deleted_at)
SELECT 105, g, NULL, NULL FROM generate_series(1, 1500) g;

INSERT INTO mem1 (s_id, ent_id, g_id, deleted_at)
SELECT 105, NULL, g, NULL FROM generate_series(1, 150) g;

INSERT INTO mem1 (s_id, ent_id, g_id, deleted_at)
SELECT 200 + (g % 50), 1 + (g % 3000), NULL, NULL FROM generate_series(1, 12000) g;

CREATE INDEX mem1_active_ent_s ON mem1 (s_id, ent_id) WHERE deleted_at IS NULL AND ent_id IS NOT NULL;
CREATE INDEX mem1_active_grp_s ON mem1 (s_id, g_id) WHERE deleted_at IS NULL AND g_id IS NOT NULL;

CREATE TABLE facts (
    id int NOT NULL,
    ent_id int NOT NULL,
    d date NOT NULL,
    deleted_at timestamptz,
    val double precision NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, d, deleted_at, val)
SELECT g,
       1 + (g % 3000),
       DATE '2026-01-01' + (g % 180),
       NULL,
       (g % 10)::double precision
FROM generate_series(1, 50000) g;

CREATE INDEX facts_ent_idx ON facts (ent_id);
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, deleted_at, val)
WITH (key_order = 'ent_id, d');

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, d)
WITH (
    base = col_idx,
    pairs = 'mem1(ent_id, s_id) using mem1_active_ent_s | mem1(g_id, s_id) using mem1_active_grp_s via mem2(g_id, ent_id) using mem2_active_pairs'
)
WHERE deleted_at IS NULL;

CREATE TABLE broad_keys (
    ent_id int NOT NULL,
    grp int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO broad_keys (ent_id, grp)
SELECT g, 1 FROM generate_series(1, 20000) g;

VACUUM ANALYZE ents, mem1, mem2, facts, broad_keys;

DO $$
DECLARE
    union_subq text := $u$
        SELECT mem1.ent_id FROM mem1
        WHERE mem1.deleted_at IS NULL AND mem1.s_id IN (105) AND mem1.ent_id IS NOT NULL
        UNION
        SELECT m2.ent_id FROM mem1
        INNER JOIN mem2 AS m2 ON m2.g_id = mem1.g_id AND m2.deleted_at IS NULL
        WHERE mem1.deleted_at IS NULL AND mem1.s_id IN (105)
    $u$;
    q_ctrl text;
    q_agg text;
    q_rows text;
    q_inner text;
    q_broad_outer text;
    plan_txt text;
    diff_fwd bigint;
    diff_rev bigint;
    n_rows bigint;
    cases text[];
    names text[] := ARRAY['ctrl_ents', 'fact_agg', 'fact_rows', 'inner_join_text', 'broad_outer_20k'];
    i int;
BEGIN
    q_ctrl := format($q$
        SELECT count(*) AS cnt
        FROM ents
        WHERE ents.id IN (%s)
          AND ents.id IN (SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id IN (1015))
    $q$, union_subq);

    q_agg := format($q$
        SELECT count(f.id) AS cnt, sum(f.val) AS sum_val
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.d >= DATE '2026-01-01' AND f.d <= DATE '2026-06-30'
          AND f.ent_id IN (%s)
          AND f.ent_id IN (SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id IN (1015))
    $q$, union_subq);

    q_rows := format($q$
        SELECT f.id, f.ent_id
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.d >= DATE '2026-01-01' AND f.d <= DATE '2026-06-30'
          AND f.ent_id IN (%s)
          AND f.ent_id IN (SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id IN (1015))
        ORDER BY f.id
    $q$, union_subq);

    q_inner := format($q$
        SELECT m.ent_id, m.tag, u.ent_id AS u_ent_id
        FROM mem2 m
        INNER JOIN (%s) u ON u.ent_id = m.ent_id
        WHERE m.deleted_at IS NULL AND m.g_id = 1015
        ORDER BY m.ent_id, m.tag
    $q$, union_subq);

    q_broad_outer := format($q$
        SELECT count(f.id) AS cnt, sum(f.val) AS sum_val
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.d >= DATE '2026-01-01' AND f.d <= DATE '2026-06-30'
          AND f.ent_id IN (%s)
          AND f.ent_id IN (SELECT ent_id FROM broad_keys WHERE grp = 1)
    $q$, union_subq);

    -- Verify plan shapes
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q_ctrl INTO plan_txt;
    IF plan_txt NOT LIKE '%Sift Scope Union Semi-Probe%' THEN
        RAISE EXCEPTION 'ctrl_ents missed Sift Scope Union Semi-Probe: %', plan_txt;
    END IF;

    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q_agg INTO plan_txt;
    IF plan_txt NOT LIKE '%Sift Aggregate%' THEN
        RAISE EXCEPTION 'fact_agg missed Sift Aggregate: %', plan_txt;
    END IF;
    IF plan_txt LIKE '%"Node Type": "Seq Scan"%' THEN
        RAISE EXCEPTION 'fact_agg fell back to Seq Scan: %', plan_txt;
    END IF;
    IF plan_txt NOT LIKE '%Sift Scope Union Semi-Probe%' THEN
        RAISE EXCEPTION 'fact_agg Lookup Joins missed Sift Scope Union Semi-Probe: %', plan_txt;
    END IF;

    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q_rows INTO plan_txt;
    IF plan_txt NOT LIKE '%Sift Scope Union Semi-Probe%' THEN
        RAISE EXCEPTION 'fact_rows missed Sift Scope Union Semi-Probe: %', plan_txt;
    END IF;

    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q_inner INTO plan_txt;
    IF plan_txt NOT LIKE '%Sift Scope Union Semi-Probe%' THEN
        RAISE EXCEPTION 'inner_join_text missed Sift Scope Union Semi-Probe: %', plan_txt;
    END IF;

    -- A broad (~20k-row) outer input must NOT pick Sift Scope Union Semi-Probe
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q_broad_outer INTO plan_txt;
    IF plan_txt LIKE '%Sift Scope Union Semi-Probe%' THEN
        RAISE EXCEPTION 'broad_outer_20k must not use Sift Scope Union Semi-Probe: %', plan_txt;
    END IF;

    -- Bidirectional EXCEPT ALL parity for all 5 cases (Sift ON vs OFF)
    cases := ARRAY[q_ctrl, q_agg, q_rows, q_inner, q_broad_outer];
    FOR i IN 1..array_length(cases, 1) LOOP
        DROP TABLE IF EXISTS _on;
        DROP TABLE IF EXISTS _off;
        SET LOCAL sift.enable_agg = on;
        EXECUTE 'CREATE TEMP TABLE _on AS ' || cases[i];
        SET LOCAL sift.enable_agg = off;
        EXECUTE 'CREATE TEMP TABLE _off AS ' || cases[i];
        SET LOCAL sift.enable_agg = on;

        SELECT count(*) INTO n_rows FROM _on;
        IF n_rows = 0 THEN
            RAISE EXCEPTION 'unexpected empty result on %', names[i];
        END IF;
        SELECT count(*) INTO diff_fwd FROM (SELECT * FROM _on EXCEPT ALL SELECT * FROM _off) x;
        SELECT count(*) INTO diff_rev FROM (SELECT * FROM _off EXCEPT ALL SELECT * FROM _on) x;
        IF diff_fwd <> 0 OR diff_rev <> 0 THEN
            RAISE EXCEPTION 'parity mismatch on %: fwd=% rev=%', names[i], diff_fwd, diff_rev;
        END IF;
        -- Verify duplicate preservation on INNER JOIN (10 dir + 3 dup + 5 hop + 1 dup_2001 = 19)
        IF names[i] = 'inner_join_text' AND n_rows <> 19 THEN
            RAISE EXCEPTION 'expected 19 rows on inner_join_text, got %', n_rows;
        END IF;
    END LOOP;

    RAISE NOTICE '[union_semi_probe_dual_in] PASS: all % cases verified', array_length(cases, 1);
END $$;

DROP SCHEMA union_semi_probe_dual_in CASCADE;

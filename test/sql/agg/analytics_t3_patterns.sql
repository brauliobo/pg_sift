-- Track 3 analytics patterns: NULL::jsonb/constant GROUPING SETS keys, SELECT DISTINCT peer CTE
-- inlining + scope journal index exclusion, parallel-safe UNION ALL + zero-interval stripping +
-- Sift Scope Scan GROUP BY key + explain_why accuracy, top_N + GROUPING SETS, and DATEOID CASE cache.
\set ON_ERROR_STOP on
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE entities (
    id int PRIMARY KEY,
    kind int NOT NULL,
    label text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO entities SELECT g, g % 4, 'e_' || g FROM generate_series(1, 200) g;

CREATE TABLE entity_clusters (
    cluster_id int NOT NULL,
    entity_id int NOT NULL REFERENCES entities(id),
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_clusters_live ON entity_clusters (cluster_id, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX entity_clusters_journal ON entity_clusters USING sift_col (entity_id, cluster_id)
    WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO entity_clusters SELECT 1, g, NULL FROM generate_series(1, 35) g;
INSERT INTO entity_clusters SELECT 2, g, NULL FROM generate_series(25, 65) g;
INSERT INTO entity_clusters SELECT 100 + g, 1 + (g % 200), NULL FROM generate_series(1, 4000) g;

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL REFERENCES entities(id),
    event_date date,
    tag text,
    amount float8,
    metrics jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT g,
       1 + ((g * 7919) % 200),
       CASE WHEN g % 41 = 0 THEN NULL ELSE DATE '2018-01-01' + (g % 2600) END,
       CASE WHEN g % 13 = 0 THEN NULL ELSE 't' || (g % 4) END,
       ((g % 47) * 0.5)::float8,
       jsonb_build_object('q', (g % 10) + 1, 'r', (g % 5) + 2)
FROM generate_series(1, 3200) g;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, tag, amount, metrics)
    WITH (key_order = 'entity_id, event_date', paths = 'metrics.* float8',
          scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id)', track_changes = 'ctid');

ANALYZE entities, entity_clusters, facts;

CREATE FUNCTION parity_ok(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE diff bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = on;
    SELECT count(*) INTO diff FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) x;
    DROP TABLE r_on, r_off;
    RETURN diff = 0;
END $$;

CREATE FUNCTION plan_tags(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; out text := '';
BEGIN
    SET LOCAL sift.enable_agg = on;
    FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
        IF l ~ '(Custom Scan|Parallel Append|Append|CTE Scan|Grouping Sets|Lookup Joins|Scope Group Key|Scope Source)' THEN
            out := out || CASE WHEN out = '' THEN '' ELSE ' | ' END || btrim(l);
        END IF;
    END LOOP;
    RETURN out;
END $$;

-- 1A: Multiple NULL::jsonb and constant keys under GROUPING SETS
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SELECT name, plan_tags(q) AS plan, parity_ok(q) AS parity FROM (VALUES
  ('1a_null_jsonb',
   $q$SELECT NULL::jsonb AS k1, NULL::jsonb AS k2, f.tag,
             GROUPING(NULL::jsonb, NULL::jsonb, f.tag) AS gmask, count(*) AS n
      FROM facts f
      GROUP BY GROUPING SETS ((1, 2), (1, 2, 3), ())
      ORDER BY 4, 3 NULLS FIRST$q$),
  ('1a_const_all_sets',
   $q$SELECT 'all'::text AS c1, 'all'::text AS c2, f.tag,
             GROUPING('all'::text, f.tag) AS gmask, count(*) AS n
      FROM facts f
      GROUP BY GROUPING SETS ((1, 2, 3), (1, 2))
      ORDER BY 4, 3 NULLS FIRST$q$),
  ('1a_const_same_presence',
   $q$SELECT 'cur'::text AS c1, 'cur'::text AS c2, f.tag,
             GROUPING('cur'::text, f.tag) AS gmask, count(*) AS n
      FROM facts f
      GROUP BY GROUPING SETS ((1, 2, 3), (1, 2), ())
      ORDER BY 4, 3 NULLS FIRST$q$),
  ('1a_const_asym_dup',
   $q$SELECT 'x'::text AS a, 'x'::text AS b, f.tag, count(*) AS n
      FROM facts f
      GROUP BY GROUPING SETS ((1, 2, 3), (1, 3))
      ORDER BY 2 NULLS FIRST, 3 NULLS FIRST$q$),
  ('1a_const_diff_presence_fallback',
   $q$SELECT 'cur'::text AS c1, 'cur'::text AS c2, count(*) AS n
      FROM facts f
      GROUP BY GROUPING SETS ((1), (2), ())
      ORDER BY 1 NULLS FIRST, 2 NULLS FIRST$q$)
) t(name, q) ORDER BY name;

-- 1B: Peer UNION ALL + SELECT DISTINCT CTE inlining + managed scope journal index exclusion
SELECT name, plan_tags(q) AS plan, parity_ok(q) AS parity FROM (VALUES
  ('1b_peer_cte_union',
   $q$WITH base_entities AS (
        SELECT DISTINCT entity_id FROM entity_clusters WHERE cluster_id = 1 AND deleted_at IS NULL
      ),
      peers AS (
        SELECT 'base'::text AS role, ec.entity_id
        FROM base_entities be JOIN entity_clusters ec ON ec.entity_id = be.entity_id AND ec.deleted_at IS NULL
        UNION ALL
        SELECT 'peer'::text AS role, ec.entity_id
        FROM entity_clusters ec WHERE ec.cluster_id = 2 AND ec.deleted_at IS NULL
      )
      SELECT p.role, kv.key AS metric, NULL::jsonb AS extra_dim, count(*) AS n, round(avg(kv.value::float8)::numeric, 2) AS avg_v
      FROM facts f
      JOIN peers p ON p.entity_id = f.entity_id
      CROSS JOIN LATERAL jsonb_each(f.metrics) kv
      GROUP BY GROUPING SETS ((1, 2, 3), (1, 3), ())
      ORDER BY 1 NULLS FIRST, 2 NULLS FIRST$q$)
) t(name, q) ORDER BY name;

-- 2A: Zero-interval month bucket in Sift Scope Summary
SELECT name, plan_tags(q) AS plan, parity_ok(q) AS parity FROM (VALUES
  ('2a_scope_summary_zero_iv',
   $q$SELECT (date_trunc('month', f.event_date)::date + interval '0 day')::date AS m,
             count(*) AS n, round(sum(f.amount)::numeric, 1) AS total
      FROM facts f
      JOIN entity_clusters ec ON ec.entity_id = f.entity_id
      WHERE ec.cluster_id = 1 AND ec.deleted_at IS NULL
        AND f.event_date >= DATE '2020-01-01' AND f.event_date < DATE '2020-04-01'
      GROUP BY 1
      ORDER BY 1$q$)
) t(name, q) ORDER BY name;

-- 2B: Multi-cluster UNION ALL Parallel Append -> Sift Aggregate + explain_why used=f accuracy
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT name, plan_tags(q) AS plan, parity_ok(q) AS parity FROM (VALUES
  ('2b_par_append_union',
   $q$SELECT 'a'::text AS branch, (date_trunc('month', f.event_date)::date + interval '0 day')::date AS m,
             count(DISTINCT f.entity_id) AS n_ent, round(sum(f.amount)::numeric, 1) AS s
      FROM facts f JOIN entity_clusters ec ON ec.entity_id = f.entity_id
      WHERE ec.cluster_id IN (1, 2) AND ec.deleted_at IS NULL AND f.tag = 't1'
      GROUP BY 2
      UNION ALL
      SELECT 'b'::text AS branch, (date_trunc('month', f.event_date)::date + interval '0 day')::date AS m,
             count(DISTINCT f.entity_id) AS n_ent, round(sum(f.amount)::numeric, 1) AS s
      FROM facts f JOIN entity_clusters ec ON ec.entity_id = f.entity_id
      WHERE ec.cluster_id IN (1, 2) AND ec.deleted_at IS NULL AND f.tag = 't2'
      GROUP BY 2
      ORDER BY 1, 2 NULLS FIRST$q$)
) t(name, q) ORDER BY name;
SET max_parallel_workers_per_gather = 0;

-- explain_why accuracy when PG normal path beats Sift (zero seq_page_cost)
SET seq_page_cost = 0.001;
SELECT arm, used FROM sift.explain_why('SELECT count(*) FROM facts f WHERE f.tag = ''t1''') ORDER BY arm;
RESET seq_page_cost;
RESET random_page_cost;

SET seq_page_cost = 1000;
SET random_page_cost = 1000;

-- 2C: Sift Scope Scan GROUP BY cluster_id (by_key = true) + array edge cases
SELECT name, plan_tags(q) AS plan, parity_ok(q) AS parity FROM (VALUES
  ('2c_scope_scan_by_key',
   $q$SELECT ec.cluster_id, count(DISTINCT f.entity_id) AS n_ent, round(sum(f.amount)::numeric, 1) AS s
      FROM facts f JOIN entity_clusters ec ON ec.entity_id = f.entity_id
      WHERE ec.cluster_id IN (1, 2) AND ec.deleted_at IS NULL AND f.tag IS NOT NULL
      GROUP BY ec.cluster_id
      ORDER BY 1$q$),
  ('2c_scope_scan_dup_missing',
   $q$SELECT ec.cluster_id, f.tag, count(*) AS n, count(DISTINCT f.entity_id) AS n_ent
      FROM facts f JOIN entity_clusters ec ON ec.entity_id = f.entity_id
      WHERE ec.cluster_id = ANY(ARRAY[2, 99999, 1, 2]) AND ec.deleted_at IS NULL AND f.tag IS NOT NULL
      GROUP BY ec.cluster_id, f.tag
      ORDER BY 1, 2 NULLS FIRST$q$),
  ('2c_scope_scan_empty_arr',
   $q$SELECT ec.cluster_id, count(*) AS n, count(DISTINCT f.entity_id) AS n_ent
      FROM facts f JOIN entity_clusters ec ON ec.entity_id = f.entity_id
      WHERE ec.cluster_id = ANY(ARRAY[]::int[]) AND ec.deleted_at IS NULL AND f.tag IS NOT NULL
      GROUP BY ec.cluster_id$q$),
  ('2c_scope_scan_zero_facts',
   $q$SELECT ec.cluster_id, count(*) AS n, count(DISTINCT f.entity_id) AS n_ent
      FROM facts f JOIN entity_clusters ec ON ec.entity_id = f.entity_id
      WHERE ec.cluster_id IN (1, 2) AND ec.deleted_at IS NULL AND f.tag = 'never_matches'
      GROUP BY ec.cluster_id$q$),
  ('2c_scope_scan_by_key_in_agg',
   $q$SELECT ec.cluster_id, sum(ec.cluster_id) AS sk, count(*) FILTER (WHERE ec.cluster_id = 1) AS cf
      FROM facts f JOIN entity_clusters ec ON ec.entity_id = f.entity_id
      WHERE ec.cluster_id IN (1, 2) AND ec.deleted_at IS NULL AND f.tag IS NOT NULL
      GROUP BY ec.cluster_id
      ORDER BY 1$q$)
) t(name, q) ORDER BY name;

-- 2D: Gather -> Parallel Append -> Sift Scope Scan & Sift Aggregate with exact PG parity
CREATE TABLE par_clusters (
    cluster_id int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX par_clusters_live ON par_clusters (cluster_id, entity_id) WHERE deleted_at IS NULL;
INSERT INTO par_clusters SELECT 1, g, NULL FROM generate_series(1, 3000) g;
INSERT INTO par_clusters SELECT 2, g, NULL FROM generate_series(1, 3000) g;
INSERT INTO par_clusters SELECT 3, g, NULL FROM generate_series(1, 2000) g;

CREATE TABLE par_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    tag text,
    amount float8
) WITH (autovacuum_enabled = false);
INSERT INTO par_facts
SELECT g, 1 + ((g * 7919) % 200),
       CASE WHEN g % 13 = 0 THEN NULL ELSE 't' || (g % 4) END,
       ((g % 47) * 0.5)::float8
FROM generate_series(1, 3200) g;
CREATE INDEX par_facts_col ON par_facts USING sift_col (id, entity_id, tag, amount)
    WITH (key_order = 'entity_id', scope = 'cluster_id: entity_id -> par_clusters(entity_id, cluster_id)', track_changes = 'ctid');
ANALYZE par_clusters, par_facts;

CREATE FUNCTION par_plan_tags(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; out text := '';
BEGIN
    SET LOCAL sift.enable_agg = on;
    FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
        IF l ~ '(Gather|Parallel Append|Custom Scan \(Sift (Scope Scan|Aggregate)\)|Scope Group Key|Scope Source)' THEN
            out := out || CASE WHEN out = '' THEN '' ELSE ' | ' END || btrim(l);
        END IF;
    END LOOP;
    RETURN out;
END $$;

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT name, par_plan_tags(q) AS plan, parity_ok(q) AS parity FROM (VALUES
  ('2d_par_append_scope_scan',
   $q$SELECT 'a'::text AS branch, pc.cluster_id, pf.tag, count(DISTINCT pf.entity_id) AS n_ent, round(sum(pf.amount)::numeric, 1) AS s
      FROM par_facts pf JOIN par_clusters pc ON pc.entity_id = pf.entity_id
      WHERE pc.cluster_id IN (1, 2) AND pc.deleted_at IS NULL AND pf.tag IS NOT NULL
      GROUP BY pc.cluster_id, pf.tag
      UNION ALL
      SELECT 'b'::text AS branch, pc.cluster_id, pf.tag, count(DISTINCT pf.entity_id) AS n_ent, round(sum(pf.amount)::numeric, 1) AS s
      FROM par_facts pf JOIN par_clusters pc ON pc.entity_id = pf.entity_id
      WHERE pc.cluster_id IN (1, 2) AND pc.deleted_at IS NULL AND pf.amount > 5
      GROUP BY pc.cluster_id, pf.tag
      ORDER BY 1, 2, 3 NULLS FIRST$q$),
  ('2d_par_append_sift_agg',
   $q$SELECT 'a'::text AS branch, f.tag, count(DISTINCT f.entity_id) AS n_ent, round(sum(f.amount)::numeric, 1) AS s
      FROM facts f WHERE f.tag IS NOT NULL GROUP BY f.tag
      UNION ALL
      SELECT 'b'::text AS branch, f.tag, count(DISTINCT f.entity_id) AS n_ent, round(sum(f.amount)::numeric, 1) AS s
      FROM facts f WHERE f.amount > 5 GROUP BY f.tag
      ORDER BY 1, 2 NULLS FIRST$q$)
) t(name, q) ORDER BY name;
SET max_parallel_workers_per_gather = 0;
DROP FUNCTION par_plan_tags(text);
DROP TABLE par_facts, par_clusters;

-- 3A: top_N_entities IN (SELECT ... LIMIT N) + GROUPING SETS
SELECT name, plan_tags(q) AS plan, parity_ok(q) AS parity FROM (VALUES
  ('3a_topn_gsets_direct',
   $q$SELECT f.entity_id, f.tag, count(*) AS n, GROUPING(f.entity_id, f.tag) AS grp
      FROM facts f
      WHERE f.entity_id IN (SELECT f2.entity_id FROM facts f2 GROUP BY 1 ORDER BY count(*) DESC, 1 LIMIT 5)
      GROUP BY GROUPING SETS ((), (f.entity_id), (f.entity_id, f.tag))
      ORDER BY 4, 1 NULLS FIRST, 2 NULLS FIRST$q$),
  ('3a_topn_gsets_joined',
   $q$SELECT e.kind, f.entity_id, count(*) AS n, GROUPING(e.kind, f.entity_id) AS grp
      FROM facts f JOIN entities e ON e.id = f.entity_id
      WHERE f.entity_id IN (SELECT f2.entity_id FROM facts f2 GROUP BY 1 ORDER BY count(*) DESC, 1 LIMIT 5)
      GROUP BY GROUPING SETS ((), (e.kind), (e.kind, f.entity_id))
      ORDER BY 4, 1 NULLS FIRST, 2 NULLS FIRST$q$)
) t(name, q) ORDER BY name;

-- 3B: DATEOID CASE WHEN memoization cache (byval date + pass-by-ref text + NULL + >2048 distinct dates)
SELECT name, plan_tags(q) AS plan, parity_ok(q) AS parity FROM (VALUES
  ('3b_date_case_byval',
   $q$SELECT (CASE
        WHEN f.event_date IS NULL THEN NULL
        WHEN f.event_date < DATE '2019-01-01' THEN DATE '2018-01-01'
        WHEN f.event_date < DATE '2020-01-01' THEN DATE '2019-01-01'
        WHEN f.event_date < DATE '2021-01-01' THEN DATE '2020-01-01'
        WHEN f.event_date < DATE '2022-01-01' THEN DATE '2021-01-01'
        WHEN f.event_date < DATE '2023-01-01' THEN DATE '2022-01-01'
        ELSE DATE '2024-01-01'
      END + interval '0 day')::date AS b,
      count(*) AS n, round(sum(f.amount)::numeric, 1) AS s
      FROM facts f
      GROUP BY 1
      ORDER BY 1 NULLS FIRST$q$),
  ('3b_date_case_byref',
   $q$SELECT CASE
        WHEN f.event_date IS NULL THEN 'missing'
        WHEN f.event_date < DATE '2019-01-01' THEN 'b1'
        WHEN f.event_date < DATE '2020-01-01' THEN 'b2'
        WHEN f.event_date < DATE '2021-01-01' THEN 'b3'
        ELSE to_char(f.event_date, 'YYYY-MM')
      END AS b,
      count(*) AS n, round(sum(f.amount)::numeric, 1) AS s
      FROM facts f
      GROUP BY 1
      ORDER BY 1$q$)
) t(name, q) ORDER BY name;

DROP FUNCTION plan_tags(text);
DROP FUNCTION parity_ok(text);
DROP TABLE facts, entity_clusters, entities;

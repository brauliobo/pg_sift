-- Lateral dimension planning memoization per PlannerInfo and try_facts pre-filtering:
-- repeated lateral_join_dim calls on the same PlannerInfo reuse memoized results without
-- conflating distinct inputs, and try_facts pre-filters non-fact / non-unnest pairs.
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE SCHEMA plan_lateral_memo;
SET search_path = plan_lateral_memo, public;

CREATE FUNCTION pg_temp.lateral_plan_stats(reset bool DEFAULT false,
  OUT lateral_dim_plans int8, OUT keyed_dim_plans int8, OUT try_fact_calls int8,
  OUT lateral_memo_hits int8, OUT keyed_memo_hits int8)
  RETURNS record AS 'pg_sift', 'sift_test_lateral_plan_stats' LANGUAGE C STRICT;

CREATE TABLE dim_e (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO dim_e SELECT i, 'k' || (i % 4) FROM generate_series(1, 200) i;
CREATE INDEX dim_e_col ON dim_e USING sift_col (id, kind);

CREATE TABLE dim_g (gid int NOT NULL, eid int NOT NULL, PRIMARY KEY (gid, eid));
INSERT INTO dim_g SELECT 1 + (i % 10), i FROM generate_series(1, 200) i;
CREATE INDEX dim_g_col ON dim_g USING sift_col (gid, eid);

CREATE TABLE dim_r (id int PRIMARY KEY, kind text NOT NULL, tag text NOT NULL, lbl text NOT NULL, band text NOT NULL);
INSERT INTO dim_r
SELECT i, 'k' || (i % 4), 't' || ((i / 4) % 32), 'l' || (i % 8), 'b' || ((i / 8) % 4)
FROM generate_series(1, 2000) i;
CREATE INDEX dim_r_idx ON dim_r (kind, tag);

CREATE TABLE facts (id int PRIMARY KEY, eid int NOT NULL, kind text NOT NULL, d date NOT NULL, doc jsonb NOT NULL);
INSERT INTO facts
SELECT i, 1 + (i % 200), 'k' || (i % 4), date '2025-01-01' + (i % 60),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('tag', 't' || (i % 16), 'v', (i % 10)::float8),
         jsonb_build_object('tag', 't' || ((i + 1) % 16), 'v', ((i + 3) % 10)::float8)))
       || CASE WHEN i % 50 = 0 THEN '{"fixed":true}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(1, 4000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, eid, kind, d, doc)
  WITH (paths = 'doc.fixed astext, doc.items[]{tag astext, v float8}');

-- Second table of similar size to facts so try_facts evaluates both as fact candidates.
CREATE TABLE facts_peer (id int PRIMARY KEY, eid int NOT NULL, kind text NOT NULL, v int NOT NULL);
INSERT INTO facts_peer SELECT i, 1 + (i % 200), 'k' || (i % 4), i % 10 FROM generate_series(1, 3000) i;
CREATE INDEX facts_peer_col ON facts_peer USING sift_col (id, eid, kind, v);

VACUUM ANALYZE dim_e, dim_g, dim_r, facts, facts_peer;

CREATE FUNCTION pg_temp.check_parity(tag text, q text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  sift_rows text[];
  pg_rows text[];
BEGIN
  EXECUTE format('SELECT array_agg(t::text ORDER BY t::text) FROM (%s) t', q) INTO sift_rows;
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE format('SELECT array_agg(t::text ORDER BY t::text) FROM (%s) t', q) INTO pg_rows;
  IF sift_rows IS DISTINCT FROM pg_rows OR coalesce(array_length(sift_rows, 1), 0) = 0 THEN
    RAISE EXCEPTION 'parity mismatch on %: sift=% pg=%', tag, coalesce(array_length(sift_rows, 1), 0), coalesce(array_length(pg_rows, 1), 0);
  END IF;
END$$;

-- Case 1: Two comparable-size fact candidates (facts and facts_peer) with one lateral lookup.
-- sift_agg_lateral_dim hits the per-PlannerInfo memo on the second fact (lateral_dim_plans = 1,
-- lateral_memo_hits >= 1), while keyed_dim keeps distinct sh->fact inputs separate.
SELECT pg_temp.lateral_plan_stats(true) IS NOT NULL AS reset_ok;

DO $$
DECLARE
  q text := $q$
    SELECT r.lbl, count(*) AS n, sum(p.v) AS sv
    FROM facts f
    JOIN facts_peer p ON p.id = f.id
    LEFT JOIN LATERAL (
      SELECT m.lbl FROM dim_r m WHERE m.kind = f.kind AND m.tag = 't0' LIMIT 1
    ) r ON true
    GROUP BY 1
  $q$;
  j jsonb;
  st record;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
  SELECT * INTO st FROM pg_temp.lateral_plan_stats(true);
  IF st.lateral_dim_plans > 1 OR st.lateral_memo_hits < 1 OR st.keyed_dim_plans > 2 THEN
    RAISE EXCEPTION 'case1 counters unexpected: lateral_dim_plans=%, keyed_dim_plans=%, try_fact_calls=%, lateral_memo_hits=%, keyed_memo_hits=%',
      st.lateral_dim_plans, st.keyed_dim_plans, st.try_fact_calls, st.lateral_memo_hits, st.keyed_memo_hits;
  END IF;
  PERFORM pg_temp.check_parity('case1_two_facts_memo', q);
END$$;

-- Case 2: EXISTS + FILTER(EXISTS) + jsonb_to_recordset + gated lateral lookup.
-- try_facts pre-filtering cuts try_fact_calls from 19 down to <= 4.
SELECT pg_temp.lateral_plan_stats(true) IS NOT NULL AS reset_ok;

DO $$
DECLARE
  q text := $q$
    SELECT CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.lbl END AS lbl,
           count(*) FILTER (WHERE EXISTS (SELECT 1 FROM dim_g g WHERE g.eid = f.eid AND g.gid = 1)) AS c1,
           round(sum(i.v)::numeric, 4) AS sv
    FROM facts f
    JOIN dim_e e ON e.id = f.eid
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, v float8)
    LEFT JOIN LATERAL (
      SELECT m.lbl FROM dim_r m
      WHERE m.kind = e.kind AND m.tag = i.tag AND NOT jsonb_exists(f.doc, 'fixed')
      LIMIT 1
    ) r ON true
    WHERE EXISTS (SELECT 1 FROM dim_g g WHERE g.eid = f.eid AND g.gid <= 5)
    GROUP BY 1
  $q$;
  j jsonb;
  st record;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
  SELECT * INTO st FROM pg_temp.lateral_plan_stats(true);
  IF st.keyed_dim_plans > 2 OR st.try_fact_calls > 4 THEN
    RAISE EXCEPTION 'case2 counters too high: lateral_dim_plans=%, keyed_dim_plans=%, try_fact_calls=%',
      st.lateral_dim_plans, st.keyed_dim_plans, st.try_fact_calls;
  END IF;
  PERFORM pg_temp.check_parity('case2_exists_unnest_prefilter', q);
END$$;

-- Case 3: 2-arm CTE rollup (one arm reads r.lbl, one arm leaves r unread).
-- try_facts pre-filtering cuts try_fact_calls from 14 down to <= 4.
SELECT pg_temp.lateral_plan_stats(true) IS NOT NULL AS reset_ok;

DO $$
DECLARE
  q text := $q$
    WITH chosen AS (
      SELECT e.id, e.kind FROM dim_e e JOIN dim_g g ON g.eid = e.id WHERE g.gid = 1
    ),
    expanded AS NOT MATERIALIZED (
      SELECT f.id, f.eid, r.lbl, i.v
      FROM facts f
      JOIN chosen e ON e.id = f.eid
      CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, v float8)
      LEFT JOIN LATERAL (
        SELECT m.lbl FROM dim_r m WHERE m.kind = e.kind AND m.tag = i.tag LIMIT 1
      ) r ON true
    )
    SELECT lbl, count(*) AS n, round(sum(av)::numeric, 4) AS s
    FROM (
      SELECT id, eid, lbl, avg(v) AS av FROM expanded GROUP BY 1, 2, 3
      UNION ALL
      SELECT id, eid, NULL::text, avg(v) AS av FROM expanded GROUP BY 1, 2
    ) c
    GROUP BY 1
  $q$;
  j jsonb;
  st record;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
  SELECT * INTO st FROM pg_temp.lateral_plan_stats(true);
  IF st.keyed_dim_plans > 1 OR st.try_fact_calls > 4 THEN
    RAISE EXCEPTION 'case3 counters too high: lateral_dim_plans=%, keyed_dim_plans=%, try_fact_calls=%',
      st.lateral_dim_plans, st.keyed_dim_plans, st.try_fact_calls;
  END IF;
  PERFORM pg_temp.check_parity('case3_cte_rollup', q);
END$$;

-- Case 4: No-conflation check: two distinct lateral lookups on the same base table dim_r
-- (different tag filters and ASC vs DESC ordering) across two comparable-size fact candidates.
SELECT pg_temp.lateral_plan_stats(true) IS NOT NULL AS reset_ok;

DO $$
DECLARE
  q text := $q$
    SELECT r1.lbl, r2.band, count(*) AS n, sum(p.v) AS sv
    FROM facts f
    JOIN facts_peer p ON p.id = f.id
    LEFT JOIN LATERAL (
      SELECT m.lbl FROM dim_r m WHERE m.kind = p.kind AND m.tag = 't0' ORDER BY m.id ASC LIMIT 1
    ) r1 ON true
    LEFT JOIN LATERAL (
      SELECT m.band FROM dim_r m WHERE m.kind = p.kind AND m.tag = 't1' ORDER BY m.id DESC LIMIT 1
    ) r2 ON true
    GROUP BY 1, 2
  $q$;
  j jsonb;
  st record;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
  SELECT * INTO st FROM pg_temp.lateral_plan_stats(true);
  IF st.lateral_dim_plans <> 2 OR st.lateral_memo_hits < 2 THEN
    RAISE EXCEPTION 'case4 counters unexpected: lateral_dim_plans=%, keyed_dim_plans=%, lateral_memo_hits=%',
      st.lateral_dim_plans, st.keyed_dim_plans, st.lateral_memo_hits;
  END IF;
  PERFORM pg_temp.check_parity('case4_distinct_laterals', q);
END$$;

SELECT 'ok' AS plan_lateral_memo_result;

DROP SCHEMA plan_lateral_memo CASCADE;
DROP EXTENSION pg_sift;

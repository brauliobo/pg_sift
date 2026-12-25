-- Two-Level Aggregate with list_lookup and WHERE out_k1 IS NOT NULL on overall (inner_elem_dims = 0) arms:
--   1. Per-fact aggregates (avg, count, bin count, count(DISTINCT id)) must never bind to a finer cube
--      (cube[1] on out_k1) that splits multi-out_k1 facts across cells.
--   2. The 0-dim per_fact rollup (cube[2]) may satisfy mapped_notnull_elem_mask only on granules where
--      no non-empty cell has out_k1 NULL; granules with any NULL out_k1 (including all-NULL facts and
--      bypass NULL keys) must reject cube[2] and fall back with exact PostgreSQL parity.
SET sift.test_create_format1 = off;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

DROP SCHEMA IF EXISTS two_mapped_nn_overall CASCADE;
CREATE SCHEMA two_mapped_nn_overall;
SET search_path TO two_mapped_nn_overall, public;

CREATE TABLE ents (
  id int PRIMARY KEY,
  kind text NOT NULL
);

CREATE TABLE maps (
  id int PRIMARY KEY,
  kind text NOT NULL,
  k1 text NOT NULL,
  k2 text NOT NULL,
  out_k1 text,
  out_k2 text
);

CREATE TABLE facts (
  id bigint PRIMARY KEY,
  ent_id int NOT NULL,
  d date NOT NULL,
  c1 text NOT NULL,
  doc jsonb NOT NULL
);

INSERT INTO ents SELECT e, 'k' || (e % 2) FROM generate_series(1, 20) e;

INSERT INTO maps
SELECT i,
       'k' || (i % 2),
       'a' || ((i / 2) % 4),
       'b' || ((i / 8) % 3),
       'g' || ((i / 2) % 4),
       's' || (i % 6)
FROM generate_series(0, 23) i;
CREATE UNIQUE INDEX maps_key ON maps (kind, k1, k2) INCLUDE (out_k1, out_k2);
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

-- Granule 0 (Jan 2025): clean granule — every item maps to a non-null out_k1,
-- each fact has 2 distinct out_k1 values with unequal vals, and multiple facts share (ent_id, d, c1)
-- so per_fact rollup cube[2] folds facts (facts > ngroups).
INSERT INTO facts
SELECT i::bigint,
       1 + (i % 20),
       date '2025-01-01' + ((i / 60) % 28),
       'x' || (i % 2),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'a' || (i % 4),       'k2', 'b' || (i % 3),       'val', (1 + (i % 3))::float8),
         jsonb_build_object('k1', 'a' || ((i + 1) % 4), 'k2', 'b' || ((i + 1) % 3), 'val', (7 + (i % 3))::float8),
         jsonb_build_object('k1', 'a' || ((i + 1) % 4), 'k2', 'b' || ((i + 2) % 3), 'val', (9 + (i % 2))::float8)
       ))
FROM generate_series(1, 5000) i;

-- Granule 1 (Feb 2025): dirty granule — mixes clean multi-out_k1 facts, partially unmapped facts
-- (one mapped item + one unmapped item -> out_k1 IS NULL), all-NULL out_k1 facts (unmapped only),
-- and bypass facts with NULL k1.
INSERT INTO facts
SELECT (10000 + i)::bigint,
       1 + (i % 20),
       date '2025-02-01' + ((i / 60) % 28),
       'x' || (i % 2),
       CASE
         WHEN i % 10 = 0 THEN
           jsonb_build_object('items', jsonb_build_array(
             jsonb_build_object('k1', 'unmapped', 'k2', 'b0', 'val', 2.0::float8)
           ))
         WHEN i % 10 = 1 THEN
           jsonb_build_object('items', jsonb_build_array(
             jsonb_build_object('k1', 'a0',       'k2', 'b0', 'val', 9.0::float8),
             jsonb_build_object('k1', 'unmapped', 'k2', 'b1', 'val', 1.0::float8)
           ))
         WHEN i % 10 = 2 THEN
           jsonb_build_object('fixed', '1', 'items', jsonb_build_array(
             jsonb_build_object('k1', NULL, 'k2', 'b0', 'val', 3.0::float8)
           ))
         ELSE
           jsonb_build_object('items', jsonb_build_array(
             jsonb_build_object('k1', 'a' || (i % 4),       'k2', 'b' || (i % 3),       'val', (2 + (i % 3))::float8),
             jsonb_build_object('k1', 'a' || ((i + 2) % 4), 'k2', 'b' || ((i + 1) % 3), 'val', (8 + (i % 2))::float8)
           ))
       END
FROM generate_series(1, 5000) i;

-- Granule 2 (Mar 2025): 1-fact-per-cell clean granule — all 5,000 rows have distinct (ent_id, d, c1)
-- (facts == ngroups, > 64 KB slack), while each fact has 2 items with distinct out_k1 (rows == 2 * ngroups).
-- cube[2] folds elements (rows > ngroups) so rollup_kept() keeps it; cube[1] folds neither facts nor elements.
INSERT INTO facts
SELECT (20001 + i)::bigint,
       1 + (i % 20),
       date '2025-03-01' + ((i / 20) % 25),
       'u' || (i / 500),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'a' || (i % 4),       'k2', 'b' || (i % 3),       'val', (2 + (i % 3))::float8),
         jsonb_build_object('k1', 'a' || ((i + 1) % 4), 'k2', 'b' || ((i + 1) % 3), 'val', (8 + (i % 2))::float8)
       ))
FROM generate_series(0, 4999) i;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, c1, doc)
  WITH (key_order = 'd, ent_id',
        paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, val float8}',
        preagg = 'off');

CREATE INDEX preagg_day ON facts USING sift_preagg (ent_id, d, c1)
  WITH (base = col_idx,
        unnest = 'doc.items',
        dims = 'out_k1, out_k2',
        measures = 'avg(val), count(val), buckets(val, 4.0, 7.0), per_fact',
        granularity = granule,
        list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL bypass doc.fixed');

VACUUM (FREEZE, ANALYZE) ents, maps, facts;

CREATE FUNCTION pg_temp.run_case(
  label text,
  shape text,
  d_lo date,
  d_hi date,
  expect_arms int,
  expect_grans_min int
) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  join_body text;
  q text;
  plan jsonb;
  stored_arms int;
  preagg_grans int;
  diffs bigint;
BEGIN
  join_body := $j$
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.out_k1, m.out_k2
      FROM two_mapped_nn_overall.maps m
      WHERE m.out_k1 IS NOT NULL
        AND m.kind = b.kind AND m.k1 = it.k1 AND m.k2 = it.k2
        AND NOT jsonb_exists(b.doc, 'fixed')
      LIMIT 1
    ) mp ON true
    WHERE it.val IS NOT NULL
      AND CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.out_k1 END IS NOT NULL
  $j$;

  IF shape = 'overall1_avg_only' THEN
    q := format($q$
      WITH base AS NOT MATERIALIZED (
        SELECT f.id, f.ent_id, f.d, e.kind, f.doc
        FROM two_mapped_nn_overall.facts f
        JOIN two_mapped_nn_overall.ents e ON e.id = f.ent_id
        WHERE f.d >= %L::date AND f.d <= %L::date
      )
      SELECT NULL::text AS out_k1, NULL::text AS out_k2,
             round(avg(favg)::numeric, 6) AS avg_v,
             sum(cnt) AS tot_cnt,
             0::bigint AS extra_a,
             0::bigint AS extra_b
      FROM (
        SELECT b.id, avg(it.val) AS favg, count(b.id) AS cnt
        %s
        GROUP BY b.id
      ) t
    $q$, d_lo, d_hi, join_body);
  ELSIF shape = 'overall1_avg_bins' THEN
    q := format($q$
      WITH base AS NOT MATERIALIZED (
        SELECT f.id, f.ent_id, f.d, e.kind, f.doc
        FROM two_mapped_nn_overall.facts f
        JOIN two_mapped_nn_overall.ents e ON e.id = f.ent_id
        WHERE f.d >= %L::date AND f.d <= %L::date
      )
      SELECT NULL::text AS out_k1, NULL::text AS out_k2,
             round(avg(favg)::numeric, 6) AS avg_v,
             count(favg) AS tot_cnt,
             count(*) FILTER (WHERE favg >= 7.0) AS extra_a,
             count(*) FILTER (WHERE favg < 4.0) AS extra_b
      FROM (
        SELECT b.id, avg(it.val) AS favg
        %s
        GROUP BY b.id
      ) t
    $q$, d_lo, d_hi, join_body);
  ELSIF shape = 'overall1_single' THEN
    q := format($q$
      WITH base AS NOT MATERIALIZED (
        SELECT f.id, f.ent_id, f.d, e.kind, f.doc
        FROM two_mapped_nn_overall.facts f
        JOIN two_mapped_nn_overall.ents e ON e.id = f.ent_id
        WHERE f.d >= %L::date AND f.d <= %L::date
      )
      SELECT NULL::text AS out_k1, NULL::text AS out_k2,
             round(avg(favg)::numeric, 6) AS avg_v,
             sum(cnt) AS tot_cnt,
             count(DISTINCT id) AS extra_a,
             0::bigint AS extra_b
      FROM (
        SELECT b.id, avg(it.val) AS favg, count(b.id) AS cnt
        %s
        GROUP BY b.id
      ) t
    $q$, d_lo, d_hi, join_body);
  ELSE
    q := format($q$
      WITH base AS NOT MATERIALIZED (
        SELECT f.id, f.ent_id, f.d, e.kind, f.doc
        FROM two_mapped_nn_overall.facts f
        JOIN two_mapped_nn_overall.ents e ON e.id = f.ent_id
        WHERE f.d >= %L::date AND f.d <= %L::date
      )
      SELECT out_k1, out_k2,
             round(avg(favg)::numeric, 6) AS avg_v,
             sum(cnt) AS tot_cnt,
             count(DISTINCT id) AS extra_a,
             0::bigint AS extra_b
      FROM (
        SELECT b.id,
               CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.out_k1 END AS out_k1,
               CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k2 ELSE mp.out_k2 END AS out_k2,
               avg(it.val) AS favg, count(b.id) AS cnt
        %s
        GROUP BY b.id, 2, 3
        UNION ALL
        SELECT b.id,
               CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.k1 ELSE mp.out_k1 END AS out_k1,
               NULL::text AS out_k2,
               avg(it.val) AS favg, count(b.id) AS cnt
        %s
        GROUP BY b.id, 2
        UNION ALL
        SELECT b.id,
               NULL::text AS out_k1,
               NULL::text AS out_k2,
               avg(it.val) AS favg, count(b.id) AS cnt
        %s
        GROUP BY b.id
      ) t
      GROUP BY 1, 2
      ORDER BY 1 NULLS LAST, 2 NULLS LAST
    $q$, d_lo, d_hi, join_body, join_body, join_body);
  END IF;

  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO plan;
  SELECT COALESCE(max(COALESCE((node->>'Stored Preaggregate Arms')::int, 0)), 0),
         COALESCE(max(COALESCE((node->>'Pre-Aggregated Granules')::int, 0)), 0)
    INTO stored_arms, preagg_grans
  FROM jsonb_path_query(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")') AS node;

  EXECUTE 'CREATE TEMP TABLE _on ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE _off ON COMMIT DROP AS ' || q;
  RESET sift.enable_agg;

  SELECT count(*) INTO diffs FROM (
    (SELECT * FROM _on EXCEPT ALL SELECT * FROM _off)
    UNION ALL
    (SELECT * FROM _off EXCEPT ALL SELECT * FROM _on)
  ) d;
  DROP TABLE _on, _off;

  IF diffs <> 0 THEN
    RAISE EXCEPTION '[%] parity mismatch: % differing rows', label, diffs;
  END IF;
  IF stored_arms <> expect_arms OR preagg_grans < expect_grans_min THEN
    RAISE EXCEPTION '[%] unexpected preagg usage: stored_arms=% (want %), preagg_grans=% (want >= %)',
      label, stored_arms, expect_arms, preagg_grans, expect_grans_min;
  END IF;

  RETURN format('%s: stored_arms=%s preagg_grans_ok=%s parity=0', label, stored_arms, (preagg_grans >= expect_grans_min));
END $$;

-- Clean granule (Jan): cube[2] answers all overall shapes and Arm 3 of 3-arm rollup
SELECT pg_temp.run_case('clean_overall1_avg_only', 'overall1_avg_only', '2025-01-01', '2025-01-28', 1, 1);
SELECT pg_temp.run_case('clean_overall1_avg_bins', 'overall1_avg_bins', '2025-01-01', '2025-01-28', 1, 1);
SELECT pg_temp.run_case('clean_overall1_single',   'overall1_single',   '2025-01-01', '2025-01-28', 1, 1);
SELECT pg_temp.run_case('clean_rollup3',           'rollup3',           '2025-01-01', '2025-01-28', 3, 3);

-- Dirty granule (Feb, contains NULL out_k1 + all-NULL facts + bypass NULL):
-- cube[2] must be rejected on overall arms (0 stored arms), Arms 1 & 2 stay stored on rollup3, 0 parity diffs
SELECT pg_temp.run_case('dirty_overall1_avg_only', 'overall1_avg_only', '2025-02-01', '2025-02-28', 0, 0);
SELECT pg_temp.run_case('dirty_overall1_avg_bins', 'overall1_avg_bins', '2025-02-01', '2025-02-28', 0, 0);
SELECT pg_temp.run_case('dirty_overall1_single',   'overall1_single',   '2025-02-01', '2025-02-28', 0, 0);
SELECT pg_temp.run_case('dirty_rollup3',           'rollup3',           '2025-02-01', '2025-02-28', 2, 2);

-- Mixed granules (Jan + Feb): Jan answered from cube[2], Feb falls back safely, 0 parity diffs
SELECT pg_temp.run_case('mixed_overall1_avg_only', 'overall1_avg_only', '2025-01-01', '2025-02-28', 1, 1);
SELECT pg_temp.run_case('mixed_overall1_single',   'overall1_single',   '2025-01-01', '2025-02-28', 1, 1);
SELECT pg_temp.run_case('mixed_rollup3',           'rollup3',           '2025-01-01', '2025-02-28', 3, 3);

-- 1-fact-per-cell granule (Mar, facts == ngroups, rows == 2 * ngroups):
-- cube[2] kept (folds elements), cube[1] dropped (unfolded), 0 parity diffs
SELECT pg_temp.run_case('single_fact_overall1_avg_only', 'overall1_avg_only', '2025-03-01', '2025-03-25', 1, 1);
SELECT pg_temp.run_case('single_fact_overall1_single',   'overall1_single',   '2025-03-01', '2025-03-25', 1, 1);
SELECT pg_temp.run_case('single_fact_rollup3',           'rollup3',           '2025-03-01', '2025-03-25', 3, 2);

DROP SCHEMA two_mapped_nn_overall CASCADE;
DROP EXTENSION pg_sift;

-- Task 2 / Worker 11B: generalized SiftAggPgExpr value memoization cache (DATE/INT2/INT4/INT8/TEXT/VARCHAR/BPCHAR),
-- uncorrelated hashed SubPlans, exact 3VL NULL handling, 4096-entry overflow / circuit-breaker fallback,
-- VOLATILE non-caching guard, and ReScan / parallel-worker private cache safety.
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
BEGIN;
LOAD 'pg_sift';
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL work_mem = '64kB';
SET LOCAL seq_page_cost = 10000;
SET LOCAL random_page_cost = 10000;

CREATE TEMP TABLE sources_dim (
  id int PRIMARY KEY,
  slug text NOT NULL UNIQUE,
  enabled boolean NOT NULL DEFAULT false
);
INSERT INTO sources_dim
SELECT g, CASE WHEN g = 1 THEN 'alpha' ELSE 'src_' || g END, (g <= 5)
FROM generate_series(1, 1000) g;
ANALYZE sources_dim;

CREATE TEMP TABLE sources_dim2 (
  id smallint PRIMARY KEY,
  enabled boolean NOT NULL DEFAULT false
);
INSERT INTO sources_dim2
SELECT g::smallint, (g <= 5)
FROM generate_series(1, 1000) g;
ANALYZE sources_dim2;

CREATE TEMP TABLE langs_dim (code text PRIMARY KEY);
INSERT INTO langs_dim VALUES ('en'), ('es'), ('fr');
ANALYZE langs_dim;

CREATE TEMP TABLE regions_dim (code varchar(2) PRIMARY KEY);
INSERT INTO regions_dim VALUES ('US'), ('BR'), ('DE');
ANALYZE regions_dim;

CREATE TEMP TABLE empty_dim (id bigint PRIMARY KEY);
ANALYZE empty_dim;

CREATE TEMP TABLE facts (
  id int PRIMARY KEY,
  source_id int NOT NULL,
  source_id2 smallint,
  source_id8 bigint,
  lang_code text,
  region_code varchar(2),
  tag_bpchar char(3),
  event_date date NOT NULL,
  deleted_at timestamptz,
  score int NOT NULL,
  pad text NOT NULL
);
ALTER TABLE facts ALTER COLUMN pad SET STORAGE PLAIN;
INSERT INTO facts
SELECT
  g,
  CASE WHEN g % 100 < 72 THEN 1 ELSE 2 + (g % 10) END,
  CASE WHEN g % 13 = 0 THEN NULL::smallint ELSE (1 + (g % 7))::smallint END,
  CASE WHEN g % 11 = 0 THEN NULL::bigint
       WHEN g % 100 < 72 THEN 1::bigint
       ELSE (2 + (g % 10))::bigint END,
  (ARRAY['en','es','fr','xx',NULL])[1 + (g % 5)],
  (ARRAY['US','BR','DE','ZZ',NULL])[1 + (g % 5)]::varchar(2),
  (ARRAY['AA ','BB ','CC ',NULL])[1 + (g % 4)]::char(3),
  DATE '2025-01-01' + ((g - 1) % 30),
  NULL,
  1 + (g % 5),
  repeat('x', 1500)
FROM generate_series(1, 2100) g;

CREATE INDEX facts_sift_idx ON facts USING sift_col (
  id, source_id, source_id2, source_id8, lang_code, region_code, tag_bpchar, event_date, deleted_at, score
);
ANALYZE facts;

-- High-cardinality table (> 4096 distinct keys) for overflow / circuit-breaker fallback gate
CREATE TEMP TABLE hi_card (
  id int PRIMARY KEY,
  val int NOT NULL,
  txt text NOT NULL
);
INSERT INTO hi_card SELECT g, g % 7, 'k_' || g FROM generate_series(1, 5000) g;
CREATE INDEX hi_card_sift_idx ON hi_card USING sift_col (id, val, txt);
ANALYZE hi_card;

-- Deterministic volatile function for non-caching guard
CREATE TEMP SEQUENCE vol_seq;
CREATE FUNCTION pg_temp.vol_bump(int) RETURNS bigint
LANGUAGE sql VOLATILE AS $$ SELECT nextval('vol_seq') $$;

CREATE FUNCTION pg_temp.plan_stats(q text)
RETURNS TABLE(sift_aggs int, hashed_subplans int)
LANGUAGE plpgsql AS $$
DECLARE
  line text;
  sa int := 0; hs int := 0;
BEGIN
  FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF line LIKE '%Custom Scan (Sift Aggregate)%' THEN sa := sa + 1; END IF;
    IF line LIKE '%hashed SubPlan%' THEN hs := hs + 1; END IF;
  END LOOP;
  RETURN QUERY SELECT sa, hs;
END;
$$;

CREATE FUNCTION pg_temp.assert_parity(label text, q text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
  pg_res jsonb;
  sift_res jsonb;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb) FROM (' || q || ') t' INTO pg_res;
  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE 'SELECT coalesce(jsonb_agg(t ORDER BY t::text), ''[]''::jsonb) FROM (' || q || ') t' INTO sift_res;
  IF pg_res IS DISTINCT FROM sift_res THEN
    RAISE EXCEPTION 'PARITY MISMATCH [%]: pg=% sift=%', label, left(pg_res::text, 300), left(sift_res::text, 300);
  END IF;
END;
$$;

DO $$
DECLARE
  q_int2 text := $Q$
    SELECT jsonb_build_object(
             'id2', COALESCE(f.source_id2, -1::smallint),
             'ok', f.source_id2 IN (SELECT id FROM sources_dim2 WHERE enabled)
           ) AS grp,
           count(*)::bigint AS c, sum(f.score)::bigint AS s
    FROM facts f WHERE f.deleted_at IS NULL GROUP BY 1
  $Q$;
  q_int4 text := $Q$
    SELECT jsonb_build_object(
             'id', f.source_id,
             'ok', f.source_id IN (SELECT id FROM sources_dim WHERE enabled)
           ) AS grp,
           count(*)::bigint AS c, sum(f.score)::bigint AS s
    FROM facts f WHERE f.deleted_at IS NULL GROUP BY 1
  $Q$;
  q_int8 text := $Q$
    SELECT CASE WHEN f.source_id8 IN (SELECT id::bigint FROM sources_dim WHERE enabled)
                THEN f.source_id8 ELSE -1 END AS grp,
           count(*)::bigint AS c, sum(f.score)::bigint AS s
    FROM facts f WHERE f.deleted_at IS NULL GROUP BY 1
  $Q$;
  q_empty text := $Q$
    SELECT (f.source_id8 IN (SELECT id FROM empty_dim)) AS in_empty,
           count(*)::bigint AS c
    FROM facts f WHERE f.deleted_at IS NULL GROUP BY 1
  $Q$;
  q_text text := $Q$
    SELECT jsonb_build_object(
             'lang', COALESCE(f.lang_code, 'unknown'),
             'known', COALESCE(f.lang_code IN (SELECT code FROM langs_dim), false)
           ) AS grp,
           count(*)::bigint AS c, sum(f.score)::bigint AS s
    FROM facts f WHERE f.deleted_at IS NULL GROUP BY 1
  $Q$;
  q_varchar text := $Q$
    SELECT jsonb_build_object(
             'reg', COALESCE(f.region_code::text, 'none'),
             'known', COALESCE(f.region_code IN (SELECT code FROM regions_dim), false)
           ) AS grp,
           count(*)::bigint AS c, sum(f.score)::bigint AS s
    FROM facts f WHERE f.deleted_at IS NULL GROUP BY 1
  $Q$;
  q_bpchar text := $Q$
    SELECT jsonb_build_object(
             'tag', COALESCE(trim(f.tag_bpchar), 'none'),
             'len', length(f.tag_bpchar)
           ) AS grp,
           count(*)::bigint AS c, sum(f.score)::bigint AS s
    FROM facts f WHERE f.deleted_at IS NULL GROUP BY 1
  $Q$;
  q_date text := $Q$
    SELECT jsonb_build_object('ym', to_char(f.event_date, 'YYYY-MM')) AS grp,
           count(*)::bigint AS c, sum(f.score)::bigint AS s
    FROM facts f WHERE f.deleted_at IS NULL GROUP BY 1
  $Q$;
  q_overflow text := $Q$
    SELECT jsonb_build_object('k', id) AS grp, count(*)::bigint AS c, sum(val)::bigint AS s
    FROM hi_card GROUP BY 1
  $Q$;
  q_overflow_txt text := $Q$
    SELECT jsonb_build_object('k', txt) AS grp, count(*)::bigint AS c, sum(val)::bigint AS s
    FROM hi_card GROUP BY 1
  $Q$;
  st record;
  vol_cnt bigint;
  ov_cnt bigint;
  rescan_pg jsonb;
  rescan_sift jsonb;
BEGIN
  PERFORM pg_temp.assert_parity('t2_int2_subplan_nulls', q_int2);
  PERFORM pg_temp.assert_parity('t2_int4_subplan', q_int4);
  PERFORM pg_temp.assert_parity('t2_int8_subplan_nulls', q_int8);
  PERFORM pg_temp.assert_parity('t2_int8_empty_subplan', q_empty);
  PERFORM pg_temp.assert_parity('t2_text_subplan_nulls', q_text);
  PERFORM pg_temp.assert_parity('t2_varchar_subplan_nulls', q_varchar);
  PERFORM pg_temp.assert_parity('t2_bpchar_nulls', q_bpchar);
  PERFORM pg_temp.assert_parity('t2_date_to_char', q_date);
  PERFORM pg_temp.assert_parity('t2_overflow_5000', q_overflow);
  PERFORM pg_temp.assert_parity('t2_overflow_text_5000', q_overflow_txt);

  FOR st IN
    SELECT 'int2' AS nm, true AS need_hs, * FROM pg_temp.plan_stats(q_int2)
    UNION ALL SELECT 'int4', true, * FROM pg_temp.plan_stats(q_int4)
    UNION ALL SELECT 'int8', true, * FROM pg_temp.plan_stats(q_int8)
    UNION ALL SELECT 'empty', true, * FROM pg_temp.plan_stats(q_empty)
    UNION ALL SELECT 'text', true, * FROM pg_temp.plan_stats(q_text)
    UNION ALL SELECT 'varchar', true, * FROM pg_temp.plan_stats(q_varchar)
    UNION ALL SELECT 'bpchar', false, * FROM pg_temp.plan_stats(q_bpchar)
    UNION ALL SELECT 'date', false, * FROM pg_temp.plan_stats(q_date)
    UNION ALL SELECT 'overflow', false, * FROM pg_temp.plan_stats(q_overflow)
    UNION ALL SELECT 'overflow_txt', false, * FROM pg_temp.plan_stats(q_overflow_txt)
  LOOP
    IF st.sift_aggs < 1 THEN
      RAISE EXCEPTION 'T2 PLAN FAILED [%]: expected Sift Aggregate >= 1, got %', st.nm, st.sift_aggs;
    END IF;
    IF st.need_hs AND st.hashed_subplans < 1 THEN
      RAISE EXCEPTION 'T2 SUBPLAN FAILED [%]: expected hashed SubPlan >= 1, got %', st.nm, st.hashed_subplans;
    END IF;
  END LOOP;

  EXECUTE 'SELECT count(*) FROM (' || q_overflow || ') t' INTO ov_cnt;
  IF ov_cnt <> 5000 THEN
    RAISE EXCEPTION 'T2 OVERFLOW COUNT FAILED: expected 5000, got %', ov_cnt;
  END IF;

  -- ReScan test: nested loop driving Sift Aggregate twice across outer values
  PERFORM set_config('sift.enable_agg', 'off', true);
  SELECT jsonb_agg(r ORDER BY r::text) INTO rescan_pg FROM (
    SELECT v.p, sub.grp, sub.c
    FROM (VALUES (1), (2)) v(p)
    CROSS JOIN LATERAL (
      SELECT jsonb_build_object(
               'id', f.source_id,
               'ok', f.source_id IN (SELECT id FROM sources_dim WHERE enabled)
             ) AS grp,
             count(*)::bigint AS c
      FROM facts f
      WHERE f.deleted_at IS NULL AND f.score = v.p
      GROUP BY 1
    ) sub
  ) r;
  PERFORM set_config('sift.enable_agg', 'on', true);
  SELECT jsonb_agg(r ORDER BY r::text) INTO rescan_sift FROM (
    SELECT v.p, sub.grp, sub.c
    FROM (VALUES (1), (2)) v(p)
    CROSS JOIN LATERAL (
      SELECT jsonb_build_object(
               'id', f.source_id,
               'ok', f.source_id IN (SELECT id FROM sources_dim WHERE enabled)
             ) AS grp,
             count(*)::bigint AS c
      FROM facts f
      WHERE f.deleted_at IS NULL AND f.score = v.p
      GROUP BY 1
    ) sub
  ) r;
  IF rescan_pg IS DISTINCT FROM rescan_sift THEN
    RAISE EXCEPTION 'T2 RESCAN PARITY FAILED';
  END IF;

  SET LOCAL sift.enable_agg = on;
  SELECT count(DISTINCT pg_temp.vol_bump(f.source_id)) INTO vol_cnt
  FROM facts f WHERE f.deleted_at IS NULL;
  IF vol_cnt <> 2100 THEN
    RAISE EXCEPTION 'T2 VOLATILE GUARD FAILED: expected 2100 distinct calls, got %', vol_cnt;
  END IF;

  RAISE NOTICE 'T2_GATES_PASSED: int2/int4/int8/empty/text/varchar/bpchar/date + overflow(5000) + rescan + volatile(2100)';
END $$;

-- Parallel worker private cache parity (serial vs parallel=2)
SET LOCAL max_parallel_workers_per_gather = 2;
SET LOCAL parallel_setup_cost = 0;
SET LOCAL parallel_tuple_cost = 0;
SET LOCAL min_parallel_table_scan_size = 0;
SET LOCAL sift.agg_force = on;
SELECT pg_temp.assert_parity('t2_parallel_text_subplan', $Q$
  SELECT jsonb_build_object(
           'lang', COALESCE(f.lang_code, 'unknown'),
           'known', COALESCE(f.lang_code IN (SELECT code FROM langs_dim), false)
         ) AS grp,
         count(*)::bigint AS c, sum(f.score)::bigint AS s
  FROM facts f WHERE f.deleted_at IS NULL GROUP BY 1
$Q$);

-- Deterministic case-insensitive / nondeterministic collation byte-equality guard:
-- 'US' and 'us' must NOT collide in SiftValCache (jsonb_build_object preserves exact input bytes).
CREATE COLLATION pg_temp.ci_icu (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TEMP TABLE ci_facts (
  id int PRIMARY KEY,
  code text COLLATE pg_temp.ci_icu NOT NULL,
  score int NOT NULL
);
INSERT INTO ci_facts
SELECT g, CASE WHEN g % 2 = 0 THEN 'US' ELSE 'us' END, 1
FROM generate_series(1, 200) g;
CREATE INDEX ci_facts_sift_idx ON ci_facts USING sift_col (id, code, score);
ANALYZE ci_facts;
SELECT pg_temp.assert_parity('t2_nondet_collation_bytes', $Q$
  SELECT jsonb_build_object('code', c.code::text) AS grp, count(*)::bigint AS c
  FROM ci_facts c GROUP BY 1
$Q$);

-- Reference SIFT_VAL_CACHE_INIT_CAP and SIFT_VAL_CACHE_MAX_BYTES / SIFT_VAL_CACHE_MAX_KEY_LEN edge cases:
-- Long string (> 256 bytes) bypasses cache safely with exact parity
CREATE TEMP TABLE long_str_facts (
  id int PRIMARY KEY,
  big text NOT NULL,
  score int NOT NULL
);
INSERT INTO long_str_facts
SELECT g, repeat(chr(65 + (g % 5)), 300), 1
FROM generate_series(1, 100) g;
CREATE INDEX long_str_sift_idx ON long_str_facts USING sift_col (id, big, score);
ANALYZE long_str_facts;
SELECT pg_temp.assert_parity('t2_long_key_gt_256', $Q$
  SELECT jsonb_build_object('b', left(big, 10), 'len', length(big)) AS grp, count(*)::bigint AS c
  FROM long_str_facts GROUP BY 1
$Q$);

-- ReScan STABLE current_setting() parity across LATERAL iterations (p=1 -> run_ONE, p=2 -> run_TWO)
SET LOCAL max_parallel_workers_per_gather = 0;
SELECT sift_aggs >= 1 AS has_sift_agg, hashed_subplans >= 1 AS has_hashed_subplan
FROM pg_temp.plan_stats($Q$
  SELECT v.p, sub.grp, sub.c
  FROM (VALUES (1, 'run_ONE'), (2, 'run_TWO')) v(p, tag)
  CROSS JOIN LATERAL (
    SELECT set_config('app.test_tag', v.tag, true) AS set_tag OFFSET 0
  ) g
  CROSS JOIN LATERAL (
    SELECT jsonb_build_object(
             'id', f.source_id,
             'ok', f.source_id IN (SELECT id FROM sources_dim WHERE enabled),
             'tag', current_setting('app.test_tag', true)
           ) AS grp,
           count(*)::bigint AS c
    FROM facts f
    WHERE f.deleted_at IS NULL AND f.score = v.p
    GROUP BY 1
  ) sub
  WHERE g.set_tag IS NOT NULL
$Q$);
SELECT pg_temp.assert_parity('t2_rescan_stable_guc', $Q$
  SELECT v.p, sub.grp, sub.c
  FROM (VALUES (1, 'run_ONE'), (2, 'run_TWO')) v(p, tag)
  CROSS JOIN LATERAL (
    SELECT set_config('app.test_tag', v.tag, true) AS set_tag OFFSET 0
  ) g
  CROSS JOIN LATERAL (
    SELECT jsonb_build_object(
             'id', f.source_id,
             'ok', f.source_id IN (SELECT id FROM sources_dim WHERE enabled),
             'tag', current_setting('app.test_tag', true)
           ) AS grp,
           count(*)::bigint AS c
    FROM facts f
    WHERE f.deleted_at IS NULL AND f.score = v.p
    GROUP BY 1
  ) sub
  WHERE g.set_tag IS NOT NULL
$Q$);

ROLLBACK;

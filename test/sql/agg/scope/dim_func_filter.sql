\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE df_facts (
  id int PRIMARY KEY,
  k1 int NOT NULL,
  d date NOT NULL,
  t1 text,
  doc jsonb NOT NULL
);

CREATE TABLE df_rel (
  g int NOT NULL,
  k1 int NOT NULL
);

INSERT INTO df_facts
SELECT g,
       ((g - 1) % 20) + 1,
       DATE '2025-01-01' + ((g - 1) % 365),
       CASE (g % 5)
         WHEN 0 THEN 'Alpha'
         WHEN 1 THEN 'alpha'
         WHEN 2 THEN 'Beta'
         WHEN 3 THEN 'gamma'
         ELSE 'delta'
       END,
       jsonb_build_object('m1', 5.0 + ((g % 50)::float8 / 10.0))
FROM generate_series(1, 40000) g;

INSERT INTO df_rel SELECT 1, k FROM generate_series(1, 10) k;
CREATE UNIQUE INDEX df_rel_pairs ON df_rel (k1, g);

CREATE INDEX df_col ON df_facts USING sift_col (id, k1, d, t1, doc)
  WITH (key_order = 'k1, d', paths = 'doc.* float8');

CREATE INDEX df_scope ON df_facts USING sift_scope (k1, d)
  WITH (base = df_col, pairs = 'df_rel(k1, g) using df_rel_pairs',
        dims = 't1', measures = 'doc.*: [6.0, 8.0]');

ANALYZE df_facts;
ANALYZE df_rel;

CREATE FUNCTION df_vol_lower(x text) RETURNS text
  LANGUAGE plpgsql VOLATILE STRICT AS $$ BEGIN RETURN lower(x); END; $$;

-- Check lower(t1) IN (...), upper(t1) IN (...), and volatile df_vol_lower(t1) IN (...)
DO $$
DECLARE
  plan_txt text;
  rec record;
  summaries int;
  diff_cnt int;
  lbl text;
  pred text;
  want_summary boolean;
BEGIN
  FOR lbl, pred, want_summary IN VALUES
    ('lower', 'lower(t1) IN (''alpha'', ''beta'')', true),
    ('upper', 'upper(t1) IN (''ALPHA'', ''BETA'')', true),
    ('volatile', 'df_vol_lower(t1) IN (''alpha'', ''beta'')', false)
  LOOP
    EXECUTE format($q$
      CREATE TEMP TABLE df_sift AS
      SELECT count(*) AS n,
             round(avg((doc->>'m1')::float8)::numeric, 6) AS avg_v
      FROM df_facts
      WHERE k1 IN (SELECT k1 FROM df_rel WHERE g = 1)
        AND d BETWEEN '2025-01-01' AND '2025-12-31'
        AND %s
    $q$, pred);

    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE format($q$
      CREATE TEMP TABLE df_pg AS
      SELECT count(*) AS n,
             round(avg((doc->>'m1')::float8)::numeric, 6) AS avg_v
      FROM df_facts
      WHERE k1 IN (SELECT k1 FROM df_rel WHERE g = 1)
        AND d BETWEEN '2025-01-01' AND '2025-12-31'
        AND %s
    $q$, pred);
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
      (SELECT * FROM df_sift EXCEPT ALL SELECT * FROM df_pg)
      UNION ALL
      (SELECT * FROM df_pg EXCEPT ALL SELECT * FROM df_sift)
    ) d;
    IF diff_cnt <> 0 THEN
      RAISE EXCEPTION 'PARITY_FAIL %: % differing rows', lbl, diff_cnt;
    END IF;
    DROP TABLE df_sift, df_pg;

    plan_txt := '';
    FOR rec IN EXECUTE format($q$
      EXPLAIN (ANALYZE, BUFFERS, COSTS OFF)
      SELECT count(*), avg((doc->>'m1')::float8)
      FROM df_facts
      WHERE k1 IN (SELECT k1 FROM df_rel WHERE g = 1)
        AND d BETWEEN '2025-01-01' AND '2025-12-31'
        AND %s
    $q$, pred) LOOP
      plan_txt := plan_txt || rec."QUERY PLAN" || E'\n';
    END LOOP;

    summaries := COALESCE((regexp_match(plan_txt, 'Stored Summaries Read: ([0-9]+)'))[1]::int, 0);
    IF want_summary THEN
      IF position('Sift Scope Summary' IN plan_txt) = 0 OR summaries <= 0 THEN
        RAISE EXCEPTION 'EXPECTED_SCOPE_SUMMARY %: summaries=% plan=%', lbl, summaries, plan_txt;
      END IF;
    ELSE
      IF position('Sift Scope Summary' IN plan_txt) > 0 OR summaries > 0 THEN
        RAISE EXCEPTION 'UNEXPECTED_SCOPE_SUMMARY %: summaries=% plan=%', lbl, summaries, plan_txt;
      END IF;
    END IF;
    RAISE NOTICE '%: ok (want_summary=%, summaries=%)', lbl, want_summary, summaries;
  END LOOP;
END $$;

DROP FUNCTION df_vol_lower(text);
DROP TABLE df_facts CASCADE;
DROP TABLE df_rel CASCADE;

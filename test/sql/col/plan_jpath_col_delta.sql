-- Regression test: warm repeated EXPLAIN (BUFFERS) stays flat after an
-- unrelated col_delta update, and a col_delta update introducing a new JSON
-- path is visible to subsequent plans (result parity).

\set ON_ERROR_STOP on
SET client_min_messages = warning;

DROP TABLE IF EXISTS w4_facts CASCADE;
DROP TABLE IF EXISTS w4_ents CASCADE;

CREATE TABLE w4_ents (id int PRIMARY KEY, kind text, region text);
INSERT INTO w4_ents SELECT g, 'k' || (g % 3), 'r' || (g % 5) FROM generate_series(1, 50) g;

CREATE TABLE w4_facts (
  id bigserial PRIMARY KEY,
  entity_id int NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  doc jsonb NOT NULL
);

INSERT INTO w4_facts (entity_id, ts, doc)
SELECT (g % 50) + 1,
       date '2026-01-01' + ((g % 300) || ' days')::interval,
       jsonb_build_object(
         'items', jsonb_build_array(
           jsonb_build_object('k1', 'c' || (g % 5), 'k2', 's' || (g % 4), 'tag', 'p', 'val', ((g % 10) + 1)::float8)
         ),
         'm', jsonb_build_object('a', ((g % 10) + 1)::float8, 'b', ((g % 5) + 1)::float8)
       )
FROM generate_series(1, 3000) g;

CREATE INDEX w4_facts_col ON w4_facts USING sift_col (id, entity_id, ts, deleted_at, doc)
  WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.m.* float8, doc.items[]{k1 astext, k2 astext, tag astext, val float8}'
  );

-- Add a sealed L1 part alongside the initial L2 part.
INSERT INTO w4_facts (entity_id, ts, doc)
SELECT (g % 50) + 1,
       date '2026-01-01' + ((g % 300) || ' days')::interval,
       jsonb_build_object(
         'items', jsonb_build_array(
           jsonb_build_object('k1', 'c' || (g % 5), 'k2', 's' || (g % 4), 'tag', 'p', 'val', ((g % 10) + 1)::float8)
         ),
         'm', jsonb_build_object('a', ((g % 10) + 1)::float8, 'b', ((g % 5) + 1)::float8)
       )
FROM generate_series(1, 600) g;
DO $$ BEGIN PERFORM sift.maintain('w4_facts_col'::regclass); END $$;

ANALYZE w4_ents;
ANALYZE w4_facts;

CREATE OR REPLACE FUNCTION w4_plan_hits(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON, BUFFERS) ' || q INTO j;
  RETURN COALESCE((j->0->'Planning'->'Shared Hit Blocks')::int, 0);
END $$;

DO $$
DECLARE
  q_single text := $q$
    SELECT e.region, it.k1, avg(it.val), count(DISTINCT f.id)
    FROM w4_facts f
    JOIN w4_ents e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
    WHERE f.deleted_at IS NULL AND f.ts >= '2026-03-01' AND f.ts <= '2026-06-01'
    GROUP BY 1, 2
  $q$;
  q_two text := $q$
    WITH base AS NOT MATERIALIZED (
      SELECT f.id, f.entity_id, e.region, it.k1, it.k2, it.tag, it.val
      FROM w4_facts f
      JOIN w4_ents e ON e.id = f.entity_id
      CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
      WHERE f.deleted_at IS NULL AND f.ts >= '2026-03-01' AND f.ts <= '2026-06-01'
    ),
    arms AS (
      SELECT id, entity_id, region, k1, k2, avg(val) AS v, count(id) AS n FROM base WHERE k1 IS NOT NULL GROUP BY 1,2,3,4,5
      UNION ALL
      SELECT id, entity_id, region, k1, NULL::text AS k2, avg(val) AS v, count(id) AS n FROM base WHERE k1 IS NOT NULL GROUP BY 1,2,3,4
      UNION ALL
      SELECT id, entity_id, region, NULL::text AS k1, NULL::text AS k2, avg(val) AS v, count(id) AS n FROM base GROUP BY 1,2,3
    )
    SELECT COALESCE(k1, 'all') AS k1, k2, region, avg(v), sum(n), count(DISTINCT id), count(DISTINCT entity_id)
    FROM arms GROUP BY 1, 2, 3
  $q$;
  plan_txt text;
  clean_single int;
  clean_two int;
  upd_single_1 int;
  upd_single_2 int;
  upd_two_1 int;
  upd_two_2 int;
  new_path_sum float8;
BEGIN
  EXECUTE 'EXPLAIN ' || q_single INTO plan_txt;
  IF position('Sift Aggregate' in plan_txt) = 0 THEN
    RAISE EXCEPTION 'expected Sift Aggregate plan, got: %', plan_txt;
  END IF;
  EXECUTE 'EXPLAIN ' || q_two INTO plan_txt;
  IF position('Sift Two-Level Aggregate' in plan_txt) = 0 THEN
    RAISE EXCEPTION 'expected Sift Two-Level Aggregate plan, got: %', plan_txt;
  END IF;

  -- Warm backend caches before baseline measurement.
  PERFORM w4_plan_hits(q_single);
  PERFORM w4_plan_hits(q_two);
  clean_single := w4_plan_hits(q_single);
  clean_two := w4_plan_hits(q_two);

  -- Update a single row on an unrelated map key (doc.m.a), introducing a col_delta.
  UPDATE w4_facts SET doc = jsonb_set(doc, '{m,a}', '9.0'::jsonb) WHERE id = 1;

  -- Inside this DO transaction, the first EXPLAIN flushes the staged col_delta during
  -- ExecutorStart; the next EXPLAIN warms one-time post-flush metadata, and the
  -- following warm plan must stay flat at clean_single.
  PERFORM w4_plan_hits(q_single);
  upd_single_1 := w4_plan_hits(q_single);
  upd_single_2 := w4_plan_hits(q_single);
  upd_two_1 := w4_plan_hits(q_two);
  upd_two_2 := w4_plan_hits(q_two);

  IF upd_single_2 > clean_single + 2 THEN
    RAISE EXCEPTION 'single-arm warm plan_blks jumped after unrelated 1-row update: clean=%, post_upd_2=% (+%)',
      clean_single, upd_single_2, upd_single_2 - clean_single;
  END IF;
  IF upd_two_2 > clean_two + 4 THEN
    RAISE EXCEPTION '3-arm two-level warm plan_blks jumped after unrelated 1-row update: clean=%, post_upd_2=% (+%)',
      clean_two, upd_two_2, upd_two_2 - clean_two;
  END IF;

  -- Introduce a brand new JSON path key via col_delta and verify the plan sees it.
  UPDATE w4_facts SET doc = jsonb_set(doc, '{m,new_key}', '42.5'::jsonb) WHERE id = 2;

  SELECT sum((doc->'m'->>'new_key')::float8)
    INTO new_path_sum
    FROM w4_facts
   WHERE deleted_at IS NULL AND (doc->'m'->>'new_key') IS NOT NULL;

  IF new_path_sum IS DISTINCT FROM 42.5 THEN
    RAISE EXCEPTION 'expected new col_delta JSON path sum 42.5, got %', new_path_sum;
  END IF;

  -- A real seal/compaction after the update must still invalidate the cached lists.
  PERFORM sift.stats_reset();
  INSERT INTO w4_facts (entity_id, ts, doc)
  SELECT (g % 50) + 1,
         date '2026-01-01' + ((g % 300) || ' days')::interval,
         jsonb_build_object(
           'items', jsonb_build_array(
             jsonb_build_object('k1', 'c' || (g % 5), 'k2', 's' || (g % 4), 'tag', 'p', 'val', ((g % 10) + 1)::float8)
           ),
           'm', jsonb_build_object('a', ((g % 10) + 1)::float8, 'b', ((g % 5) + 1)::float8)
         )
  FROM generate_series(1, 200) g;
  PERFORM sift.maintain('w4_facts_col'::regclass);
  PERFORM w4_plan_hits(q_single);
  IF COALESCE((SELECT value FROM sift.stats() WHERE name = 'leaf_stats_dir_read'), 0) < 1 THEN
    RAISE EXCEPTION 'expected seal/compaction to invalidate cached plan directory';
  END IF;
END $$;

DROP FUNCTION w4_plan_hits(text);
DROP TABLE w4_facts CASCADE;
DROP TABLE w4_ents CASCADE;

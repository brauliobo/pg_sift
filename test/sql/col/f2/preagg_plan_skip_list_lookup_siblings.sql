\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

DROP SCHEMA IF EXISTS preagg_skip_ll CASCADE;
CREATE SCHEMA preagg_skip_ll;
SET search_path = preagg_skip_ll, public;

CREATE TABLE ents (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE maps (id serial PRIMARY KEY, kind text NOT NULL, k1 text NOT NULL, k2 text NOT NULL, out_k1 text, out_k2 text);
CREATE TABLE dims (scope_id int NOT NULL, ent_id int NOT NULL, PRIMARY KEY (scope_id, ent_id));
CREATE TABLE bench_metrics (label text PRIMARY KEY, blks bigint NOT NULL);

INSERT INTO ents SELECT g, 'k' || ((g % 5) + 1) FROM generate_series(1, 200) g;
INSERT INTO maps (kind, k1, k2, out_k1, out_k2)
SELECT 'k' || k, 'a' || i, 'b' || j, 'k' || k || '_oa' || i, 'ob' || j
FROM generate_series(1, 5) k, generate_series(1, 5) i, generate_series(1, 5) j;
INSERT INTO dims SELECT s, ((s * 7 + g) % 200) + 1 FROM generate_series(1, 20) s, generate_series(1, 30) g ON CONFLICT DO NOTHING;

CREATE INDEX ents_col ON ents USING sift_col (id, kind);
CREATE INDEX maps_col ON maps USING sift_col (id, kind, k1, k2, out_k1, out_k2);

CREATE TABLE facts_plain (
  id bigserial PRIMARY KEY,
  ent_id int NOT NULL,
  day date NOT NULL,
  cat int NOT NULL,
  score float8 NOT NULL,
  doc jsonb NOT NULL
);
INSERT INTO facts_plain (ent_id, day, cat, score, doc)
SELECT ((g - 1) % 200) + 1,
       DATE '2024-01-01' + ((g - 1) % 180),
       (g % 10) + 1,
       ((g % 50) + 1)::float8 / 10.0,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'a' || ((g % 5) + 1), 'k2', 'b' || ((g % 5) + 1), 'val', (g % 10) + 1)
       ))
FROM generate_series(1, 4000) g;

CREATE INDEX col_idx_plain ON facts_plain USING sift_col (ent_id, day, cat, score, doc)
  WITH (key_order = 'ent_id, day',
        paths = 'doc.items[]{k1 text, k2 text, val int4}');
CREATE INDEX by_day_plain ON facts_plain USING sift_preagg (ent_id, day, cat)
  INCLUDE (score)
  WITH (granularity = 'granule', refresh = 'manual', measures = 'count(*), sum(score)');
CREATE INDEX by_month_plain ON facts_plain USING sift_preagg (ent_id, day)
  INCLUDE (score)
  WITH (granularity = 'part', refresh = 'manual', measures = 'count(*), sum(score)');
CREATE INDEX scope_a_plain ON facts_plain USING sift_scope (ent_id, day)
  WITH (pairs = 'dims(scope_id, ent_id)', refresh = 'manual');

CREATE TABLE facts (LIKE facts_plain INCLUDING DEFAULTS INCLUDING CONSTRAINTS);
INSERT INTO facts SELECT * FROM facts_plain;

CREATE INDEX col_idx ON facts USING sift_col (ent_id, day, cat, score, doc)
  WITH (key_order = 'ent_id, day',
        paths = 'doc.items[]{k1 text, k2 text, val int4}');
CREATE INDEX by_day ON facts USING sift_preagg (ent_id, day, cat)
  INCLUDE (score)
  WITH (granularity = 'granule', refresh = 'manual', measures = 'count(*), sum(score)');
CREATE INDEX by_month ON facts USING sift_preagg (ent_id, day)
  INCLUDE (score)
  WITH (granularity = 'part', refresh = 'manual', measures = 'count(*), sum(score)');
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, day)
  WITH (pairs = 'dims(scope_id, ent_id)', refresh = 'manual');

CREATE INDEX pa_lk_1 ON facts USING sift_preagg (ent_id, day)
  WITH (granularity = 'granule', refresh = 'manual',
        unnest = 'doc.items', dims = 'out_k1, out_k2', measures = 'count(*), sum(val)',
        list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL');
CREATE INDEX pa_lk_2 ON facts USING sift_preagg (ent_id, day, cat)
  WITH (granularity = 'granule', refresh = 'manual',
        unnest = 'doc.items', dims = 'out_k1', measures = 'count(*), sum(val)',
        list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL');
CREATE INDEX pa_lk_3 ON facts USING sift_preagg (day, ent_id)
  WITH (granularity = 'granule', refresh = 'manual',
        unnest = 'doc.items', dims = 'out_k2', measures = 'count(*), sum(val)',
        list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL');
CREATE INDEX pa_un_1 ON facts USING sift_preagg (ent_id, day)
  WITH (granularity = 'granule', refresh = 'manual',
        unnest = 'doc.items', dims = 'k1', measures = 'count(*), sum(val)');

ANALYZE facts_plain, facts, ents, maps, dims;

-- Fresh backend #1: measure planning buffers on facts_plain (0 list_lookup/unnest siblings)
\c
SET client_min_messages = warning;
SET search_path = preagg_skip_ll, public;
EXPLAIN SELECT * FROM facts_plain WHERE ent_id = 1 \g /dev/null
DO $$
DECLARE
  j json;
  b bigint;
BEGIN
  EXECUTE $q$
    EXPLAIN (BUFFERS, FORMAT JSON)
    SELECT 'p1' AS period, cat, count(*), sum(score)
    FROM facts_plain
    WHERE ent_id = 1 AND day BETWEEN DATE '2024-01-01' AND DATE '2024-03-31'
    GROUP BY cat
    UNION ALL
    SELECT 'p2' AS period, cat, count(*), sum(score)
    FROM facts_plain
    WHERE ent_id = 1 AND day BETWEEN DATE '2024-04-01' AND DATE '2024-06-30'
    GROUP BY cat
  $q$ INTO j;
  b := COALESCE((j->0->'Planning'->>'Shared Hit Blocks')::bigint, 0)
     + COALESCE((j->0->'Planning'->>'Shared Read Blocks')::bigint, 0);
  INSERT INTO bench_metrics VALUES ('plain_0_lk', b);
END $$;

-- Fresh backend #2: measure planning buffers on facts (3 list_lookup + 1 unnest siblings)
\c
SET client_min_messages = warning;
SET search_path = preagg_skip_ll, public;
EXPLAIN SELECT * FROM facts WHERE ent_id = 1 \g /dev/null
DO $$
DECLARE
  j json;
  b_plain bigint;
  b_lk bigint;
  chk_bad int;
  diff_cnt int;
  ll_diff int;
BEGIN
  EXECUTE $q$
    EXPLAIN (BUFFERS, FORMAT JSON)
    SELECT 'p1' AS period, cat, count(*), sum(score)
    FROM facts
    WHERE ent_id = 1 AND day BETWEEN DATE '2024-01-01' AND DATE '2024-03-31'
    GROUP BY cat
    UNION ALL
    SELECT 'p2' AS period, cat, count(*), sum(score)
    FROM facts
    WHERE ent_id = 1 AND day BETWEEN DATE '2024-04-01' AND DATE '2024-06-30'
    GROUP BY cat
  $q$ INTO j;
  b_lk := COALESCE((j->0->'Planning'->>'Shared Hit Blocks')::bigint, 0)
        + COALESCE((j->0->'Planning'->>'Shared Read Blocks')::bigint, 0);
  SELECT blks INTO b_plain FROM bench_metrics WHERE label = 'plain_0_lk';

  IF b_lk - b_plain > 20 THEN
    RAISE EXCEPTION 'non-unnest planning read % shared blocks with list_lookup/unnest siblings vs % without (delta=%)',
      b_lk, b_plain, b_lk - b_plain;
  END IF;

  SELECT count(*) INTO chk_bad FROM sift.check('by_day', true);
  IF chk_bad > 0 THEN
    RAISE EXCEPTION 'sift.check(by_day, true) reported % problems', chk_bad;
  END IF;

  SET LOCAL sift.enable_agg = on;
  CREATE TEMP TABLE q_sift AS
  SELECT cat, count(*) AS c, round(sum(score)::numeric, 6) AS s
  FROM facts WHERE ent_id = 1 AND day BETWEEN DATE '2024-01-01' AND DATE '2024-03-31' GROUP BY cat;

  SET LOCAL sift.enable_agg = off;
  CREATE TEMP TABLE q_ref AS
  SELECT cat, count(*) AS c, round(sum(score)::numeric, 6) AS s
  FROM facts WHERE ent_id = 1 AND day BETWEEN DATE '2024-01-01' AND DATE '2024-03-31' GROUP BY cat;

  SELECT count(*) INTO diff_cnt FROM (
    (SELECT * FROM q_sift EXCEPT ALL SELECT * FROM q_ref)
    UNION ALL
    (SELECT * FROM q_ref EXCEPT ALL SELECT * FROM q_sift)
  ) d;
  IF diff_cnt <> 0 THEN
    RAISE EXCEPTION 'non-unnest parity failed: % differing rows', diff_cnt;
  END IF;

  -- Verify list_lookup unnest query still produces exact parity
  SET LOCAL sift.enable_agg = on;
  CREATE TEMP TABLE ll_sift AS
  SELECT m.out_k1, m.out_k2, count(*) AS c, sum((e->>'val')::int) AS s
  FROM facts f
  JOIN ents en ON en.id = f.ent_id
  CROSS JOIN LATERAL jsonb_array_elements(f.doc -> 'items') AS e
  JOIN maps m ON m.kind = en.kind AND m.k1 = e->>'k1' AND m.k2 = e->>'k2' AND m.out_k1 IS NOT NULL
  WHERE f.ent_id = 1 AND f.day BETWEEN DATE '2024-01-01' AND DATE '2024-03-31'
  GROUP BY m.out_k1, m.out_k2;

  SET LOCAL sift.enable_agg = off;
  CREATE TEMP TABLE ll_ref AS
  SELECT m.out_k1, m.out_k2, count(*) AS c, sum((e->>'val')::int) AS s
  FROM facts f
  JOIN ents en ON en.id = f.ent_id
  CROSS JOIN LATERAL jsonb_array_elements(f.doc -> 'items') AS e
  JOIN maps m ON m.kind = en.kind AND m.k1 = e->>'k1' AND m.k2 = e->>'k2' AND m.out_k1 IS NOT NULL
  WHERE f.ent_id = 1 AND f.day BETWEEN DATE '2024-01-01' AND DATE '2024-03-31'
  GROUP BY m.out_k1, m.out_k2;

  SELECT count(*) INTO ll_diff FROM (
    (SELECT * FROM ll_sift EXCEPT ALL SELECT * FROM ll_ref)
    UNION ALL
    (SELECT * FROM ll_ref EXCEPT ALL SELECT * FROM ll_sift)
  ) d;
  IF ll_diff <> 0 THEN
    RAISE EXCEPTION 'list_lookup unnest parity failed: % differing rows', ll_diff;
  END IF;
END $$;

DROP SCHEMA preagg_skip_ll CASCADE;
DROP EXTENSION pg_sift;

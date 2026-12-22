-- Unnest pull-scan pruning (src/col/f2/pull_prune.c):
-- 1. SEC_SKIP_INDEX (bloom and exact-set) and fact-column SEC_DICTS prune granules on LATERAL jsonb_each scans.
-- 2. col_delta patches on bloom/exact-set/dict/Z_ALL columns are never falsely pruned.
-- 3. sift_f2_pull_prune_rows() skips Z_ALL-proven predicates and loads remaining predicate chunks lazily by ascending length.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;

-- Part 1: Bloom, exact-set, fact-column dictionary pruning + col_delta safety
CREATE TABLE pp_skip_f (
  id   bigint PRIMARY KEY,
  dt   date NOT NULL,
  c1   int NOT NULL,
  code int NOT NULL,
  tag  text NOT NULL,
  pad  text NOT NULL,
  doc  jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO pp_skip_f (id, dt, c1, code, tag, pad, doc)
SELECT g,
       DATE '2025-01-01' + ((g - 1) / 300),
       CASE
         WHEN g % 4000 = 1 THEN 1
         WHEN g % 4000 = 2 THEN 100000
         WHEN g = 50 THEN 55555
         ELSE (g % 200) + 100
       END,
       CASE
         WHEN g % 4000 = 1 THEN 10
         WHEN g % 4000 = 2 THEN 9000
         WHEN g = 50 THEN 7777
         ELSE ((g % 4) + 1) * 500 + ((g / 4096) % 25)
       END,
       CASE WHEN g = 50 THEN 'rare_hit' ELSE 't_' || (g % 20)::text END,
       md5(g::text) || md5((g * 3)::text),
       jsonb_build_object('m', jsonb_build_object('k1', (g % 5) + 1, 'k2', (g % 7) + 1))
FROM generate_series(1, 100000) g; -- spans multiple granules so pull-prune skip ratios are measurable

CREATE INDEX pp_skip_idx ON pp_skip_f USING sift_col (dt, code, c1, tag, pad, doc)
  WITH (key_order = 'dt', paths = 'doc.m.* float8', skip_index = 'c1:bloom, tag:bloom');
VACUUM ANALYZE pp_skip_f;

CREATE FUNCTION _pp_check_prune(label text, q text, want_bloom bool, want_skip bool, want_dict bool)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  j jsonb;
  gr jsonb;
  sc int; bl int; sk int; di int;
  ok bool;
BEGIN
  SET LOCAL enable_bitmapscan = off;
  SET LOCAL enable_indexscan = off;
  SET LOCAL enable_seqscan = off;
  SET LOCAL sift.enable_scan = off;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
  gr := j->0->'Plan'->'Sift'->'Granules';
  sc := COALESCE((gr->>'Scanned')::int, 0);
  bl := COALESCE((gr->>'Pruned By Bloom Filter')::int, 0);
  sk := COALESCE((gr->>'Pruned By Skip Index')::int, 0);
  di := COALESCE((gr->>'Pruned By Dictionary')::int, 0);
  ok := sc <= 2
    AND (NOT want_bloom OR bl > 0)
    AND (NOT want_skip  OR sk > 0)
    AND (NOT want_dict  OR di > 0);
  RETURN label || ': ' || CASE WHEN ok THEN 'ok' ELSE format('FAILED (scanned=%s bloom=%s skip=%s dict=%s)', sc, bl, sk, di) END;
END $$;

CREATE FUNCTION _pp_parity(label text, q text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  r_sift text;
  r_pg   text;
BEGIN
  EXECUTE format('SELECT coalesce(string_agg(t::text, '';'' ORDER BY t::text), '''') FROM (%s) t', q) INTO r_sift;
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  EXECUTE format('SELECT coalesce(string_agg(t::text, '';'' ORDER BY t::text), '''') FROM (%s) t', q) INTO r_pg;
  RETURN label || ': ' || CASE WHEN r_sift = r_pg THEN 'ok' ELSE format('FAILED (sift=%s pg=%s)', r_sift, r_pg) END;
END $$;

SELECT _pp_check_prune('bloom_prune',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_skip_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.c1 = 55555 GROUP BY e.key$$,
  true, false, false);
SELECT _pp_parity('bloom_parity',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_skip_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.c1 = 55555 GROUP BY e.key$$);

SELECT _pp_check_prune('exact_set_prune',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_skip_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.code = 7777 GROUP BY e.key$$,
  false, true, false);
SELECT _pp_parity('exact_set_parity',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_skip_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.code = 7777 GROUP BY e.key$$);

SELECT _pp_check_prune('fact_dict_and_bitset_prune',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_skip_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.tag = 'rare_hit' GROUP BY e.key$$,
  false, true, true);
SELECT _pp_parity('fact_dict_parity',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_skip_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.tag = 'rare_hit' GROUP BY e.key$$);
SELECT _pp_check_prune('fact_dict_all_parts_prune',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_skip_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.tag = 'never_present' GROUP BY e.key$$,
  false, false, true);

-- col_delta safety: update a row in a previously-pruned granule/part without VACUUM
UPDATE pp_skip_f SET c1 = 55555, code = 7777, tag = 'rare_hit' WHERE id = 95000;
UPDATE pp_skip_f SET tag = 'delta_only_tag' WHERE id = 95001;

SELECT _pp_parity('delta_bloom_parity',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_skip_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.c1 = 55555 GROUP BY e.key$$);
SELECT _pp_parity('delta_exact_parity',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_skip_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.code = 7777 GROUP BY e.key$$);
SELECT _pp_parity('delta_dict_existing_parity',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_skip_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.tag = 'rare_hit' GROUP BY e.key$$);
SELECT _pp_parity('delta_dict_new_parity',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_skip_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.tag = 'delta_only_tag' GROUP BY e.key$$);

-- Part 2: Lazy predicate chunk loading & Z_ALL skipping in sift_f2_pull_prune_rows() + col_delta safety
CREATE TABLE pp_lazy_f (
  id     bigint PRIMARY KEY,
  ent_id int NOT NULL,
  dt     date NOT NULL,
  flag   timestamptz,
  v1     text NOT NULL,
  doc    jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO pp_lazy_f (id, ent_id, dt, flag, v1, doc)
SELECT g,
       (g % 20) + 1,
       CASE WHEN ((g / 20) % 365) = 165 THEN DATE '2025-06-16' ELSE DATE '2025-01-01' + ((g / 20) % 365) END,
       NULL::timestamptz,
       md5(g::text) || md5((g * 3)::text) || md5((g * 7)::text) || md5((g * 11)::text) ||
       md5((g * 13)::text) || md5((g * 17)::text) || md5((g * 19)::text) || md5((g * 23)::text),
       jsonb_build_object('m', jsonb_build_object('k1', (g % 5) + 1, 'k2', (g % 7) + 1))
FROM generate_series(1, 40000) g;

CREATE INDEX pp_lazy_idx ON pp_lazy_f USING sift_col (ent_id, dt, flag, v1, doc)
  WITH (key_order = 'ent_id, dt', paths = 'doc.m.* float8');
VACUUM ANALYZE pp_lazy_f;

SELECT _pp_parity('lazy_wide_parity',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_lazy_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.ent_id <= 10 AND f.dt = DATE '2025-06-15' AND f.flag IS NULL AND f.v1 <> 'zzz' GROUP BY e.key$$);

DO $$
DECLARE
  j_base jsonb;
  j_wide jsonb;
  base_hits bigint;
  wide_hits bigint;
BEGIN
  PERFORM e.key, count(*), avg(e.value::float8)
  FROM pp_lazy_f f, LATERAL jsonb_each(f.doc->'m') e
  WHERE f.ent_id <= 10 AND f.dt = DATE '2025-06-15' AND f.flag IS NULL AND f.v1 <> 'zzz'
  GROUP BY e.key;

  EXECUTE $q$
    EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
    SELECT e.key, count(*), avg(e.value::float8)
    FROM pp_lazy_f f, LATERAL jsonb_each(f.doc->'m') e
    WHERE f.ent_id <= 10 AND f.dt = DATE '2025-06-15' AND f.flag IS NULL
    GROUP BY e.key
  $q$ INTO j_base;

  EXECUTE $q$
    EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
    SELECT e.key, count(*), avg(e.value::float8)
    FROM pp_lazy_f f, LATERAL jsonb_each(f.doc->'m') e
    WHERE f.ent_id <= 10 AND f.dt = DATE '2025-06-15' AND f.flag IS NULL AND f.v1 <> 'zzz'
    GROUP BY e.key
  $q$ INTO j_wide;

  base_hits := (j_base->0->'Plan'->>'Shared Hit Blocks')::bigint;
  wide_hits := (j_wide->0->'Plan'->>'Shared Hit Blocks')::bigint;
  IF wide_hits > base_hits * 2 THEN
    RAISE EXCEPTION 'lazy_wide_io FAILED: wide_hits=% base_hits=%', wide_hits, base_hits;
  END IF;
END $$;

-- col_delta safety for Z_ALL: patching flag to non-NULL must not be ignored by Z_ALL skip
UPDATE pp_lazy_f SET flag = TIMESTAMPTZ '2025-06-16 00:00:00+00' WHERE ent_id = 1 AND dt = DATE '2025-01-01';
SELECT _pp_parity('delta_zall_parity',
  $$SELECT e.key, count(*), avg(e.value::float8) FROM pp_lazy_f f, LATERAL jsonb_each(f.doc->'m') e WHERE f.ent_id = 1 AND f.dt = DATE '2025-01-01' AND f.flag IS NULL GROUP BY e.key$$);

DROP FUNCTION _pp_check_prune(text, text, bool, bool, bool);
DROP FUNCTION _pp_parity(text, text);
DROP TABLE pp_skip_f, pp_lazy_f;

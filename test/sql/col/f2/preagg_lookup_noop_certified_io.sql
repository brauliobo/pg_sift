\set ECHO none
-- A certified list_lookup preaggregate validates its certified lookup stamps once at ledger level
-- so NO-OP refreshes stay O(1) via checked_epochs(), tiny base inserts skip unchanged sources,
-- and entity/mapping table edits still invalidate and refresh accurately.
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=512';
SET client_min_messages = warning;

CREATE SCHEMA lookup_noop_io;
SET search_path = lookup_noop_io, public;

CREATE TABLE ents (id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE maps (id serial PRIMARY KEY, kind text NOT NULL, k1 text NOT NULL, k2 text NOT NULL, out_k1 text, out_k2 text) WITH (autovacuum_enabled = false);
CREATE TABLE facts (
  id bigserial PRIMARY KEY,
  ent_id int NOT NULL,
  day date NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ents SELECT g, 'k1' FROM generate_series(1, 200) g;
INSERT INTO maps (kind, k1, k2, out_k1, out_k2)
SELECT 'k' || k, 'a' || i, 'b' || j, 'k' || k || '_oa' || i, 'ob' || j
FROM generate_series(1, 5) k, generate_series(1, 5) i, generate_series(1, 5) j;

-- 8,192 rows = 16 granules at f2_granule_rows=512; ent_id monotonic so each granule owns distinct ent_ids
INSERT INTO facts (ent_id, day, doc)
SELECT ((g - 1) / 41) + 1,
       DATE '2024-01-01' + ((g - 1) % 30),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'a' || ((g % 5) + 1), 'k2', 'b' || ((g % 5) + 1), 'val', (g % 10) + 1)
       ))
FROM generate_series(1, 8192) g;

CREATE INDEX ents_col ON ents USING sift_col (id, kind);
CREATE INDEX maps_col ON maps USING sift_col (id, kind, k1, k2, out_k1, out_k2);
CREATE INDEX col_idx ON facts USING sift_col (ent_id, day, doc)
  WITH (key_order = 'ent_id, day',
        paths = 'doc.items[]{k1 text, k2 text, val int4}');
CREATE INDEX by_day ON facts USING sift_preagg (ent_id, day)
  WITH (granularity = 'granule', refresh = 'manual',
        unnest = 'doc.items',
        dims = 'out_k1, out_k2',
        measures = 'count(*), sum(val)',
        list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL');

CREATE FUNCTION pg_temp.phase_visits(p text, r text) RETURNS bigint LANGUAGE sql AS $$
  SELECT COALESCE((SELECT backend_visits FROM sift._test_phases()
                   WHERE phase_id = p AND resource_id = r), 0)
$$;

CREATE FUNCTION pg_temp.noop_measure(OUT blks bigint, OUT src_checks bigint, OUT lookup_checks bigint) LANGUAGE plpgsql AS $$
DECLARE
  j json;
  s0 bigint;
  l0 bigint;
BEGIN
  s0 := pg_temp.phase_visits('col.derived.stream', 'derived_source_current.visits');
  l0 := pg_temp.phase_visits('col.derived.inputs', 'source_current.visits');
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT sift.maintain(''by_day'')' INTO j;
  blks := COALESCE((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
        + COALESCE((j->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
  src_checks := pg_temp.phase_visits('col.derived.stream', 'derived_source_current.visits') - s0;
  lookup_checks := pg_temp.phase_visits('col.derived.inputs', 'source_current.visits') - l0;
END $$;

CREATE FUNCTION pg_temp.parity_ok() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
  chk_bad int;
  diff_cnt int;
BEGIN
  SELECT count(*) INTO chk_bad FROM sift.check('by_day', true);
  IF chk_bad > 0 THEN
    RETURN false;
  END IF;
  DROP TABLE IF EXISTS pg_temp.q_sift, pg_temp.q_ref;
  SET LOCAL sift.enable_agg = on;
  CREATE TEMP TABLE q_sift AS
  SELECT m.out_k1, count(*) AS c, sum((it->>'val')::int) AS s
  FROM facts f
  JOIN ents e ON e.id = f.ent_id
  CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
  JOIN maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2'
  WHERE f.ent_id BETWEEN 1 AND 200 AND m.out_k1 IS NOT NULL
  GROUP BY m.out_k1;

  SET LOCAL sift.enable_agg = off;
  CREATE TEMP TABLE q_ref AS
  SELECT m.out_k1, count(*) AS c, sum((it->>'val')::int) AS s
  FROM facts f
  JOIN ents e ON e.id = f.ent_id
  CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
  JOIN maps m ON m.kind = e.kind AND m.k1 = it->>'k1' AND m.k2 = it->>'k2'
  WHERE f.ent_id BETWEEN 1 AND 200 AND m.out_k1 IS NOT NULL
  GROUP BY m.out_k1;

  SELECT count(*) INTO diff_cnt FROM (
    (SELECT * FROM q_sift EXCEPT ALL SELECT * FROM q_ref)
    UNION ALL
    (SELECT * FROM q_ref EXCEPT ALL SELECT * FROM q_sift)
  ) d;
  RETURN diff_cnt = 0;
END $$;

-- Slice into 2 payloads (non-empty ents journal baseline)
UPDATE ents SET kind = 'k2' WHERE id = 2;
SELECT sift.maintain('by_day') \g /dev/null
SELECT sift.maintain('by_day') \g /dev/null
CREATE TEMP TABLE metrics (label text PRIMARY KEY, blks bigint NOT NULL);
DO $$
DECLARE r record;
BEGIN
  SELECT * INTO r FROM pg_temp.noop_measure();
  INSERT INTO metrics VALUES ('noop_2_payloads', r.blks);
  IF r.src_checks <> 0 OR r.lookup_checks <> 0 THEN
    RAISE EXCEPTION 'expected 0 source/lookup checks on 2-payload NO-OP, got % / %', r.src_checks, r.lookup_checks;
  END IF;
END $$;

-- Slice into 16 distinct payloads (one committed update + maintain per granule)
UPDATE ents SET kind = 'k3' WHERE id = 14;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k4' WHERE id = 26;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k5' WHERE id = 38;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k2' WHERE id = 50;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k3' WHERE id = 62;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k4' WHERE id = 74;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k5' WHERE id = 86;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k2' WHERE id = 98;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k3' WHERE id = 110;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k4' WHERE id = 122;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k5' WHERE id = 134;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k2' WHERE id = 146;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k3' WHERE id = 158;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k4' WHERE id = 170;
SELECT sift.maintain('by_day') \g /dev/null
UPDATE ents SET kind = 'k5' WHERE id = 182;
SELECT sift.maintain('by_day') \g /dev/null

SELECT sift.maintain('by_day') \g /dev/null
SELECT sift.maintain('by_day') \g /dev/null

-- Verify 16-payload NO-OP is strictly O(1) with 0 per-payload checks
SELECT 'noop_16_ok',
       r.src_checks = 0,
       r.lookup_checks = 0,
       r.blks - (SELECT blks FROM metrics WHERE label = 'noop_2_payloads') <= 4
FROM pg_temp.noop_measure() r;
SELECT 'parity_after_slices', pg_temp.parity_ok();

-- Tiny base insert: unchanged base part is skipped via unchanged_sources()
INSERT INTO facts (ent_id, day, doc)
VALUES (1, DATE '2024-02-01', jsonb_build_object('items', jsonb_build_array(
  jsonb_build_object('k1', 'a1', 'k2', 'b1', 'val', 7)
)));
SELECT sift.maintain('col_idx') \g /dev/null
DO $$
DECLARE
  l0 bigint := pg_temp.phase_visits('col.derived.inputs', 'source_current.visits');
  dl bigint;
BEGIN
  PERFORM sift.maintain('by_day');
  dl := pg_temp.phase_visits('col.derived.inputs', 'source_current.visits') - l0;
  IF dl > 1 THEN
    RAISE EXCEPTION 'tiny insert opened too many lookup payloads: %', dl;
  END IF;
END $$;
SELECT 'parity_after_tiny_insert', pg_temp.parity_ok();

-- Entity edit and mapping edit must both invalidate certified lookup and refresh accurately
UPDATE ents SET kind = 'k5' WHERE id = 1;
SELECT sift.maintain('by_day') \g /dev/null
SELECT 'parity_after_ent_edit', pg_temp.parity_ok();

UPDATE maps SET out_k1 = 'k5_oa1_v2' WHERE kind = 'k5' AND k1 = 'a1' AND k2 = 'b1';
SELECT sift.maintain('by_day') \g /dev/null
SELECT 'parity_after_map_edit', pg_temp.parity_ok();

DROP SCHEMA lookup_noop_io CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;

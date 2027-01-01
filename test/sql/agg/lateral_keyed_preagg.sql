SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET seq_page_cost = 100;
SET jit = off;
CREATE TABLE a2_entities (id int PRIMARY KEY, kind text);
INSERT INTO a2_entities VALUES (1, 'a'), (2, 'b'), (3, NULL);
CREATE TABLE a2_facts (id int PRIMARY KEY, entity_id int, day date, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO a2_facts
SELECT i, 1 + (i / 11 % 3), date '2025-01-01' + (i / 401 % 88),
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('cat', 'c' || i % 15, 'sub', 's' || i % 7, 'score', i % 9),
           jsonb_build_object('cat', 'missing', 'sub', 's1', 'score', 2),
           jsonb_build_object('cat', 'c1', 'sub', NULL, 'score', 3),
           jsonb_build_object('cat', NULL, 'sub', 's1', 'score', 4),
           jsonb_build_object('cat', 'unscored', 'sub', 's1', 'score', NULL)))
FROM generate_series(1, 26000) i;
INSERT INTO a2_facts VALUES (0, 1, '2025-01-01', NULL);
CREATE TABLE a2_map (kind text, cat text, sub text, priority int NOT NULL, mapped text, tenant_ids int[]);
INSERT INTO a2_map
SELECT k, 'c' || c, 's' || s, p, CASE WHEN p = 3 THEN NULL ELSE k || c || '_' || s || '_' || p END,
       CASE WHEN p = 0 THEN ARRAY[1] ELSE NULL END
FROM unnest(ARRAY['a', 'b']) k, generate_series(0, 14) c, generate_series(0, 6) s, generate_series(0, 3) p
WHERE (c + s) % 3 <> 0;
INSERT INTO a2_map
SELECT 'z', 'c' || i, 'pad', 1, 'padding', NULL FROM generate_series(1, 50000) i;
CREATE UNIQUE INDEX a2_map_probe ON a2_map (kind, cat, sub, priority);
VACUUM (FREEZE, ANALYZE) a2_entities, a2_facts, a2_map;
CREATE INDEX a2_fact_cube ON a2_facts USING sift_col (id, entity_id, day, doc)
WITH (key_order = 'entity_id, day',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
      buckets = 'doc.items[].score: [3.0, 6.0]');

CREATE FUNCTION pg_temp.check_keyed_cube(lo date, hi date, ordered boolean DEFAULT true, two_level boolean DEFAULT false, trailing_qual text DEFAULT '',
    stored_only boolean DEFAULT false)
RETURNS TABLE (parity boolean, from_cube boolean, scanned boolean, ordered_probes boolean, fused boolean) LANGUAGE plpgsql AS $$
DECLARE
  q text := format($q$
    SELECT m.mapped, count(*) AS n
    FROM a2_facts f JOIN a2_entities d ON d.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
      SELECT mapped FROM a2_map
      WHERE sub = e.sub AND kind = d.kind AND cat = e.cat AND mapped IS NOT NULL
        AND coalesce(tenant_ids, '{}') = '{}' AND NOT jsonb_exists(f.doc, 'mapped')
      %s LIMIT 1
    ) m ON true
    WHERE f.day >= %L::date AND f.day < %L::date AND e.score IS NOT NULL %s
    GROUP BY m.mapped
  $q$, CASE WHEN ordered THEN 'ORDER BY priority' ELSE '' END, lo, hi, trailing_qual);
  result_sql text;
  hits_before bigint;
  accelerated jsonb;
  reference jsonb;
  plan jsonb;
  keys jsonb;
  probes int;
BEGIN
  IF two_level THEN
    q := 'SELECT mapped, sum(n), count(DISTINCT id) FROM (' ||
         replace(replace(q, 'SELECT m.mapped,', 'SELECT f.id, m.mapped,'), 'GROUP BY m.mapped', 'GROUP BY f.id, m.mapped') ||
         ') per_fact GROUP BY mapped';
  END IF;
  result_sql := 'SELECT jsonb_object_agg(coalesce(mapped, ''missing''), to_jsonb(r)) FROM (' || q || ') r';
  SET LOCAL sift.enable_agg = on;
  SELECT value INTO hits_before FROM sift.stats(local => true) WHERE name = 'units_preagg';
  EXECUTE result_sql INTO accelerated;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  SELECT n -> 'Plans' -> 0, (n #>> '{Plans,1,Actual Loops}')::int
  INTO keys, probes
  FROM jsonb_path_query(plan, 'strict $.** ? (@."Node Type" == "Nested Loop")') n
  WHERE n #>> '{Plans,0,Custom Plan Provider}' = 'Sift Aggregate'
    AND n #>> '{Plans,1,Plans,0,Index Name}' = 'a2_map_probe';

  SET LOCAL sift.enable_agg = off;
  EXECUTE result_sql INTO reference;
  parity := accelerated = reference AND reference ? 'missing' AND reference ? 'b1_0_1';
  fused := plan #>> '{0,Plan,Custom Plan Provider}' = 'Sift Two-Level Aggregate';
  from_cube := CASE WHEN two_level THEN (SELECT value > hits_before FROM sift.stats(local => true) WHERE name = 'units_preagg') ELSE coalesce((keys #>> '{Sift,Granules,Answered From Stored Aggregates}')::int > 0, false) END;
  scanned := (keys #>> '{Sift,Granules,Scanned}')::int > 0;
  ordered_probes := coalesce((keys ->> 'Group Sort Key Count')::int = 3
    AND (keys ->> 'Actual Rows')::numeric = probes AND probes > 100, false);
  IF stored_only AND scanned THEN
    RAISE WARNING 'scanned rows, snapshot %, misses %, keys %', pg_current_snapshot(),
      (SELECT jsonb_agg(to_jsonb(x)) FROM sift.col_rollup_misses() x), keys;
  END IF;
  RETURN NEXT;
END $$;

\pset format unaligned
-- The whole month needs no raw key scan. Tied mapping rows are also tested with the index's native first row.
SELECT 'whole month' AS scenario, * FROM pg_temp.check_keyed_cube('2025-01-01', '2025-02-01', stored_only => true);
SELECT 'two-level' AS scenario, parity, from_cube, fused FROM pg_temp.check_keyed_cube('2025-01-01', '2025-02-01', true, true);
SELECT 'native first row' AS scenario, * FROM pg_temp.check_keyed_cube('2025-01-01', '2025-02-01', false, stored_only => true);
SELECT 'partial month' AS scenario, * FROM pg_temp.check_keyed_cube('2025-01-12', '2025-02-01');
SELECT 'trailing raising qual' AS scenario, parity, from_cube, scanned
FROM pg_temp.check_keyed_cube('2025-01-01', '2025-02-01', true, false, 'AND 1 / (f.id + 1) >= 0');

-- An update introduces a new probe key and prevents using the old cube for its granule.
INSERT INTO a2_map VALUES ('b', 'new', 's1', 1, 'updated', NULL);
UPDATE a2_facts SET doc = '{"items":[{"cat":"new","sub":"s1","score":1}]}' WHERE id = 12;
SELECT 'dirty granule' AS scenario, * FROM pg_temp.check_keyed_cube('2025-01-01', '2025-02-01');

-- A mixed granule must check each row. JSON null and false both fail the lookup gate.
UPDATE a2_facts
SET doc = doc || CASE WHEN id % 2 = 0 THEN '{"mapped": null}'::jsonb ELSE '{"mapped": false}'::jsonb END
WHERE entity_id = 1 AND id % 5 < 2;
VACUUM (FREEZE, ANALYZE) a2_facts;
REINDEX INDEX a2_fact_cube;
SELECT 'mixed key presence' AS scenario, * FROM pg_temp.check_keyed_cube('2025-01-01', '2025-02-01');

CREATE TABLE a2_group_members (entity_id int NOT NULL, group_id int NOT NULL, deleted_at timestamp);
CREATE UNIQUE INDEX a2_group_active ON a2_group_members (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO a2_group_members VALUES (1, 10, NULL), (2, 10, NULL), (3, 10, '2025-01-01');
ALTER TABLE a2_facts ADD COLUMN deleted_at timestamp;
DROP INDEX a2_fact_cube;
VACUUM (FREEZE, ANALYZE) a2_group_members, a2_facts;
CREATE INDEX a2_fact_cube ON a2_facts USING sift_col (id, entity_id, day, deleted_at, doc)
WITH (key_order = 'entity_id, day',
      paths = 'doc.mapped astext, doc.blocked astext, doc.items[]{cat astext, sub astext, score float8}',
      buckets = 'doc.items[].score: [3.0, 6.0]',
      track_changes = 'ctid',
      scope = 'group_id: entity_id -> a2_group_members(entity_id, group_id) using a2_group_active');

DROP INDEX a2_map_probe;
DELETE FROM a2_map WHERE priority > 1;
CREATE UNIQUE INDEX a2_map_probe ON a2_map (coalesce(tenant_ids, '{}'::int[]), kind, cat, sub);
VACUUM (FREEZE, ANALYZE) a2_map;

CREATE FUNCTION pg_temp.check_scoped_keys(bound_key text, changed boolean DEFAULT false, blocked boolean DEFAULT false)
RETURNS TABLE (parity boolean, from_cube boolean, scanned boolean, ordered_probes boolean) LANGUAGE plpgsql AS $$
DECLARE
  q text := format($q$
    WITH periods(period, span) AS (
      VALUES ('early', daterange('2025-01-12', '2025-01-31', '[]')),
             ('late', daterange('2025-02-05', '2025-03-15', '[]'))
    )
    SELECT p.period, m.mapped, count(*) AS n
    FROM a2_facts f JOIN a2_entities d ON d.id = f.entity_id
    JOIN periods p ON f.day <@ p.span
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) e(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
      SELECT mapped FROM a2_map
      WHERE %s AND sub = e.sub AND kind = d.kind AND cat = e.cat
        AND NOT jsonb_exists(f.doc, 'mapped') %s
      LIMIT 1
    ) m ON true
    WHERE f.deleted_at IS NULL
      AND ((f.day >= DATE '2025-01-12' AND f.day <= DATE '2025-01-31')
        OR (f.day >= DATE '2025-02-05' AND f.day <= DATE '2025-03-15'))
      AND f.entity_id IN (SELECT entity_id FROM a2_group_members WHERE group_id IN (10) AND deleted_at IS NULL)
      AND e.score IS NOT NULL
    GROUP BY p.period, m.mapped
  $q$, bound_key, CASE WHEN blocked THEN 'AND NOT jsonb_exists(f.doc, ''blocked'')' ELSE '' END);
  result_sql text := 'SELECT jsonb_agg(to_jsonb(r) ORDER BY period, mapped) FROM (' || q || ') r';
  accelerated jsonb;
  reference jsonb;
  plan jsonb;
  keys jsonb;
  probes int;
BEGIN
  SET LOCAL sift.enable_agg = on;
  EXECUTE result_sql INTO accelerated;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  SELECT n -> 'Plans' -> 0, (n #>> '{Plans,1,Actual Loops}')::int INTO keys, probes
  FROM jsonb_path_query(plan, 'strict $.** ? (@."Node Type" == "Nested Loop")') n
  WHERE n #>> '{Plans,0,Custom Plan Provider}' = 'Sift Aggregate'
    AND n #>> '{Plans,1,Plans,0,Index Name}' = 'a2_map_probe';
  SET LOCAL sift.enable_agg = off;
  EXECUTE result_sql INTO reference;
  parity := accelerated = reference AND jsonb_array_length(reference) > 100
    AND (NOT changed OR '[{"period":"late","mapped":"overlay","n":1}]'::jsonb <@ reference)
    AND (NOT changed OR blocked <> ('[{"period":"late","mapped":"changed","n":1}]'::jsonb <@ reference));
  from_cube := coalesce((keys #>> '{Sift,Granules,Answered From Stored Aggregates}')::int > 0
    AND keys ->> 'Scope Route' = 'a2_fact_cube (group_id)', false);
  scanned := coalesce((keys #>> '{Sift,Granules,Scanned}')::int > 0, false);
  ordered_probes := coalesce((keys ->> 'Group Sort Key Count')::int = 3
    AND (keys ->> 'Actual Rows')::numeric = probes AND probes > 100, false);
  RETURN NEXT;
END $$;

SELECT 'scoped expression key' AS scenario, *
FROM pg_temp.check_scoped_keys($$coalesce(tenant_ids, '{}'::int[]) = '{}'::int[]$$);

-- Both an updated row and a fresh row introduce keys that the stored cube does not contain.
INSERT INTO a2_map VALUES ('b', 'changed', 's1', 1, 'changed', NULL), ('b', 'overlay', 's1', 1, 'overlay', NULL);
UPDATE a2_facts SET doc = '{"blocked":true,"items":[{"cat":"changed","sub":"s1","score":1}]}' WHERE id = 15026;
INSERT INTO a2_facts (id, entity_id, day, doc)
VALUES (26001, 2, '2025-02-11', '{"items":[{"cat":"overlay","sub":"s1","score":1}]}');
SELECT 'scoped dirty and overlay' AS scenario, *
FROM pg_temp.check_scoped_keys($$coalesce(tenant_ids, '{}'::int[]) = '{}'::int[]$$, true);

SELECT 'scoped two absence checks' AS scenario, *
FROM pg_temp.check_scoped_keys($$coalesce(tenant_ids, '{}'::int[]) = '{}'::int[]$$, true, true);

DROP INDEX a2_map_probe;
ALTER TABLE a2_map ADD COLUMN tenant_id int GENERATED ALWAYS AS (coalesce(tenant_ids[1], 0)) STORED;
CREATE UNIQUE INDEX a2_map_probe ON a2_map (tenant_id, kind, cat, sub);
VACUUM (FREEZE, ANALYZE) a2_map;
SELECT 'scoped plain key' AS scenario, * FROM pg_temp.check_scoped_keys('tenant_id = 0');

DROP TABLE a2_facts, a2_map, a2_entities, a2_group_members;
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET sift.async_maintenance;
RESET sift.enable_agg;
RESET seq_page_cost;
RESET jit;

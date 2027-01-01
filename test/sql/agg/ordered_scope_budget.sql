SET client_min_messages = warning;
\pset format unaligned
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.test_create_format1 = off;
CREATE TABLE ranks (k int, g int, v text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO ranks SELECT i, i % 16, i::text FROM generate_series(1, 6000) i;
VACUUM ranks;
CREATE INDEX ranks_by_group ON ranks USING sift_proj (g, k);
VACUUM ANALYZE ranks;
SET work_mem = '64kB';
CREATE FUNCTION pg_temp.check_order(q text) RETURNS TABLE(bounded bool, agrees bool)
LANGUAGE plpgsql AS $$
DECLARE p json; a text[]; b text[];
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) ' || q INTO p;
  bounded := p::text LIKE '%Base relation with bounded sort%';
  EXECUTE 'SELECT array_agg(t::text) FROM (' || q || ') t' INTO a;
  EXECUTE 'SELECT array_agg(t::text) FROM (' || replace(q, 'ORDER BY k', 'ORDER BY k + 0') || ') t' INTO b;
  agrees := a = b;
  RETURN NEXT;
END $$;
SELECT * FROM pg_temp.check_order('SELECT k FROM ranks WHERE g IN (1,2,3,4,5,6,7,8) ORDER BY k LIMIT 10');
SELECT backend_visits = 0 AS no_cursors FROM sift._test_phases()
WHERE phase_id = 'agg.projection.merge' AND resource_id = 'open_stream.visits';
DROP INDEX ranks_by_group;
CREATE INDEX ranks_by_key ON ranks USING sift_proj (k) INCLUDE (v);
SET work_mem = '2MB';
DO $$ BEGIN PERFORM sift._test_mem_highwater(true); END $$;
INSERT INTO ranks SELECT -i, 1, repeat('x', 24576) FROM generate_series(1, 120) i;
SELECT * FROM pg_temp.check_order('SELECT k,v FROM ranks ORDER BY k LIMIT 120');
SELECT checks > 2 AND peak <= budget AS checked_growth FROM sift._test_mem_highwater(false) WHERE scope = 'proj_sort_rest';
DROP TABLE ranks;
RESET work_mem;
CREATE TABLE members (group_id int NOT NULL, entity_id int NOT NULL, deleted_at timestamp);
CREATE UNIQUE INDEX active_members ON members (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE INDEX member_changes ON members USING sift_col (entity_id, group_id)
  WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO members SELECT 1, i FROM generate_series(1, 3) i;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, category int NOT NULL, doc jsonb, deleted_at timestamp);
INSERT INTO facts SELECT i, 1 + i % 3, date '2022-01-01' + (i * 7) % 1461, i % 2, '{"items":[{"score":5}]}'
FROM generate_series(1, 12000) i;
VACUUM (FREEZE, ANALYZE) members, facts;
CREATE INDEX facts_summary ON facts USING sift_col (entity_id, event_date, category, id, doc, deleted_at)
WITH (key_order = 'entity_id, event_date', paths = 'doc.items[]{score float8}',
      buckets = 'category: [1, 2]; doc.items[].score: [6.0, 8.0]', track_changes = 'ctid',
      scope = 'group_id: entity_id -> members(entity_id, group_id) using active_members max_multiplicity(3)');
SET work_mem = '64kB';
DO $$
DECLARE
  template text := $q$
    SELECT period, mo%1$s, count(DISTINCT entity_id), sum(score) FROM (
      SELECT f.id, f.entity_id, p.period%1$s, date_trunc('month', f.event_date)::date AS mo, avg(it.score) AS score
      FROM facts f JOIN (VALUES (1, date '2022-01-01', date '2024-12-31'),
                               (2, date '2023-01-01', date '2025-12-31'),
                               (3, date '2026-01-01', date '2026-12-31')) p(period, lo, hi)
        ON f.event_date BETWEEN p.lo AND p.hi
      CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(score float8)
      WHERE f.deleted_at IS NULL AND it.score IS NOT NULL AND f.entity_id IN
        (SELECT entity_id FROM members WHERE deleted_at IS NULL AND group_id = 1)
      GROUP BY f.id, f.entity_id, p.period%1$s, date_trunc('month', f.event_date)::date
    ) s GROUP BY period, mo%1$s ORDER BY period, mo%1$s
  $q$;
  p json; a text[]; b text[]; q text; dim text; before_reads bigint;
  monthly record;
BEGIN
  SET LOCAL work_mem = '64MB';
  FOR monthly IN EXECUTE format(template, '') LOOP
    IF monthly.count IS DISTINCT FROM 3 THEN
      RAISE EXCEPTION 'expected three members in %, got %', monthly.mo, monthly.count;
    END IF;
  END LOOP;
  SET LOCAL work_mem = '64kB';
  FOREACH dim IN ARRAY ARRAY['', ', category'] LOOP
    q := format(template, dim);
    SET LOCAL sift.enable_agg = on;
    SELECT backend_visits INTO STRICT before_reads FROM sift._test_phases()
    WHERE phase_id = 'agg.summary.stage' AND resource_id = 'collect_span_cube.visits';
    PERFORM sift._test_mem_highwater(true);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO p;
    IF p::text NOT LIKE '%Stored summary%' OR p::text NOT LIKE '%Sift Two-Level Aggregate%' THEN
      RAISE EXCEPTION 'missing summary for %', dim;
    END IF;
    IF NOT EXISTS (SELECT FROM sift._test_phases() WHERE phase_id = 'agg.summary.stage'
                   AND resource_id = 'collect_span_cube.visits' AND backend_visits - before_reads = 72)
      THEN RAISE EXCEPTION 'expected only the 72 intersecting months'; END IF;
    IF NOT coalesce((p->0->'Plan'->>'Temp Written Blocks')::int > 0, false) THEN RAISE EXCEPTION 'no spill'; END IF;
    IF NOT EXISTS (SELECT FROM sift._test_mem_highwater(false) WHERE scope = 'two_scope_months' AND begins = 1)
      THEN RAISE EXCEPTION 'expected one month directory'; END IF;
    EXECUTE 'SELECT array_agg(t::text) FROM (' || q || ') t' INTO a;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'SELECT array_agg(t::text) FROM (' || q || ') t' INTO b;
    IF a IS DISTINCT FROM b OR cardinality(a) IS DISTINCT FROM (CASE WHEN dim = '' THEN 72 ELSE 144 END) THEN
      RAISE EXCEPTION 'monthly totals differ';
    END IF;
  END LOOP;
END $$;
WITH expected(phase_id, resource_id) AS (VALUES
  ('agg.projection.merge', 'proj_merge_new.visits'),
  ('agg.projection.merge', 'proj_merge_add.visits'),
  ('agg.projection.merge', 'proj_topk_add.visits'),
  ('agg.projection.merge', 'kept_copy.visits'),
  ('agg.projection.merge', 'open_streams.visits'),
  ('agg.projection.merge', 'open_stream.visits'),
  ('agg.summary.stage', 'agg_two_scope_level.visits'),
  ('agg.summary.stage', 'two_scope_collect_period.visits'),
  ('agg.summary.stage', 'collect_span_cube.visits'),
  ('agg.summary.stage', 'collect_dim_groups.visits'),
  ('agg.summary.stage', 'collect_flat_group.visits'),
  ('agg.summary.stage', 'stage_members.visits'),
  ('agg.summary.stage', 'two_scope_emit_groups.visits'),
  ('agg.summary.stage', 'emit_one_target.visits')
)
SELECT phase_id, bool_and(coalesce(backend_visits, 0) > 0) AS visited
FROM expected LEFT JOIN (SELECT * FROM sift._test_phases() WHERE unit = 'count') p USING (phase_id, resource_id)
GROUP BY phase_id ORDER BY phase_id;
DROP TABLE facts, members;
DROP EXTENSION pg_sift_test;

-- Deferred scope lookup byte budget, INNER JOIN costing, and top-level [cost] refusal wording.
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE dlb_links (unit int NOT NULL, band int NOT NULL, PRIMARY KEY (band, unit));
INSERT INTO dlb_links SELECT i, 1 FROM generate_series(1, 64) i;

CREATE TABLE dlb_vocab_big (origin int, wire text, label text, PRIMARY KEY (origin, wire));
WITH base AS (
  SELECT string_agg(md5(j::text), '') AS s FROM generate_series(1, 250) j
)
INSERT INTO dlb_vocab_big
  SELECT i, 'amp', lpad(i::text, 6, '0') || substr(base.s, 1 + (i % 64) * 32) || substr(base.s, 1, (i % 64) * 32)
  FROM generate_series(0, 599) i, base;

CREATE TABLE dlb_vocab_wide (origin int, wire text, label text, PRIMARY KEY (origin, wire));
INSERT INTO dlb_vocab_wide
  SELECT i, 'amp', repeat('L' || lpad(i::text, 4, '0'), 13000)
  FROM generate_series(0, 999) i;

CREATE TABLE dlb_events (
  seq int PRIMARY KEY,
  unit int NOT NULL,
  stamp date NOT NULL,
  origin int NOT NULL,
  zone int,
  metrics jsonb
);
INSERT INTO dlb_events
  SELECT i, 1 + i % 64, DATE '2010-01-01' + (i / 64) % 30, i % 10, i % 4,
         jsonb_build_object('amp', i % 11, 'hz', i % 8)
  FROM generate_series(0, 4095) i;
VACUUM (FREEZE, ANALYZE) dlb_links, dlb_vocab_big, dlb_vocab_wide, dlb_events;

CREATE INDEX dlb_links_log ON dlb_links USING sift_col (unit, band) WITH (track_changes = 'ctid');
CREATE INDEX dlb_events_col ON dlb_events USING sift_col (seq, unit, stamp, origin, zone, metrics)
  WITH (key_order = 'unit, stamp', paths = 'metrics.* float8', buckets = 'metrics.*: [6.0, 8.0]', preagg = 'basic');
CREATE INDEX dlb_events_scope ON dlb_events USING sift_scope (unit, stamp)
  WITH (base = 'dlb_events_col', pairs = 'dlb_links(unit, band) using dlb_links_pkey',
        dims = 'origin, zone', measures = 'metrics.*: [6.0, 8.0]');

CREATE FUNCTION dlb_check(p_tbl text, p_join text, p_expr text, p_work_mem text, p_expect_stored boolean, p_measure_mem boolean)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  q text := format($q$
    SELECT left(%3$s, 8) AS lbl, count(*) n, avg((v #>> '{}')::float8) mean
    FROM dlb_events JOIN dlb_links USING (unit)
    CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
    %2$s JOIN %1$I d ON d.origin = dlb_events.origin AND d.wire = k
    WHERE band = 1 AND stamp >= '2010-01-01' AND stamp < '2010-02-01'
    GROUP BY %3$s$q$, p_tbl, p_join, p_expr);
  j jsonb;
  p jsonb;
  d int;
  provider text;
  stored int;
  temp_blocks bigint;
  wrong int;
  mem_bytes bigint := 0;
  cur refcursor;
  rec record;
BEGIN
  PERFORM set_config('work_mem', p_work_mem, true);

  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE dlb_want AS ' || q;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
    CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
    ') CREATE TEMP TABLE dlb_got AS ' || q INTO j;

  SELECT count(*) INTO d FROM (
    (TABLE dlb_want EXCEPT ALL TABLE dlb_got)
    UNION ALL
    (TABLE dlb_got EXCEPT ALL TABLE dlb_want)
  ) delta;
  DROP TABLE dlb_want, dlb_got;

  IF p_measure_mem THEN
    OPEN cur NO SCROLL FOR EXECUTE q;
    FETCH cur INTO rec;
    SELECT coalesce(sum(used_bytes), 0) INTO mem_bytes
      FROM pg_backend_memory_contexts
      WHERE name IN ('sift agg scope rows', 'sift agg scope lookup');
    CLOSE cur;
  END IF;

  p := j #> '{0,Plan}';
  provider := coalesce(p->>'Custom Plan Provider', p->>'Node Type');
  stored := coalesce((p->>'Stored Summaries Read')::int, 0);
  temp_blocks := coalesce((p->>'Temp Read Blocks')::bigint, 0) + coalesce((p->>'Temp Written Blocks')::bigint, 0);

  SELECT count(*) INTO wrong
  FROM jsonb_array_elements(coalesce(j #> '{0,Sift Refusals}', '[]'::jsonb)) r
  WHERE r->>'Slug' = 'cost'
    AND r->>'Reason' LIKE '%normal plan is estimated cheaper%'
    AND (
      ((r->>'Scan Cost') IS NOT NULL AND (r->>'Normal Cost') IS NOT NULL
       AND (r->>'Scan Cost')::numeric * 1.01 < (r->>'Normal Cost')::numeric)
      OR (r->>'Reason' ~ 'sift_cost=[0-9.]+ vs pg_cost=[0-9.]+'
          AND substring(r->>'Reason' FROM 'sift_cost=([0-9.]+)')::numeric * 1.01
            < substring(r->>'Reason' FROM 'pg_cost=([0-9.]+)')::numeric)
    );

  IF d <> 0 THEN
    RETURN format('DIFF=%s', d);
  END IF;
  IF p_measure_mem AND mem_bytes > 4 * 1024 * 1024 THEN
    RETURN format('MEM_OVER=%s', mem_bytes);
  END IF;
  IF p_expect_stored AND (provider IS DISTINCT FROM 'Sift Scope Summary' OR stored < 1 OR temp_blocks > 0) THEN
    RETURN format('BAD_PLAN provider=%s stored=%s temp=%s', provider, stored, temp_blocks);
  END IF;
  IF wrong > 0 THEN
    RETURN format('MISLEADING_COST=%s', wrong);
  END IF;
  RETURN 'ok';
END $$;

SELECT dlb_check('dlb_vocab_big', 'LEFT', $$d.label || ''$$, '2MB', false, true) AS left_wide_mem;
SELECT dlb_check('dlb_vocab_wide', 'LEFT', 'd.label', '4MB', true, false) AS left_inline_ok;
SELECT dlb_check('dlb_vocab_wide', 'INNER', 'd.label', '4MB', true, false) AS inner_cost_inv;

DROP FUNCTION dlb_check(text, text, text, text, boolean, boolean);
DROP TABLE dlb_events, dlb_vocab_wide, dlb_vocab_big, dlb_links;
DROP EXTENSION pg_sift;

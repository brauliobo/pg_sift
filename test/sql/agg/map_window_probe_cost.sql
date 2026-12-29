SET client_min_messages=warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS install_sift \gset
\if :install_sift
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET jit=off;
SET sift.enable_scan=on;
SET sift.enable_col_scan=on;
SET sift.async_maintenance=off;
SET max_parallel_workers_per_gather=0;
SET max_parallel_maintenance_workers=0;
SET work_mem='64MB';
SET maintenance_work_mem='96MB';

CREATE SCHEMA map_window_probe_cost_reg;
SET search_path=map_window_probe_cost_reg, public;

CREATE UNLOGGED TABLE units(unit_id int PRIMARY KEY, region text NOT NULL);
INSERT INTO units SELECT i, 'r' || (i % 4) FROM generate_series(1, 44) i;

CREATE UNLOGGED TABLE group_members(group_id int, unit_id int, PRIMARY KEY(group_id, unit_id));
INSERT INTO group_members
  SELECT 1, i FROM generate_series(1, 44) i WHERE (i - 1) % 11 < 5
  UNION ALL
  SELECT 2, i FROM generate_series(1, 44) i WHERE (i - 1) % 11 BETWEEN 4 AND 6;

CREATE UNLOGGED TABLE label_map(src int, k text, label text, PRIMARY KEY(src, k));
INSERT INTO label_map
  SELECT i, k, k FROM generate_series(0, 7) i CROSS JOIN unnest(ARRAY['a', 'b', 'c']) k;

CREATE UNLOGGED TABLE events(
  id int PRIMARY KEY,
  unit_id int NOT NULL,
  event_date date NOT NULL,
  src int,
  metrics jsonb,
  payload jsonb
);
INSERT INTO events
SELECT i,
  1 + (i / 1024) % 4 * 11 + i / 4096,
  date '2024-01-01' + CASE WHEN i % 1024 < 44 THEN i % 30 + i % 1024 / 22 * 366
                           ELSE 70 + (i * 31 % 260) + 366 * (1 + i % 6) END,
  i % 8,
  jsonb_build_object('a', i % 9, 'b', i % 5, 'c', i % 7),
  '[{"k":"a","v":2},{"k":"b","v":3}]'
FROM generate_series(0, 44 * 1024 - 1) i;

CREATE INDEX by_key ON events(unit_id, event_date);
ALTER TABLE events ALTER COLUMN event_date SET STATISTICS 500;
VACUUM (FREEZE, ANALYZE) events, units, group_members, label_map;

CREATE INDEX members_log ON group_members USING sift_col(unit_id, group_id)
  WITH (track_changes='ctid');
CREATE INDEX events_col ON events USING sift_col(id, unit_id, event_date, src, metrics, payload)
  WITH (key_order='id', paths='metrics.* float8, payload[]{k text, v float8}', preagg='off');
CREATE INDEX by_group ON events USING sift_scope(unit_id, event_date)
  WITH (base='events_col', pairs='group_members(unit_id, group_id) using group_members_pkey',
        dims='src', measures='metrics.*: [6.0, 8.0]');
CREATE INDEX by_month ON events USING sift_preagg(unit_id, date_trunc('month', event_date::timestamp), src)
  WITH (base='events_col', unnest='metrics.*',
        measures='avg(value), count(distinct id), count(distinct unit_id), per_fact',
        granularity=granule);
CREATE INDEX by_date ON events USING sift_preagg(unit_id, event_date, src)
  WITH (base='events_col', unnest='metrics.*',
        measures='avg(value), count(distinct id), count(distinct unit_id), per_fact',
        granularity=granule);

CREATE TEMP TABLE samples(
  tag text PRIMARY KEY,
  n int,
  lo int,
  hi int,
  missing int,
  extra int,
  raw int,
  stored int,
  stored_summary int,
  route text,
  kept int,
  total int,
  misses int,
  refused int,
  touches int,
  pg_touches int,
  probes int,
  native_path boolean
);

CREATE PROCEDURE pg_temp.measure(p_tag text, q text) LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  node jsonb;
  g jsonb;
  pg jsonb;
  actual jsonb;
  searches int;
  native_path boolean;
  absent int;
  added int;
BEGIN
  SET LOCAL sift.enable_agg=off;
  EXECUTE q;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
    CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
    ') ' || q INTO plan;
  pg := plan#>'{0,Plan}';
  IF jsonb_path_exists(pg, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name"=="events_col")') THEN
    RAISE EXCEPTION '% reference accelerated', p_tag;
  END IF;
  SELECT sum((x->>'Actual Loops')::int) INTO searches
    FROM jsonb_path_query(pg, 'strict $.** ? (@."Index Name"=="by_key")') x;

  SET LOCAL sift.enable_agg=on;
  EXECUTE q;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
    CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
    ') ' || q INTO plan;
  actual := plan->0;

  SET LOCAL sift.enable_agg=off;
  EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;
  SET LOCAL sift.enable_agg=on;
  EXECUTE 'CREATE TEMP TABLE got AS ' || q;

  SELECT count(*) INTO absent FROM (TABLE wanted EXCEPT ALL TABLE got) d;
  SELECT count(*) INTO added FROM (TABLE got EXCEPT ALL TABLE wanted) d;
  IF (SELECT count(DISTINCT slot) FROM wanted) <> 2 THEN
    RAISE EXCEPTION '% incomplete', p_tag;
  END IF;

  node := actual->'Plan';
  g := node#>'{Sift,Granules}';
  native_path := NOT jsonb_path_exists(node,
    'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name"=="events_col")');
  INSERT INTO samples SELECT p_tag,
    (SELECT count(*) FROM got), (SELECT min(n) FROM got), (SELECT max(n) FROM got),
    absent, added,
    (g->>'Scanned')::int,
    (g->>'Answered From Stored Aggregates')::int,
    coalesce((node->>'Stored Summaries Read')::int, 0),
    node->>'Scope Route',
    (node->>'Scope Granules Kept')::int,
    (node->>'Scope Granules Total')::int,
    (SELECT count(*) FROM jsonb_path_query(node, 'strict $.**."Fallback Reason" ? (@=="cube_cost_exceeds_raw")')),
    (SELECT count(*) FROM jsonb_array_elements(actual->'Sift Refusals') r
      WHERE r->>'Arm'='sift_preagg' AND r->>'Slug'='cost'),
    (node->>'Shared Hit Blocks')::int + (node->>'Shared Read Blocks')::int,
    (pg->>'Shared Hit Blocks')::int + (pg->>'Shared Read Blocks')::int,
    searches,
    native_path;
  DROP TABLE got, wanted;
  COMMIT;
END$$;

CREATE PROCEDURE pg_temp.run_cases(stage text) LANGUAGE plpgsql AS $$
DECLARE
  t record;
  q text;
  members text;
  start_day date;
BEGIN
  FOR t IN SELECT * FROM (VALUES
    ('group_cal',  1, false, 'pairs', false),
    ('group_roll', 1, true,  'pairs', false),
    ('cal_arm',  2, false, 'join',  true),
    ('roll_arm', 2, true,  'join',  true),
    ('id_arm',  2, false, 'ids',   true)
  ) AS cases(tag, grp, shifted, kind, fenced)
  WHERE stage = '' OR tag IN ('group_cal', 'group_roll') OR (stage = 'raw_' AND tag = 'roll_arm') LOOP
    IF t.kind = 'pairs' THEN
      members := 'SELECT unit_id FROM group_members WHERE group_id=' || t.grp;
    ELSIF t.kind = 'ids' THEN
      members := 'SELECT unit_id FROM units WHERE unit_id IN (5,6,7,16,17,18,27,28,29,38,39,40)';
    ELSE
      members := 'SELECT unit_id FROM units JOIN group_members USING(unit_id) WHERE group_id=' || t.grp;
    END IF;
    start_day := date '2024-01-01' - CASE WHEN t.shifted THEN 3 ELSE 0 END;
    q := format($q$WITH chosen AS %s MATERIALIZED (%s), active AS NOT MATERIALIZED (
      SELECT id, unit_id, src, metrics, 1 slot FROM events JOIN chosen USING(unit_id)
      WHERE event_date BETWEEN %L AND %L
      UNION ALL
      SELECT id, unit_id, src, metrics, 2 slot FROM events JOIN chosen USING(unit_id)
      WHERE event_date BETWEEN %L AND %L)
    SELECT slot, label, avg((v #>> '{}')::float8), count(DISTINCT id) n, count(DISTINCT unit_id) ne
    FROM active CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
    LEFT JOIN label_map d ON d.k = m.k AND d.src = active.src
    GROUP BY 1, 2$q$,
      CASE WHEN t.fenced THEN '' ELSE 'NOT' END, members,
      start_day, start_day + 30, start_day + 366, start_day + 396);
    CALL pg_temp.measure(stage || t.tag, q);
  END LOOP;
END$$;

CALL pg_temp.run_cases('');
DROP INDEX by_month, by_date;
CALL pg_temp.run_cases('raw_');

CREATE INDEX by_month ON events USING sift_preagg(unit_id, date_trunc('month', event_date::timestamp), src)
  WITH (base='events_col', unnest='metrics.*',
        measures='avg(value), count(distinct id), count(distinct unit_id), per_fact',
        granularity=granule)
  WHERE event_date < date '2025-02-01';
CREATE INDEX by_date ON events USING sift_preagg(unit_id, event_date, src)
  WITH (base='events_col', unnest='metrics.*',
        measures='avg(value), count(distinct id), count(distinct unit_id), per_fact',
        granularity=granule)
  WHERE event_date < date '2025-02-01';

CALL pg_temp.run_cases('compact_');

DO $$
DECLARE
  failures text;
BEGIN
  IF (SELECT count(*) FROM samples) <> 10 OR EXISTS (
    SELECT FROM samples WHERE missing <> 0 OR extra <> 0 OR n <> 6 OR lo <= 0 OR touches <= 0 OR pg_touches <= 0
  ) THEN
    RAISE EXCEPTION 'Parity or cardinality check failed';
  END IF;

  WITH checks AS (
    SELECT s.tag, 'cube work' AS issue,
      (s.tag = 'group_roll' AND s.misses = 1 AND s.touches <= r.touches + 16 AND
       s.raw + s.stored = r.raw AND r.raw = 8) OR
      (s.tag = 'group_cal' AND s.stored_summary = 1 AND r.stored_summary = 1 AND
       coalesce(s.raw, 0) = 0 AND coalesce(s.stored, 0) = 0 AND s.misses = 0 AND s.touches < s.pg_touches) AS ok
    FROM samples s JOIN samples r ON r.tag = 'raw_' || s.tag
    WHERE s.tag IN ('group_cal', 'group_roll')
    UNION ALL
    SELECT tag, 'compact coverage',
      ((tag = 'compact_group_cal' AND stored_summary = 1 AND coalesce(stored, 0) = 0 AND coalesce(raw, 0) = 0) OR
       (tag = 'compact_group_roll' AND stored = 8 AND raw = 0)) AND
      misses = 0 AND touches < pg_touches
    FROM samples WHERE tag LIKE 'compact_%'
    UNION ALL
    -- by_month touches 61-65 vs raw 18 on F2.3, or 34 with F2.5 PAG2 micro-blocks on cal_arm
    SELECT tag, 'grp cost',
      probes = 24 AND
      ((tag = 'raw_board_roll' AND misses = 0 AND raw = 5 AND stored = 0) OR
       (tag = 'cal_arm' AND ((misses = 1 AND raw = 5 AND stored = 0) OR (misses = 0 AND raw = 0 AND stored = 5 AND touches < pg_touches))) OR
       (tag IN ('roll_arm', 'id_arm') AND misses = 1 AND raw = 5 AND stored = 0)) AND
      touches <= 2 * pg_touches AND
      route IS NOT NULL AND kept = 5 AND total = 17
    FROM samples WHERE tag IN ('cal_arm', 'roll_arm', 'id_arm', 'raw_board_roll')
  )
  SELECT string_agg(tag || ' (' || issue || ')', ', ' ORDER BY tag) INTO failures
  FROM checks WHERE ok IS NOT TRUE;
  IF failures IS NOT NULL THEN
    RAISE EXCEPTION 'Work gate failed for %', failures;
  END IF;
  IF current_setting('server_version_num')::int >= 180000 AND EXISTS (
    SELECT FROM samples
    WHERE (tag IN ('compact_group_cal', 'group_cal', 'group_roll', 'cal_arm', 'id_arm', 'roll_arm') AND refused <= 0)
       OR (tag IN ('compact_group_roll', 'raw_group_cal', 'raw_group_roll', 'raw_board_roll') AND refused <> 0)
  ) THEN
    RAISE EXCEPTION 'Unexpected planner refusal flags';
  END IF;
END$$;

SELECT tag, n, missing, extra, misses,
       coalesce(raw, 0) AS raw,
       coalesce(stored, 0) AS stored,
       stored_summary,
       native_path
FROM samples ORDER BY tag;

DROP PROCEDURE pg_temp.run_cases(text), pg_temp.measure(text, text);
DROP TABLE samples;
DROP SCHEMA map_window_probe_cost_reg CASCADE;
RESET search_path;
\if :install_sift
DROP EXTENSION pg_sift;
\endif

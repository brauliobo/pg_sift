SET client_min_messages = warning;
LOAD 'pg_sift';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.agg_force = off;

CREATE TEMP TABLE dim_entity (
  id int PRIMARY KEY,
  kind text NOT NULL,
  zone text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4), 'z' || (i % 8)
FROM generate_series(1, 128) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind, zone);

CREATE TEMP TABLE dim_group_members (
  gid int NOT NULL,
  entity_id int NOT NULL,
  active boolean NOT NULL DEFAULT true,
  PRIMARY KEY (gid, entity_id)
);
INSERT INTO dim_group_members
SELECT 1 + (i % 4), i, true
FROM generate_series(1, 128) i;
CREATE INDEX dim_group_members_active_pairs
  ON dim_group_members (entity_id, gid) WHERE active;

CREATE TEMP TABLE dim_rules (
  id int PRIMARY KEY,
  kind text NOT NULL,
  tag text NOT NULL,
  label text NOT NULL,
  band text NOT NULL
);
INSERT INTO dim_rules
SELECT i, 'k' || (i % 4), 't' || ((i / 4) % 16), 'lbl' || ((i / 4) % 4), 'bnd' || ((i / 16) % 8)
FROM generate_series(1, 512) i;
CREATE UNIQUE INDEX dim_rules_uniq ON dim_rules (kind, tag, id);
CREATE INDEX dim_rules_lookup_idx ON dim_rules (kind, tag, label, band);

CREATE TEMP TABLE facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  src_id int NOT NULL,
  event_date date NOT NULL,
  inactive timestamp,
  val float8 NOT NULL,
  doc jsonb NOT NULL
);
INSERT INTO facts
SELECT
  i,
  1 + (i % 128),
  1 + (i % 4),
  (date '2025-07-01' + ((i * 7) % 90))::date,
  NULL,
  (i % 10)::float8,
  jsonb_build_object(
    'items',
    jsonb_build_array(
      jsonb_build_object('tag', 't' || (i % 6), 'val', (i % 10)::float8),
      jsonb_build_object('tag', 't' || ((i + 1) % 6), 'val', ((i + 3) % 10)::float8)
    )
  )
FROM generate_series(1, 8192) i;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, event_date, inactive, val, doc)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.items[]{tag astext, val float8}',
    preagg = basic
  );
CREATE INDEX facts_scope_grp ON facts
  USING sift_scope (entity_id, event_date)
  WITH (
    base = facts_col,
    pairs = 'dim_group_members(entity_id, gid) using dim_group_members_active_pairs',
    dims = 'src_id',
    measures = 'src_id, val'
  ) WHERE inactive IS NULL;
VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE FUNCTION pg_temp.plan_work() RETURNS text
  AS 'pg_sift', 'sift_test_plan_work' LANGUAGE C;
CREATE FUNCTION pg_temp.lateral_plan_stats(reset bool DEFAULT false,
  OUT lateral_dim_plans int8, OUT keyed_dim_plans int8, OUT try_fact_calls int8,
  OUT lateral_memo_hits int8, OUT keyed_memo_hits int8)
  RETURNS record AS 'pg_sift', 'sift_test_lateral_plan_stats' LANGUAGE C STRICT;

CREATE TEMP TABLE results (
  scenario text PRIMARY KEY,
  plan_passes int NOT NULL,
  uses_sift boolean NOT NULL,
  parity_ok boolean NOT NULL
);

DO $run$
DECLARE
  scenarios text[][] := ARRAY[
    ARRAY['two_level_mat_dim', $q$
      WITH chosen AS MATERIALIZED (
        SELECT e.id, e.kind, e.zone
        FROM dim_entity e
        JOIN dim_group_members gm ON gm.entity_id = e.id
        WHERE gm.gid = 1 AND gm.active
      ),
      slots(slot) AS (VALUES ('p'::text), ('q'::text)),
      active AS NOT MATERIALIZED (
        SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
        FROM facts f JOIN chosen e ON e.id = f.entity_id
        WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-08-15' AND date '2025-09-14'
        UNION ALL
        SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
        FROM facts f JOIN chosen e ON e.id = f.entity_id
        WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-07-15' AND date '2025-08-14'
      ),
      expanded AS (
        SELECT f.id, f.entity_id, f.slot, i.tag, i.val
        FROM active f
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, val float8)
        WHERE i.val IS NOT NULL
      ),
      cells AS (
        SELECT id, entity_id, slot, tag, avg(val) AS v, count(id) AS n
        FROM expanded WHERE tag IS NOT NULL GROUP BY 1, 2, 3, 4
        UNION ALL
        SELECT id, entity_id, slot, NULL::text, avg(val), count(id)
        FROM expanded GROUP BY 1, 2, 3
      )
      SELECT slot, tag, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn, count(DISTINCT id) AS nf
      FROM slots LEFT JOIN cells USING (slot)
      GROUP BY 1, 2
      ORDER BY 1, 2 NULLS LAST
    $q$],
    ARRAY['scope_mat_dim', $q$
      WITH chosen AS MATERIALIZED (
        SELECT gm.entity_id AS id
        FROM dim_group_members gm
        WHERE gm.gid = 1 AND gm.active
      ),
      scoped AS (
        SELECT f.src_id, f.val
        FROM facts f
        WHERE f.entity_id IN (SELECT id FROM chosen)
          AND f.inactive IS NULL AND f.event_date BETWEEN date '2025-07-15' AND date '2025-09-14'
      ),
      arms AS (
        SELECT src_id, count(*) AS cnt, sum(val) AS total FROM scoped GROUP BY src_id
        UNION ALL
        SELECT NULL::int, count(*), sum(val) FROM scoped
      )
      SELECT src_id, cnt, total FROM arms ORDER BY 1 NULLS LAST
    $q$]
  ];
  i int;
  warm int;
  name text;
  q text;
  j jsonb;
  passes int;
  uses_sift boolean;
  parity_ok boolean;
BEGIN
  FOR i IN 1..array_length(scenarios, 1) LOOP
    name := scenarios[i][1];
    q := scenarios[i][2];

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE actual AS ' || q;

    FOR warm IN 1..2 LOOP
      EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
      passes := split_part(pg_temp.plan_work(), ',', 6)::int;
    END LOOP;

    uses_sift := j::text LIKE '%Sift%Aggregate%';
    parity_ok := EXISTS (TABLE actual) AND NOT EXISTS (
      (TABLE actual EXCEPT ALL TABLE wanted)
      UNION ALL
      (TABLE wanted EXCEPT ALL TABLE actual)
    );
    DROP TABLE actual, wanted;
    INSERT INTO results VALUES (name, passes, uses_sift, parity_ok);
  END LOOP;
END $run$;

SELECT scenario, plan_passes <= 2 AS bounded_passes, uses_sift, parity_ok
FROM results
ORDER BY scenario;

DO $$
DECLARE r record;
BEGIN
  FOR r IN SELECT * FROM results ORDER BY scenario LOOP
    IF NOT r.parity_ok OR NOT r.uses_sift OR r.plan_passes > 2 THEN
      RAISE EXCEPTION 'scenario % failed: plan_passes=%, uses_sift=%, parity_ok=%',
        r.scenario, r.plan_passes, r.uses_sift, r.parity_ok;
    END IF;
  END LOOP;
END $$;

-- 3-arm UNION ALL with non-materialized dimension CTE and lateral lookup:
-- lateral memo reuses across arms (>= 2 hits) and planning buffer hits stay <= 3x PG.
CREATE FUNCTION pg_temp.union3_sql() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
SELECT $q$
  WITH chosen AS (
    SELECT e.id, e.kind, e.zone
    FROM dim_entity e
    JOIN dim_group_members gm ON gm.entity_id = e.id
    WHERE gm.gid = 1 AND gm.active
  ),
  slots(slot) AS (VALUES ('p'::text), ('q'::text)),
  active AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
    FROM facts f JOIN chosen e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-08-15' AND date '2025-09-14'
    UNION ALL
    SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
    FROM facts f JOIN chosen e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-07-15' AND date '2025-08-14'
  ),
  expanded AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.slot, r.label, r.band, i.val
    FROM active f
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, val float8)
    LEFT JOIN LATERAL (
      SELECT m.label, m.band
      FROM dim_rules m
      WHERE m.kind = f.kind AND m.tag = i.tag
      LIMIT 1
    ) r ON true
    WHERE i.val IS NOT NULL
  ),
  cells AS (
    SELECT id, entity_id, slot, label, band, avg(val) AS v, count(id) AS n
    FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT id, entity_id, slot, label, NULL::text, avg(val), count(id)
    FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT id, entity_id, slot, label, band, avg(val), count(id)
    FROM expanded WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4, 5
  )
  SELECT slot, label, band, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn, count(DISTINCT id) AS nf
  FROM slots LEFT JOIN cells USING (slot)
  GROUP BY 1, 2, 3
  ORDER BY 1, 2 NULLS LAST, 3 NULLS LAST
$q$;
$fn$;

DO $union3$
DECLARE
  q text := pg_temp.union3_sql();
  parity_ok boolean;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'CREATE TEMP TABLE actual AS ' || q;

  parity_ok := EXISTS (TABLE actual) AND NOT EXISTS (
    (TABLE actual EXCEPT ALL TABLE wanted)
    UNION ALL
    (TABLE wanted EXCEPT ALL TABLE actual)
  );
  DROP TABLE actual, wanted;
  IF NOT parity_ok THEN
    RAISE EXCEPTION 'three_arm_union_lateral parity failed';
  END IF;
END $union3$;

BEGIN READ ONLY;
DO $union3_plan$
DECLARE
  q text := pg_temp.union3_sql();
  j jsonb;
  passes int;
  sift_hits bigint;
  pg_hits bigint;
  st record;
  uses_sift boolean;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'EXPLAIN (SUMMARY ON, BUFFERS, FORMAT JSON) ' || q INTO j;
  EXECUTE 'EXPLAIN (SUMMARY ON, BUFFERS, FORMAT JSON) ' || q INTO j;
  pg_hits := COALESCE((j->0->'Planning'->>'Shared Hit Blocks')::bigint, 0)
           + COALESCE((j->0->'Planning'->>'Local Hit Blocks')::bigint, 0);

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'EXPLAIN (SUMMARY ON, BUFFERS, FORMAT JSON) ' || q INTO j;
  PERFORM pg_temp.lateral_plan_stats(true);
  EXECUTE 'EXPLAIN (SUMMARY ON, BUFFERS, FORMAT JSON) ' || q INTO j;
  SELECT * INTO st FROM pg_temp.lateral_plan_stats(true);
  passes := split_part(pg_temp.plan_work(), ',', 6)::int;
  sift_hits := COALESCE((j->0->'Planning'->>'Shared Hit Blocks')::bigint, 0)
             + COALESCE((j->0->'Planning'->>'Local Hit Blocks')::bigint, 0);
  uses_sift := j::text LIKE '%Sift Two-Level Aggregate%';
  IF NOT uses_sift OR passes > 2 OR st.lateral_memo_hits < 2 OR sift_hits > GREATEST(pg_hits, 1) * 3 THEN
    RAISE EXCEPTION 'three_arm_union_lateral failed: uses_sift=%, passes=%, lateral_memo_hits=%, keyed_memo_hits=%, sift_hits=%, pg_hits=%',
      uses_sift, passes, st.lateral_memo_hits, st.keyed_memo_hits, sift_hits, pg_hits;
  END IF;
END $union3_plan$;
COMMIT;

DROP FUNCTION pg_temp.union3_sql();

DROP TABLE results, facts, dim_rules, dim_group_members, dim_entity;
DROP FUNCTION pg_temp.lateral_plan_stats(bool);
DROP FUNCTION pg_temp.plan_work();
RESET sift.agg_force;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;

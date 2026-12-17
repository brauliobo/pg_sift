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
VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, facts;

CREATE FUNCTION pg_temp.plan_work() RETURNS text
  AS 'pg_sift', 'sift_test_plan_work' LANGUAGE C;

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

DROP TABLE results, facts, dim_group_members, dim_entity;
DROP FUNCTION pg_temp.plan_work();
RESET sift.agg_force;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;

-- Characterize CTE trial selection, pass counts, error order, and sift.explain_why
-- diagnostics across accepted/rejected dimension, deferred-fence, unfenced rows-only,
-- inline scope-keys, and reversed FULL JOIN retry paths.
SET client_min_messages = warning;
LOAD 'pg_sift';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.agg_force = off;

CREATE TEMP TABLE dim_a (
  id int PRIMARY KEY,
  kind text NOT NULL
);
INSERT INTO dim_a SELECT i, 'k' || (i % 4) FROM generate_series(1, 128) i;

CREATE TEMP TABLE dim_group_members (
  set_id int NOT NULL,
  foreign_id int NOT NULL,
  active boolean NOT NULL DEFAULT true,
  PRIMARY KEY (set_id, foreign_id)
);
INSERT INTO dim_group_members
SELECT 1 + (i % 4), i, true
FROM generate_series(1, 128) i;
CREATE INDEX dim_group_members_active_pairs
  ON dim_group_members (foreign_id, set_id) WHERE active;

CREATE TEMP TABLE facts (
  id bigint PRIMARY KEY,
  foreign_id int NOT NULL,
  category_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  value_num float8 NOT NULL,
  value_txt text NOT NULL,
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
  (i % 10)::text,
  jsonb_build_object(
    'items',
    jsonb_build_array(
      jsonb_build_object('tag', 't' || (i % 6), 'val', (i % 10)::float8),
      jsonb_build_object('tag', 't' || ((i + 1) % 6), 'val', ((i + 3) % 10)::float8)
    )
  )
FROM generate_series(1, 8192) i;
CREATE INDEX facts_col ON facts
  USING sift_col (id, foreign_id, category_id, event_date, deleted_at, value_num, value_txt, doc)
  WITH (
    key_order = 'foreign_id, event_date',
    paths = 'doc.items[]{tag astext, val float8}',
    preagg = basic
  );
CREATE INDEX facts_scope ON facts
  USING sift_scope (foreign_id, event_date)
  WITH (
    base = facts_col,
    pairs = 'dim_group_members(foreign_id, set_id) using dim_group_members_active_pairs',
    dims = 'category_id',
    measures = 'category_id, value_num'
  ) WHERE deleted_at IS NULL;

CREATE TEMP TABLE tiny_facts (
  id bigint PRIMARY KEY,
  foreign_id int NOT NULL,
  category_id int NOT NULL,
  value_num float8 NOT NULL
);
INSERT INTO tiny_facts
SELECT i, 1 + (i % 4), 1 + (i % 2), i::float8
FROM generate_series(1, 8) i;
CREATE INDEX tiny_facts_col ON tiny_facts
  USING sift_col (id, foreign_id, category_id, value_num);

VACUUM (FREEZE, ANALYZE) dim_a, dim_group_members, facts, tiny_facts;

CREATE FUNCTION pg_temp.plan_work() RETURNS text
  AS 'pg_sift', 'sift_test_plan_work' LANGUAGE C;

CREATE FUNCTION pg_temp.sqlstate_of(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE q;
  RETURN '00000';
EXCEPTION WHEN OTHERS THEN
  RETURN SQLSTATE;
END $$;

CREATE TEMP TABLE trial_cases (
  ord int PRIMARY KEY,
  scenario text NOT NULL,
  sql text NOT NULL
);

INSERT INTO trial_cases VALUES
  (1, 'accepted_dim', $q$
    WITH chosen AS MATERIALIZED (
      SELECT gm.foreign_id AS id
      FROM dim_group_members gm
      WHERE gm.set_id = 1 AND gm.active
    ),
    scoped AS (
      SELECT f.category_id, f.value_num
      FROM facts f
      WHERE f.foreign_id IN (SELECT id FROM chosen)
        AND f.deleted_at IS NULL
        AND f.event_date BETWEEN date '2025-07-15' AND date '2025-09-14'
    ),
    arms AS (
      SELECT category_id, count(*) AS cnt, sum(value_num) AS total FROM scoped GROUP BY category_id
      UNION ALL
      SELECT NULL::int, count(*), sum(value_num) FROM scoped
    )
    SELECT category_id, cnt, total FROM arms ORDER BY 1 NULLS LAST
  $q$),
  (2, 'rejected_dim', $q$
    WITH chosen AS MATERIALIZED (
      SELECT gm.foreign_id AS id
      FROM dim_group_members gm
      WHERE gm.set_id = 1 AND gm.active
    )
    SELECT f.category_id, count(*) AS cnt, sum(f.value_num) AS total
    FROM tiny_facts f
    WHERE f.foreign_id IN (SELECT id FROM chosen)
    GROUP BY f.category_id
    ORDER BY 1
  $q$),
  (3, 'deferred_fence', $q$
    WITH base_facts AS (
      SELECT f.id, f.category_id, f.doc, d.kind
      FROM facts f
      INNER JOIN dim_a d ON d.id = f.foreign_id
      WHERE f.deleted_at IS NULL
    )
    SELECT bf.category_id, sum(o.val)::bigint AS total
    FROM base_facts bf
    INNER JOIN LATERAL (
      SELECT it.tag, it.val
      FROM jsonb_to_recordset(bf.doc['items']) AS it(tag text, val float8)
      WHERE it.val IS NOT NULL
    ) o ON true
    GROUP BY bf.category_id
    UNION ALL
    SELECT bf.category_id, count(*)::bigint AS total
    FROM base_facts bf
    INNER JOIN LATERAL (
      SELECT it.tag, it.val
      FROM jsonb_to_recordset(bf.doc['items']) AS it(tag text, val float8)
      WHERE it.val IS NOT NULL
    ) o ON true
    GROUP BY bf.category_id
    ORDER BY 1, 2
  $q$),
  (4, 'unfenced_rows_only_accepted', $q$
    WITH chosen AS (
      SELECT gm.foreign_id AS id
      FROM dim_group_members gm
      WHERE gm.set_id = 1 AND gm.active
    )
    SELECT category_id, count(*) AS cnt, sum(value_num) AS total
    FROM facts
    WHERE foreign_id IN (SELECT id FROM chosen)
      AND deleted_at IS NULL
      AND event_date BETWEEN date '2025-07-15' AND date '2025-09-14'
    GROUP BY category_id
    UNION ALL
    SELECT NULL::int, count(*), sum(value_num)
    FROM facts
    WHERE foreign_id IN (SELECT id FROM chosen)
      AND deleted_at IS NULL
      AND event_date BETWEEN date '2025-07-15' AND date '2025-09-14'
    ORDER BY 1 NULLS LAST
  $q$),
  (5, 'unfenced_rows_only_rejected', $q$
    WITH chosen AS (
      SELECT gm.foreign_id AS id
      FROM dim_group_members gm
      WHERE gm.set_id = 1 AND gm.active
    )
    SELECT category_id, count(*) AS cnt, sum(value_num) AS total
    FROM tiny_facts
    WHERE foreign_id IN (SELECT id FROM chosen)
    GROUP BY category_id
    UNION ALL
    SELECT NULL::int, count(*), sum(value_num)
    FROM tiny_facts
    WHERE foreign_id IN (SELECT id FROM chosen)
    ORDER BY 1 NULLS LAST
  $q$),
  (6, 'inline_scope_keys_accepted', $q$
    WITH chosen AS (
      SELECT gm.foreign_id AS id
      FROM dim_group_members gm
      WHERE gm.set_id = 1 AND gm.active
    ),
    base AS (
      SELECT category_id, value_num
      FROM facts
      WHERE foreign_id IN (SELECT id FROM chosen)
        AND deleted_at IS NULL
        AND event_date BETWEEN date '2025-07-15' AND date '2025-09-14'
    )
    SELECT category_id, count(*) AS cnt, sum(value_num) AS total
    FROM base GROUP BY category_id
    UNION ALL
    SELECT NULL::int, count(*), sum(value_num)
    FROM base
    ORDER BY 1 NULLS LAST
  $q$),
  (7, 'inline_scope_keys_rejected', $q$
    WITH chosen AS (
      SELECT gm.foreign_id AS id
      FROM dim_group_members gm
      WHERE gm.set_id = 1 AND gm.active
    ),
    base AS (
      SELECT id, category_id, value_num
      FROM tiny_facts
    )
    SELECT category_id, count(*) AS cnt, sum(value_num) AS total
    FROM tiny_facts
    WHERE foreign_id IN (SELECT id FROM chosen)
    GROUP BY category_id
    UNION ALL
    SELECT category_id, count(*), sum(value_num)
    FROM base
    WHERE id IN (SELECT id FROM chosen)
    GROUP BY category_id
    UNION ALL
    SELECT NULL::int, count(*), sum(value_num)
    FROM base
    ORDER BY 1 NULLS LAST, 2
  $q$);

CREATE TEMP TABLE trial_results (
  ord int PRIMARY KEY,
  scenario text NOT NULL,
  plan_passes int NOT NULL,
  uses_sift boolean NOT NULL,
  parity_ok boolean NOT NULL
);

DO $run$
DECLARE
  r record;
  j jsonb;
  passes int;
  uses_sift boolean;
  parity_ok boolean;
BEGIN
  FOR r IN SELECT ord, scenario, sql FROM trial_cases ORDER BY ord LOOP
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || r.sql;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE actual AS ' || r.sql;

    EXECUTE 'EXPLAIN (FORMAT JSON) ' || r.sql INTO j;
    passes := split_part(pg_temp.plan_work(), ',', 6)::int;
    uses_sift := j::text LIKE '%Sift%';
    parity_ok := EXISTS (TABLE actual) AND NOT EXISTS (
      (TABLE actual EXCEPT ALL TABLE wanted)
      UNION ALL
      (TABLE wanted EXCEPT ALL TABLE actual)
    );
    DROP TABLE actual, wanted;
    INSERT INTO trial_results VALUES (r.ord, r.scenario, passes, uses_sift, parity_ok);
  END LOOP;
END $run$;

SELECT scenario, plan_passes, uses_sift, parity_ok
FROM trial_results
ORDER BY ord;

-- Diagnostics per scenario in separate runs of sift.explain_why.
SELECT c.scenario, w.arm, w.used, w.slug
FROM trial_cases c,
LATERAL sift.explain_why(c.sql) w
ORDER BY c.ord, w.arm, w.used, w.slug;

-- Reversed FULL JOIN retry: competing raising casts on a shared CTE joined via FULL OUTER JOIN.
UPDATE facts SET value_txt = 'not_int', doc = '{"items": 1}'::jsonb WHERE id = 1;

WITH foj_case(sql) AS (
  VALUES ($q$
    WITH base AS (
      SELECT f.id, f.category_id, f.foreign_id, f.value_txt, f.doc
      FROM facts f
    ),
    b1 AS (
      SELECT category_id AS k, sum(value_txt::int) AS sv
      FROM base
      GROUP BY category_id
    ),
    b2 AS (
      SELECT b.foreign_id AS k, sum(it.val) AS sv2
      FROM base b
      CROSS JOIN LATERAL jsonb_to_recordset(b.doc['items']) AS it(tag text, val float8)
      GROUP BY b.foreign_id
    )
    SELECT coalesce(b1.k, b2.k) AS k, b1.sv, b2.sv2
    FROM b1 FULL OUTER JOIN b2 USING (k)
  $q$)
)
SELECT
  pg_temp.sqlstate_of(sql, false) AS pg_state,
  pg_temp.sqlstate_of(sql, true) AS sift_state,
  pg_temp.sqlstate_of(sql, false) = pg_temp.sqlstate_of(sql, true) AS same_state
FROM foj_case;

SELECT w.arm, w.used, w.slug
FROM sift.explain_why($q$
  WITH base AS (
    SELECT f.id, f.category_id, f.foreign_id, f.value_txt, f.doc
    FROM facts f
  ),
  b1 AS (
    SELECT category_id AS k, sum(value_txt::int) AS sv
    FROM base
    GROUP BY category_id
  ),
  b2 AS (
    SELECT b.foreign_id AS k, sum(it.val) AS sv2
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc['items']) AS it(tag text, val float8)
    GROUP BY b.foreign_id
  )
  SELECT coalesce(b1.k, b2.k) AS k, b1.sv, b2.sv2
  FROM b1 FULL OUTER JOIN b2 USING (k)
$q$) w
ORDER BY 1, 2, 3;

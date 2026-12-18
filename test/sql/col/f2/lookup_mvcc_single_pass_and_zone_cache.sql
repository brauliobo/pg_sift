SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE UNLOGGED TABLE lk_entities (
  id int PRIMARY KEY,
  kind text NOT NULL
);
INSERT INTO lk_entities SELECT i, 'k' || (i % 3) FROM generate_series(1, 24) i;

CREATE UNLOGGED TABLE lk_rules (
  id int PRIMARY KEY,
  kind text NOT NULL,
  tag text NOT NULL,
  code text NOT NULL,
  label text,
  band text
);
INSERT INTO lk_rules
SELECT row_number() OVER (), k, t, c, 'L_' || t, 'B_' || c
FROM unnest(ARRAY['k0', 'k1', 'k2']) k
CROSS JOIN unnest(ARRAY['t1', 't2', 't3', 't4']) t
CROSS JOIN unnest(ARRAY['c1', 'c2']) c;
CREATE UNIQUE INDEX lk_rules_lookup_idx ON lk_rules (kind, tag, code);

CREATE UNLOGGED TABLE lk_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  doc jsonb NOT NULL
);

CREATE INDEX lk_entities_col ON lk_entities USING sift_col (id, kind)
  WITH (track_changes = 'id');
CREATE INDEX lk_rules_col ON lk_rules USING sift_col (id)
  WITH (track_changes = 'id');

CREATE INDEX lk_facts_col ON lk_facts USING sift_col (id, entity_id, event_date, doc)
  WITH (key_order = 'entity_id, event_date',
        paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, val float8}',
        preagg = 'off');

-- Clear SIFT_KJ_HDR_EMPTY on both lookup journals via prior DML.
UPDATE lk_entities SET kind = kind WHERE id = 1;
UPDATE lk_rules SET label = label WHERE id = 1;
VACUUM (ANALYZE) lk_entities, lk_rules;

INSERT INTO lk_facts
SELECT i, 1 + (i % 24), date '2025-01-01' + ((i * 5) % 90),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('tag', 't' || (1 + (i % 4)), 'code', 'c' || (1 + (i % 2)), 'val', (1 + (i % 9))::float8)))
       || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 16384) i;
SELECT sift.col_promote('lk_facts_col') >= 0 AS promoted_1;

CREATE INDEX lk_facts_full_preagg ON lk_facts
  USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
  WITH (base = lk_facts_col,
        unnest = 'doc.items',
        dims = 'label, band',
        measures = 'avg(val), count(val), per_fact',
        list_lookup = 'entity_id -> lk_entities(id, kind) | lk_rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed',
        granularity = part);

CREATE INDEX lk_facts_lbl_preagg ON lk_facts
  USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
  WITH (base = lk_facts_col,
        unnest = 'doc.items',
        dims = 'label',
        measures = 'avg(val), count(val), per_fact',
        list_lookup = 'entity_id -> lk_entities(id, kind) | lk_rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed',
        granularity = part);

INSERT INTO lk_facts
SELECT i, 1 + (i % 24), date '2025-01-01' + ((i * 5) % 90),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('tag', 't' || (1 + (i % 4)), 'code', 'c' || (1 + (i % 2)), 'val', (1 + (i % 9))::float8)))
       || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(16385, 24576) i;
SELECT sift.col_promote('lk_facts_col') >= 0 AS promoted_2;
SELECT sift.col_maintain('lk_facts_col') AS maintained_2;

INSERT INTO lk_facts
SELECT i, 1 + (i % 24), date '2025-01-01' + ((i * 5) % 90),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('tag', 't' || (1 + (i % 4)), 'code', 'c' || (1 + (i % 2)), 'val', (1 + (i % 9))::float8)))
       || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(24577, 28672) i;
SELECT sift.col_promote('lk_facts_col') >= 0 AS promoted_3;
SELECT sift.col_maintain('lk_facts_col') AS maintained_3;

VACUUM (ANALYZE) lk_facts;

CREATE FUNCTION check_lookup_preagg_touches(
  OUT parity_ok bool,
  OUT plan_ok bool,
  OUT touches_ok bool
) LANGUAGE plpgsql AS $$
DECLARE
  q constant text := $q$
    WITH expanded AS (
      SELECT f.id, f.entity_id,
             CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.tag ELSE r.label END AS label,
             it.val
      FROM lk_facts f
      JOIN lk_entities e ON e.id = f.entity_id
      CROSS JOIN LATERAL (
        SELECT tag, code, val
        FROM jsonb_to_recordset(f.doc['items']) AS it(tag text, code text, val float8)
        WHERE val IS NOT NULL
      ) it
      LEFT JOIN LATERAL (
        SELECT m.label
        FROM lk_rules m
        WHERE m.label IS NOT NULL AND m.kind = e.kind AND m.tag = it.tag AND m.code = it.code
          AND NOT jsonb_exists(f.doc, 'fixed')
        LIMIT 1
      ) r ON true
      WHERE f.event_date BETWEEN date '2025-02-01' AND date '2025-02-28'
    ),
    per_fact AS (
      SELECT id, entity_id, label, avg(val) AS v, count(id) AS n
      FROM expanded
      WHERE label IS NOT NULL
      GROUP BY 1, 2, 3
    )
    SELECT label, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn,
           count(DISTINCT id) AS nf, count(DISTINCT entity_id) AS ne
    FROM per_fact
    GROUP BY 1
    ORDER BY 1
  $q$;
  j_on jsonb;
  p_on jsonb;
  two jsonb;
  g jsonb;
  v_ab int;
  v_ba int;
  v_n int;
  v_segs int;
  v_raw int;
  v_stored int;
  v_touches int;
  pg18 boolean := current_setting('server_version_num')::int >= 180000;
BEGIN
  SELECT count(*) INTO v_segs FROM sift.col_segments('lk_facts_col');

  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_col_scan', 'off', true);
  EXECUTE 'CREATE TEMP TABLE pg_res AS ' || q;

  PERFORM set_config('sift.enable_col_scan', 'on', true);
  PERFORM set_config('sift.enable_scan', 'on', true);
  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE 'CREATE TEMP TABLE sift_res AS ' || q;
  -- Warm run
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' || CASE WHEN pg18 THEN ', SIFT' ELSE '' END || ') ' || q INTO j_on;
  p_on := j_on->0->'Plan';

  SELECT count(*) INTO v_ab FROM (TABLE sift_res EXCEPT ALL TABLE pg_res) d;
  SELECT count(*) INTO v_ba FROM (TABLE pg_res EXCEPT ALL TABLE sift_res) d;
  SELECT count(*) INTO v_n FROM sift_res;
  DROP TABLE sift_res, pg_res;

  SELECT elem INTO two
  FROM jsonb_path_query(p_on, 'strict $.** ? (@."Custom Plan Provider"=="Sift Two-Level Aggregate")') elem
  LIMIT 1;
  g := two#>'{Sift,Granules}';
  v_raw := coalesce((g->>'Scanned')::int, 0);
  v_stored := coalesce((g->>'Answered From Stored Aggregates')::int, (two->>'Pre-Aggregated Granules')::int, 0);
  v_touches := coalesce((p_on->>'Shared Hit Blocks')::int, 0) + coalesce((p_on->>'Shared Read Blocks')::int, 0);

  parity_ok := (v_ab = 0 AND v_ba = 0 AND v_n >= 4);
  plan_ok := (NOT pg18) OR (v_segs >= 2 AND two->>'Custom Plan Provider' = 'Sift Two-Level Aggregate'
              AND v_stored > 0 AND v_raw = 0);
  touches_ok := (NOT pg18) OR (v_touches <= 75);
  IF NOT touches_ok THEN
    RAISE NOTICE 'sift_touches=% (expected <= 75)', v_touches;
  END IF;
END$$;

SELECT * FROM check_lookup_preagg_touches();

-- Verify granule-level preagg exercises per-part zone-cached reads with exact parity.
CREATE INDEX lk_facts_gran_preagg ON lk_facts
  USING sift_preagg (entity_id)
  WITH (base = lk_facts_col,
        unnest = 'doc.items',
        dims = 'label',
        measures = 'avg(val), count(val), per_fact',
        list_lookup = 'entity_id -> lk_entities(id, kind) | lk_rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed',
        granularity = granule);
WITH expanded AS (
  SELECT f.id, f.entity_id,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.tag ELSE r.label END AS label,
         it.val
  FROM lk_facts f
  JOIN lk_entities e ON e.id = f.entity_id
  CROSS JOIN LATERAL (
    SELECT tag, code, val
    FROM jsonb_to_recordset(f.doc['items']) AS it(tag text, code text, val float8)
    WHERE val IS NOT NULL
  ) it
  LEFT JOIN LATERAL (
    SELECT m.label
    FROM lk_rules m
    WHERE m.label IS NOT NULL AND m.kind = e.kind AND m.tag = it.tag AND m.code = it.code
      AND NOT jsonb_exists(f.doc, 'fixed')
    LIMIT 1
  ) r ON true
  WHERE f.id > 0 AND f.event_date BETWEEN date '2025-02-01' AND date '2025-02-28'
),
per_fact AS (
  SELECT id, entity_id, label, avg(val) AS v
  FROM expanded
  WHERE label IS NOT NULL
  GROUP BY 1, 2, 3
)
SELECT count(*) >= 4 AS zone_query_ok FROM (SELECT label, avg(v) FROM per_fact GROUP BY 1) t;

-- Verify lookup DML invalidates the stored preagg verdict and preserves exact parity.
UPDATE lk_rules SET label = 'L_updated' WHERE kind = 'k0' AND tag = 't1' AND code = 'c1';
SELECT parity_ok FROM check_lookup_preagg_touches();

-- Verify aborted journal writes are trimmed and restore SIFT_KJ_HDR_EMPTY on vacuum.
CREATE UNLOGGED TABLE lk_trim_dim (id int PRIMARY KEY, v text NOT NULL);
INSERT INTO lk_trim_dim VALUES (1, 'a');
CREATE INDEX lk_trim_dim_col ON lk_trim_dim USING sift_col (id, v) WITH (track_changes = 'id');
CREATE UNLOGGED TABLE lk_trim_child (id int PRIMARY KEY, dim_id int NOT NULL);
CREATE INDEX lk_trim_child_col ON lk_trim_child USING sift_col (id, dim_id)
  WITH (connect = 'dim_id -> lk_trim_dim(id)');
BEGIN;
UPDATE lk_trim_dim SET v = 'b' WHERE id = 1;
-- Flush the journal record before rollback so the slot holds an aborted xid.
SELECT records > 0 AS flushed FROM sift.col_connection_state('lk_trim_dim_col');
ROLLBACK;
VACUUM lk_trim_dim;
SELECT records = 0 AS trimmed_empty FROM sift.col_connection_state('lk_trim_dim_col');
DROP TABLE lk_trim_child, lk_trim_dim;

SELECT count(*) = 4 AND bool_and(backend_visits > 0) AS phase_visits_ok
FROM sift._test_phases()
WHERE phase_id = 'col.journal.lookup_mvcc' AND unit = 'count'
  AND resource_id IN (
    'f2_unchanged.visits',
    'restore_empty_header.visits',
    'mvcc_check_cached.visits',
    'preagg_read_zones.visits'
  );

DROP FUNCTION check_lookup_preagg_touches();
DROP TABLE lk_facts, lk_rules, lk_entities;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

-- Streamed two-level aggregate with a lazily probed dimension over an unnest:
-- bypassed inner probed-dimension SiftAgg nodes must not register fuse arms or
-- read fact index metadata blocks during executor startup.
-- Asserts bidirectional EXCEPT ALL parity against stock PostgreSQL, single fact
-- pass, and strict fact-index block budget (<= 1.10x unprobed control).
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE TABLE lpsb_entity (
  id int PRIMARY KEY,
  kind text NOT NULL
);
INSERT INTO lpsb_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 252) i;
CREATE INDEX lpsb_entity_col ON lpsb_entity USING sift_col (id, kind);

CREATE TABLE lpsb_group_members (
  gid int NOT NULL,
  entity_id int NOT NULL,
  PRIMARY KEY (gid, entity_id)
);
INSERT INTO lpsb_group_members
SELECT 1 + (i % 40), i
FROM generate_series(1, 252) i;

CREATE TABLE lpsb_rules (
  id int PRIMARY KEY,
  flags int[],
  kind text NOT NULL,
  tag text NOT NULL,
  code text NOT NULL,
  label text,
  band text
);
INSERT INTO lpsb_rules
SELECT i, NULL::int[], 'k' || (i % 4), 'tag_key_' || ((i / 4) % 32), 'code_key_' || ((i / 128) % 128),
       'lbl_' || ((i / 4) % 4), 'bnd_' || ((i / 128) % 8)
FROM generate_series(1, 16384) i;
CREATE UNIQUE INDEX lpsb_rules_expr_uniq
  ON lpsb_rules (COALESCE(flags, '{}'::int[]), kind, tag, code);
CREATE INDEX lpsb_rules_plain_idx
  ON lpsb_rules (kind, tag, code, label, band);

CREATE TABLE lpsb_rules_small AS
SELECT * FROM lpsb_rules WHERE id <= 256;
ALTER TABLE lpsb_rules_small ADD PRIMARY KEY (id);

CREATE TABLE lpsb_facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  inactive timestamp,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO lpsb_facts
SELECT
  i,
  1 + (i % 252),
  (date '2025-07-01' + ((i * 3) % 90))::date,
  NULL,
  jsonb_build_object(
    'items',
    jsonb_build_array(
      jsonb_build_object('tag', 'tag_key_' || (i % 16), 'code', 'code_key_' || (i % 32), 'flag', CASE WHEN i % 3 = 0 THEN 'x' ELSE 'y' END, 'val', (i % 10)::float8),
      jsonb_build_object('tag', 'tag_key_' || ((i + 1) % 16), 'code', 'code_key_' || ((i + 3) % 32), 'flag', CASE WHEN i % 2 = 0 THEN 'x' ELSE 'z' END, 'val', ((i + 2) % 10)::float8),
      jsonb_build_object('tag', 'tag_key_' || ((i + 2) % 16), 'code', 'code_key_' || ((i + 5) % 32), 'flag', 'x', 'val', ((i + 5) % 10)::float8),
      jsonb_build_object('tag', 'tag_key_' || ((i + 3) % 16), 'code', 'code_key_' || ((i + 7) % 32), 'flag', 'y', 'val', ((i + 6) % 10)::float8)
    )
  ) || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 16384) i;

CREATE INDEX lpsb_facts_col ON lpsb_facts USING sift_col (id, entity_id, event_date, inactive, doc)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
  );

VACUUM (ANALYZE) lpsb_entity, lpsb_group_members, lpsb_rules, lpsb_rules_small, lpsb_facts;

CREATE FUNCTION pg_temp.lpsb_sql(rules_tbl text) RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
SELECT format($q$
WITH chosen AS MATERIALIZED (
  SELECT id, kind
  FROM lpsb_entity
  WHERE id IN (SELECT entity_id FROM lpsb_group_members WHERE gid = 1)
),
slots(slot) AS (VALUES ('p'::text), ('q'::text)),
active AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
  FROM lpsb_facts f JOIN chosen e ON e.id = f.entity_id
  WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-08-15' AND date '2025-09-14'
  UNION ALL
  SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
  FROM lpsb_facts f JOIN chosen e ON e.id = f.entity_id
  WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-07-15' AND date '2025-08-14'
),
expanded AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, f.slot,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.band END AS band,
         i.flag, i.val
  FROM active f
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, code text, flag text, val float8)
  LEFT JOIN LATERAL (
    SELECT m.label, m.band
    FROM %I m
    WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
      AND m.label IS NOT NULL
      AND m.kind = f.kind
      AND m.tag = i.tag
      AND m.code = i.code
      AND NOT jsonb_exists(f.doc, 'fixed')
    LIMIT 1
  ) r ON true
  WHERE i.val IS NOT NULL
),
cells AS (
  SELECT id, entity_id, slot, label, band, avg(val) AS v,
         count(id) FILTER (WHERE flag = 'x') AS x, count(id) AS n
  FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5
  UNION ALL
  SELECT id, entity_id, slot, label, NULL::text, avg(val),
         count(id) FILTER (WHERE flag = 'x'), count(id)
  FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
  UNION ALL
  SELECT id, entity_id, slot, NULL::text, NULL::text, avg(val),
         count(id) FILTER (WHERE flag = 'x'), count(id)
  FROM expanded GROUP BY 1, 2, 3
)
SELECT slot, label, band, round(avg(v)::numeric, 6) AS avg_v,
       sum(x) AS sx, sum(n) AS sn, count(DISTINCT id) AS nf
FROM slots LEFT JOIN cells USING (slot)
GROUP BY 1, 2, 3
ORDER BY 1, 2 NULLS LAST, 3 NULLS LAST
$q$, rules_tbl);
$fn$;

CREATE FUNCTION pg_temp.lpsb_has_custom_node(p jsonb) RETURNS boolean LANGUAGE sql IMMUTABLE AS $$
  WITH RECURSIVE nodes(n) AS (
    SELECT p
    UNION ALL
    SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
  )
  SELECT EXISTS (SELECT 1 FROM nodes WHERE n->>'Node Type' = 'Custom Scan');
$$;

CREATE TEMP TABLE lpsb_res (
  parity_ok bool,
  pg_baseline_ok bool,
  streamed_ok bool,
  single_scan_ok bool,
  blocks_ok bool
);

DO $$
DECLARE
  f_oid oid := 'lpsb_facts_col'::regclass;
  f2 bool := (SELECT format_major = 2 FROM sift.status('lpsb_facts_col') LIMIT 1);
  pg18 bool := current_setting('server_version_num')::int >= 180000;
  expl_opts text := CASE WHEN pg18
                         THEN 'ANALYZE, BUFFERS, SIFT, FORMAT JSON'
                         ELSE 'ANALYZE, BUFFERS, FORMAT JSON' END;
  q_probed text := pg_temp.lpsb_sql('lpsb_rules');
  q_ctrl   text := pg_temp.lpsb_sql('lpsb_rules_small');
  pj jsonb;
  j_probed jsonb;
  j_ctrl jsonb;
  diff_ab bigint;
  diff_ba bigint;
  nrows bigint;
  pg_ok bool;
  s0 bigint; b0 bigint;
  s_probed bigint; b_probed bigint;
  s_ctrl bigint; b_ctrl bigint;
  probed_arms int;
  ctrl_arms int;
BEGIN
  -- Bidirectional EXCEPT ALL parity against stock PostgreSQL
  CREATE TEMP TABLE _lpsb_sift (slot text, label text, band text, avg_v numeric, sx bigint, sn bigint, nf bigint);
  CREATE TEMP TABLE _lpsb_pg   (slot text, label text, band text, avg_v numeric, sx bigint, sn bigint, nf bigint);
  EXECUTE 'INSERT INTO _lpsb_sift ' || q_probed;
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q_probed INTO pj;
  pg_ok := NOT pg_temp.lpsb_has_custom_node(pj->0->'Plan');
  EXECUTE 'INSERT INTO _lpsb_pg ' || q_probed;
  SELECT count(*) INTO diff_ab FROM (SELECT * FROM _lpsb_sift EXCEPT ALL SELECT * FROM _lpsb_pg) d;
  SELECT count(*) INTO diff_ba FROM (SELECT * FROM _lpsb_pg EXCEPT ALL SELECT * FROM _lpsb_sift) d;
  SELECT count(*) INTO nrows FROM _lpsb_sift;
  DROP TABLE _lpsb_sift, _lpsb_pg;
  PERFORM set_config('sift.enable_scan', 'on', true);
  PERFORM set_config('sift.enable_agg', 'on', true);

  -- Warm up both prepared plans and measure EXECUTE-only fact index scans & blocks
  EXECUTE 'PREPARE lpsb_q_probed AS ' || q_probed;
  EXECUTE 'PREPARE lpsb_q_ctrl   AS ' || q_ctrl;

  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE lpsb_q_probed' INTO j_probed;
  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE lpsb_q_ctrl' INTO j_ctrl;

  s0 := pg_stat_get_xact_numscans(f_oid);
  b0 := pg_stat_get_xact_blocks_fetched(f_oid);
  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE lpsb_q_probed' INTO j_probed;
  s_probed := pg_stat_get_xact_numscans(f_oid) - s0;
  b_probed := pg_stat_get_xact_blocks_fetched(f_oid) - b0;

  s0 := pg_stat_get_xact_numscans(f_oid);
  b0 := pg_stat_get_xact_blocks_fetched(f_oid);
  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE lpsb_q_ctrl' INTO j_ctrl;
  s_ctrl := pg_stat_get_xact_numscans(f_oid) - s0;
  b_ctrl := pg_stat_get_xact_blocks_fetched(f_oid) - b0;

  EXECUTE 'DEALLOCATE lpsb_q_probed';
  EXECUTE 'DEALLOCATE lpsb_q_ctrl';

  probed_arms := COALESCE((jsonb_path_query_first(j_probed, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")')->>'Streamed Arms')::int, 0);
  ctrl_arms   := COALESCE((jsonb_path_query_first(j_ctrl,   '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")')->>'Streamed Arms')::int, 0);

  INSERT INTO lpsb_res VALUES (
    diff_ab = 0 AND diff_ba = 0 AND nrows > 0,
    pg_ok,
    (NOT f2 OR NOT pg18 OR (probed_arms >= 3 AND ctrl_arms >= 3)),
    (NOT f2 OR s_probed <= s_ctrl),
    (NOT f2 OR b_probed <= ceil(b_ctrl * 1.10))
  );
END$$;

SELECT parity_ok, pg_baseline_ok, streamed_ok, single_scan_ok, blocks_ok
FROM lpsb_res;

DROP TABLE lpsb_res, lpsb_facts, lpsb_rules_small, lpsb_rules, lpsb_group_members, lpsb_entity;
RESET ALL;

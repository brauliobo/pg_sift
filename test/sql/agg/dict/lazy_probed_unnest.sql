-- Lazy probed star lookup for unnest queries with expression-prefixed and sibling B-tree indexes:
-- 1. Passing the fact SiftAggScanSrc to sift_star_lazy_try() lets probe_recordset_safe() verify
--    unnest safety instead of rejecting every unnest query unconditionally.
-- 2. init_probed_lazy() supports leading constant-matched expression index columns (e.g.
--    COALESCE(flags, '{}'::int[]) = '{}'::int[]) and falls back to sibling plain B-tree indexes.
-- Asserts bidirectional EXCEPT ALL parity, single fact scan (no duplicate inner Sift Aggregate),
-- and bounded B-tree point-probe counters, plus parallel worker initialization parity.
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';

CREATE TABLE lpu_entity (
  id int PRIMARY KEY,
  kind text NOT NULL
);
INSERT INTO lpu_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 120) i;
CREATE INDEX lpu_entity_col ON lpu_entity USING sift_col (id, kind);

CREATE TABLE lpu_group_members (
  gid int NOT NULL,
  entity_id int NOT NULL,
  PRIMARY KEY (gid, entity_id)
);
INSERT INTO lpu_group_members
SELECT 1 + (i % 20), i
FROM generate_series(1, 120) i;

-- Case 1: expression-prefixed unique index + sibling plain covering index.
-- Includes rows with non-empty flags = ARRAY[1] to verify const-prefix filtering.
CREATE TABLE lpu_rules (
  id int PRIMARY KEY,
  flags int[],
  kind text NOT NULL,
  tag text NOT NULL,
  code text NOT NULL,
  label text,
  band text,
  prio int NOT NULL DEFAULT 1
);
INSERT INTO lpu_rules
SELECT i,
       CASE WHEN i % 17 = 0 THEN ARRAY[1] ELSE NULL::int[] END,
       'k' || (i % 4),
       'tag_' || ((i / 4) % 32),
       'code_' || ((i / 128) % 64),
       'lbl_' || ((i / 4) % 4),
       'bnd_' || ((i / 128) % 8),
       1 + (i % 5)
FROM generate_series(1, 8192) i;
CREATE UNIQUE INDEX lpu_rules_expr_uniq
  ON lpu_rules (COALESCE(flags, '{}'::int[]), kind, tag, code);
CREATE INDEX lpu_rules_plain_idx
  ON lpu_rules (kind, tag, code, label, band);

-- Case 2: expression-prefixed unique index ONLY (no sibling plain index).
CREATE TABLE lpu_rules_expr_only (
  id int PRIMARY KEY,
  flags int[],
  kind text NOT NULL,
  tag text NOT NULL,
  code text NOT NULL,
  label text,
  band text
);
INSERT INTO lpu_rules_expr_only
SELECT id, flags, kind, tag, code, label, band
FROM lpu_rules;
CREATE UNIQUE INDEX lpu_rules_eo_expr_uniq
  ON lpu_rules_expr_only (COALESCE(flags, '{}'::int[]), kind, tag, code);

-- Case 3: leading non-const range index + sibling plain B-tree index fallback.
CREATE TABLE lpu_rules_sib (
  id int PRIMARY KEY,
  prio int NOT NULL,
  kind text NOT NULL,
  tag text NOT NULL,
  code text NOT NULL,
  label text,
  band text
);
INSERT INTO lpu_rules_sib
SELECT id, prio, kind, tag, code, label, band
FROM lpu_rules;
CREATE INDEX lpu_rules_sib_range_idx
  ON lpu_rules_sib (prio, kind, tag, code);
CREATE INDEX lpu_rules_sib_plain_idx
  ON lpu_rules_sib (kind, tag, code);

-- Small unprobed control table for single-pass baseline comparison.
CREATE TABLE lpu_rules_small AS
SELECT id, flags, kind, tag, code, label, band, prio
FROM lpu_rules WHERE id <= 128;
ALTER TABLE lpu_rules_small ADD PRIMARY KEY (id);

CREATE TABLE lpu_facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  inactive timestamp,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO lpu_facts
SELECT
  i,
  1 + (i % 120),
  (date '2025-07-01' + ((i * 3) % 90))::date,
  NULL,
  jsonb_build_object(
    'items',
    jsonb_build_array(
      jsonb_build_object('tag', 'tag_' || (i % 16), 'code', 'code_' || (i % 16), 'flag', CASE WHEN i % 3 = 0 THEN 'x' ELSE 'y' END, 'val', (i % 10)::float8),
      jsonb_build_object('tag', 'tag_' || ((i + 1) % 16), 'code', 'code_' || ((i + 3) % 16), 'flag', CASE WHEN i % 2 = 0 THEN 'x' ELSE 'z' END, 'val', ((i + 2) % 10)::float8),
      jsonb_build_object('tag', 'tag_' || ((i + 2) % 16), 'code', 'code_' || ((i + 5) % 16), 'flag', 'x', 'val', ((i + 5) % 10)::float8)
    )
  ) || CASE WHEN i % 1024 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 8192) i;

CREATE INDEX lpu_facts_col ON lpu_facts USING sift_col (id, entity_id, event_date, inactive, doc)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
  );

VACUUM (ANALYZE) lpu_entity, lpu_group_members, lpu_rules, lpu_rules_expr_only, lpu_rules_sib, lpu_rules_small, lpu_facts;

CREATE FUNCTION pg_temp.lpu_sql(rules_tbl text, extra_pred text) RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
SELECT format($q$
WITH chosen AS MATERIALIZED (
  SELECT id, kind
  FROM lpu_entity
  WHERE id IN (SELECT entity_id FROM lpu_group_members WHERE gid = 1)
),
slots(slot) AS (VALUES ('p'::text), ('q'::text)),
active AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
  FROM lpu_facts f JOIN chosen e ON e.id = f.entity_id
  WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-08-15' AND date '2025-09-14'
  UNION ALL
  SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
  FROM lpu_facts f JOIN chosen e ON e.id = f.entity_id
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
    WHERE %s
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
$q$, rules_tbl, extra_pred);
$fn$;

CREATE FUNCTION pg_temp.check_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  diff_ab bigint;
  diff_ba bigint;
  nrows   bigint;
BEGIN
  CREATE TEMP TABLE _lpu_sift (slot text, label text, band text, avg_v numeric, sx bigint, sn bigint, nf bigint);
  CREATE TEMP TABLE _lpu_pg   (slot text, label text, band text, avg_v numeric, sx bigint, sn bigint, nf bigint);
  EXECUTE 'INSERT INTO _lpu_sift ' || q;
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'INSERT INTO _lpu_pg ' || q;
  SELECT count(*) INTO diff_ab FROM (SELECT * FROM _lpu_sift EXCEPT ALL SELECT * FROM _lpu_pg) d;
  SELECT count(*) INTO diff_ba FROM (SELECT * FROM _lpu_pg EXCEPT ALL SELECT * FROM _lpu_sift) d;
  SELECT count(*) INTO nrows FROM _lpu_sift;
  DROP TABLE _lpu_sift, _lpu_pg;
  RETURN diff_ab = 0 AND diff_ba = 0 AND nrows > 0;
END$$;

CREATE TEMP TABLE lpu_res (
  case_name text,
  parity_ok bool,
  streamed_ok bool,
  single_scan_ok bool,
  blocks_ok bool,
  lazy_probes_ok bool
);

DO $$
DECLARE
  f_oid oid := 'lpu_facts_col'::regclass;
  eo_ix oid := 'lpu_rules_eo_expr_uniq'::regclass;
  sib_ix oid := 'lpu_rules_sib_plain_idx'::regclass;
  both_ix1 oid := 'lpu_rules_expr_uniq'::regclass;
  both_ix2 oid := 'lpu_rules_plain_idx'::regclass;
  f2 bool := (SELECT format_major = 2 FROM sift.status('lpu_facts_col') LIMIT 1);
  expl_opts text := CASE WHEN current_setting('server_version_num')::int >= 180000
                         THEN 'ANALYZE, BUFFERS, SIFT, FORMAT JSON'
                         ELSE 'ANALYZE, BUFFERS, FORMAT JSON' END;
  q_ctrl text := pg_temp.lpu_sql('lpu_rules_small', $p$COALESCE(m.flags, '{}'::int[]) = '{}'::int[]$p$);
  q_both text := pg_temp.lpu_sql('lpu_rules', $p$COALESCE(m.flags, '{}'::int[]) = '{}'::int[]$p$);
  q_eo   text := pg_temp.lpu_sql('lpu_rules_expr_only', $p$COALESCE(m.flags, '{}'::int[]) = '{}'::int[]$p$);
  q_sib  text := pg_temp.lpu_sql('lpu_rules_sib', $p$m.prio > 0$p$);
  s0 bigint; b0 bigint; p0 bigint;
  s_ctrl bigint; b_ctrl bigint;
  s_cur  bigint; b_cur  bigint; p_cur bigint;
  j jsonb;
  arms int;
BEGIN
  EXECUTE 'PREPARE p_ctrl AS ' || q_ctrl;
  EXECUTE 'PREPARE p_both AS ' || q_both;
  EXECUTE 'PREPARE p_eo   AS ' || q_eo;
  EXECUTE 'PREPARE p_sib  AS ' || q_sib;

  -- Warm up prepared plans
  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE p_ctrl' INTO j;
  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE p_both' INTO j;
  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE p_eo'   INTO j;
  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE p_sib'  INTO j;

  -- Baseline single-pass control
  s0 := pg_stat_get_xact_numscans(f_oid);
  b0 := pg_stat_get_xact_blocks_fetched(f_oid);
  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE p_ctrl' INTO j;
  s_ctrl := pg_stat_get_xact_numscans(f_oid) - s0;
  b_ctrl := pg_stat_get_xact_blocks_fetched(f_oid) - b0;

  -- Case 1: expression-prefixed + sibling plain index
  s0 := pg_stat_get_xact_numscans(f_oid);
  b0 := pg_stat_get_xact_blocks_fetched(f_oid);
  p0 := pg_stat_get_xact_numscans(both_ix1) + pg_stat_get_xact_numscans(both_ix2);
  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE p_both' INTO j;
  s_cur := pg_stat_get_xact_numscans(f_oid) - s0;
  b_cur := pg_stat_get_xact_blocks_fetched(f_oid) - b0;
  p_cur := (pg_stat_get_xact_numscans(both_ix1) + pg_stat_get_xact_numscans(both_ix2)) - p0;
  arms := COALESCE((jsonb_path_query_first(j, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")')->>'Streamed Arms')::int, 0);
  INSERT INTO lpu_res VALUES ('expr_and_sibling', pg_temp.check_parity(q_both), (NOT f2 OR arms >= 3), s_cur <= s_ctrl, b_cur <= ceil(b_ctrl * 1.15), p_cur > 0 AND p_cur <= 256);

  -- Case 2: expression-prefixed index ONLY
  s0 := pg_stat_get_xact_numscans(f_oid);
  b0 := pg_stat_get_xact_blocks_fetched(f_oid);
  p0 := pg_stat_get_xact_numscans(eo_ix);
  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE p_eo' INTO j;
  s_cur := pg_stat_get_xact_numscans(f_oid) - s0;
  b_cur := pg_stat_get_xact_blocks_fetched(f_oid) - b0;
  p_cur := pg_stat_get_xact_numscans(eo_ix) - p0;
  arms := COALESCE((jsonb_path_query_first(j, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")')->>'Streamed Arms')::int, 0);
  INSERT INTO lpu_res VALUES ('expr_only', pg_temp.check_parity(q_eo), (NOT f2 OR arms >= 3), s_cur <= s_ctrl, b_cur <= ceil(b_ctrl * 1.15), p_cur > 0 AND p_cur <= 256);

  -- Case 3: sibling plain B-tree fallback
  s0 := pg_stat_get_xact_numscans(f_oid);
  b0 := pg_stat_get_xact_blocks_fetched(f_oid);
  p0 := pg_stat_get_xact_numscans(sib_ix);
  EXECUTE 'EXPLAIN (' || expl_opts || ') EXECUTE p_sib' INTO j;
  s_cur := pg_stat_get_xact_numscans(f_oid) - s0;
  b_cur := pg_stat_get_xact_blocks_fetched(f_oid) - b0;
  p_cur := pg_stat_get_xact_numscans(sib_ix) - p0;
  arms := COALESCE((jsonb_path_query_first(j, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")')->>'Streamed Arms')::int, 0);
  INSERT INTO lpu_res VALUES ('sibling_fallback', pg_temp.check_parity(q_sib), (NOT f2 OR arms >= 3), (NOT f2 OR s_cur <= s_ctrl), (NOT f2 OR b_cur <= ceil(b_ctrl * 1.30)), p_cur > 0 AND p_cur <= 256);

  EXECUTE 'DEALLOCATE p_ctrl';
  EXECUTE 'DEALLOCATE p_both';
  EXECUTE 'DEALLOCATE p_eo';
  EXECUTE 'DEALLOCATE p_sib';
END$$;

SELECT case_name, parity_ok, streamed_ok, single_scan_ok, blocks_ok, lazy_probes_ok
FROM lpu_res
ORDER BY case_name;

-- Case 4: parallel worker lazy initialization parity
SET max_parallel_workers_per_gather = 2;
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SELECT pg_temp.check_parity(pg_temp.lpu_sql('lpu_rules_expr_only', $p$COALESCE(m.flags, '{}'::int[]) = '{}'::int[]$p$)) AS parallel_parity_ok;

-- Case 5: EXPLAIN (ANALYZE) on single-level lazy-probed star lookup with deferred inner Sift Aggregate
SET max_parallel_workers_per_gather = 0;
CREATE TEMP TABLE lpu_deferred_res (
  parity_ok bool,
  single_scan_ok bool,
  outer_probes_ok bool,
  inner_joins_ok bool
);
DO $$
DECLARE
  f_oid oid := 'lpu_facts_col'::regclass;
  f2 bool := (SELECT format_major = 2 FROM sift.status('lpu_facts_col') LIMIT 1);
  expl_opts text := CASE WHEN current_setting('server_version_num')::int >= 180000
                         THEN 'ANALYZE, BUFFERS, SIFT, FORMAT JSON'
                         ELSE 'ANALYZE, BUFFERS, FORMAT JSON' END;
  q text := $q$
SELECT r.label, r.band, count(*) AS n, round(avg(i.val)::numeric, 6) AS avg_v
FROM lpu_facts f
JOIN lpu_entity e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, code text, flag text, val float8)
LEFT JOIN LATERAL (
  SELECT m.label, m.band
  FROM lpu_rules m
  WHERE m.kind = e.kind
    AND m.tag = i.tag
    AND m.code = i.code
    AND m.label IS NOT NULL
    AND COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
    AND NOT jsonb_exists(f.doc, 'fixed')
  LIMIT 1
) r ON true
WHERE f.event_date >= date '2025-07-01' AND f.event_date < date '2025-09-01'
  AND e.id <= 10
  AND i.val IS NOT NULL
GROUP BY r.label, r.band
ORDER BY r.label NULLS LAST, r.band NULLS LAST
$q$;
  s0 bigint;
  s_cur bigint;
  j jsonb;
  outer_probes bigint;
  inner_joins jsonb;
  diff_ab bigint;
  diff_ba bigint;
  nrows bigint;
BEGIN
  s0 := pg_stat_get_xact_numscans(f_oid);
  EXECUTE 'EXPLAIN (' || expl_opts || ') ' || q INTO j;
  s_cur := pg_stat_get_xact_numscans(f_oid) - s0;
  SELECT COALESCE((n->'Lookup Work'->>'Child Direct Probes')::bigint,
                  (n->>'Child Direct Probes')::bigint, 0)
    INTO outer_probes
  FROM jsonb_path_query(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)') n
  LIMIT 1;
  SELECT n->'Lookup Joins'
    INTO inner_joins
  FROM jsonb_path_query(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 0)') n
  LIMIT 1;

  CREATE TEMP TABLE _lpu5_sift (label text, band text, n bigint, avg_v numeric);
  CREATE TEMP TABLE _lpu5_pg   (label text, band text, n bigint, avg_v numeric);
  EXECUTE 'INSERT INTO _lpu5_sift ' || q;
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'INSERT INTO _lpu5_pg ' || q;
  SELECT count(*) INTO diff_ab FROM (SELECT * FROM _lpu5_sift EXCEPT ALL SELECT * FROM _lpu5_pg) d;
  SELECT count(*) INTO diff_ba FROM (SELECT * FROM _lpu5_pg EXCEPT ALL SELECT * FROM _lpu5_sift) d;
  SELECT count(*) INTO nrows FROM _lpu5_sift;
  DROP TABLE _lpu5_sift, _lpu5_pg;

  INSERT INTO lpu_deferred_res VALUES (
    diff_ab = 0 AND diff_ba = 0 AND nrows > 0,
    (NOT f2 OR s_cur = 1),
    (NOT f2 OR outer_probes > 0),
    (NOT f2 OR (inner_joins IS NOT NULL AND jsonb_array_length(inner_joins) > 0))
  );
END$$;
SELECT parity_ok, single_scan_ok, outer_probes_ok, inner_joins_ok FROM lpu_deferred_res;

DROP TABLE lpu_deferred_res, lpu_res, lpu_facts, lpu_rules_small, lpu_rules_sib, lpu_rules_expr_only, lpu_rules, lpu_group_members, lpu_entity;
RESET ALL;

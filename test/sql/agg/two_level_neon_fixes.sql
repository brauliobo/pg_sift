-- Regression tests for Track 2 Neon review fixes under default GUCs (sift.agg_force = off):
-- 1) Lookup sharing distinguishes IndexScan direction (ASC vs DESC) under LIMIT 1.
-- 2) Lookup sharing distinguishes jsonb_to_recordset column identity (it(cat) vs it(sub)).
-- 3) extract(year FROM date)::int4 treats 'infinity'::date as raising unless proven finite.
-- 4) plan_exec_unconditional for Sift Two-Level Aggregate respects raising outer dims.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE entities (id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE label_maps (
  id serial PRIMARY KEY,
  kind text NOT NULL,
  cat text NOT NULL,
  sub text NOT NULL,
  mapped text NOT NULL,
  pad text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX label_maps_lookup_idx ON label_maps (kind, cat, sub, id);
CREATE INDEX label_maps_cat_idx ON label_maps (kind, cat, id);

CREATE TABLE d_dim (d text NOT NULL, x int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO d_dim VALUES ('dim_0', 0);

CREATE TABLE facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  dim text NOT NULL,
  pad text NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO entities SELECT g, 'kind_' || (g % 3) FROM generate_series(1, 50) g;

INSERT INTO label_maps (kind, cat, sub, mapped, pad)
SELECT 'kind_' || k,
       CASE WHEN c = 0 THEN 'cat_' || s ELSE 'sub_' || s END,
       'sub_' || ((s + 1) % 3),
       'm_' || k || '_' || c || '_' || s || '_' || ord,
       repeat('m', 400)
FROM generate_series(0, 2) k,
     generate_series(0, 1) c,
     generate_series(0, 999) s,
     generate_series(1, 2) ord;

INSERT INTO facts (id, entity_id, event_date, dim, pad, doc)
SELECT g,
       ((g - 1) % 50) + 1,
       CASE WHEN g = 1 THEN DATE '4713-01-01 BC'
            WHEN g = 2 THEN DATE 'infinity'
            ELSE DATE '2025-01-01' + (g % 365) END,
       'dim_' || (g % 3),
       repeat('x', 300),
       jsonb_build_object(
         'items', jsonb_build_array(
           jsonb_build_object('cat', 'cat_' || (g % 3), 'sub', 'sub_' || ((g + 1) % 3), 'score', (g % 7) + 1.0)
         )
       ) || CASE WHEN g % 5 = 0 THEN '{"mapped":"1"}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(1, 10000) g;

CREATE INDEX facts_sift_idx ON facts USING sift_col (entity_id, event_date, id, dim, doc)
WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}');

VACUUM (FREEZE, ANALYZE) entities, label_maps, d_dim, facts;

CREATE FUNCTION check_parity(q text) RETURNS TABLE (n bigint, diff bigint) LANGUAGE plpgsql AS $$
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
	RESET sift.enable_agg;
	SELECT count(*) INTO diff FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) x;
	SELECT count(*) INTO n FROM r_off;
	DROP TABLE r_on, r_off;
	RETURN NEXT;
END $$;

CREATE FUNCTION outcome(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', enabled::text, true);
	EXECUTE format('SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<empty>'') FROM (%s) x', q) INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN SQLSTATE || ' ' || SQLERRM;
END $$;

CREATE FUNCTION lm_lookup_info(q text)
RETURNS TABLE (sift_scans int, shared_lookups int, lm1_never_executed bool) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	sift_scans := 0;
	shared_lookups := 0;
	lm1_never_executed := false;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift Aggregate\)' THEN sift_scans := sift_scans + 1; END IF;
		IF l ~ 'Shared Lookup Relations: [12]' THEN shared_lookups := shared_lookups + 1; END IF;
		IF l ~ 'Index Scan( Backward)? using label_maps_\w+ on label_maps lm_1 .*never executed' THEN
			lm1_never_executed := true;
		END IF;
	END LOOP;
	RETURN NEXT;
END $$;

-- 1) Lookup sharing: ORDER BY lm.id ASC LIMIT 1 vs ORDER BY lm.id DESC LIMIT 1
\set q_dir 'WITH base_facts AS (SELECT f.id, f.entity_id, f.dim, f.doc, e.kind FROM facts f JOIN entities e ON e.id = f.entity_id WHERE f.entity_id <= 3 AND f.event_date BETWEEN DATE ''2025-01-01'' AND DATE ''2025-12-31''), m_asc AS MATERIALIZED (SELECT bf.id, CASE WHEN jsonb_exists(bf.doc, ''mapped'') THEN it.cat ELSE rm.mapped END AS mapped FROM base_facts bf CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->''items'') AS it(cat text, sub text) LEFT JOIN LATERAL (SELECT lm.mapped FROM label_maps lm WHERE lm.kind = bf.kind AND lm.cat = it.cat AND lm.sub = it.sub AND lm.mapped IS NOT NULL AND NOT jsonb_exists(bf.doc, ''mapped'') ORDER BY lm.id ASC LIMIT 1) rm ON true), m_desc AS MATERIALIZED (SELECT bf.id, CASE WHEN jsonb_exists(bf.doc, ''mapped'') THEN it.cat ELSE rm.mapped END AS mapped FROM base_facts bf CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->''items'') AS it(cat text, sub text) LEFT JOIN LATERAL (SELECT lm.mapped FROM label_maps lm WHERE lm.kind = bf.kind AND lm.cat = it.cat AND lm.sub = it.sub AND lm.mapped IS NOT NULL AND NOT jsonb_exists(bf.doc, ''mapped'') ORDER BY lm.id DESC LIMIT 1) rm ON true) SELECT ''asc'' AS dir, mapped, count(*) AS n FROM m_asc GROUP BY mapped UNION ALL SELECT ''desc'' AS dir, mapped, count(*) AS n FROM m_desc GROUP BY mapped'
SELECT (check_parity(:'q_dir')).*, (lm_lookup_info(:'q_dir')).lm1_never_executed;

-- Identical ASC vs ASC still shares the lookup relation
\set q_same_dir 'WITH base_facts AS (SELECT f.id, f.entity_id, f.dim, f.doc, e.kind FROM facts f JOIN entities e ON e.id = f.entity_id WHERE f.entity_id <= 3 AND f.event_date BETWEEN DATE ''2025-01-01'' AND DATE ''2025-12-31''), m1 AS MATERIALIZED (SELECT bf.id, CASE WHEN jsonb_exists(bf.doc, ''mapped'') THEN it.cat ELSE rm.mapped END AS mapped FROM base_facts bf CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->''items'') AS it(cat text, sub text) LEFT JOIN LATERAL (SELECT lm.mapped FROM label_maps lm WHERE lm.kind = bf.kind AND lm.cat = it.cat AND lm.sub = it.sub AND lm.mapped IS NOT NULL AND NOT jsonb_exists(bf.doc, ''mapped'') ORDER BY lm.id ASC LIMIT 1) rm ON true), m2 AS MATERIALIZED (SELECT bf.id, CASE WHEN jsonb_exists(bf.doc, ''mapped'') THEN it.cat ELSE rm.mapped END AS mapped FROM base_facts bf CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->''items'') AS it(cat text, sub text) LEFT JOIN LATERAL (SELECT lm.mapped FROM label_maps lm WHERE lm.kind = bf.kind AND lm.cat = it.cat AND lm.sub = it.sub AND lm.mapped IS NOT NULL AND NOT jsonb_exists(bf.doc, ''mapped'') ORDER BY lm.id ASC LIMIT 1) rm ON true) SELECT ''a'' AS arm, mapped, count(*) AS n FROM m1 GROUP BY mapped UNION ALL SELECT ''b'' AS arm, mapped, count(*) AS n FROM m2 GROUP BY mapped'
SELECT (check_parity(:'q_same_dir')).*, (lm_lookup_info(:'q_same_dir')).lm1_never_executed;

-- 2) Lookup sharing: jsonb_to_recordset projecting AS it(cat text) vs AS it(sub text)
\set q_rec 'WITH base_facts AS (SELECT f.id, f.entity_id, f.dim, f.doc, e.kind FROM facts f JOIN entities e ON e.id = f.entity_id WHERE f.entity_id <= 3 AND f.event_date BETWEEN DATE ''2025-01-01'' AND DATE ''2025-12-31''), m_cat AS MATERIALIZED (SELECT bf.id, CASE WHEN jsonb_exists(bf.doc, ''mapped'') THEN it.cat ELSE rm.mapped END AS mapped FROM base_facts bf CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->''items'') AS it(cat text) LEFT JOIN LATERAL (SELECT lm.mapped FROM label_maps lm WHERE lm.kind = bf.kind AND lm.cat = it.cat AND lm.mapped IS NOT NULL AND NOT jsonb_exists(bf.doc, ''mapped'') ORDER BY lm.id ASC LIMIT 1) rm ON true), m_sub AS MATERIALIZED (SELECT bf.id, CASE WHEN jsonb_exists(bf.doc, ''mapped'') THEN it.sub ELSE rm.mapped END AS mapped FROM base_facts bf CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->''items'') AS it(sub text) LEFT JOIN LATERAL (SELECT lm.mapped FROM label_maps lm WHERE lm.kind = bf.kind AND lm.cat = it.sub AND lm.mapped IS NOT NULL AND NOT jsonb_exists(bf.doc, ''mapped'') ORDER BY lm.id ASC LIMIT 1) rm ON true) SELECT ''cat'' AS arm, mapped, count(*) AS n FROM m_cat GROUP BY mapped UNION ALL SELECT ''sub'' AS arm, mapped, count(*) AS n FROM m_sub GROUP BY mapped'
SELECT (check_parity(:'q_rec')).*, (lm_lookup_info(:'q_rec')).lm1_never_executed;

-- Non-Var outer expression in NestLoop lookup (nl_expr_mutator renumbering)
SELECT * FROM check_parity($q$
WITH base_facts AS (
  SELECT f.id, f.entity_id, f.dim, f.doc, e.kind
  FROM facts f JOIN entities e ON e.id = f.entity_id
  WHERE f.entity_id <= 3 AND f.event_date BETWEEN DATE '2025-01-01' AND DATE '2025-12-31'
),
m AS MATERIALIZED (
  SELECT bf.id, CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.cat ELSE rm.mapped END AS mapped
  FROM base_facts bf
  CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(cat text)
  LEFT JOIN LATERAL (
    SELECT lm.mapped FROM label_maps lm
    WHERE lm.kind = coalesce(bf.kind, 'kind_0') AND lm.cat = it.cat
      AND lm.mapped IS NOT NULL AND NOT jsonb_exists(bf.doc, 'mapped')
    ORDER BY lm.id ASC LIMIT 1
  ) rm ON true
)
SELECT 'a' AS arm, mapped, count(*) FROM m GROUP BY mapped
UNION ALL
SELECT 'b' AS arm, mapped, count(*) FROM m GROUP BY mapped
$q$);

-- 3) extract(year FROM d)::int4 with 'infinity'::date in CTE vs finite bounded date in CTE
SELECT outcome($q$
WITH c AS (
  SELECT id, dim, extract(year FROM event_date)::int4 AS yr
  FROM facts
  WHERE id > 1
)
SELECT dim, count(*) FROM c GROUP BY dim
UNION ALL
SELECT dim, sum(yr)::bigint FROM c WHERE id < 0 GROUP BY dim
$q$, true) AS extract_inf_on,
outcome($q$
WITH c AS (
  SELECT id, dim, extract(year FROM event_date)::int4 AS yr
  FROM facts
  WHERE id > 1
)
SELECT dim, count(*) FROM c GROUP BY dim
UNION ALL
SELECT dim, sum(yr)::bigint FROM c WHERE id < 0 GROUP BY dim
$q$, false) AS extract_inf_off;

CREATE FUNCTION cte_plan_info(q text)
RETURNS TABLE (sift_scans int, cte_scans int, two_level int) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	sift_scans := 0;
	cte_scans := 0;
	two_level := 0;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift Aggregate\)' THEN sift_scans := sift_scans + 1; END IF;
		IF l ~ 'CTE Scan' THEN cte_scans := cte_scans + 1; END IF;
		IF l ~ 'Custom Scan \(Sift Two-Level Aggregate\)' THEN two_level := two_level + 1; END IF;
	END LOOP;
	RETURN NEXT;
END $$;

\set q_fin 'WITH periods(period, start_date, end_date) AS (VALUES (''cur'', DATE ''2025-01-01'', DATE ''2025-12-31'')), base_facts AS (SELECT f.id, f.dim, p.period, extract(year FROM f.event_date)::int4 AS yr FROM facts f JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date) SELECT period, yr, count(*) FROM base_facts GROUP BY period, yr UNION ALL SELECT period, NULL::int4, count(*) FROM base_facts GROUP BY period'
SELECT (check_parity(:'q_fin')).*, (cte_plan_info(:'q_fin')).sift_scans, (cte_plan_info(:'q_fin')).cte_scans;

-- 4) Fused Sift Two-Level Aggregate with raising outer dim (22012) + raising inner arm (22008)
\set q_two_raise 'SELECT ''arm1'' AS src, dim, count(*) AS n FROM facts WHERE id > 1 GROUP BY dim UNION ALL (WITH spine AS (SELECT d FROM d_dim WHERE 1 / x > 0), per_fact AS (SELECT f.id, f.dim, date_trunc(''millennium'', f.event_date)::date AS m, count(*) AS c FROM facts f GROUP BY f.id, f.dim, date_trunc(''millennium'', f.event_date)::date) SELECT ''arm2'' AS src, pf.dim, sum(pf.c)::bigint AS n FROM spine s JOIN per_fact pf ON pf.dim = s.d GROUP BY pf.dim)'
SELECT (cte_plan_info(:'q_two_raise')).two_level,
       outcome(:'q_two_raise', true) AS two_raise_on,
       outcome(:'q_two_raise', false) AS two_raise_off;

-- Optional lateral with FETCH FIRST 1 ROW WITH TIES must fall back cleanly
SELECT * FROM check_parity($q$
WITH per_fact AS (
  SELECT f.id, f.entity_id, count(*) AS cnt
  FROM facts f
  WHERE f.entity_id <= 5 AND f.event_date BETWEEN DATE '2025-01-01' AND DATE '2025-12-31'
  GROUP BY f.id, f.entity_id
)
SELECT pf.entity_id, lm.kind, sum(pf.cnt)
FROM per_fact pf
LEFT JOIN LATERAL (
  SELECT e.kind FROM entities e WHERE e.id = pf.entity_id ORDER BY e.kind FETCH FIRST 1 ROW WITH TIES
) lm ON true
GROUP BY pf.entity_id, lm.kind
$q$);

-- 5) NestLoop shared dim must not share FETCH FIRST 1 ROW ONLY with FETCH FIRST 1 ROW WITH TIES
CREATE INDEX label_maps_sub_idx ON label_maps (kind, cat, sub);
VACUUM (FREEZE, ANALYZE) label_maps;
SET enable_memoize = off;
SET enable_material = off;

\set q_nl_only 'SELECT ''a'' AS mode, sub.mapped, count(*) AS n FROM facts f JOIN (SELECT e.id, rm.mapped FROM entities e JOIN LATERAL (SELECT lm.mapped FROM label_maps lm WHERE lm.kind = e.kind AND lm.cat = ''cat_0'' ORDER BY lm.sub FETCH FIRST 1 ROW ONLY) rm ON true OFFSET 0) sub ON sub.id = f.entity_id GROUP BY sub.mapped UNION ALL SELECT ''b'' AS mode, sub.mapped, count(*) AS n FROM facts f JOIN (SELECT e.id, rm.mapped FROM entities e JOIN LATERAL (SELECT lm.mapped FROM label_maps lm WHERE lm.kind = e.kind AND lm.cat = ''cat_0'' ORDER BY lm.sub FETCH FIRST 1 ROW ONLY) rm ON true OFFSET 0) sub ON sub.id = f.entity_id GROUP BY sub.mapped'
SELECT (check_parity(:'q_nl_only')).*, (lm_lookup_info(:'q_nl_only')).shared_lookups;

\set q_nl_ties 'SELECT ''only'' AS mode, sub.mapped, count(*) AS n FROM facts f JOIN (SELECT e.id, rm.mapped FROM entities e JOIN LATERAL (SELECT lm.mapped FROM label_maps lm WHERE lm.kind = e.kind AND lm.cat = ''cat_0'' ORDER BY lm.sub FETCH FIRST 1 ROW ONLY) rm ON true OFFSET 0) sub ON sub.id = f.entity_id GROUP BY sub.mapped UNION ALL SELECT ''ties'' AS mode, sub.mapped, count(*) AS n FROM facts f JOIN (SELECT e.id, rm.mapped FROM entities e JOIN LATERAL (SELECT lm.mapped FROM label_maps lm WHERE lm.kind = e.kind AND lm.cat = ''cat_0'' ORDER BY lm.sub FETCH FIRST 1 ROW WITH TIES) rm ON true OFFSET 0) sub ON sub.id = f.entity_id GROUP BY sub.mapped'
SELECT (check_parity(:'q_nl_ties')).*, (lm_lookup_info(:'q_nl_ties')).shared_lookups;

RESET enable_memoize;
RESET enable_material;

-- 6) Genuinely fused timestamp Two-Level Aggregate: fuses when quiet, refuses fusion when dim qual OR spine_keys may raise (22012 vs 22008)
CREATE TABLE ts_facts (
  id bigint PRIMARY KEY,
  ts timestamp NOT NULL,
  dim text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO ts_facts (id, ts, dim)
SELECT g,
       CASE WHEN g = 1 THEN TIMESTAMP '4713-01-01 BC'
            ELSE TIMESTAMP '2025-01-01' + (g || ' hours')::interval END,
       'dim_' || (g % 3)
FROM generate_series(1, 10000) g;
CREATE INDEX ts_facts_sift_idx ON ts_facts USING sift_col (id, ts, dim);
VACUUM (FREEZE, ANALYZE) ts_facts;

CREATE FUNCTION ts_fuse_info(q text)
RETURNS TABLE (shared_scans int, two_level int) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	shared_scans := 0;
	two_level := 0;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q LOOP
		IF l ~ 'Aggregates Sharing Scan: 2' THEN shared_scans := shared_scans + 1; END IF;
		IF l ~ 'Custom Scan \(Sift Two-Level Aggregate\)' THEN two_level := two_level + 1; END IF;
	END LOOP;
	RETURN NEXT;
EXCEPTION WHEN OTHERS THEN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift Two-Level Aggregate\)' THEN two_level := two_level + 1; END IF;
	END LOOP;
	RETURN NEXT;
END $$;

-- Safe spine (x = 1) + safe timestamp rows genuinely fuses inner arm of Sift Two-Level Aggregate with arm1
UPDATE d_dim SET x = 1;
\set q_two_ts_fused 'SELECT ''arm1'' AS src, dim, count(*)::numeric AS n FROM ts_facts WHERE id > 1 GROUP BY dim UNION ALL (WITH spine AS (SELECT d FROM d_dim WHERE x > 0), per_fact AS (SELECT f.id, f.dim, date_trunc(''millennium'', f.ts) AS m, count(*) AS c FROM ts_facts f WHERE f.id > 1 GROUP BY f.id, f.dim, date_trunc(''millennium'', f.ts)) SELECT ''arm2'' AS src, pf.dim, sum(pf.c) AS n FROM spine s JOIN per_fact pf ON pf.dim = s.d GROUP BY pf.dim)'
SELECT (check_parity(:'q_two_ts_fused')).*, (ts_fuse_info(:'q_two_ts_fused')).*;

-- Raising dim qual (WHERE 1 / x > 0) AND raising spine_keys (ON pf.dim = 'dim_' || (1 / s.x)::text) must match PG 22012 (not fused 22008)
UPDATE d_dim SET x = 0;
\set q_two_ts_qual_raise 'SELECT ''arm1'' AS src, dim, count(*)::numeric AS n FROM ts_facts WHERE id > 0 GROUP BY dim UNION ALL (WITH spine AS (SELECT d FROM d_dim WHERE 1 / x > 0), per_fact AS (SELECT f.id, f.dim, date_trunc(''millennium'', f.ts) AS m, count(*) AS c FROM ts_facts f WHERE f.id > 0 GROUP BY f.id, f.dim, date_trunc(''millennium'', f.ts)) SELECT ''arm2'' AS src, pf.dim, sum(pf.c) AS n FROM spine s JOIN per_fact pf ON pf.dim = s.d GROUP BY pf.dim)'
SELECT (ts_fuse_info(:'q_two_ts_qual_raise')).two_level,
       outcome(:'q_two_ts_qual_raise', true) AS ts_qual_on,
       outcome(:'q_two_ts_qual_raise', false) AS ts_qual_off;

\set q_two_ts_key_raise 'SELECT ''arm1'' AS src, dim, count(*)::numeric AS n FROM ts_facts WHERE id > 0 GROUP BY dim UNION ALL (WITH spine AS (SELECT d, x FROM d_dim), per_fact AS (SELECT f.id, f.dim, date_trunc(''millennium'', f.ts) AS m, count(*) AS c FROM ts_facts f WHERE f.id > 0 GROUP BY f.id, f.dim, date_trunc(''millennium'', f.ts)) SELECT ''arm2'' AS src, pf.dim, sum(pf.c) AS n FROM spine s JOIN per_fact pf ON pf.dim = (''dim_'' || (1 / s.x)::text) GROUP BY pf.dim)'
SELECT (ts_fuse_info(:'q_two_ts_key_raise')).two_level,
       outcome(:'q_two_ts_key_raise', true) AS ts_key_on,
       outcome(:'q_two_ts_key_raise', false) AS ts_key_off;

-- 7) 3-arm Append: arm1(ts_facts) UNION ALL arm2(Sift Two-Level Aggregate on other_facts) UNION ALL arm3(ts_facts date_trunc)
-- plan_may_raise must inspect Two-Level Aggregate spine_keys, match_quals, and post_quals (22012 vs fused 22008), while quiet control still fuses.
CREATE TABLE other_facts (
  id bigint PRIMARY KEY,
  dim text NOT NULL,
  pad text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO other_facts (id, dim, pad)
SELECT g, 'dim_' || (g % 3), repeat('x', 300) FROM generate_series(1, 10000) g;
CREATE INDEX other_facts_sift_idx ON other_facts USING sift_col (id, dim);
VACUUM (FREEZE, ANALYZE) other_facts;

UPDATE d_dim SET x = 1;
\set q_3arm_quiet 'SELECT ''arm1'' AS src, dim, count(*)::numeric AS n FROM ts_facts WHERE id > 1 GROUP BY dim UNION ALL (WITH spine AS (SELECT d, x FROM d_dim), per_fact AS (SELECT f.id, f.dim, count(*) AS c FROM other_facts f GROUP BY f.id, f.dim) SELECT ''arm2'' AS src, pf.dim, sum(pf.c) AS n FROM spine s LEFT JOIN per_fact pf ON pf.dim = (s.d || '''') AND (pf.c > 0 OR s.d <> '''') WHERE (coalesce(pf.c, 1) > 0 OR s.d <> '''') GROUP BY pf.dim) UNION ALL SELECT ''arm3'' AS src, dim, count(*)::numeric AS n FROM ts_facts WHERE id > 1 GROUP BY dim, date_trunc(''millennium'', ts)'
SELECT (check_parity(:'q_3arm_quiet')).*, (ts_fuse_info(:'q_3arm_quiet')).*;

UPDATE d_dim SET x = 0;
\set q_3arm_spine_key 'SELECT ''arm1'' AS src, dim, count(*)::numeric AS n FROM ts_facts WHERE id > 1 GROUP BY dim UNION ALL (WITH spine AS (SELECT d, x FROM d_dim), per_fact AS (SELECT f.id, f.dim, count(*) AS c FROM other_facts f GROUP BY f.id, f.dim) SELECT ''arm2'' AS src, pf.dim, sum(pf.c) AS n FROM spine s JOIN per_fact pf ON pf.dim = (''dim_'' || (1 / s.x)::text) GROUP BY pf.dim) UNION ALL SELECT ''arm3'' AS src, dim, count(*)::numeric AS n FROM ts_facts WHERE id > 0 GROUP BY dim, date_trunc(''millennium'', ts)'
SELECT (ts_fuse_info(:'q_3arm_spine_key')).two_level,
       outcome(:'q_3arm_spine_key', true) AS spine_key_on,
       outcome(:'q_3arm_spine_key', false) AS spine_key_off;

\set q_3arm_match_qual 'SELECT ''arm1'' AS src, dim, count(*)::numeric AS n FROM ts_facts WHERE id > 1 GROUP BY dim UNION ALL (WITH spine AS (SELECT d, x FROM d_dim), per_fact AS (SELECT f.id, f.dim, count(*) AS c FROM other_facts f GROUP BY f.id, f.dim) SELECT ''arm2'' AS src, pf.dim, sum(pf.c) AS n FROM spine s JOIN per_fact pf ON pf.dim = s.d AND (pf.c / s.x) > 0 GROUP BY pf.dim) UNION ALL SELECT ''arm3'' AS src, dim, count(*)::numeric AS n FROM ts_facts WHERE id > 0 GROUP BY dim, date_trunc(''millennium'', ts)'
SELECT (ts_fuse_info(:'q_3arm_match_qual')).two_level,
       outcome(:'q_3arm_match_qual', true) AS match_qual_on,
       outcome(:'q_3arm_match_qual', false) AS match_qual_off;

\set q_3arm_post_qual 'SELECT ''arm1'' AS src, dim, count(*)::numeric AS n FROM ts_facts WHERE id > 1 GROUP BY dim UNION ALL (WITH spine AS (SELECT d, x FROM d_dim), per_fact AS (SELECT f.id, f.dim, count(*) AS c FROM other_facts f GROUP BY f.id, f.dim) SELECT ''arm2'' AS src, pf.dim, sum(pf.c) AS n FROM spine s LEFT JOIN per_fact pf ON pf.dim = s.d WHERE (coalesce(pf.c, 1) / s.x) > 0 GROUP BY pf.dim) UNION ALL SELECT ''arm3'' AS src, dim, count(*)::numeric AS n FROM ts_facts WHERE id > 0 GROUP BY dim, date_trunc(''millennium'', ts)'
SELECT (ts_fuse_info(:'q_3arm_post_qual')).two_level,
       outcome(:'q_3arm_post_qual', true) AS post_qual_on,
       outcome(:'q_3arm_post_qual', false) AS post_qual_off;

DROP TABLE other_facts;
DROP FUNCTION ts_fuse_info(text);
DROP TABLE ts_facts;

-- 8) two_run_preagg bailout (!ok && k == 0 && grans_preagg == grans0 && hash == NULL) must exit PG_TRY()
--    cleanly (and close ist->star in PG_FINALLY) so a subsequent error (1 / (count(*) - count(*))) catches 22012.
CREATE TABLE preagg_bail_facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  pad text NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO preagg_bail_facts (id, entity_id, pad, doc)
SELECT g,
       ((g - 1) % 50) + 1,
       repeat('x', 300),
       jsonb_build_object(
         'items', jsonb_build_array(
           jsonb_build_object('cat', 'cat_' || (g % 3), 'score', (g % 7) + 1.0),
           jsonb_build_object('cat', 'cat_' || ((g + 1) % 3), 'score', ((g + 1) % 7) + 1.0)
         )
       )
FROM generate_series(1, 10000) g;
CREATE INDEX preagg_bail_facts_sift_idx ON preagg_bail_facts USING sift_col (entity_id, id, doc)
WITH (paths = 'doc.items[]{cat astext, score float8}', buckets = 'doc.items[].score: [3.0, 5.0]');
VACUUM (FREEZE, ANALYZE) preagg_bail_facts;

\set q_preagg_bail 'SELECT cat, count(DISTINCT id), round(avg(s)::numeric, 4), 1 / (count(*) - count(*)) FROM (SELECT f.id, it.cat, avg(it.score) AS s FROM preagg_bail_facts f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->''items'') AS it(cat text, score float8) WHERE (f.id % 2) = 0 GROUP BY f.id, it.cat) pf GROUP BY cat'
SELECT (cte_plan_info(:'q_preagg_bail')).two_level;

SET client_min_messages = notice;
DO $$
BEGIN
	PERFORM 1 / (count(*) - count(*))
	FROM (
		SELECT f.id, it.cat, avg(it.score) AS s
		FROM preagg_bail_facts f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(cat text, score float8)
		WHERE (f.id % 2) = 0
		GROUP BY f.id, it.cat
	) pf
	GROUP BY cat;
	RAISE EXCEPTION 'expected division_by_zero';
EXCEPTION WHEN division_by_zero THEN
	RAISE NOTICE 'caught 22012 after two_run_preagg bailout';
END $$;

DO $$
DECLARE l text; got_two bool := false;
BEGIN
	SET LOCAL sift.agg_force = on;
	FOR l IN EXECUTE $q$EXPLAIN (COSTS OFF)
		SELECT cat, count(DISTINCT id), round(avg(s)::numeric, 4), 1 / (count(*) - count(*))
		FROM (
			SELECT f.id, it.cat, avg(it.score) AS s
			FROM preagg_bail_facts f
			JOIN entities e ON e.id = f.entity_id
			CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(cat text, score float8)
			WHERE (f.id % 2) = 0 AND e.kind = 'kind_0'
			GROUP BY f.id, it.cat
		) pf
		GROUP BY cat$q$
	LOOP
		IF l ~ 'Custom Scan \(Sift Two-Level Aggregate\)' THEN got_two := true; END IF;
	END LOOP;
	IF NOT got_two THEN RAISE EXCEPTION 'expected Sift Two-Level Aggregate for star bailout'; END IF;
	PERFORM 1 / (count(*) - count(*))
	FROM (
		SELECT f.id, it.cat, avg(it.score) AS s
		FROM preagg_bail_facts f
		JOIN entities e ON e.id = f.entity_id
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(cat text, score float8)
		WHERE (f.id % 2) = 0 AND e.kind = 'kind_0'
		GROUP BY f.id, it.cat
	) pf
	GROUP BY cat;
	RAISE EXCEPTION 'expected division_by_zero';
EXCEPTION WHEN division_by_zero THEN
	RAISE NOTICE 'caught 22012 after star two_run_preagg bailout';
END $$;
SET client_min_messages = warning;

DROP TABLE preagg_bail_facts;
DROP FUNCTION cte_plan_info(text);
DROP FUNCTION lm_lookup_info(text);
DROP FUNCTION outcome(text, bool);
DROP FUNCTION check_parity(text);
DROP TABLE facts, d_dim, label_maps, entities;
RESET ALL;

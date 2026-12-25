-- Regression test: warm planning of a multi-arm UNION ALL two-level CTE
-- query with post-build L0 rows must not re-read col_idx O(passes x arms)
-- times or re-run a duplicate mark_dimensions=false CTE planning pass when
-- the identical variant was already evaluated and declined on cost.

SET client_min_messages = warning;
LOAD 'pg_sift';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET random_page_cost = 1.1;

CREATE SCHEMA readiness_memo_no_dup_pass;
SET search_path TO readiness_memo_no_dup_pass, public;

CREATE FUNCTION pg_temp.plan_work() RETURNS text
  AS 'pg_sift', 'sift_test_plan_work' LANGUAGE C;

CREATE TABLE ents (id int PRIMARY KEY, kind text NOT NULL, name text NOT NULL);
CREATE TABLE mem2 (k2 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE maps (id int PRIMARY KEY, kind text NOT NULL, k1 text NOT NULL, k2 text NOT NULL, tag text);
CREATE TABLE facts (
  id bigint PRIMARY KEY,
  ent_id int NOT NULL,
  d date NOT NULL,
  doc jsonb NOT NULL
);

INSERT INTO ents SELECT e, 'k' || (e % 3), 'e' || e FROM generate_series(1, 1500) e;
INSERT INTO mem2 SELECT 1, e FROM generate_series(1, 1200) e;
CREATE UNIQUE INDEX mem2_pk ON mem2 (ent_id, k2);
CREATE INDEX mem2_k2 ON mem2 (k2, ent_id);

INSERT INTO maps
SELECT i, 'k' || (i % 3), 'a' || ((i / 3) % 10), 'b' || ((i / 30) % 10), 'tag_' || (i % 20)
FROM generate_series(0, 299) i;
CREATE UNIQUE INDEX maps_key ON maps (kind, k1, k2) INCLUDE (tag);
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

INSERT INTO facts
SELECT i::bigint,
       1 + ((i - 1) % 1500),
       date '2024-01-01' + ((i * 17) % 400),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'a' || (i % 10), 'k2', 'b' || ((i / 10) % 10), 'val', (1 + i % 9)::float8)
       ))
FROM generate_series(1, 12000) i;

CREATE INDEX by_day ON facts (ent_id, d);
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, doc)
  WITH (key_order = 'd, ent_id', paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}', preagg = 'off');
CREATE INDEX scope_b ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem2(ent_id, k2)', refresh = 'manual');
CREATE INDEX preagg_day ON facts USING sift_preagg (ent_id, d)
  WITH (base = col_idx, unnest = 'doc.items', dims = tag, measures = 'avg(val), count(val), per_fact', granularity = granule,
        list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (tag) where tag IS NOT NULL bypass doc.fixed');

-- Post-build L0 insert
INSERT INTO facts
SELECT (20000 + i)::bigint, 1 + (i % 1500), date '2025-01-01' + (i % 28),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'a1', 'k2', 'b1', 'val', 7.0::float8)
       ))
FROM generate_series(1, 20) i;

ANALYZE ents, mem2, maps, facts;

\set q1 'WITH ent_scope AS MATERIALIZED (SELECT e.id, e.kind, e.name FROM ents e WHERE e.id IN (SELECT m2.ent_id FROM mem2 m2 WHERE m2.k2 = 1) AND e.id = 1), periods AS (SELECT * FROM (VALUES (''cur'', daterange(''2025-01-01'',''2025-01-01'',''[]'')), (''prev'', daterange(''2024-01-01'',''2024-01-01'',''[]''))) AS p(period, rng)), base_f AS NOT MATERIALIZED (SELECT f.id, f.ent_id, f.doc, e.kind, ''cur''::text AS period FROM facts f JOIN ent_scope e ON e.id = f.ent_id WHERE f.d >= date ''2025-01-01'' AND f.d <= date ''2025-01-01'' UNION ALL SELECT f.id, f.ent_id, f.doc, e.kind, ''prev''::text AS period FROM facts f JOIN ent_scope e ON e.id = f.ent_id WHERE f.d >= date ''2024-01-01'' AND f.d <= date ''2024-01-01''), mapped AS NOT MATERIALIZED (SELECT f.id, f.ent_id, f.period, CASE WHEN f.doc ? ''fixed'' THEN it.tag ELSE mp.tag END AS tag, it.k2 AS sub, it.val FROM base_f f JOIN LATERAL (SELECT x.k1, x.k2, x.tag, x.val FROM jsonb_to_recordset(f.doc->''items'') AS x(k1 text, k2 text, tag text, val float8) WHERE x.val IS NOT NULL) it ON true LEFT JOIN LATERAL (SELECT m.tag FROM maps m WHERE m.kind = f.kind AND m.k1 = it.k1 AND m.k2 = it.k2 AND m.tag IS NOT NULL AND NOT (f.doc ? ''fixed'') LIMIT 1) mp ON true), per_fact AS (SELECT id, ent_id, period, tag, sub, avg(val) AS v, count(id) AS n FROM mapped WHERE tag IS NOT NULL GROUP BY id, ent_id, period, tag, sub), grouped AS (SELECT p.period, coalesce(pf.tag, ''all'') AS tag, pf.sub, round(avg(pf.v)::numeric, 6) AS avg_v, sum(pf.n)::bigint AS cnt, count(DISTINCT pf.id) AS facts_cnt FROM periods p LEFT JOIN per_fact pf ON pf.period = p.period GROUP BY p.period, coalesce(pf.tag, ''all''), pf.sub) SELECT * FROM grouped ORDER BY period, tag, sub'

\set q3 'WITH ent_scope AS MATERIALIZED (SELECT e.id, e.kind, e.name FROM ents e WHERE e.id IN (SELECT m2.ent_id FROM mem2 m2 WHERE m2.k2 = 1) AND e.id = 1), periods AS (SELECT * FROM (VALUES (''cur'', daterange(''2025-01-01'',''2025-01-01'',''[]'')), (''prev'', daterange(''2024-01-01'',''2024-01-01'',''[]''))) AS p(period, rng)), base_f AS NOT MATERIALIZED (SELECT f.id, f.ent_id, f.doc, e.kind, ''cur''::text AS period FROM facts f JOIN ent_scope e ON e.id = f.ent_id WHERE f.d >= date ''2025-01-01'' AND f.d <= date ''2025-01-01'' UNION ALL SELECT f.id, f.ent_id, f.doc, e.kind, ''prev''::text AS period FROM facts f JOIN ent_scope e ON e.id = f.ent_id WHERE f.d >= date ''2024-01-01'' AND f.d <= date ''2024-01-01''), mapped AS NOT MATERIALIZED (SELECT f.id, f.ent_id, f.period, CASE WHEN f.doc ? ''fixed'' THEN it.tag ELSE mp.tag END AS tag, it.k2 AS sub, it.val FROM base_f f JOIN LATERAL (SELECT x.k1, x.k2, x.tag, x.val FROM jsonb_to_recordset(f.doc->''items'') AS x(k1 text, k2 text, tag text, val float8) WHERE x.val IS NOT NULL) it ON true LEFT JOIN LATERAL (SELECT m.tag FROM maps m WHERE m.kind = f.kind AND m.k1 = it.k1 AND m.k2 = it.k2 AND m.tag IS NOT NULL AND NOT (f.doc ? ''fixed'') LIMIT 1) mp ON true), per_fact AS (SELECT * FROM (SELECT id, ent_id, period, tag, sub, avg(val) AS v, count(id) AS n FROM mapped WHERE tag IS NOT NULL GROUP BY id, ent_id, period, tag, sub UNION ALL SELECT id, ent_id, period, tag, NULL::text AS sub, avg(val) AS v, count(id) AS n FROM mapped WHERE tag IS NOT NULL GROUP BY id, ent_id, period, tag) t1 UNION ALL SELECT id, ent_id, period, NULL::text AS tag, NULL::text AS sub, avg(val) AS v, count(id) AS n FROM mapped GROUP BY id, ent_id, period), grouped AS (SELECT p.period, coalesce(pf.tag, ''all'') AS tag, pf.sub, round(avg(pf.v)::numeric, 6) AS avg_v, sum(pf.n)::bigint AS cnt, count(DISTINCT pf.id) AS facts_cnt FROM periods p LEFT JOIN per_fact pf ON pf.period = p.period GROUP BY p.period, coalesce(pf.tag, ''all''), pf.sub) SELECT * FROM grouped ORDER BY period, tag, sub'

-- Bidirectional EXCEPT ALL parity on 3-arm query (ON vs OFF)
CREATE TEMP TABLE _on3 AS :q3;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE _off3 AS :q3;
SET sift.enable_agg = on;
SET sift.enable_scan = on;

SELECT count(*) = 0 AS parity_ok FROM (
  (SELECT * FROM _on3 EXCEPT ALL SELECT * FROM _off3)
  UNION ALL
  (SELECT * FROM _off3 EXCEPT ALL SELECT * FROM _on3)
) d;

CREATE TEMP TABLE _m (
  col_1arm_on int,
  col_3arm_on int,
  col_3arm_off int,
  passes_3arm_on int
);
INSERT INTO _m VALUES (0, 0, 0, 0);

-- Warm & measure 1-arm Sift ON
EXPLAIN (BUFFERS, COSTS) :q1 \g /dev/null
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_stat_reset() \g /dev/null
EXPLAIN (BUFFERS, COSTS) :q1 \g /dev/null
SELECT pg_stat_force_next_flush() \g /dev/null
UPDATE _m SET col_1arm_on = COALESCE((SELECT idx_blks_hit::int FROM pg_statio_user_indexes WHERE schemaname = 'readiness_memo_no_dup_pass' AND indexrelname = 'col_idx'), 0);

-- Warm & measure 3-arm Sift ON
EXPLAIN (BUFFERS, COSTS) :q3 \g /dev/null
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_stat_reset() \g /dev/null
EXPLAIN (BUFFERS, COSTS) :q3 \g /dev/null
UPDATE _m SET passes_3arm_on = split_part(pg_temp.plan_work(), ',', 6)::int;
SELECT pg_stat_force_next_flush() \g /dev/null
UPDATE _m SET col_3arm_on = COALESCE((SELECT idx_blks_hit::int FROM pg_statio_user_indexes WHERE schemaname = 'readiness_memo_no_dup_pass' AND indexrelname = 'col_idx'), 0);

-- Warm & measure 3-arm Sift OFF
SET sift.enable_agg = off;
SET sift.enable_scan = off;
EXPLAIN (BUFFERS, COSTS) :q3 \g /dev/null
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_stat_reset() \g /dev/null
EXPLAIN (BUFFERS, COSTS) :q3 \g /dev/null
SELECT pg_stat_force_next_flush() \g /dev/null
UPDATE _m SET col_3arm_off = COALESCE((SELECT idx_blks_hit::int FROM pg_statio_user_indexes WHERE schemaname = 'readiness_memo_no_dup_pass' AND indexrelname = 'col_idx'), 0);

SELECT col_1arm_on <= 2 AS arm1_ok,
       col_3arm_on <= 2 AS arm3_ok,
       col_3arm_off <= 2 AS arm3_off_ok,
       passes_3arm_on <= 3 AS no_dup_pass
FROM _m;

DROP TABLE _on3, _off3, _m;
DROP FUNCTION pg_temp.plan_work();
DROP SCHEMA readiness_memo_no_dup_pass CASCADE;

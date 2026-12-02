-- Warm planning buffer cache (lazy card SEC_ZONES, scope_dir_gen tolerance, cached scope map_meas, DDL safety)
-- and fact_probe()/key_prune() parity across multi-table/LATERAL join spines.
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

-- Part 1: Warm planning shared hits across L0 inserts, scope refresh, and DDL transitions
CREATE TABLE pbp_grp (item_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (item_id, grp_id)) WITH (autovacuum_enabled = false);
INSERT INTO pbp_grp SELECT i, 1 + i % 10 FROM generate_series(1, 200) i;

CREATE TABLE pbp_ev (
	id int PRIMARY KEY,
	item_id int NOT NULL,
	ts date NOT NULL,
	c1 int NOT NULL,
	c2 int NOT NULL,
	c3 int NOT NULL,
	c4 int NOT NULL,
	val float8 NOT NULL,
	meta jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO pbp_ev
SELECT i, 1 + (i * 37) % 200, DATE '2025-01-01' + (i % 90), i % 7, i % 11, i % 13, i % 17,
       (i % 100) * 0.5, jsonb_build_object('k1', (i % 19) + 0.5, 'k2', (i % 23) + 0.25)
FROM generate_series(1, 8000) i;

CREATE INDEX pbp_ev_col ON pbp_ev USING sift_col (id, item_id, ts, c1, c2, c3, c4, val, meta)
WITH (key_order = 'item_id, ts', paths = 'meta.* float8', scope = 'grp_id: item_id -> pbp_grp(item_id, grp_id)', track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) pbp_ev, pbp_grp;

CREATE FUNCTION pg_temp.plan_bufs(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (BUFFERS, FORMAT JSON) ' || q INTO j;
	RETURN coalesce((j->0->'Planning'->>'Shared Hit Blocks')::int, 0) +
	       coalesce((j->0->'Planning'->>'Shared Read Blocks')::int, 0);
END $$;

CREATE FUNCTION pg_temp.same_vs_off(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE d bigint;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE format('CREATE TEMP TABLE r_on ON COMMIT DROP AS %s', q);
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE r_off ON COMMIT DROP AS %s', q);
	RESET sift.enable_agg;
	SELECT count(*) INTO d FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) x;
	DROP TABLE r_on, r_off;
	RETURN d = 0;
END $$;

\set q_scope 'SELECT date_trunc(''month'', e.ts) AS m, count(*) AS n, sum((e.meta->>''k1'')::float8) AS s1, sum(e.val) AS s2 FROM pbp_ev e JOIN pbp_grp g ON g.item_id = e.item_id WHERE g.grp_id = 3 GROUP BY 1'
\set q_c3    'SELECT c3, count(*) AS n, sum(val) AS s FROM pbp_ev WHERE c3 BETWEEN 2 AND 5 GROUP BY c3'

-- Cold plan populates snapshot + lazy ts zones + scope map_meas; second (warm) plan cuts shared hits sharply.
SELECT pg_temp.plan_bufs(:'q_scope') AS cold_scope,
       pg_temp.plan_bufs(:'q_scope') AS warm_scope \gset
SELECT :cold_scope > 150 AS cold_populated,
       :warm_scope < :cold_scope / 2 AND :warm_scope <= 80 AS warm_low_hits;

-- Unreferenced column c3 loads its SEC_ZONES lazily on first reference, then warm drops to <= 4 blocks.
SELECT pg_temp.plan_bufs(:'q_c3') AS cold_c3,
       pg_temp.plan_bufs(:'q_c3') AS warm_c3 \gset
SELECT :cold_c3 > :warm_c3 AS c3_lazy_loaded,
       :warm_c3 <= 4 AS c3_warm_low_hits;

-- Small L0 insert stays within card_view tolerance window; warm re-plan stays at baseline warm hits.
INSERT INTO pbp_ev VALUES (8001, 3, DATE '2025-01-10', 1, 2, 3, 4, 1.25, '{"k1":2.5,"k2":1.5}');
SELECT pg_temp.plan_bufs(:'q_scope') AS l0_first,
       pg_temp.plan_bufs(:'q_scope') AS l0_warm \gset
SELECT :l0_first - :warm_scope < (:cold_scope - :warm_scope) / 2 AS post_l0_no_full_rebuild,
       :l0_warm <= :warm_scope + 4 AS post_l0_warm_low_hits,
       pg_temp.same_vs_off(:'q_scope') AS post_l0_parity;

-- Scope refresh ticks scope_dir_gen without invalidating card_view; warm re-plan stays at baseline warm hits.
UPDATE pbp_grp SET grp_id = 3 WHERE item_id = 1;
VACUUM pbp_ev;
SELECT pg_temp.plan_bufs(:'q_scope') AS refresh_first,
       pg_temp.plan_bufs(:'q_scope') AS refresh_warm \gset
SELECT :refresh_first - :warm_scope < (:cold_scope - :warm_scope) / 2 AS post_refresh_no_full_rebuild,
       :refresh_warm <= :warm_scope + 4 AS post_refresh_warm_low_hits,
       pg_temp.same_vs_off(:'q_scope') AS post_refresh_parity;

-- DDL safety for lazy card_view: REINDEX, TRUNCATE + reload, ALTER TABLE on sift_table, and DROP.
REINDEX INDEX pbp_ev_col;
SELECT pg_temp.same_vs_off(:'q_c3') AS post_reindex_parity;

TRUNCATE pbp_ev;
INSERT INTO pbp_ev
SELECT i, 1 + (i * 37) % 200, DATE '2025-02-01' + (i % 30), i % 7, i % 11, i % 13, i % 17,
       (i % 50) * 0.5, jsonb_build_object('k1', (i % 19) + 0.5)
FROM generate_series(1, 500) i;
SELECT pg_temp.same_vs_off(:'q_c3') AS post_truncate_parity;

CREATE TABLE pbp_tbl (id int NOT NULL, grp int NOT NULL, c1 int NOT NULL, c2 int NOT NULL, v float8 NOT NULL) USING sift_table;
INSERT INTO pbp_tbl SELECT i, i % 10, i % 5, i % 7, i * 0.5 FROM generate_series(1, 1000) i;
ANALYZE pbp_tbl;
SELECT pg_temp.same_vs_off('SELECT grp, sum(v) AS s FROM pbp_tbl WHERE c1 = 2 GROUP BY grp') AS tbl_pre_alter_parity;
ALTER TABLE pbp_tbl ADD COLUMN c3 int DEFAULT 7;
SELECT pg_temp.same_vs_off('SELECT grp, sum(v) AS s, sum(c3) AS s3 FROM pbp_tbl WHERE c2 = 3 GROUP BY grp') AS tbl_post_alter_parity;
DROP TABLE pbp_tbl;

-- Part 2: Multi-table & LATERAL NestPath/HashPath fact_probe() + key_prune() parity vs sift.enable_agg = off
CREATE TABLE pbp_d1 (id int PRIMARY KEY, tag jsonb NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pbp_d1 SELECT i, jsonb_build_object('tier', CASE WHEN i <= 2 THEN 'tier_a' WHEN i <= 30 THEN 'tier_b' ELSE 'tier_c' END) FROM generate_series(1, 60) i;

CREATE TABLE pbp_d2 (k text PRIMARY KEY, grp text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pbp_d2 SELECT 'k' || i, 'g' || (i % 3) FROM generate_series(0, 7) i;

CREATE TABLE pbp_fact (id int PRIMARY KEY, d1_id int NOT NULL, k text NOT NULL, ts date NOT NULL, amount float8 NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pbp_fact SELECT i, 1 + (i - 1) % 60, 'k' || (i % 8), DATE '2025-01-01' + (i - 1) / 200, 1 + (i % 17) FROM generate_series(1, 24000) i;
CREATE INDEX pbp_fact_btree ON pbp_fact (d1_id, ts);
CREATE INDEX pbp_fact_col ON pbp_fact USING sift_col (id, d1_id, k, ts, amount) WITH (key_order = 'd1_id, ts');
SET default_statistics_target = 1000;
VACUUM (FREEZE, ANALYZE) pbp_fact, pbp_d1, pbp_d2;
RESET default_statistics_target;

\set q_multi 'SELECT d2.grp, count(*) AS n, sum(f.amount) AS s FROM pbp_d1 d1 JOIN pbp_fact f ON f.d1_id = d1.id JOIN pbp_d2 d2 ON d2.k = f.k WHERE d1.tag->>''tier'' = ''tier_b'' AND f.ts >= DATE ''2025-02-01'' AND f.ts < DATE ''2025-02-15'' GROUP BY d2.grp ORDER BY d2.grp'
\set q_semi  'SELECT d2.grp, count(*) AS n, sum(f.amount) AS s FROM pbp_fact f JOIN pbp_d2 d2 ON d2.k = f.k WHERE f.d1_id IN (SELECT id FROM pbp_d1 WHERE tag->>''tier'' = ''tier_b'') GROUP BY d2.grp ORDER BY d2.grp'
\set q_lat1  'SELECT d2.grp, count(*) AS n, sum(f.amount) AS s FROM pbp_d1 d1 JOIN pbp_fact f ON f.d1_id = d1.id LEFT JOIN LATERAL (SELECT grp FROM pbp_d2 WHERE k = f.k LIMIT 1) d2 ON true WHERE d1.tag->>''tier'' = ''tier_b'' GROUP BY d2.grp ORDER BY d2.grp'
\set q_lat2  'SELECT l.k, sum(l.n) AS n, sum(l.s) AS s FROM pbp_d1 d1 CROSS JOIN LATERAL (SELECT f.k, count(*) AS n, sum(f.amount) AS s FROM pbp_fact f WHERE f.d1_id = d1.id GROUP BY f.k) l WHERE d1.tag->>''tier'' = ''tier_b'' GROUP BY l.k ORDER BY l.k'

SELECT pg_temp.same_vs_off(:'q_multi') AS multi_default,
       pg_temp.same_vs_off(:'q_semi')  AS semi_default,
       pg_temp.same_vs_off(:'q_lat1')  AS lateral_inner_default,
       pg_temp.same_vs_off(:'q_lat2')  AS lateral_subquery_default;

-- Exercise NestPath spine explicitly
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT pg_temp.same_vs_off(:'q_multi') AS multi_nestpath,
       pg_temp.same_vs_off(:'q_lat1')  AS lateral_nestpath;
RESET enable_hashjoin;
RESET enable_mergejoin;

-- Exercise HashPath spine explicitly
SET enable_nestloop = off;
SET enable_mergejoin = off;
SELECT pg_temp.same_vs_off(:'q_multi') AS multi_hashpath,
       pg_temp.same_vs_off(:'q_semi')  AS semi_hashpath;
RESET enable_nestloop;
RESET enable_mergejoin;

DROP FUNCTION pg_temp.plan_bufs(text), pg_temp.same_vs_off(text);
DROP TABLE pbp_fact, pbp_d2, pbp_d1, pbp_ev, pbp_grp;
DROP EXTENSION pg_sift;

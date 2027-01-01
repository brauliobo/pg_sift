\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
-- Parallel sift_preagg builds with granule links must allocate and grow
-- seen_payloads in the claim/build lifetime context rather than the per-batch
-- payload context reset between granules.
SET client_min_messages = warning;

CREATE EXTENSION IF NOT EXISTS pg_sift_test;
CREATE SCHEMA derived_preagg_par_granule_links_t;
SET search_path = derived_preagg_par_granule_links_t, public;

SET max_parallel_maintenance_workers = 2;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE facts (
	id int NOT NULL,
	ent_id int NOT NULL,
	dt date NOT NULL,
	cat int NOT NULL,
	amount int NOT NULL
) WITH (parallel_workers = 0, autovacuum_enabled = off);

-- 4,096 rows across 2 time-slice parts x 16 granules each (32 granules total)
-- so each parallel participant processes >8 granules per claim, exercising both
-- multi-granule claim execution and more shared payloads than the first size of their set.
INSERT INTO facts
SELECT
	g,
	((g - 1) / 64) + 1,
	DATE '2025-01-01' + ((g - 1) / 2048),
	((g - 1) % 8) + 1,
	(g % 19) + 1
FROM generate_series(1, 4096) g;

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_col ON facts USING sift_col (dt, ent_id, cat, amount)
	WITH (key_order = 'dt, ent_id', time_slice = '1 day', preagg = 'off');

ALTER TABLE facts SET (parallel_workers = 2);

SELECT 'base_parts', count(*) = 2 AND min(granules) = 16
FROM sift.parts('facts_col') WHERE level > 0;

CREATE INDEX facts_pa_granule ON facts USING sift_preagg (ent_id, dt, cat)
	WITH (base = 'facts_col', measures = 'count(*), sum(amount)', granularity = 'granule');

SELECT 'granule_workers', workers_launched > 0 FROM sift._test_build_stats();
SELECT 'granule_check', count(*) = 0
FROM sift.check('derived_preagg_par_granule_links_t.facts_pa_granule', true);

CREATE TEMP TABLE g_on AS
SELECT cat, count(*) AS cnt, sum(amount) AS total
FROM facts GROUP BY cat;
SET sift.enable_agg = off;
CREATE TEMP TABLE g_off AS
SELECT cat, count(*) AS cnt, sum(amount) AS total
FROM facts GROUP BY cat;
RESET sift.enable_agg;

SELECT 'granule_parity',
	(SELECT count(*) FROM (SELECT * FROM g_on EXCEPT ALL SELECT * FROM g_off) a) = 0 AND
	(SELECT count(*) FROM (SELECT * FROM g_off EXCEPT ALL SELECT * FROM g_on) b) = 0;

SELECT * FROM sift.maintain('derived_preagg_par_granule_links_t.facts_pa_granule') \g /dev/null
SELECT 'granule_maint_check', count(*) = 0
FROM sift.check('derived_preagg_par_granule_links_t.facts_pa_granule', true);

DROP INDEX facts_pa_granule;

CREATE INDEX facts_pa_part ON facts USING sift_preagg (ent_id, dt, cat)
	WITH (base = 'facts_col', measures = 'count(*), sum(amount)', granularity = 'part');

SELECT 'part_workers', workers_launched > 0 FROM sift._test_build_stats();
SELECT 'part_check', count(*) = 0
FROM sift.check('derived_preagg_par_granule_links_t.facts_pa_part', true);

CREATE TEMP TABLE p_on AS
SELECT cat, count(*) AS cnt, sum(amount) AS total
FROM facts GROUP BY cat;
SET sift.enable_agg = off;
CREATE TEMP TABLE p_off AS
SELECT cat, count(*) AS cnt, sum(amount) AS total
FROM facts GROUP BY cat;
RESET sift.enable_agg;

SELECT 'part_parity',
	(SELECT count(*) FROM (SELECT * FROM p_on EXCEPT ALL SELECT * FROM p_off) a) = 0 AND
	(SELECT count(*) FROM (SELECT * FROM p_off EXCEPT ALL SELECT * FROM p_on) b) = 0;

DROP TABLE g_on, g_off, p_on, p_off;
DROP SCHEMA derived_preagg_par_granule_links_t CASCADE;
RESET sift.test_limits;
RESET sift.agg_force;
RESET max_parallel_maintenance_workers;
DROP EXTENSION pg_sift_test;

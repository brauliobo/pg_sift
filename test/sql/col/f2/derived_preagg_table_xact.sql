\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;

CREATE TEMP TABLE preagg_modes (tbl text, granularity text);
INSERT INTO preagg_modes VALUES ('events_part', 'part'), ('events_global', 'global'), ('events_granule', 'granule');
SELECT format('CREATE TABLE %I (id int PRIMARY KEY, kind int, amount int, active bool) USING sift_table WITH (autovacuum_enabled = off)', tbl)
FROM preagg_modes \gexec
SELECT sift.table_set_option(tbl::regclass, 'preagg', 'off') FROM preagg_modes \g /dev/null
SELECT format('INSERT INTO %I SELECT i, 0, 10, i %% 2 = 0 FROM generate_series(1, 16384) i', tbl)
FROM preagg_modes \gexec
SELECT format('VACUUM (FREEZE, ANALYZE) %I', tbl) FROM preagg_modes \gexec
SELECT format('CREATE INDEX %I ON %I USING sift_preagg (kind) INCLUDE (amount) WITH (granularity = %L) WHERE active',
	tbl || '_summary', tbl, granularity) FROM preagg_modes \gexec

CREATE FUNCTION pg_temp.events_query(tbl text) RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT kind, count(*) AS n, sum(amount) AS total FROM %I WHERE active GROUP BY kind', tbl)
$$;
CREATE FUNCTION pg_temp.events_match(tbl text, expected text[]) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE actual text[];
BEGIN
	EXECUTE format('SELECT ARRAY(SELECT g::text FROM (%s) g ORDER BY kind)', pg_temp.events_query(tbl)) INTO actual;
	RETURN actual = expected;
END $$;

SELECT granularity, pg_temp.derived_uses(pg_temp.derived_plan(pg_temp.events_query(tbl)), tbl || '_summary'),
	pg_temp.events_match(tbl, ARRAY['(0,8192,81920)'])
FROM preagg_modes ORDER BY granularity;

BEGIN;
SELECT format('INSERT INTO %I VALUES (16385, 1, 20, true)', tbl) FROM preagg_modes \gexec
SELECT granularity, 'insert', pg_temp.events_match(tbl, ARRAY['(0,8192,81920)', '(1,1,20)'])
FROM preagg_modes ORDER BY granularity;
CREATE TEMP TABLE events_tids (tbl text, tids tid[]);
SELECT format('INSERT INTO events_tids SELECT %L, ARRAY(SELECT ctid FROM %I WHERE id IN (2, 3, 4) ORDER BY id)', tbl, tbl)
FROM preagg_modes \gexec
SELECT format('UPDATE %I SET kind = 1, amount = id * 10 + 10, active = id <> 4 WHERE id IN (2, 3, 4)', tbl)
FROM preagg_modes \gexec
SELECT granularity, 'update', pg_temp.events_match(tbl, ARRAY['(0,8190,81900)', '(1,3,90)'])
FROM preagg_modes ORDER BY granularity;
SELECT format('SELECT %L, %L, tids = ARRAY(SELECT ctid FROM %I WHERE id IN (2, 3, 4) ORDER BY id) FROM events_tids WHERE tbl = %L',
	granularity, 'col_delta', tbl, tbl) FROM preagg_modes ORDER BY granularity \gexec

SELECT format('DELETE FROM %I WHERE id IN (6, 16385)', tbl) FROM preagg_modes \gexec
SELECT granularity, 'delete', pg_temp.events_match(tbl, ARRAY['(0,8189,81890)', '(1,2,70)'])
FROM preagg_modes ORDER BY granularity;
ROLLBACK;
SELECT granularity, 'rollback', pg_temp.events_match(tbl, ARRAY['(0,8192,81920)']),
	pg_temp.derived_same(pg_temp.events_query(tbl))
FROM preagg_modes ORDER BY granularity;
DROP TABLE events_global, events_part, events_granule, preagg_modes;
DROP EXTENSION pg_sift;

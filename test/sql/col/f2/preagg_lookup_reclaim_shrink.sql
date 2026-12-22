\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '64MB';
\set n 64
\set width 16
\set slice '1 day'
\ir test/common/sql/col/f2/lookup_batches.sql
CREATE TEMP TABLE steps(n serial, phase text, kind text, blocks bigint, reusable bigint, wal bigint, more bool);
CREATE FUNCTION pg_temp.step(phase text, kind text) RETURNS bool LANGUAGE sql AS $$
	INSERT INTO steps(phase, kind, blocks, reusable, wal, more)
	SELECT phase, kind, pg_relation_size('totals') / 8192, (SELECT reusable_bytes / 8192 FROM sift.status('totals')), r.wal, r.more
	FROM pg_temp.refresh('totals', CASE WHEN kind = 'turn' THEN 8 ELSE 10 END, 0) r
	RETURNING more $$;
CREATE FUNCTION pg_temp.turns(phase text) RETURNS int LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN 1..4 LOOP
		IF NOT pg_temp.step(phase, 'turn') THEN
			RETURN i;
		END IF;
	END LOOP;
	RETURN 5;
END $$;
UPDATE links SET active = false WHERE id >= 900;
SELECT pg_temp.step('shrink', 'publish') IS NOT NULL;
SELECT pg_temp.step('shrink', 'idle') IS NOT NULL;
SELECT 'free', reusable * 2 > blocks FROM steps WHERE phase = 'shrink' AND kind = 'publish';
SELECT 'idle', NOT more, wal = 0, blocks = (SELECT blocks FROM steps WHERE phase = 'shrink' AND kind = 'publish') FROM steps WHERE phase = 'shrink' AND kind = 'idle';
SELECT 'turns', pg_temp.turns('shrink') <= 4;
SELECT pg_temp.step('settled', 'turn') IS NOT NULL;
SELECT 'reclaimed', count(*) <= 4, NOT bool_or(more) FILTER (WHERE n = (SELECT max(n) FROM steps WHERE phase = 'shrink')),
       ((SELECT blocks FROM steps WHERE phase = 'shrink' AND kind = 'publish') - min(blocks)) * 2 >= (SELECT reusable FROM steps WHERE phase = 'shrink' AND kind = 'publish'),
       sum(wal) <= (SELECT wal FROM steps WHERE phase = 'shrink' AND kind = 'publish') * 2
FROM steps WHERE phase = 'shrink' AND kind = 'turn';
SELECT 'settled', NOT more, wal = 0, blocks = (SELECT min(blocks) FROM steps WHERE phase = 'shrink') FROM steps WHERE phase = 'settled';
DO $$ BEGIN
	FOR i IN 1..4 LOOP
		UPDATE links SET label = CASE WHEN i % 2 = 0 THEN 'v0' ELSE 'changed' END WHERE id = 100;
		PERFORM pg_temp.step('cycle', 'publish');
		PERFORM pg_temp.step('cycle', 'idle');
		PERFORM pg_temp.turns('cycle');
	END LOOP;
END $$;
SELECT 'cycles', count(*) FILTER (WHERE kind = 'publish') = 4, bool_and(wal = 0 AND NOT more) FILTER (WHERE kind = 'idle'),
       max(blocks) <= (SELECT blocks FROM steps WHERE phase = 'settled') + 4
FROM steps WHERE phase = 'cycle';
SELECT 'answers', pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');
DROP TABLE facts, links, entities;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;

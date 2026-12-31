-- The rows a transaction holds back go to a hot partition in several batches. An error after some of them, in a savepoint that is rolled back, leaves the rest to a later flush: each row
-- is stored once. Its large values stay with it.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
CREATE FUNCTION bytes_of(i int, n int) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT string_agg(md5((i * 1000 + g)::text), '') FROM generate_series(1, n) g $$;
CREATE FUNCTION state(t regclass) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	stored text; counted bigint; by_key text; problems bigint;
BEGIN
	SET LOCAL enable_indexscan = off; SET LOCAL enable_indexonlyscan = off; SET LOCAL enable_bitmapscan = off;
	EXECUTE format('SELECT string_agg(id::text, '','' ORDER BY id) FROM (SELECT id, length(pad) FROM %s OFFSET 0) r', t) INTO stored;
	EXECUTE format('SELECT count(*) FROM %s', t) INTO counted;
	RESET enable_indexscan; RESET enable_indexonlyscan; SET LOCAL enable_seqscan = off;
	SELECT string_agg(k::text, ',' ORDER BY k) INTO by_key FROM generate_series(1, 40) k, LATERAL (SELECT found_rows(t, k) AS n) f, generate_series(1, f.n);
	RESET enable_seqscan; RESET enable_bitmapscan;
	SELECT count(*) INTO problems FROM sift.check(t, true);
	RETURN format('table %s | count %s | key %s | problems %s', stored, counted, CASE WHEN by_key = stored THEN 'same' ELSE by_key END, problems);
END $$;
CREATE FUNCTION found_rows(t regclass, k int) RETURNS int LANGUAGE plpgsql AS $$
DECLARE n int;
BEGIN EXECUTE format('SELECT count(id)::int FROM %s WHERE id = %s', t, k) INTO n; RETURN n; END $$;
CREATE PROCEDURE hot_table(name text) LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE format('CREATE TABLE %I (id int PRIMARY KEY, pad text) USING sift_table WITH (autovacuum_enabled = false)', name);
	EXECUTE format('INSERT INTO %I VALUES (1, ''seed'')', name);
	PERFORM sift._test_f2_l0_hot_promote(name::regclass, false);
END $$;

-- an error in a savepoint, and the commit of what is left
CALL hot_table('once');
BEGIN;
INSERT INTO once VALUES (10, bytes_of(10, 5));
INSERT INTO once VALUES (11, bytes_of(11, 78));
INSERT INTO once VALUES (12, bytes_of(12, 78));
INSERT INTO once VALUES (13, bytes_of(13, 78));
INSERT INTO once VALUES (14, bytes_of(14, 78));
INSERT INTO once VALUES (15, bytes_of(15, 78));
SAVEPOINT s;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.test_dsm_fail = 'l0_shard_0,l0_shard_rotate';
SELECT id FROM once WHERE id = 12;
ROLLBACK TO s;
SELECT 'inside: ' || state('once');
COMMIT;
SELECT 'once: ' || state('once');
VACUUM once;
SELECT 'vacuumed: ' || state('once');

-- the same, handled by a block of PL/pgSQL whose next try commits as a subtransaction
CALL hot_table('tried');
DO $$
BEGIN
	FOR i IN 10..16 LOOP
		INSERT INTO tried VALUES (i, bytes_of(i, 78));
	END LOOP;
	SET LOCAL enable_seqscan = off;
	FOR try IN 1..2 LOOP
		BEGIN
			IF try = 1 THEN
				SET LOCAL sift.test_dsm_fail = 'l0_shard_0,l0_shard_rotate';
			END IF;
			INSERT INTO tried VALUES (20 + try, bytes_of(20 + try, 78));
			PERFORM id FROM tried WHERE id = 12;
		EXCEPTION WHEN OTHERS THEN
			RAISE NOTICE 'try %: %', try, SQLERRM;
		END;
	END LOOP;
END $$;
SELECT 'tried: ' || state('tried');

-- wide values keep their pages, whether their row was stored before the error or after it
CALL hot_table('wide');
BEGIN;
INSERT INTO wide VALUES (10, bytes_of(10, 300));
INSERT INTO wide VALUES (11, bytes_of(11, 78));
INSERT INTO wide VALUES (12, bytes_of(12, 78));
INSERT INTO wide VALUES (13, bytes_of(13, 78));
INSERT INTO wide VALUES (14, bytes_of(14, 78));
INSERT INTO wide VALUES (15, bytes_of(15, 78));
INSERT INTO wide VALUES (16, bytes_of(16, 300));
SAVEPOINT s;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.test_dsm_fail = 'l0_shard_0,l0_shard_rotate';
SELECT id FROM wide WHERE id = 12;
ROLLBACK TO s;
COMMIT;
SELECT 'wide: ' || state('wide');
CREATE FUNCTION lost(t regclass) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN EXECUTE format('SELECT count(*) FROM %s WHERE id > 1 AND (length(pad) > 0 AND pad = bytes_of(id, length(pad) / 32)) IS NOT TRUE', t) INTO n; RETURN n; END $$;
SELECT count(*) AS rows, lost('wide') AS lost FROM wide;

-- the same after an error while the rows move to other partitions, before any is stored
CALL hot_table('unstored');
BEGIN;
INSERT INTO unstored VALUES (10, bytes_of(10, 300));
INSERT INTO unstored VALUES (11, bytes_of(11, 2));
INSERT INTO unstored VALUES (12, bytes_of(12, 300));
SAVEPOINT s;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.test_dsm_fail = 'stage_route_moved,stage_reroute';
SELECT id FROM unstored WHERE id = 12;
ROLLBACK TO s;
INSERT INTO unstored VALUES (13, bytes_of(13, 300));
COMMIT;
SELECT 'unstored: ' || state('unstored') AS state, lost('unstored');
VACUUM unstored;
SELECT 'vacuumed: ' || state('unstored') AS state, lost('unstored');

-- the same after a timeout between the pages of the wide values and their rows
CALL hot_table('timed');
CREATE TEMP TABLE source AS SELECT g AS id, bytes_of(g, 1500) AS pad FROM generate_series(10, 49) g;
BEGIN;
DO $$ BEGIN FOR i IN 10..49 LOOP INSERT INTO timed SELECT * FROM source WHERE id = i; END LOOP; END $$;
SAVEPOINT s;
SET LOCAL enable_seqscan = off;
SET LOCAL statement_timeout = '1ms';
SELECT id FROM timed WHERE id = 12;
ROLLBACK TO s;
COMMIT;
SELECT count(*) AS rows, lost('timed') FROM timed;

DROP TABLE once, tried, wide, unstored, timed, source;
DROP PROCEDURE hot_table(text);
DROP FUNCTION state(regclass), found_rows(regclass, int), bytes_of(int, int), lost(regclass);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

-- The rows a transaction holds back go to a hot partition in several batches. An error after some of them, in a savepoint that is rolled back, leaves the rest to a later flush: each row
-- is stored once. Its large values stay with it. sift.check finds rows that older versions stored twice, and the statements of docs/OPERATIONS.md keep one of each.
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

-- the same after a COPY into the table that times out
SELECT '/tmp/sift_rows_stored_once_' || current_setting('port') || '.tsv' AS copied_tsv \gset
\setenv COPIED_TSV :copied_tsv
CALL hot_table('copied');
COPY (SELECT id + 1000, pad FROM source) TO :'copied_tsv';
BEGIN;
INSERT INTO copied SELECT * FROM source;
SAVEPOINT s;
SET LOCAL statement_timeout = '1ms';
\set SHOW_CONTEXT never
COPY copied FROM :'copied_tsv';
\set SHOW_CONTEXT errors
ROLLBACK TO s;
COMMIT;
SELECT count(*) AS rows, lost('copied') FROM copied;

-- a column index of a heap table
CREATE TABLE heaped (id int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO heaped VALUES (1, 'seed');
CREATE INDEX heaped_idx ON heaped USING sift_col (id, pad);
SELECT sift._test_f2_l0_hot_promote('heaped_idx', false) IS NOT NULL AS hot;
BEGIN;
INSERT INTO heaped VALUES (10, bytes_of(10, 78));
INSERT INTO heaped VALUES (11, bytes_of(11, 78));
INSERT INTO heaped VALUES (12, bytes_of(12, 78));
INSERT INTO heaped VALUES (13, bytes_of(13, 78));
INSERT INTO heaped VALUES (14, bytes_of(14, 78));
SAVEPOINT s;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.test_dsm_fail = 'l0_shard_0,l0_shard_rotate,stage_keep_stored';
SELECT id FROM heaped WHERE id = 12;
ROLLBACK TO s;
COMMIT;
SELECT problem, detail FROM sift.check('heaped_idx', true);
REINDEX INDEX heaped_idx;
SELECT count(*) AS problems FROM sift.check('heaped_idx', true);

-- what older versions stored twice: found, however little memory the check has, and repaired
CREATE TABLE owner (id int PRIMARY KEY);
INSERT INTO owner VALUES (7);
CREATE TABLE twice (id int PRIMARY KEY, num int GENERATED ALWAYS AS IDENTITY, owner int, pad text, half int GENERATED ALWAYS AS (id / 2) STORED)
	USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE refers (twice int REFERENCES twice ON DELETE CASCADE);
CREATE FUNCTION no_trigger() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'a trigger fired'; END $$;
INSERT INTO twice (id, owner, pad) SELECT g, 7, 'x' FROM generate_series(1000, 21000) g;
SELECT sift._test_f2_l0_hot_promote('twice', false) IS NOT NULL AS hot;
BEGIN;
INSERT INTO twice (id, owner, pad) VALUES (10, 7, bytes_of(10, 300));
INSERT INTO twice (id, owner, pad) VALUES (11, 7, bytes_of(11, 78));
INSERT INTO twice (id, owner, pad) VALUES (12, 7, bytes_of(12, 78));
INSERT INTO twice (id, owner, pad) VALUES (13, 7, bytes_of(13, 78));
INSERT INTO twice (id, owner, pad) VALUES (14, 7, bytes_of(14, 78));
INSERT INTO twice (id, owner, pad) VALUES (15, 7, bytes_of(15, 78));
SAVEPOINT s;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.test_dsm_fail = 'l0_shard_0,l0_shard_rotate,stage_keep_stored';
SELECT id FROM twice WHERE id = 12;
ROLLBACK TO s;
COMMIT;
ALTER TABLE twice ADD FOREIGN KEY (owner) REFERENCES owner;
INSERT INTO refers VALUES (10), (11), (12), (13), (14), (15);
CREATE TRIGGER no_trigger BEFORE INSERT OR DELETE ON twice FOR EACH ROW EXECUTE FUNCTION no_trigger();
SET maintenance_work_mem = '64kB';
SELECT problem, regexp_replace(detail, '\([0-9]+,[0-9]+\)', '(b,o)') AS detail FROM sift.check('twice');
RESET maintenance_work_mem;
SELECT problem, regexp_replace(detail, '\([0-9]+,[0-9]+\)', '(b,o)') AS detail FROM sift.check('twice');
CREATE TEMP TABLE before AS SELECT DISTINCT ON (id) * FROM twice ORDER BY id, pad NULLS LAST;

BEGIN;
LOCK TABLE twice IN ACCESS EXCLUSIVE MODE;
SET LOCAL session_replication_role = replica;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_indexonlyscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_tidscan = off;
CREATE TEMP TABLE stored_twice ON COMMIT DROP AS
	SELECT DISTINCT ON (ctid) ctid AS address, * FROM twice
	WHERE ctid IN (SELECT ctid FROM twice GROUP BY ctid HAVING count(*) > 1 AND count(DISTINCT id) = 1) ORDER BY ctid, num_nulls(owner, pad);
SELECT id FROM stored_twice ORDER BY id;
DELETE FROM twice t USING stored_twice s WHERE t.ctid = s.address;
INSERT INTO twice (id, num, owner, pad) OVERRIDING SYSTEM VALUE SELECT id, num, owner, pad FROM stored_twice;
COMMIT;

SELECT count(*) AS problems FROM sift.check('twice', true);
SELECT count(id) AS rows, count(DISTINCT id) AS ids FROM twice;
SELECT count(*) AS differences FROM ((SELECT * FROM before EXCEPT ALL SELECT * FROM twice) UNION ALL (SELECT * FROM twice EXCEPT ALL SELECT * FROM before)) d;
SELECT count(*) AS referring FROM refers;
VACUUM FULL twice;
SELECT count(*) AS problems FROM sift.check('twice', true);

DROP TABLE once, tried, wide, unstored, timed, copied, source, heaped, refers, twice, owner;
DROP PROCEDURE hot_table(text);
DROP FUNCTION state(regclass), found_rows(regclass, int), bytes_of(int, int), no_trigger(), lost(regclass);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
\! rm -f "$COPIED_TSV"

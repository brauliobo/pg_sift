#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

pg_config --configure | grep -q -- --enable-injection-points || { echo "1..0 # SKIP PostgreSQL without injection points"; exit 0; }

plan 4
node_init bulk 1 "autovacuum = off
sift.async_maintenance = off"
node_start bulk || bail "start failed"
sql bulk <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION injection_points;
CREATE FUNCTION fail_bulk(point text, stmt text) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
	PERFORM injection_points_set_local();
	PERFORM injection_points_attach(point, 'error');
	BEGIN
		EXECUTE stmt;
	EXCEPTION WHEN internal_error THEN
		PERFORM injection_points_detach(point);
		RETURN SQLERRM = 'error triggered for injection point ' || point;
	END;
	PERFORM injection_points_detach(point);
	RETURN false;
END $$;
SET sift.format_version = '2.0';
CREATE TABLE streams (id int);
CREATE INDEX streams_idx ON streams USING sift_col (id);
CREATE TABLE parts (id int, payload text);
CREATE INDEX parts_idx ON parts USING sift_col (id, payload) WITH (compression = 'none');
CREATE TABLE holes AS SELECT (sift._test_f2_alloc('parts_idx', 256)).start AS blk;
INSERT INTO parts SELECT g, md5(g::text) || md5((g * 997)::text) FROM generate_series(1, 8192) g;
SELECT sift.col_promote('parts_idx');
SET sift.format_version = '2.1';
CREATE TABLE wide_holes (blk bigint);
DO $$
DECLARE
	cols text := 'id int PRIMARY KEY';
	vals text := 'g';
BEGIN
	FOR k IN 1 .. 32 LOOP
		cols := cols || format(', c%s int', k);
		vals := vals || format(', (g * %s) %% 7919', k);
	END LOOP;
	EXECUTE format('CREATE TABLE wide (%s) USING sift_table', cols);
	EXECUTE format('CREATE FUNCTION load_wide() RETURNS boolean LANGUAGE plpgsql AS $fn$ BEGIN EXECUTE %L; RETURN true; END $fn$',
		format('INSERT INTO wide SELECT %s FROM generate_series(1, 8192) g', vals));
	INSERT INTO wide_holes SELECT (sift._test_f2_alloc('wide', 128)).start;
END $$;
SELECT sift._test_f2_release('wide', blk, 128, 'none') FROM wide_holes;
SELECT sift._test_f2_reclaim('wide');
CREATE TABLE blobs (id int, payload text) USING sift_table;
INSERT INTO blobs VALUES (0, 'initial');
CREATE TABLE payload AS SELECT string_agg(md5(g::text), '') AS val FROM generate_series(1, 2048) g;
SQL

out=$(sql bulk <<'SQL'
SELECT fail_bulk('sift-part-stream-buffered',
                 $$SELECT sift._test_f2_sections('streams_idx', false, 100, 1000, 20000)$$);
SELECT sift._test_f2_sections('streams_idx', false, 100, 1000, 20000) LIKE 'sections=5 verified=5 %';
DROP TABLE streams;
SQL
) || out=
check "a failed buffered part write releases its pages for the next write" test "$out" = $'t\nt'

out=$(sql bulk <<'SQL'
SELECT sift._test_f2_release('parts_idx', blk, 256, 'none') IS NOT NULL FROM holes;
SELECT fail_bulk('sift-part-move-buffered', $$SELECT sift._test_f2_tail_relocate('parts_idx')$$);
SELECT sift._test_f2_tail_relocate('parts_idx') >= 0;
SELECT count(*) = 0 FROM sift.check('parts_idx', true);
SQL
) || out=
check "a failed buffered relocation leaves the next relocation and the source part usable" test "$out" = $'t\nt\nt\nt'

out=$(sql bulk <<'SQL'
SET sift.format_version = '2.1';
DO $$ BEGIN
	PERFORM injection_points_set_local();
	PERFORM injection_points_attach('sift-part-wide-buffered', 'error');
END $$;
\set ON_ERROR_STOP off
SELECT load_wide();
\set ON_ERROR_STOP on
SELECT :'SQLSTATE' = 'XX000';
DO $$ BEGIN PERFORM injection_points_detach('sift-part-wide-buffered'); END $$;
SELECT load_wide();
SELECT bool_and((fmt21_flags & 1) = 1) FROM sift._test_f2_part_versions('wide');
SELECT count(*) = 0 FROM sift.check('wide', true);
SQL
) || out=
check "a failed buffered wide write releases its pages for the next insert" test "$out" = $'t\nt\nt\nt'

out=$(sql bulk <<'SQL'
DO $$ BEGIN
	PERFORM injection_points_set_local();
	PERFORM injection_points_attach('sift-table-blob-buffered', 'error');
END $$;
\set ON_ERROR_STOP off
INSERT INTO blobs SELECT 1, val FROM payload;
\set ON_ERROR_STOP on
SELECT :'SQLSTATE' = 'XX000';
DO $$ BEGIN PERFORM injection_points_detach('sift-table-blob-buffered'); END $$;
INSERT INTO blobs SELECT 2, val FROM payload;
SELECT array_agg(id ORDER BY id) = ARRAY[0,2] FROM blobs;
SELECT payload = val FROM blobs, payload WHERE id = 2;
SELECT count(*) = 0 FROM sift.check('blobs', true);
SQL
) || out=
check "a failed buffered blob write releases its pages for the next insert" test "$out" = $'t\nt\nt\nt'
finish

-- sift.check decodes every chunk of a granule, reads every section, scope summary, projection part, micro-slab and wide value against what describes it: one byte damaged where no
-- checksum covers it, or a section written again with a value its checksum covers and its meaning rules out, is a problem of the check and never a crash.
SET client_min_messages = warning;
\set VERBOSITY terse
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
CREATE FUNCTION check_flip(regclass, int, int, int) RETURNS text AS '$libdir/pg_sift', 'sift_test_check_flip' LANGUAGE C STRICT;
CREATE FUNCTION check_rewrite(regclass, int, int) RETURNS text AS '$libdir/pg_sift', 'sift_test_check_rewrite' LANGUAGE C STRICT;
CREATE FUNCTION dec_damage(regclass, int) RETURNS void AS '$libdir/pg_sift', 'sift_test_dec_damage' LANGUAGE C STRICT;
CREATE FUNCTION problems(regclass, text) RETURNS text LANGUAGE sql AS $$
	SELECT count(*) || ' ' || coalesce(bool_or(problem || ' ' || coalesce(detail, '') LIKE $2)::text, 'none') FROM sift.check($1) $$;
-- a table of every kind of column, written as one part: 0 id, 1 a decimal double, 2 a double of many digits, 3 strings of their own, 4 a few strings, 5 a boolean, 6 a numeric, 7 a uuid
CREATE FUNCTION kinds(name text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE format('CREATE TABLE %I (id int, f float8, r float8, t text, c text, b bool, n numeric(10, 2), u uuid) USING sift_table WITH (autovacuum_enabled = false)', name);
	PERFORM sift.table_set_option(name::regclass, 'preagg', 'cube(c; distinct(b))');
	EXECUTE format($q$INSERT INTO %I SELECT i, i * 0.25, sin(i), md5(i::text) || 'x', 'v' || i %% 5, i %% 3 = 0, i / 7.0, md5(i::text)::uuid
		FROM generate_series(1, 20000) i$q$, name);
END $$;

-- a byte of the chunk of a column of the first granule, on a fresh table each: the encoding, then what sift.check says. The bytes are those of the headers, lengths and first values of each
-- encoding (int delta, split-bits doubles, ALP_RD, symbol table strings, dictionary codes, packed booleans, numeric): a byte of a value that stays a value inside the zone of its column (a uuid, a
-- packed integer between the least and the greatest) no check can tell from the right one without a checksum of the chunk, which format 2.0 does not keep
CREATE FUNCTION chunk_case(col int, off int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	enc text;
	res text;
BEGIN
	PERFORM kinds('kc');
	enc := check_flip('kc', 0, col, off);
	res := problems('kc', '%');
	DROP TABLE kc;
	RETURN enc || ': ' || res;
END $$;

SELECT kinds('k0');
SELECT problems('k0', '%');
DROP TABLE k0;
SELECT c, o, chunk_case(c, o) FROM (VALUES (0, 0), (0, 8), (1, 0), (1, 8), (1, 16), (2, 0), (2, 8), (3, 0), (3, 8), (3, 16), (4, 0), (4, 8), (4, 16), (5, 0), (5, 8), (5, 16), (6, 8),
	(6, 16)) v(c, o) ORDER BY c, o;

-- a section written again with its checksum: 0 a null count of a zone, 1 a code of a cube past the dictionary, 2 a set of distinct values of a cube, 3 two strings of a dictionary out of
-- order, 4 the first key mark, 5 the end of the addresses of the first granule, 6 a bitmap of distinct codes without its trailing zero byte, 7 a chunk read as a list of strings
CREATE FUNCTION rewrite_case(mode int, col int, rel text DEFAULT 'kinds') RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	what text;
	res text;
BEGIN
	IF rel = 'kinds' THEN
		PERFORM kinds('kr');
		rel := 'kr';
	ELSE
		CREATE TABLE kr (id int, g text, m int, d int) WITH (autovacuum_enabled = false);
		INSERT INTO kr SELECT i, 'g' || i % 7, i % 100, i % 13 FROM generate_series(1, 20000) i;
		CREATE INDEX kr_idx ON kr USING sift_col (id, g, m, d) WITH (key_order = 'id', preagg = 'cube(g; distinct(d))');
		rel := 'kr_idx';
	END IF;
	what := check_rewrite(rel::regclass, mode, col);
	res := problems(rel::regclass, '%');
	DROP TABLE kr;
	RETURN what || ': ' || res;
END $$;
SELECT rewrite_case(0, 1);
SELECT rewrite_case(3, -1);
SELECT rewrite_case(1, 0);
SELECT rewrite_case(2, 0);
SELECT rewrite_case(5, 0);
SELECT rewrite_case(0, 0, 'index');
SELECT rewrite_case(2, 0, 'index');
SELECT rewrite_case(4, 0, 'index');
SELECT rewrite_case(5, 0, 'index');

-- a byte of the summary of a scope, past its header: 60000 rows of 20000 entities make a summary larger than the header page, whose stream is on pages that keep no checksum
CREATE TABLE eg (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO eg SELECT e, 1 + e % 300 FROM generate_series(1, 20000) e;
CREATE INDEX eg_col ON eg USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');
CREATE TABLE fs (id int PRIMARY KEY, entity_id int NOT NULL, m int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO fs SELECT i, 1 + i % 20000, i % 100 FROM generate_series(1, 60000) i; -- a summary past the header page
CREATE INDEX fs_col ON fs USING sift_col (entity_id, id, m) WITH (scope = 'group_id: entity_id -> eg(entity_id, group_id)', track_changes = 'ctid');
VACUUM fs, eg;
SELECT problems('fs_col', '%');
SELECT check_flip('fs_col', 2, 0, 200);
SELECT problems('fs_col', '%');
DROP TABLE fs, eg;

-- a byte of a chunk of a part of a projection
CREATE TABLE pc (id bigint, tenant int, status text, amount bigint);
CREATE INDEX pc_idx ON pc USING sift_col (id, tenant, status, amount) WITH (key_order = 'id');
INSERT INTO pc SELECT i, i % 5, (ARRAY['new', 'open', 'closed'])[1 + i % 3], i % 50 FROM generate_series(1, 20000) i;
VACUUM pc;
CREATE INDEX pc_sort ON pc USING sift_proj (amount, id) WITH (base = 'pc_idx');
SELECT problems('pc_sort', '%');
SELECT check_flip('pc_sort', 1, 0, 0);
SELECT problems('pc_sort', '%');
DROP TABLE pc;

-- A granule pre-aggregate keeps its deletion vector after REINDEX drops the base directory. The section is only the stream, so the entries are what a check can still read.
CREATE FUNCTION check_legacy_delvec(regclass, int, bool DEFAULT false) RETURNS void AS '$libdir/pg_sift', 'sift_test_check_legacy_delvec' LANGUAGE C STRICT;
CREATE TABLE dv (id int, k int, v int) WITH (autovacuum_enabled = false);
INSERT INTO dv SELECT i, i % 4, i FROM generate_series(1, 64) i;
VACUUM (FREEZE) dv;
CREATE INDEX dv_base ON dv USING sift_col (id, k, v) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
DELETE FROM dv WHERE id <= 2;
SELECT sift.maintain('dv_base') \g /dev/null
VACUUM (FREEZE) dv;
CREATE INDEX dv_rollup ON dv USING sift_preagg (k) INCLUDE (v) WITH (base = 'dv_base', granularity = 'granule', refresh = 'manual');
REINDEX INDEX dv_base;
SELECT check_legacy_delvec('dv_rollup', -1) \g /dev/null
SELECT problems('dv_rollup', '%');
SELECT check_legacy_delvec('dv_rollup', 256) \g /dev/null
SELECT problems('dv_rollup', '%lists a dead row out of order or out of range%');
DROP TABLE dv;
-- An offset past one granule's rows, or past the part, is one finding with the directory, with the stored counts, and with only the stream.
CREATE FUNCTION delvec_load(n int, gran int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.test_limits', CASE WHEN gran > 0 THEN 'f2_granule_rows=' || gran ELSE '' END, false);
	CREATE TABLE dv (id int, k int, v int) WITH (autovacuum_enabled = false);
	EXECUTE format('INSERT INTO dv SELECT i, i %% 4, i FROM generate_series(1, %s) i', n);
END $$;
CREATE FUNCTION delvec_delete(dead int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	CREATE INDEX dv_base ON dv USING sift_col (id, k, v) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
	EXECUTE format('DELETE FROM dv WHERE id IN (%s, %s)', dead, dead + 1);
	PERFORM sift.maintain('dv_base');
END $$;
CREATE FUNCTION delvec_probe(off int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	dir text;
	tail text;
	bare text;
BEGIN
	CREATE INDEX dv_rollup ON dv USING sift_preagg (k) INCLUDE (v) WITH (base = 'dv_base', granularity = 'granule', refresh = 'manual');
	IF off < 0 THEN
		REINDEX INDEX dv_base;
		PERFORM check_legacy_delvec('dv_rollup', -1, false);
		bare := problems('dv_rollup', '%lists a dead row out of order or out of range%');
	ELSE
		PERFORM check_legacy_delvec('dv_rollup', off, true);
		dir := problems('dv_rollup', '%lists a dead row out of order or out of range%');
		REINDEX INDEX dv_base;
		tail := problems('dv_rollup', '%lists a dead row out of order or out of range%');
		PERFORM check_legacy_delvec('dv_rollup', -1, false);
		bare := problems('dv_rollup', '%lists a dead row out of order or out of range%');
	END IF;
	DROP TABLE dv;
	PERFORM set_config('sift.test_limits', '', false);
	RETURN CASE WHEN off < 0 THEN bare ELSE dir || ' ' || tail || ' ' || bare END;
END $$;
SELECT delvec_load(260, 256) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_delete(257) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_probe(-1);
SELECT delvec_load(260, 256) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_delete(257) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_probe(100);
SELECT delvec_load(8196, 0) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_delete(8195) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_probe(-1);
SELECT delvec_load(8196, 0) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_delete(8195) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_probe(100);
SELECT delvec_load(512, 256) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_delete(1) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_probe(259);
SELECT delvec_load(200, 100) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_delete(1) \g /dev/null
VACUUM (FREEZE) dv;
SELECT delvec_probe(150);
-- Thirty rows of 20-byte text with a byte cap of 200 seal three granules inside a row cap of 256. Each granule has rows, including the stream with no directory.
SELECT set_config('sift.test_limits', 'f2_granule_rows=256,granule_bytes_max=200', false) \g /dev/null
CREATE TABLE dv (id int, k int, v int, t text) WITH (autovacuum_enabled = false);
INSERT INTO dv SELECT i, i % 4, i, repeat('x', 20) FROM generate_series(1, 30) i;
VACUUM (FREEZE) dv;
CREATE INDEX dv_base ON dv USING sift_col (id, k, v, t) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
DELETE FROM dv WHERE id IN (1, 2);
SELECT sift.maintain('dv_base') \g /dev/null
VACUUM (FREEZE) dv;
CREATE INDEX dv_rollup ON dv USING sift_preagg (k) INCLUDE (v) WITH (base = 'dv_base', granularity = 'granule', refresh = 'manual');
SELECT problems('dv_rollup', '%') AS problems \gset
\echo :problems
REINDEX INDEX dv_base;
SELECT problems('dv_rollup', '%') AS problems \gset
\echo :problems
SELECT check_legacy_delvec('dv_rollup', -1, false) \g /dev/null
SELECT problems('dv_rollup', '%') AS problems \gset
\echo :problems
DROP TABLE dv;
SELECT set_config('sift.test_limits', '', false) \g /dev/null
-- A byte cap seals every granule short of the row cap. The dead row is past the uniform tail of the last granule, and the stream with no directory still accepts it.
CREATE FUNCTION seal_load(rel text, n int, cap int, wide int, cut int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.test_limits', format('f2_granule_rows=256,granule_bytes_max=%s', cap), false);
	EXECUTE format('CREATE TABLE %I (entity_id int, event_date int, body text) WITH (autovacuum_enabled = false)', rel);
	EXECUTE format('INSERT INTO %I SELECT i, i, repeat(%L, CASE WHEN i <= %s THEN %s ELSE 10 END) FROM generate_series(1, %s) i', rel, 'n', cut, wide, n);
END $$;
CREATE FUNCTION seal_delete(rel text, dead int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	idx text := rel || '_base';
BEGIN
	EXECUTE format('CREATE INDEX %I ON %I USING sift_col (entity_id, event_date, body) WITH (key_order = ''entity_id'', preagg = ''off'', track_changes = ''ctid'')', idx, rel);
	EXECUTE format('DELETE FROM %I WHERE entity_id IN (%s, %s)', rel, dead, dead + 1);
	PERFORM sift.maintain(idx);
END $$;
CREATE FUNCTION seal_probe(rel text, corrupt int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	roll text := rel || '_roll';
	pat text := CASE WHEN corrupt < 0 THEN '%' ELSE '%lists a dead row out of order or out of range%' END;
	dir text;
	tail text;
	bare text;
BEGIN
	EXECUTE format('CREATE INDEX %I ON %I USING sift_preagg (event_date) INCLUDE (entity_id) WITH (base = %L, granularity = ''granule'', refresh = ''manual'')', roll, rel, rel || '_base');
	IF corrupt >= 0 THEN
		PERFORM check_legacy_delvec(roll::regclass, corrupt, true);
	END IF;
	dir := problems(roll::regclass, pat);
	EXECUTE format('REINDEX INDEX %I', rel || '_base');
	tail := problems(roll::regclass, pat);
	PERFORM check_legacy_delvec(roll::regclass, -1, false);
	bare := problems(roll::regclass, pat);
	EXECUTE format('DROP TABLE %I', rel);
	PERFORM set_config('sift.test_limits', '', false);
	RETURN dir || ' ' || tail || ' ' || bare;
END $$;
SELECT seal_load('orders', 360, 1800, 10, 360) \g /dev/null
VACUUM (FREEZE) orders;
SELECT seal_delete('orders', 331) \g /dev/null
VACUUM (FREEZE) orders;
SELECT seal_probe('orders', -1) AS orders \gset
\echo :orders
SELECT seal_load('events', 540, 1800, 10, 540) \g /dev/null
VACUUM (FREEZE) events;
SELECT seal_delete('events', 461) \g /dev/null
VACUUM (FREEZE) events;
SELECT seal_probe('events', -1) AS events \gset
\echo :events
SELECT seal_load('items', 280, 2000, 20, 100) \g /dev/null
VACUUM (FREEZE) items;
SELECT seal_delete('items', 201) \g /dev/null
VACUUM (FREEZE) items;
SELECT seal_probe('items', -1) AS items \gset
\echo :items
-- The rewritten offset fits a shorter earlier granule. The last stored row still fits the uniform tail, so the directory, the stored counts and the stream reject it.
SELECT seal_load('facts', 360, 1800, 10, 360) \g /dev/null
VACUUM (FREEZE) facts;
SELECT seal_delete('facts', 181) \g /dev/null
VACUUM (FREEZE) facts;
SELECT seal_probe('facts', 200) AS facts \gset
\echo :facts
DROP FUNCTION seal_load(text, int, int, int, int), seal_delete(text, int), seal_probe(text, int);
DROP FUNCTION delvec_load(int, int), delvec_delete(int), delvec_probe(int);
DROP FUNCTION check_legacy_delvec(regclass, int, bool);

-- a batch of the micro-slab that claims rows it does not hold
CREATE TABLE sl (id int, n bigint) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO sl SELECT i, i * 7 FROM generate_series(1, 50) i;
SELECT problems('sl', '%');
SELECT dec_damage('sl', 2);
SELECT problems('sl', '%');
DROP TABLE sl;

-- a byte of the first page of a wide value
CREATE FUNCTION wide(i int) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT string_agg(md5((i * 10000 + j)::text), '') FROM generate_series(1, 2048) j $$;
CREATE TABLE wv (id int, v text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO wv SELECT i, CASE WHEN i % 1000 = 1 THEN wide(i) END FROM generate_series(1, 20000) i;
SELECT problems('wv', '%');
SELECT check_flip('wv', 3, 0, 100);
SELECT problems('wv', '%wide value%');
DROP TABLE wv;

-- a micro-slab of a sift_table marked as references to heap tuples, which only an index keeps: a problem, never a read of a heap the table does not have
CREATE TABLE sh (id int, n bigint) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO sh SELECT i, i * 7 FROM generate_series(1, 50) i;
SELECT problems('sh', '%');
SELECT check_flip('sh', 4, 0, 0);
SELECT problems('sh', '%references to a heap%');
DROP TABLE sh;

-- the chunk of a uuid key column read as a list of strings, its granule header sealed again: a problem, never an assertion on the length of a uuid
CREATE TABLE uk (id int, u uuid, t text) WITH (autovacuum_enabled = false);
INSERT INTO uk SELECT i, md5(i::text)::uuid, md5(i::text) FROM generate_series(1, 20000) i;
CREATE INDEX uk_idx ON uk USING sift_col (u, id, t) WITH (key_order = 'u');
SELECT problems('uk_idx', '%');
SELECT check_rewrite('uk_idx', 7, 0);
SELECT problems('uk_idx', '%');
DROP TABLE uk;

-- a bitmap of distinct codes that leaves out its trailing zero bytes, as hybrid compaction writes one for a dictionary grown past the codes of a granule: no problem
CREATE TABLE bt (id int, d int, c text, v int) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('bt', 'preagg', 'cube(d; distinct(c))') IS NOT NULL AS option_set;
INSERT INTO bt SELECT i, (i % 12) / 8, 'v' || chr(97 + i % 12), i FROM generate_series(1, 20000) i;
SELECT problems('bt', '%');
SELECT check_rewrite('bt', 6, 0);
SELECT problems('bt', '%');
DROP TABLE bt;

DROP FUNCTION chunk_case(int, int), rewrite_case(int, int, text), kinds(text), wide(int), problems(regclass, text), check_flip(regclass, int, int, int), check_rewrite(regclass, int, int),
	dec_damage(regclass, int);

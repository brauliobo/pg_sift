-- Validation and boundary tests for sift_table F2 options (scope, key_order, connect, sketches, skip_index, compression)
-- and sift_col options (paths, sketches, scope cols(..)):
--   1. Invalid/malformed/nonexistent-column options on sift_table F2 are rejected cleanly BEFORE persisting (never bricking the table).
--   2. at_limit passes cleanly vs over_limit rejects cleanly for key_order (8), scope (4), connect (8), sketches (256 kll).
--   3. sift_col rejects invalid paths and duplicate/over-limit sketches at CREATE INDEX and ALTER INDEX.
--   4. 1600-column compression option and wide scope cols(..) parse in linear time.
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;

CREATE TABLE f2_opt (
	id int PRIMARY KEY,
	a int NOT NULL,
	b int NOT NULL,
	c int NOT NULL,
	d int NOT NULL,
	e int NOT NULL,
	f int NOT NULL,
	g int NOT NULL,
	h int NOT NULL,
	t text,
	num numeric(25, 2)
) USING sift_table WITH (autovacuum_enabled = false);
DO $$
BEGIN
	IF current_setting('server_version_num')::int >= 180000 THEN
		EXECUTE 'ALTER TABLE f2_opt ADD COLUMN vgen int GENERATED ALWAYS AS (id + 1) VIRTUAL';
	END IF;
END $$;
INSERT INTO f2_opt (id, a, b, c, d, e, f, g, h, t, num) VALUES (1, 10, 20, 30, 40, 50, 60, 70, 80, 'hi', 12.34);

CREATE FUNCTION try_set_opt(tbl regclass, opt text, val text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	PERFORM sift.table_set_option(tbl, opt, val);
	RETURN 'ok';
EXCEPTION WHEN OTHERS THEN
	RETURN SQLSTATE || ': ' || SQLERRM;
END $$;

-- 1. Invalid values for scope, key_order, connect, sketches, skip_index, compression must reject cleanly without bricking f2_opt
SELECT
	left(try_set_opt('f2_opt', 'scope', 'bad syntax'), 5) AS bad_scope,
	left(try_set_opt('f2_opt', 'scope', 'k: missing_col -> r(m, k)'), 5) AS scope_missing_col,
	left(try_set_opt('f2_opt', 'key_order', 'bad, , syntax'), 5) AS bad_ko_syntax,
	left(try_set_opt('f2_opt', 'key_order', 'missing_col'), 5) AS ko_missing_col,
	CASE WHEN current_setting('server_version_num')::int >= 180000
		THEN left(try_set_opt('f2_opt', 'key_order', 'vgen'), 5) = '0A000'
		ELSE true
	END AS ko_virtual_col_ok,
	left(try_set_opt('f2_opt', 'connect', 'not a connect'), 5) AS bad_connect,
	left(try_set_opt('f2_opt', 'sketches', 'bogus(a)'), 5) AS bad_sketches,
	left(try_set_opt('f2_opt', 'sketches', 'kll(a, a)'), 5) AS dup_sketches,
	left(try_set_opt('f2_opt', 'sketches', 'kll(t)'), 5) AS wrong_type_sketches,
	left(try_set_opt('f2_opt', 'sketches', 'kll(num)'), 5) AS wide_num_sketches,
	left(try_set_opt('f2_opt', 'sketches', 'kll(missing_col)'), 5) AS missing_col_sketches,
	left(try_set_opt('f2_opt', 'skip_index', 'a: bogus'), 5) AS bad_skip_kind,
	left(try_set_opt('f2_opt', 'skip_index', 'no_colon'), 5) AS bad_skip_syntax,
	left(try_set_opt('f2_opt', 'skip_index', ': bloom'), 5) AS empty_skip_col,
	left(try_set_opt('f2_opt', 'skip_index', 'a: bloom,'), 5) AS trailing_comma_skip,
	left(try_set_opt('f2_opt', 'compression', 'lz4; zstd'), 5) AS dup_comp_defaults,
	left(try_set_opt('f2_opt', 'compression', '=none'), 5) AS empty_comp_col,
	left(try_set_opt('f2_opt', 'compression', '""=none'), 5) AS quoted_empty_comp_col;

-- Table remains completely usable after all rejected option attempts
INSERT INTO f2_opt (id, a, b, c, d, e, f, g, h, t, num) VALUES (2, 11, 21, 31, 41, 51, 61, 71, 81, 'yo', 56.78);
SELECT count(*) AS rows_still_readable, sum(a) AS sum_a FROM f2_opt;
SELECT count(*) AS zero_problems FROM sift.check('f2_opt'::regclass, true);

-- 2. at_limit vs over_limit boundaries for key_order (max 8), scope (max 4), connect (max 8)
SELECT try_set_opt('f2_opt', 'key_order', 'a, b, c, d, e, f, g, h') AS ko_at_limit;
SELECT left(try_set_opt('f2_opt', 'key_order', 'a, b, c, d, e, f, g, h, id'), 5) AS ko_over_limit;
SELECT sift.table_get_option('f2_opt', 'key_order') = 'a, b, c, d, e, f, g, h' AS ko_kept;

SELECT try_set_opt('f2_opt', 'scope', 's1: a -> r1(m, k); s2: b -> r2(m, k); s3: c -> r3(m, k); s4: d -> r4(m, k)') AS scope_at_limit;
SELECT left(try_set_opt('f2_opt', 'scope', 's1: a -> r1(m, k); s2: b -> r2(m, k); s3: c -> r3(m, k); s4: d -> r4(m, k); s5: e -> r5(m, k)'), 5) AS scope_over_limit;
SELECT try_set_opt('f2_opt', 'scope', 'off') AS scope_off_ok;
SELECT count(*) AS after_scope_off FROM f2_opt;

SELECT try_set_opt('f2_opt', 'connect',
	'id -> p1(k); a -> p2(k); b -> p3(k); c -> p4(k); d -> p5(k); e -> p6(k); f -> p7(k); g -> p8(k)') AS conn_at_limit;
SELECT left(try_set_opt('f2_opt', 'connect',
	'id -> p1(k); a -> p2(k); b -> p3(k); c -> p4(k); d -> p5(k); e -> p6(k); f -> p7(k); g -> p8(k); h -> p9(k)'), 5) AS conn_over_limit;

SELECT try_set_opt('f2_opt', 'skip_index', 'a: bloom, t: trigram') AS skip_valid_ok;
SELECT try_set_opt('f2_opt', 'sketches', 'kll(a(k=128), b)') AS sketches_valid_ok;
SELECT count(*) AS rows_after_valid_opts FROM f2_opt;

-- 3. sift_col paths & sketches validation at CREATE INDEX / ALTER INDEX
CREATE TABLE col_opt (id int, a int, b int, doc jsonb, arr int[]);
INSERT INTO col_opt VALUES (1, 2, 3, '{"k": 1}', ARRAY[1, 2]);
CREATE INDEX col_opt_bad_paths ON col_opt USING sift_col (id, a) WITH (paths = 'not valid paths');
CREATE INDEX col_opt_bad_paths2 ON col_opt USING sift_col (id, doc) WITH (paths = 'doc.a nope_type');
CREATE INDEX col_opt_bad_sk ON col_opt USING sift_col (id, a) WITH (sketches = 'kll(a, a)');
DO $$
DECLARE klist text;
BEGIN
	SELECT string_agg('c' || g, ', ') INTO klist FROM generate_series(1, 257) g;
	BEGIN
		EXECUTE format('CREATE INDEX col_opt_over_sk ON col_opt USING sift_col (id, a) WITH (sketches = ''kll(%s)'')', klist);
		RAISE EXCEPTION 'expected over-limit sketches to fail';
	EXCEPTION WHEN program_limit_exceeded THEN
		NULL;
	END;
END $$;

CREATE INDEX col_opt_ok ON col_opt USING sift_col (id, a, arr) WITH (paths = 'auto:');
ALTER INDEX col_opt_ok SET (paths = 'bad syntax');
ALTER INDEX col_opt_ok SET (sketches = 'kll(a, a)');
ALTER INDEX col_opt_ok SET (paths = '+arr[] int4');
CREATE INDEX col_opt_doc ON col_opt USING sift_col (id, doc) WITH (paths = 'doc.k int4');
SELECT sift.col_verify('col_opt_ok', true), sift.col_verify('col_opt_doc', true);

-- 4. Linear-time 1600-column compression option & wide scope cols(..)
DO $$
DECLARE
	cols text;
	comp text;
	t0 timestamptz;
BEGIN
	SELECT string_agg('c' || g || ' int', ', '),
	       string_agg('c' || g || '=lz4', '; ')
	INTO cols, comp
	FROM generate_series(1, 1600) g;
	EXECUTE format('CREATE TABLE wide_comp (%s) USING sift_table WITH (autovacuum_enabled = false)', cols);
	t0 := clock_timestamp();
	PERFORM sift.table_set_option('wide_comp', 'compression', comp);
	INSERT INTO wide_comp (c1, c1600) VALUES (1, 2);
	IF clock_timestamp() - t0 > interval '2 seconds' THEN
		RAISE EXCEPTION '1600-col compression too slow: %', clock_timestamp() - t0;
	END IF;
	DROP TABLE wide_comp;
END $$;

-- Wide scope cols(..) O(K) duplicate/missing check (31 columns on sift_col, the PG INDEX_MAX_KEYS limit)
CREATE TABLE scope_ref (m int NOT NULL, k int NOT NULL, PRIMARY KEY (m, k));
DO $$
DECLARE
	cols text;
	collist text;
	t0 timestamptz;
BEGIN
	SELECT string_agg('c' || g || ' int', ', '),
	       string_agg('c' || g, ', ')
	INTO cols, collist
	FROM generate_series(1, 30) g;
	EXECUTE format('CREATE TABLE wide_sc (m int NOT NULL, %s)', cols);
	t0 := clock_timestamp();
	EXECUTE format('CREATE INDEX wide_sc_col ON wide_sc USING sift_col (m, %s) WITH (scope = ''k: m -> scope_ref(m, k) cols(%s)'')', collist, collist);
	IF clock_timestamp() - t0 > interval '2 seconds' THEN
		RAISE EXCEPTION 'wide scope cols too slow: %', clock_timestamp() - t0;
	END IF;
	BEGIN
		EXECUTE format('CREATE INDEX wide_sc_dup ON wide_sc USING sift_col (m, %s) WITH (scope = ''k: m -> scope_ref(m, k) cols(%s, c1)'')', collist, collist);
		RAISE EXCEPTION 'expected duplicate cols(..) to fail';
	EXCEPTION WHEN duplicate_column THEN
		NULL;
	END;
	DROP TABLE wide_sc;
END $$;

DROP TABLE scope_ref, col_opt, f2_opt;
DROP FUNCTION try_set_opt(regclass, text, text);
DROP EXTENSION pg_sift;

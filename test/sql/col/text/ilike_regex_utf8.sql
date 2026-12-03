-- UTF-8 non-C locale ILIKE and regex (~ / ~* / !~ / !~*) pushdown and exact parity.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;

CREATE TABLE facts (
	id int NOT NULL,
	dim_text text,
	dim_c text COLLATE "C"
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	i,
	'Row_' || (i % 50) || '_' || (ARRAY['Alpha', 'BETA', 'Gamma', 'delta', 'item_42'])[1 + (i % 5)] || '_' || md5((i % 500)::text),
	'Code_' || (i % 30) || '_' || upper(substr(md5(i::text), 1, 6))
FROM generate_series(1, 5000) i;

INSERT INTO facts VALUES
	(6001, NULL, NULL),
	(6002, '', ''),
	(6003, 'CAFÉ naïve', 'CAFÉ'),
	(6004, 'İK', 'ik'),
	(6005, E'Kelvin', 'kelvin'),
	(6006, 'xİx', 'xix'),
	(6007, 'AbC-123-XyZ', 'ABC-123-XYZ');

CREATE INDEX facts_col ON facts USING sift_col (id, dim_text, dim_c);
VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION pat_check(tag text, q text, want_topn bool, OUT pushed bool, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE
	line text;
	plan text := '';
	got text;
	want text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		plan := plan || line || E'\n';
	END LOOP;
	pushed := CASE WHEN want_topn THEN plan ~ 'Custom Scan \(Sift (Top-N|Ordered Scan)\)' AND plan !~ E'\n[[:space:]]+Filter:' ELSE plan ~ 'Custom Scan \(Sift Aggregate\)' AND plan !~ E'\n[[:space:]]+Filter:' END;
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO got;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT md5(coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''')) FROM (' || q || ') x' INTO want;
	same := got IS NOT DISTINCT FROM want;
END $$;

CREATE TABLE cases (n serial, tag text, want_topn bool, q text);
INSERT INTO cases (tag, want_topn, q) VALUES
	('ilike_utf8_ascii',  false, $q$SELECT count(*), sum(id) FROM facts WHERE dim_text ILIKE '%alpha%'$q$),
	('ilike_utf8_ik',     false, $q$SELECT count(*), sum(id) FROM facts WHERE dim_text ILIKE '%ik%'$q$),
	('ilike_utf8_kelvin', false, $q$SELECT count(*), sum(id) FROM facts WHERE dim_text ILIKE '%kelvin%'$q$),
	('ilike_utf8_topn',   true,  $q$SELECT id FROM facts WHERE dim_text ILIKE '%item_42%' ORDER BY id LIMIT 20$q$),
	('ilike_c_topn',      true,  $q$SELECT id FROM facts WHERE dim_c ILIKE '%code_7%' ORDER BY id LIMIT 20$q$),
	('regex_cs_agg',      false, $q$SELECT count(*), sum(id) FROM facts WHERE dim_text ~ '^Row_1[0-5]_'$q$),
	('regex_ci_agg',      false, $q$SELECT count(*), sum(id) FROM facts WHERE dim_text ~* 'alpha|beta'$q$),
	('regex_cs_topn',     true,  $q$SELECT id FROM facts WHERE dim_text ~ '^Row_[0-9]+_BETA_' ORDER BY id LIMIT 20$q$),
	('regex_ci_topn',     true,  $q$SELECT id FROM facts WHERE dim_text ~* 'kelvin|abc-123' ORDER BY id LIMIT 20$q$),
	('regex_not_cs_topn', true,  $q$SELECT id FROM facts WHERE dim_text !~ 'Row_' ORDER BY id LIMIT 20$q$),
	('regex_not_ci_topn', true,  $q$SELECT id FROM facts WHERE dim_text !~* 'row_|caf' ORDER BY id LIMIT 20$q$);

SELECT n, tag, (pat_check(tag, q, want_topn)).* FROM cases ORDER BY n;

-- Also verify non-C ICU / libc UTF-8 collations if present on this host
SELECT coalesce(bool_and((pat_check(collname,
	format('SELECT count(*), sum(id) FROM facts WHERE dim_text COLLATE %I ILIKE ''%%ik%%''', collname), false)).same), true) AS collations_parity
FROM pg_collation
WHERE collname IN ('und-x-icu', 'en_US.utf8', 'tr-TR-x-icu') AND collencoding IN (-1, 6);

-- Untaken CASE branch with invalid regex must NOT fail at plan/compile time, and NULL-only rows must not fail either
SELECT
	(pat_check('case_untaken_bad_regex', $q$SELECT count(*) FROM facts WHERE CASE WHEN id < 0 THEN dim_text ~ '[invalid' ELSE id <= 10 END$q$, false)).same AS case_untaken_ok,
	(pat_check('case_false_bad_regex',   $q$SELECT count(*) FROM facts WHERE CASE WHEN false THEN dim_text ~ '[invalid' ELSE id <= 10 END$q$, false)).same AS case_false_ok,
	(pat_check('case_null_bad_regex',    $q$SELECT count(*) FROM facts WHERE CASE WHEN id = 6001 THEN dim_text ~ '[invalid' ELSE false END$q$, false)).same AS case_null_ok;

-- Nondeterministic collation LIKE / ILIKE / regex must match PostgreSQL semantics (never silently run byte fast path)
DO $$
DECLARE
	have_icu bool;
	sift_like text;
	pg_like text;
	err_ilike text := 'ok';
	err_re text := 'ok';
BEGIN
	SELECT EXISTS (SELECT 1 FROM pg_collation WHERE collprovider = 'i') INTO have_icu;
	IF NOT have_icu THEN
		RAISE NOTICE 'nd_collation_skipped';
		RETURN;
	END IF;
	EXECUTE 'CREATE COLLATION pg_temp.sift_nd (provider = icu, locale = ''und-u-ks-level2'', deterministic = false)';
	-- LIKE on nondeterministic collation: PG 18 matches case-insensitively; PG 17 raises feature_not_supported.
	-- Either way, sift.enable_agg = on must match sift.enable_agg = off identically (never byte fast-path mismatch).
	PERFORM set_config('sift.enable_agg', 'on', true);
	BEGIN
		SELECT count(*)::text INTO sift_like FROM facts WHERE dim_text COLLATE pg_temp.sift_nd LIKE '%alpha%';
	EXCEPTION WHEN feature_not_supported THEN
		sift_like := 'feature_not_supported';
	END;
	PERFORM set_config('sift.enable_agg', 'off', true);
	BEGIN
		SELECT count(*)::text INTO pg_like FROM facts WHERE dim_text COLLATE pg_temp.sift_nd LIKE '%alpha%';
	EXCEPTION WHEN feature_not_supported THEN
		pg_like := 'feature_not_supported';
	END;
	IF sift_like IS DISTINCT FROM pg_like THEN
		RAISE EXCEPTION 'nd collation LIKE mismatch: sift=%, pg=%', sift_like, pg_like;
	END IF;
	PERFORM set_config('sift.enable_agg', 'on', true);
	BEGIN
		PERFORM count(*) FROM facts WHERE dim_text COLLATE pg_temp.sift_nd ILIKE '%alpha%';
	EXCEPTION WHEN feature_not_supported THEN
		err_ilike := 'feature_not_supported';
	END;
	BEGIN
		PERFORM count(*) FROM facts WHERE dim_text COLLATE pg_temp.sift_nd ~ 'alpha';
	EXCEPTION WHEN feature_not_supported THEN
		err_re := 'feature_not_supported';
	END;
	IF err_ilike <> 'feature_not_supported' OR err_re <> 'feature_not_supported' THEN
		RAISE EXCEPTION 'expected feature_not_supported, got ilike=%, re=%', err_ilike, err_re;
	END IF;
END $$;

DROP FUNCTION pat_check(text, text, bool);
DROP TABLE cases, facts;

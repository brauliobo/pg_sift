-- doc @? 'strict $.k ? (@ == literal)' (or !=, the literal first, a nested path, a $var) and jsonb_path_exists(doc, .., silent => true) on the shredded leaves of a document: the scan
-- decides each row from the JSON type of the leaf and its text or integer, without the document. A lax path, an order of numbers, a literal the leaf does not hold exactly
-- and a NOT of the test keep the normal plan (a NULL test is not a false one there). Every document shape (no object, an array at the path, a number the leaf cannot hold, a JSON null, a missing key) gives what the heap gives.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE analysis (id int, entity_id int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO analysis
SELECT i, i % 50,
       CASE i % 16
            WHEN 0 THEN NULL
            WHEN 1 THEN '{}'::jsonb
            WHEN 2 THEN jsonb_build_object('score', jsonb_build_array(i % 9, 1), 'kind', jsonb_build_array('a'), 'flag', '{}'::jsonb)
            WHEN 3 THEN jsonb_build_object('score', i % 9 + 0.5, 'kind', 5, 'flag', 'true')
            WHEN 4 THEN jsonb_build_object('score', (i % 9)::text, 'kind', NULL, 'flag', NULL)
            WHEN 5 THEN jsonb_build_array(jsonb_build_object('score', i % 9, 'kind', 'a', 'flag', true))
            WHEN 6 THEN jsonb_build_object('score', NULL, 'flag', 1, 'm', jsonb_build_array(jsonb_build_object('v', i % 9)))
            WHEN 7 THEN jsonb_build_object('score', 3.0, 'kind', 'a', 'm', jsonb_build_object('v', 3e9))
            WHEN 8 THEN to_jsonb(i % 9)
            WHEN 9 THEN jsonb_build_object('score', 12345678901234567890, 'm', 'x')
            ELSE jsonb_build_object('score', i % 9, 'kind', CASE WHEN i % 3 = 0 THEN 'a' ELSE 'b' END, 'flag', i % 2 = 0, 'm', jsonb_build_object('v', i % 9))
       END
FROM generate_series(1, 4000) i;
CREATE INDEX analysis_col ON analysis USING sift_col (id, entity_id, doc) WITH (paths = 'doc.score int8, doc.kind text, doc.flag bool, doc.m.v int4');
VACUUM (FREEZE, ANALYZE) analysis;

CREATE FUNCTION scan_same(q text) RETURNS TABLE (scan bool, same bool) LANGUAGE plpgsql AS $$
DECLARE l text; got bigint; want bigint;
BEGIN
	scan := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		scan := scan OR l ~ 'Custom Scan \(Sift';
	END LOOP;
	EXECUTE q INTO got;
	SET LOCAL sift.enable_agg = off;
	EXECUTE q INTO want;
	RESET sift.enable_agg;
	same := got = want;
	RETURN NEXT;
END $$;

CREATE TABLE paths (pat text);
INSERT INTO paths VALUES
	('strict $.score ? (@ == 3)'), ('strict $.score ? (@ != 3)'), ('strict $.score ? (3 == @)'), ('strict $.score ? (@ == 0)'),
	('strict $.score ? (@ == null)'), ('strict $.score ? (@ != null)'), ('strict $.score ? (@ == "3")'), ('strict $.score ? (@ == 3.5)'),
	('strict $.kind ? (@ == "a")'), ('strict $.kind ? (@ != "a")'), ('strict $.kind ? (@ == 5)'), ('strict $.kind ? (@ != null)'),
	('strict $.flag ? (@ == true)'), ('strict $.flag ? (@ != false)'), ('strict $.flag ? (@ == "true")'), ('strict $.flag ? (@ == null)'),
	('strict $.m.v ? (@ == 4)'), ('strict $.m.v ? (@ != 4)'), ('strict $.m.v ? (@ == 3000000000)'),
	('strict $.score ? (@ > 5)'), ('$.score ? (@ == 3)'), ('strict $.score'), ('strict $.nokey ? (@ == 1)');

SELECT p.pat, (scan_same(format('SELECT count(*) FROM analysis WHERE doc @? %L', p.pat))).* FROM paths p ORDER BY p.pat;

SELECT p.pat, (scan_same(format('SELECT count(*) FROM analysis WHERE jsonb_path_exists(doc, %L, silent => true)', p.pat))).* FROM paths p
WHERE p.pat LIKE 'strict%==%' ORDER BY p.pat;

-- a $var, IS TRUE, an OR, a FILTER, another qual and IS NOT TRUE (a NULL and a false test are alike) run in the scan; a NOT keeps the normal plan
SELECT t.q, (scan_same(t.q)).* FROM (VALUES
	($$SELECT count(*) FROM analysis WHERE jsonb_path_exists(doc, 'strict $.kind ? (@ == $k)', '{"k": "b"}', true)$$),
	($$SELECT count(*) FROM analysis WHERE (doc @? 'strict $.score ? (@ == 4)') IS TRUE$$),
	($$SELECT count(*) FROM analysis WHERE doc @? 'strict $.score ? (@ == 4)' OR doc @? 'strict $.kind ? (@ == "a")'$$),
	($$SELECT count(*) FILTER (WHERE doc @? 'strict $.flag ? (@ == true)') FROM analysis$$),
	($$SELECT count(*) FROM analysis WHERE entity_id < 10 AND doc @? 'strict $.m.v ? (@ != 2)'$$),
	($$SELECT count(*) FROM analysis WHERE NOT (doc @? 'strict $.kind ? (@ == "a")')$$),
	($$SELECT count(*) FROM analysis WHERE (doc @? 'strict $.kind ? (@ == "a")') IS NOT TRUE$$)) t(q);

DROP TABLE analysis, paths;
DROP FUNCTION scan_same(text);
DROP EXTENSION pg_sift;
RESET max_parallel_workers_per_gather;
RESET seq_page_cost;
RESET random_page_cost;

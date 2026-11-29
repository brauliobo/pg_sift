-- `sum((doc ->> 'score')::float8)` beside a batch qual of another key (`doc ->> 'flag' = 'ok'`): PostgreSQL casts the score of a row the WHERE keeps only, so a text that is no number raises for
-- such a row alone. The scan of an index of format major 2 reads the value of the exception of every row its scan keys keep, and raises the error of the cast for the rows its batch quals keep
-- too: the statement runs in Sift Aggregate with PostgreSQL's rows and error. A statement whose expression decides which rows reach the cast (a CASE, a FILTER) raises for the rows it keeps (Format 2.0),
-- or keeps the normal plan. Format 1 raises for the rows its batch quals keep too, and for the rows a FILTER keeps. Each statement runs with the scan and without it: `scan` or `plain`, then whether the rows (or the error) are the same; `why` says whether
-- sift.explain_why reports an arm the plan uses.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;
-- the score of a row of group 5 is the text `bad` (its flag is `ok` when okbad), of group 6 a container; the others hold a number, a number as a string, null or no score
CREATE FUNCTION co_make(tbl text, bad jsonb, okbad bool, f1 bool) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.test_create_format1', f1::text, true);
	EXECUTE format('CREATE TABLE %I (id int, g int, doc jsonb) WITH (autovacuum_enabled = false)', tbl);
	EXECUTE format($i$INSERT INTO %I SELECT i, i %% 8, CASE WHEN i %% 29 = 0 THEN NULL ELSE jsonb_build_object('channel', 'ch_' || i %% 3,
		'flag', CASE WHEN i %% 8 = 5 THEN CASE WHEN %L THEN 'ok' ELSE 'no' END WHEN i %% 8 = 6 THEN 'skip' WHEN i %% 2 = 0 THEN 'ok' ELSE 'no' END,
		'score', CASE i %% 8 WHEN 5 THEN %L::jsonb WHEN 6 THEN '[1, 2]'::jsonb WHEN 7 THEN to_jsonb((i %% 5)::text) WHEN 3 THEN 'null'::jsonb ELSE to_jsonb((i %% 13) * 0.5) END)
		- CASE WHEN i %% 23 = 0 THEN 'score' ELSE '' END END FROM generate_series(1, 1200) i$i$, tbl, okbad, bad);
	EXECUTE format('CREATE INDEX %I ON %I USING sift_col (id, g, doc) WITH (paths = ''doc.channel text, doc.score float8, doc.flag text'')', tbl || '_col', tbl);
END $$;
SELECT co_make('co', '"bad"', false, false), co_make('co_ok', '"bad"', true, false), co_make('co_num', '4.5', true, false), co_make('co_f1', '"bad"', false, true);
VACUUM ANALYZE co, co_ok, co_num, co_f1;
SELECT sift._test_index_format('co_col') AS f2, sift._test_index_format('co_f1_col') AS f1;

CREATE FUNCTION co_check(q text) RETURNS text LANGUAGE sql AS $$
	SELECT sift_helpers.agg_check_outcome(q) || CASE WHEN EXISTS (SELECT 1 FROM sift.explain_why(q) WHERE used) THEN ' why' ELSE '' END
$$;
CREATE TABLE shapes (n int, label text, q text);
INSERT INTO shapes VALUES
  (1,  'sum beside a text qual',  $q$SELECT count(*), sum((doc ->> 'score')::float8) FROM @ WHERE doc ->> 'flag' = 'ok'$q$),
  (2,  'grouped',                 $q$SELECT doc ->> 'channel' AS channel, sum((doc ->> 'score')::float8), avg((doc ->> 'score')::float8) FROM @ WHERE doc ->> 'flag' = 'ok' GROUP BY 1$q$),
  (3,  'two text quals',          $q$SELECT max((doc ->> 'score')::float8) FROM @ WHERE doc ->> 'flag' = 'ok' AND doc ->> 'channel' <> 'ch_9'$q$),
  (4,  'text qual and scan key',  $q$SELECT sum((doc ->> 'score')::float8) FROM @ WHERE doc ->> 'flag' = 'ok' AND g <> 6$q$),
  (5,  'or of the flag',          $q$SELECT count(*), sum((doc ->> 'score')::float8) FROM @ WHERE doc ->> 'flag' = 'ok' OR id < 3$q$),
  (6,  'key of the read',         $q$SELECT (doc ->> 'score')::float8 AS score, count(*) FROM @ WHERE doc ->> 'flag' = 'ok' AND g IN (0, 2, 4, 5) GROUP BY 1$q$),
  (7,  'cast in the where',       $q$SELECT count(*) FROM @ WHERE (doc ->> 'score')::float8 > 2 AND doc ->> 'flag' = 'ok'$q$),
  (8,  'case guard',              $q$SELECT sum(CASE WHEN doc ->> 'flag' = 'ok' THEN (doc ->> 'score')::float8 END) FROM @ WHERE doc ->> 'channel' = 'ch_1'$q$),
  (9,  'filter guard',            $q$SELECT sum((doc ->> 'score')::float8) FILTER (WHERE g <> 5) FROM @ WHERE doc ->> 'flag' = 'ok'$q$),
  (10, 'no qual',                 $q$SELECT sum((doc ->> 'score')::float8) FROM @$q$);

SELECT tbl, n, label, co_check(replace(q, '@', tbl)) AS outcome
FROM (VALUES (1, 'co'), (2, 'co_ok'), (3, 'co_num'), (4, 'co_f1')) t(ord, tbl), shapes ORDER BY ord, n;

-- after writes (a bad score whose flag is not `ok`) and after the vacuum that rewrites the segments
INSERT INTO co SELECT 5000 + i, 5, jsonb_build_object('flag', 'no', 'score', 'worse', 'channel', 'ch_1') FROM generate_series(1, 50) i;
UPDATE co SET doc = jsonb_set(doc, '{score}', '"x"') WHERE id % 17 = 0 AND doc ->> 'flag' = 'no';
SELECT 'after writes' AS stage, n, co_check(replace(q, '@', 'co')) AS outcome FROM shapes WHERE n <= 6 ORDER BY n;
VACUUM co;
SELECT 'after vacuum' AS stage, n, co_check(replace(q, '@', 'co')) AS outcome FROM shapes WHERE n <= 6 ORDER BY n;

-- a FILTER that casts a member of a map (`m.* float8`, read by its key): PostgreSQL evaluates the conjuncts of a FILTER in order and stops at the first false one, so the cast of a later
-- conjunct, of a later arm of an OR, or of an aggregate's argument under a FILTER, never runs for a row an earlier one drops; a first conjunct casts every row, as the scan does
CREATE TABLE cm (id int, g int, m jsonb) WITH (autovacuum_enabled = false);
INSERT INTO cm SELECT i, i % 5, jsonb_build_object('a', (i % 17) + 0.5, 'b', i % 3) FROM generate_series(1, 1200) i;
UPDATE cm SET m = jsonb_set(m, '{a}', '"bad"') WHERE id = 1234 % 1200;
CREATE INDEX cm_col ON cm USING sift_col (id, g, m) WITH (paths = 'm.* float8');
VACUUM ANALYZE cm;
SELECT n, co_check(q) AS outcome FROM (VALUES
  (1, $q$SELECT count(*) FILTER (WHERE g = 3 AND (m ->> 'a')::float8 > 3) FROM cm$q$),
  (2, $q$SELECT count(*) FILTER (WHERE g = 3 AND (m -> 'a')::float8 > 3) FROM cm$q$),
  (3, $q$SELECT g, count(*) FILTER (WHERE g = 3 AND (m -> 'a')::int > 3) FROM cm GROUP BY 1$q$),
  (4, $q$SELECT sum((m ->> 'a')::float8) FILTER (WHERE g = 3) FROM cm$q$),
  (5, $q$SELECT count(*) FILTER (WHERE (m -> 'a')::float8 > 3 AND g = 3) FROM cm$q$),
  (6, $q$SELECT count(*) FILTER (WHERE g = 3) AS three, count(*) FILTER (WHERE (m -> 'a')::float8 > 3) AS big FROM cm WHERE g <> 4$q$),
  (7, $q$SELECT count(*) FILTER (WHERE (m -> 'a')::float8 > 3 OR g = 3) FROM cm WHERE g <> 4$q$),
  (8, $q$SELECT count(*) FILTER (WHERE g = 3 OR (m -> 'a')::float8 > 3) FROM cm WHERE g <> 4$q$)) v(n, q) ORDER BY n;

DROP TABLE shapes, co, co_ok, co_num, co_f1, cm;
DROP FUNCTION co_check(text), co_make(text, jsonb, bool, bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

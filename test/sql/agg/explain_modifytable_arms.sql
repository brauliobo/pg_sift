-- Characterize arm attribution under ModifyTable (INSERT INTO ... SELECT ...)
-- versus top-level SELECT for the three reconciled arms (single, topn, two_level).
-- PostgreSQL plans grouped/limited INSERT sources at query_level >= 2, so why_arms
-- traverses ModifyTable via plan_has rather than sift_agg_plan_top_arm_used.
SET max_parallel_workers_per_gather = 0;

CREATE TABLE events (
  id int PRIMARY KEY,
  kind text NOT NULL,
  val int NOT NULL,
  doc jsonb,
  pad text NOT NULL DEFAULT repeat('x', 300)
) WITH (autovacuum_enabled = false);
INSERT INTO events (id, kind, val, doc)
SELECT i, 'k' || (i % 5), i % 100,
       jsonb_build_object('parts', (
         SELECT jsonb_agg(jsonb_build_object('cat', 'cat_' || (i + j) % 6, 'score', (i * j) % 10))
         FROM generate_series(1, 1 + i % 3) j
       ))
FROM generate_series(1, 3000) i;
SET client_min_messages = warning;
CREATE INDEX events_col ON events USING sift_col (id, kind, val, doc)
  WITH (paths = 'doc.parts[]{cat text, score float8}');
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) events;

CREATE TABLE tiny_events (id int PRIMARY KEY, kind text NOT NULL, val int NOT NULL, doc jsonb)
  WITH (autovacuum_enabled = false);
INSERT INTO tiny_events
VALUES (1, 'k0', 1, '{"parts":[{"cat":"cat_0","score":5}]}'::jsonb);
SET client_min_messages = warning;
CREATE INDEX tiny_events_col ON tiny_events USING sift_col (id, kind, val, doc)
  WITH (paths = 'doc.parts[]{cat text, score float8}');
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) tiny_events;

CREATE TABLE gate (k int) PARTITION BY RANGE (k);
CREATE TABLE gate_p1 PARTITION OF gate FOR VALUES FROM (1) TO (100);
INSERT INTO gate VALUES (1);
ANALYZE gate;

CREATE TABLE sink_single (kind text, c bigint);
CREATE TABLE sink_topn (id int, val int);
CREATE TABLE sink_two (cat text, a float8);

CREATE FUNCTION plan_info(q text, pat text, OUT is_modifytable boolean, OUT in_plan boolean)
LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	is_modifytable := false;
	in_plan := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ '^Insert on ' THEN
			is_modifytable := true;
		END IF;
		IF l ~ pat THEN
			in_plan := true;
		END IF;
	END LOOP;
END $$;

-- Top-level SELECT baseline: single, topn, two_level winners and native winners.
SELECT q.name,
       (plan_info(q.sql, q.scan_pat)).in_plan AS in_plan,
       w.arm,
       w.used,
       w.slug
FROM (VALUES
  ('select_single_win', 'Sift Aggregate', 'single',
   $q$SELECT kind, count(*) FROM events GROUP BY kind$q$),
  ('select_single_native', 'Sift Aggregate', 'single',
   $q$SELECT kind, count(*) FROM tiny_events GROUP BY kind$q$),
  ('select_topn_win', 'Sift Top-N', 'topn',
   $q$SELECT id, val FROM events ORDER BY val, id LIMIT 10$q$),
  ('select_topn_native', 'Sift Top-N', 'topn',
   $q$SELECT id, val FROM tiny_events ORDER BY val, id LIMIT 10$q$),
  ('select_two_win', 'Sift Two-Level Aggregate', 'two_level',
   $q$SELECT category, avg(score) FROM (
     SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
     FROM events, jsonb_array_elements(doc->'parts') x
     GROUP BY id, x->>'cat'
   ) a GROUP BY 1$q$),
  ('select_two_native', 'Sift Two-Level Aggregate', 'two_level',
   $q$SELECT category, avg(score) FROM (
     SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
     FROM tiny_events, jsonb_array_elements(doc->'parts') x
     GROUP BY id, x->>'cat'
   ) a GROUP BY 1$q$)
) q(name, scan_pat, want_arm, sql),
LATERAL sift.explain_why(q.sql) w
WHERE w.arm = q.want_arm
ORDER BY 1;

-- ModifyTable (INSERT INTO ... SELECT ...): verify ModifyTable is top node,
-- Sift scan presence matches, and sift.explain_refusals notices fire only for
-- native winners and pruned branches (zero false refusals on winning INSERTs).
CREATE TEMP TABLE mt_cases (
  name text,
  scan_pat text,
  expect_arms text[],
  expect_candidates text[],
  sql text
);
INSERT INTO mt_cases VALUES
  ('insert_single_win', 'Sift Aggregate', '{}', '{}',
   $q$INSERT INTO sink_single SELECT kind, count(*) FROM events GROUP BY kind$q$),
  ('insert_single_nested_win', 'Sift Aggregate', '{}', '{}',
   $q$INSERT INTO sink_single
     WITH c AS MATERIALIZED (SELECT kind, count(*) AS c FROM events GROUP BY kind)
     SELECT * FROM c$q$),
  ('insert_single_native', 'Sift Aggregate', '{single}', '{Aggregate}',
   $q$INSERT INTO sink_single SELECT kind, count(*) FROM tiny_events GROUP BY kind$q$),
  ('insert_topn_win', 'Sift Top-N', '{}', '{}',
   $q$INSERT INTO sink_topn SELECT id, val FROM events ORDER BY val, id LIMIT 10$q$),
  ('insert_topn_nested_win', 'Sift Top-N', '{}', '{}',
   $q$INSERT INTO sink_topn
     WITH c AS MATERIALIZED (SELECT id, val FROM events ORDER BY val, id LIMIT 10)
     SELECT * FROM c$q$),
  ('insert_topn_native', 'Sift Top-N', '{topn}', '{Top-N}',
   $q$INSERT INTO sink_topn SELECT id, val FROM tiny_events ORDER BY val, id LIMIT 10$q$),
  ('insert_two_win', 'Sift Two-Level Aggregate', '{}', '{}',
   $q$INSERT INTO sink_two
     SELECT category, avg(score) FROM (
       SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
       FROM events, jsonb_array_elements(doc->'parts') x
       GROUP BY id, x->>'cat'
     ) a GROUP BY 1$q$),
  ('insert_two_nested_kept', 'Sift Two-Level Aggregate', '{}', '{}',
   $q$INSERT INTO sink_two
     SELECT sub.* FROM gate g JOIN (
       WITH c AS MATERIALIZED (
         SELECT category, avg(score) AS a FROM (
           SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
           FROM events, jsonb_array_elements(doc->'parts') x
           GROUP BY id, x->>'cat'
         ) a GROUP BY 1
       )
       SELECT * FROM c OFFSET 0
     ) sub ON true WHERE g.k = 1$q$),
  ('insert_two_native', 'Sift Two-Level Aggregate', '{single,two_level}', '{Aggregate,"Two-Level Aggregate"}',
   $q$INSERT INTO sink_two
     SELECT category, avg(score) FROM (
       SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
       FROM tiny_events, jsonb_array_elements(doc->'parts') x
       GROUP BY id, x->>'cat'
     ) a GROUP BY 1$q$),
  ('insert_two_pruned', 'Sift Two-Level Aggregate', '{single,two_level}', '{Aggregate,"Two-Level Aggregate"}',
   $q$INSERT INTO sink_two
     SELECT sub.* FROM gate g JOIN (
       WITH c AS MATERIALIZED (
         SELECT category, avg(score) AS a FROM (
           SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
           FROM events, jsonb_array_elements(doc->'parts') x
           GROUP BY id, x->>'cat'
         ) a GROUP BY 1
       )
       SELECT * FROM c OFFSET 0
     ) sub ON true WHERE g.k = 999$q$);

SET sift.explain_refusals = on;
SELECT c.name, p.is_modifytable, p.in_plan
FROM mt_cases c,
LATERAL plan_info(c.sql, c.scan_pat) p
ORDER BY c.name;
RESET sift.explain_refusals;

-- EXPLAIN (SIFT, FORMAT JSON) is PostgreSQL 18+: verify JSON refusal Arm,
-- Slug and public Candidate labels match expected attribution on ModifyTable.
DO $$
DECLARE
	r record;
	j jsonb;
	got_arms text[];
	got_candidates text[];
	got_slugs text[];
BEGIN
	IF current_setting('server_version_num')::int < 180000 THEN
		RETURN;
	END IF;
	FOR r IN SELECT * FROM mt_cases ORDER BY name LOOP
		EXECUTE 'EXPLAIN (SIFT, FORMAT JSON, COSTS OFF) ' || r.sql INTO j;
		SELECT coalesce(array_agg(e->>'Arm' ORDER BY e->>'Arm'), '{}'),
		       coalesce(array_agg(e->>'Candidate' ORDER BY e->>'Arm'), '{}'),
		       coalesce(array_agg(DISTINCT e->>'Slug'), '{}')
		INTO got_arms, got_candidates, got_slugs
		FROM jsonb_array_elements(coalesce(j->0->'Sift Refusals', '[]'::jsonb)) e;

		IF got_arms IS DISTINCT FROM r.expect_arms THEN
			RAISE EXCEPTION '%: JSON arms expected %, got %', r.name, r.expect_arms, got_arms;
		END IF;
		IF got_candidates IS DISTINCT FROM r.expect_candidates THEN
			RAISE EXCEPTION '%: JSON candidates expected %, got %', r.name, r.expect_candidates, got_candidates;
		END IF;
		IF array_length(r.expect_arms, 1) IS NOT NULL AND got_slugs IS DISTINCT FROM ARRAY['cost'] THEN
			RAISE EXCEPTION '%: JSON slugs expected {cost}, got %', r.name, got_slugs;
		END IF;
	END LOOP;
END $$;

DROP TABLE mt_cases;
DROP FUNCTION plan_info(text, text);
DROP TABLE sink_two, sink_topn, sink_single;
DROP TABLE gate, tiny_events, events;

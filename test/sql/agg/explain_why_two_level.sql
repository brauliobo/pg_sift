-- sift.explain_why reconciles the two_level arm against the final plan tree,
-- so a two_level scan chosen inside a pruned branch reports used = f (cost)
-- rather than stale used = t.
SET max_parallel_workers_per_gather = 0;

CREATE TABLE events (id int PRIMARY KEY, parent_id int, kind text, doc jsonb)
  WITH (autovacuum_enabled = false);
INSERT INTO events
SELECT i, i % 100, 'k' || i % 5,
       jsonb_build_object('parts', (
         SELECT jsonb_agg(jsonb_build_object('cat', 'cat_' || (i + j) % 6, 'score', (i * j) % 10))
         FROM generate_series(1, 1 + i % 3) j
       ))
FROM generate_series(1, 3000) i;
SET client_min_messages = warning;
CREATE INDEX events_col ON events USING sift_col (id, parent_id, kind, doc)
  WITH (paths = 'doc.parts[]{cat text, score float8}');
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) events;

CREATE TABLE tiny_events (id int PRIMARY KEY, doc jsonb)
  WITH (autovacuum_enabled = false);
INSERT INTO tiny_events
VALUES (1, '{"parts":[{"cat":"cat_0","score":5}]}'::jsonb);
SET client_min_messages = warning;
CREATE INDEX tiny_events_col ON tiny_events USING sift_col (id, doc)
  WITH (paths = 'doc.parts[]{cat text, score float8}');
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) tiny_events;

CREATE TABLE gate (k int) PARTITION BY RANGE (k);
CREATE TABLE gate_p1 PARTITION OF gate FOR VALUES FROM (1) TO (100);
INSERT INTO gate VALUES (1);
ANALYZE gate;

CREATE FUNCTION has_two_level(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Sift Two-Level Aggregate' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

CREATE FUNCTION explain_sift_has_two_level_refusal(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	IF current_setting('server_version_num')::int < 180000 THEN
		RETURN NULL;
	END IF;
	FOR l IN EXECUTE 'EXPLAIN (SIFT, COSTS OFF) ' || q LOOP
		IF l ~ 'Sift Refusal: Two-Level Aggregate \[cost\]' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

CREATE TEMP TABLE two_level_cases (name text, sql text);
INSERT INTO two_level_cases VALUES
  ('top_winner', $q$
    SELECT category, avg(score) AS a FROM (
      SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
      FROM events, jsonb_array_elements(doc->'parts') x
      GROUP BY id, x->>'cat'
    ) a GROUP BY 1
  $q$),
  ('native_winner', $q$
    SELECT category, avg(score) AS a FROM (
      SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
      FROM tiny_events, jsonb_array_elements(doc->'parts') x
      GROUP BY id, x->>'cat'
    ) a GROUP BY 1
  $q$),
  ('nested_kept', $q$
    SELECT sub.* FROM gate g JOIN (
      WITH c AS MATERIALIZED (
        SELECT category, avg(score) AS a FROM (
          SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
          FROM events, jsonb_array_elements(doc->'parts') x
          GROUP BY id, x->>'cat'
        ) a GROUP BY 1
      )
      SELECT * FROM c OFFSET 0
    ) sub ON true WHERE g.k = 1
  $q$),
  ('pruned_branch', $q$
    SELECT sub.* FROM gate g JOIN (
      WITH c AS MATERIALIZED (
        SELECT category, avg(score) AS a FROM (
          SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
          FROM events, jsonb_array_elements(doc->'parts') x
          GROUP BY id, x->>'cat'
        ) a GROUP BY 1
      )
      SELECT * FROM c OFFSET 0
    ) sub ON true WHERE g.k = 999
  $q$);

SELECT q.name,
       has_two_level(q.sql) AS in_plan,
       w.arm,
       w.used,
       w.slug
FROM two_level_cases q,
LATERAL sift.explain_why(q.sql) w
WHERE w.arm = 'two_level'
ORDER BY 1;

-- EXPLAIN (SIFT) is PostgreSQL 18+: verify its refusal line matches NOT w.used.
DO $$
DECLARE r record; got boolean;
BEGIN
	IF current_setting('server_version_num')::int < 180000 THEN
		RETURN;
	END IF;
	FOR r IN
		SELECT q.name, q.sql, NOT w.used AS expect_refusal
		FROM two_level_cases q, LATERAL sift.explain_why(q.sql) w
		WHERE w.arm = 'two_level'
		ORDER BY q.name
	LOOP
		got := explain_sift_has_two_level_refusal(r.sql);
		IF got IS DISTINCT FROM r.expect_refusal THEN
			RAISE EXCEPTION '%: EXPLAIN (SIFT) refusal expected %, got %', r.name, r.expect_refusal, got;
		END IF;
	END LOOP;
END $$;

-- Answer parity against stock PostgreSQL on the winning two-level query.
CREATE TEMP TABLE sift_ans AS
SELECT category, round(avg(score)::numeric, 6) AS a FROM (
  SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
  FROM events, jsonb_array_elements(doc->'parts') x
  GROUP BY id, x->>'cat'
) a GROUP BY 1;

SET sift.enable_agg = off;
CREATE TEMP TABLE pg_ans AS
SELECT category, round(avg(score)::numeric, 6) AS a FROM (
  SELECT id, x->>'cat' AS category, avg((x->>'score')::float8) AS score
  FROM events, jsonb_array_elements(doc->'parts') x
  GROUP BY id, x->>'cat'
) a GROUP BY 1;
RESET sift.enable_agg;

SELECT count(*) AS diff_rows FROM (
  (TABLE sift_ans EXCEPT ALL TABLE pg_ans)
  UNION ALL
  (TABLE pg_ans EXCEPT ALL TABLE sift_ans)
) d;

DROP TABLE sift_ans, pg_ans, two_level_cases;
DROP FUNCTION explain_sift_has_two_level_refusal(text);
DROP FUNCTION has_two_level(text);
DROP TABLE gate;
DROP TABLE tiny_events;
DROP TABLE events;

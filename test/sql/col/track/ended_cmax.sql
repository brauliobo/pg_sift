-- The tombstone of a version a DELETE or an UPDATE ended carries the command that ended it (the cmax of the heap tuple), not the command current when the AFTER trigger of the index
-- runs: a function the statement calls runs SQL of its own and advances the counter before the trigger fires. A cursor the statement opened sees every row it deleted gone (their cmax
-- precedes the cursor's command); with the later command on the tombstone a read through the index without the heap kept them.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE tk (code text PRIMARY KEY, tenant int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false, fillfactor = 100);
INSERT INTO tk SELECT 'c' || i, i % 10, i FROM generate_series(1, 20000) i;
CREATE INDEX tk_c ON tk USING sift_col (code, tenant, amount);
VACUUM (FREEZE, ANALYZE) tk;

-- the first row the statement returns opens a cursor through the index (heap-free) and one over the heap, under the statement's command plus the function's own
CREATE FUNCTION open_cursors() RETURNS int LANGUAGE plpgsql AS $$
DECLARE free refcursor := 'free'; heap refcursor := 'heap'; p text;
BEGIN
	IF EXISTS (SELECT FROM pg_cursors WHERE name = 'free') THEN RETURN 0; END IF;
	PERFORM sift_helpers.set_arm(true);
	p := sift_helpers.plan_text('SELECT tenant, count(*), sum(amount) FROM tk GROUP BY tenant');
	IF NOT sift_helpers.plan_pushed(p) THEN RAISE EXCEPTION 'the plan does not read the index: %', p; END IF;
	OPEN free FOR SELECT string_agg(format('%s:%s:%s', tenant, n, s), ' ' ORDER BY tenant) FROM (SELECT tenant, count(*) AS n, sum(amount) AS s FROM tk GROUP BY tenant) q;
	PERFORM sift_helpers.set_arm(false);
	OPEN heap FOR SELECT string_agg(format('%s:%s:%s', tenant, n, s), ' ' ORDER BY tenant) FROM (SELECT tenant, count(*) AS n, sum(amount) AS s FROM tk GROUP BY tenant) q;
	RETURN 0;
END $$;
CREATE FUNCTION same_answer() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE f refcursor := 'free'; h refcursor := 'heap'; a text; b text;
BEGIN
	FETCH f INTO a;
	FETCH h INTO b;
	CLOSE f;
	CLOSE h;
	IF a IS DISTINCT FROM b THEN RAISE NOTICE 'index: %, heap: %', a, b; END IF;
	RETURN a IS NOT DISTINCT FROM b;
END $$;

BEGIN;
WITH d AS (DELETE FROM tk WHERE code IN (SELECT 'c' || i FROM generate_series(3, 20000, 3) i) RETURNING open_cursors()) SELECT count(*) AS deleted FROM d;
SELECT same_answer() AS delete_cursor_equals_heap;
COMMIT;

BEGIN;
WITH u AS (UPDATE tk SET tenant = tenant + 1 WHERE code IN (SELECT 'c' || i FROM generate_series(4, 20000, 7) i) RETURNING open_cursors()) SELECT count(*) AS updated FROM u;
SELECT same_answer() AS update_cursor_equals_heap;
COMMIT;

SELECT sift_helpers.tk_sums_with_plan_check(0) = sift_helpers.tk_sums_with_plan_check(2) AS committed_equals_heap;
DROP TABLE tk;
DROP FUNCTION open_cursors();
DROP FUNCTION same_answer();
DROP EXTENSION pg_sift_helpers;

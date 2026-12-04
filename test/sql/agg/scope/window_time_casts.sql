-- A window on the time leaf of a scope written through a cast or a date_trunc of it: date::timestamp, timestamp::date against a date (>=, <=, >, =: the bound moves to the next day where
-- the cast rounds), and date_trunc('day'|'month', ts) against a timestamp on and off the start of the unit, each unwrapped into bounds on the leaf itself. Every answer is the heap's.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE wt_pr (entity_id int NOT NULL, parent_id int NOT NULL, PRIMARY KEY (entity_id, parent_id)) WITH (autovacuum_enabled = false);
INSERT INTO wt_pr SELECT e, 1 + e % 5 FROM generate_series(1, 40) e;
CREATE TABLE wt_d (id int PRIMARY KEY, entity_id int NOT NULL, at date NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wt_d SELECT g, 1 + g % 40, DATE '2025-01-01' + g / 20, g % 97 FROM generate_series(1, 6000) g;
CREATE INDEX wt_d_scope ON wt_d USING sift_col (id, entity_id, at, amount) WITH (scope = 'parent_id: entity_id -> wt_pr(entity_id, parent_id)', track_changes = 'ctid');
CREATE TABLE wt_t (id int PRIMARY KEY, entity_id int NOT NULL, ts timestamp NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wt_t SELECT g, 1 + g % 40, TIMESTAMP '2025-01-01' + g * interval '37 minutes', g % 97 FROM generate_series(1, 6000) g;
CREATE INDEX wt_t_scope ON wt_t USING sift_col (id, entity_id, ts, amount) WITH (scope = 'parent_id: entity_id -> wt_pr(entity_id, parent_id)', track_changes = 'ctid');
VACUUM (ANALYZE) wt_d, wt_t, wt_pr;

CREATE FUNCTION wt_check(q text, OUT scope bool, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE l text; a text; b text;
BEGIN
	scope := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		scope := scope OR l ~ 'Custom Scan \(Sift (Scope Scan|Scope Summary)\)';
	END LOOP;
	EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO b;
	PERFORM set_config('sift.enable_agg', 'on', true);
	same := a IS NOT DISTINCT FROM b;
END $$;

SELECT w AS window, (wt_check(format('SELECT p.parent_id, count(*), sum(e.amount) FROM %s e JOIN wt_pr p ON p.entity_id = e.entity_id WHERE p.parent_id = 2 AND %s GROUP BY 1',
	CASE WHEN w ~ 'e\.at' THEN 'wt_d' ELSE 'wt_t' END, w))).*
FROM unnest(ARRAY[
	$$e.at::timestamp >= '2025-02-01' AND e.at::timestamp < '2025-03-01'$$,
	$$e.ts::date >= DATE '2025-02-01' AND e.ts::date <= DATE '2025-02-10'$$,
	$$e.ts::date > DATE '2025-02-03' AND e.ts::date < DATE '2025-02-20'$$,
	$$e.ts::date = DATE '2025-02-03'$$,
	$$date_trunc('day', e.ts) = TIMESTAMP '2025-02-03'$$,
	$$date_trunc('month', e.ts) >= TIMESTAMP '2025-02-15' AND date_trunc('month', e.ts) < TIMESTAMP '2025-03-01'$$,
	$$date_trunc('day', e.ts) > TIMESTAMP '2025-02-03 12:00'$$]) w;

DROP TABLE wt_d, wt_t, wt_pr;
DROP FUNCTION wt_check(text);

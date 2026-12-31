-- The summary answers a scope read once a period: the rows of a VALUES list joined by windows of the time leaf (a fact in two rows counts in both), and the arms of an OR of whole months
-- that never meet, labeled by a CASE of the time leaf; a lookup table larger than the small-dimension limit whose rows the statement filters below it, and a parent the foreign key proves
-- present, compose with the summary. A statement that also names the scope relation by IN over rows that include those it joins is read as the join it is; IN over fewer rows is not.
-- Every answer equals the heap's; a period source the summary cannot tell apart (labels that repeat, arms that meet, a CASE that splits an arm) runs the join, with the same rows.
\set ON_ERROR_STOP on
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE members (entity_id int NOT NULL, set_id int NOT NULL, deleted_at timestamp) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX members_live ON members (set_id, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX members_journal ON members USING sift_col (entity_id, set_id) WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO members SELECT e, 1 + (e - 1) / 30, NULL FROM generate_series(1, 120) e;
CREATE TABLE dim_a (id int PRIMARY KEY, enabled bool NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false);
-- 3000 rows, more than the 1024 a small dimension may have, and 138 of them enabled
INSERT INTO dim_a SELECT d, d <= 160 AND d % 7 <> 0, 'l' || d FROM generate_series(1, 3000) d;
CREATE TABLE dim_b (id int PRIMARY KEY, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_b SELECT d, 'b' || d FROM generate_series(1, 120) d;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL REFERENCES dim_b (id), dim_a_id int NOT NULL, event_date date NOT NULL, deleted_at timestamp, amount float8,
	metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i % 120), 1 + (i % 30), DATE '2025-01-01' + (i % 700), CASE WHEN i % 100 = 0 THEN TIMESTAMP '2025-04-01' END, (i % 41) * 0.5,
	CASE WHEN i % 31 = 0 THEN NULL ELSE jsonb_build_object('score', i % 10) END
FROM generate_series(1, 12000) i;
CREATE INDEX facts_scope ON facts USING sift_col (id, entity_id, dim_a_id, event_date, deleted_at, amount, metrics)
	WITH (key_order = 'entity_id, event_date', paths = 'metrics.score int', scope = 'set_id: entity_id -> members(entity_id, set_id)', track_changes = 'ctid');
ANALYZE members, dim_a, dim_b, facts;

CREATE FUNCTION pg_temp.plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE result jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO result;
	RETURN result->0->'Plan';
END $$;

CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE actual jsonb; expected jsonb;
BEGIN
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO actual;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO expected;
	SET LOCAL sift.enable_agg = on;
	RETURN actual IS NOT DISTINCT FROM expected;
END $$;

-- the node that answered: the stored summary with no granule scanned, else the plan's top custom node
CREATE FUNCTION pg_temp.answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE p jsonb := pg_temp.plan_of(q);
BEGIN
	IF jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")') AND jsonb_path_exists(p, '$.**."Stored Summaries Read" ? (@ >= 1)')
		AND NOT jsonb_path_exists(p, '$.**."Granules" ? (@ like_regex "^[1-9][0-9]* scanned")') THEN
		RETURN 'summary';
	END IF;
	RETURN coalesce((SELECT x #>> '{}' FROM jsonb_path_query(p, '$.**."Custom Plan Provider"') x LIMIT 1), p->>'Node Type')
		|| CASE WHEN jsonb_path_exists(p, '$.**."Scope Route"') THEN ' + route' ELSE '' END;
END $$;

CREATE TABLE cases (name text, q text);
INSERT INTO cases VALUES
	('values_periods', $q$SELECT p.n, count(*), avg((f.metrics->>'score')::int), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (VALUES (1, DATE '2025-03-01', DATE '2025-03-31'), (2, DATE '2026-03-01', DATE '2026-03-31'), (3, DATE '2025-03-10', DATE '2025-05-20')) p(n, s, e)
		ON f.event_date BETWEEN p.s AND p.e WHERE g.set_id = 2 AND g.deleted_at IS NULL GROUP BY p.n ORDER BY p.n$q$),
	('values_half_open', $q$SELECT p.label, count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (VALUES ('prev', DATE '2025-03-01', DATE '2025-04-01'), ('cur', DATE '2026-03-01', DATE '2026-04-01'), ('none', DATE '2030-01-01', DATE '2030-02-01')) p(label, s, e)
		ON f.event_date >= p.s AND f.event_date < p.e WHERE g.set_id = 3 AND g.deleted_at IS NULL AND f.deleted_at IS NULL GROUP BY p.label ORDER BY 1$q$),
	('values_by_key', $q$SELECT g.set_id, p.n, count(*) FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (VALUES (1, DATE '2025-03-01', DATE '2025-04-01'), (2, DATE '2026-03-01', DATE '2026-04-01')) p(n, s, e) ON f.event_date >= p.s AND f.event_date < p.e
		WHERE g.set_id IN (1, 2) AND g.deleted_at IS NULL GROUP BY 1, 2 ORDER BY 1, 2$q$),
	('values_repeated_label', $q$SELECT p.label, count(*) FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (VALUES ('a', DATE '2025-03-01', DATE '2025-04-01'), ('a', DATE '2026-03-01', DATE '2026-04-01')) p(label, s, e) ON f.event_date >= p.s AND f.event_date < p.e
		WHERE g.set_id = 2 AND g.deleted_at IS NULL GROUP BY p.label ORDER BY 1$q$),
	('values_filtered', $q$SELECT p.n, count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (VALUES (1, DATE '2025-03-01', DATE '2025-04-01'), (2, DATE '2026-03-01', DATE '2026-04-01')) p(n, s, e) ON f.event_date >= p.s AND f.event_date < p.e
		WHERE g.set_id = 2 AND g.deleted_at IS NULL AND p.n > 1 GROUP BY p.n ORDER BY p.n$q$),
	('union_periods', $q$SELECT p.n, count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (SELECT 1 AS n, DATE '2025-03-01' AS s, DATE '2025-04-01' AS e UNION ALL SELECT 2, DATE '2026-03-01', DATE '2026-04-01') p ON f.event_date >= p.s AND f.event_date < p.e
		WHERE g.set_id = 2 AND g.deleted_at IS NULL GROUP BY p.n ORDER BY p.n$q$),
	('union_filtered', $q$SELECT p.n, count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (SELECT 1 AS n, DATE '2025-03-01' AS s, DATE '2025-04-01' AS e UNION ALL SELECT 2, DATE '2026-03-01', DATE '2026-04-01') p ON f.event_date >= p.s AND f.event_date < p.e
		WHERE g.set_id = 2 AND g.deleted_at IS NULL AND p.n > 1 GROUP BY p.n ORDER BY p.n$q$),
	('union_repeated_label', $q$SELECT p.n, count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (SELECT 1 AS n, DATE '2025-03-01' AS s, DATE '2025-04-01' AS e UNION ALL SELECT 1, DATE '2026-03-01', DATE '2026-04-01') p ON f.event_date >= p.s AND f.event_date < p.e
		WHERE g.set_id = 2 AND g.deleted_at IS NULL GROUP BY p.n ORDER BY p.n$q$),
	('member_values', $q$SELECT n, count(*), max(c) FROM (SELECT p.n, f.entity_id, count(*) AS c FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (VALUES (1, DATE '2025-03-01', DATE '2025-04-01'), (2, DATE '2026-03-01', DATE '2026-04-01')) p(n, s, e) ON f.event_date >= p.s AND f.event_date < p.e
		WHERE g.set_id = 2 AND g.deleted_at IS NULL
		GROUP BY p.n, f.entity_id) q GROUP BY n ORDER BY n$q$),
	('member_values_filtered', $q$SELECT n, count(*), max(c) FROM (SELECT p.n, f.entity_id, count(*) AS c FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (VALUES (1, DATE '2025-03-01', DATE '2025-04-01'), (2, DATE '2026-03-01', DATE '2026-04-01')) p(n, s, e) ON f.event_date >= p.s AND f.event_date < p.e
		WHERE g.set_id = 2 AND g.deleted_at IS NULL AND p.n > 1
		GROUP BY p.n, f.entity_id) q GROUP BY n ORDER BY n$q$),
	('member_union', $q$SELECT n, count(*), max(c) FROM (SELECT p.n, f.entity_id, count(*) AS c FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (SELECT 1 AS n, DATE '2025-03-01' AS s, DATE '2025-04-01' AS e UNION ALL SELECT 2, DATE '2026-03-01', DATE '2026-04-01') p ON f.event_date >= p.s AND f.event_date < p.e
		WHERE g.set_id = 2 AND g.deleted_at IS NULL
		GROUP BY p.n, f.entity_id) q GROUP BY n ORDER BY n$q$),
	('member_union_filtered', $q$SELECT n, count(*), max(c) FROM (SELECT p.n, f.entity_id, count(*) AS c FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (SELECT 1 AS n, DATE '2025-03-01' AS s, DATE '2025-04-01' AS e UNION ALL SELECT 2, DATE '2026-03-01', DATE '2026-04-01') p ON f.event_date >= p.s AND f.event_date < p.e
		WHERE g.set_id = 2 AND g.deleted_at IS NULL AND p.n > 1
		GROUP BY p.n, f.entity_id) q GROUP BY n ORDER BY n$q$),
	('member_union_repeated_label', $q$SELECT n, count(*), max(c) FROM (SELECT p.n, f.entity_id, count(*) AS c FROM facts f JOIN members g ON g.entity_id = f.entity_id
		JOIN (SELECT 1 AS n, DATE '2025-03-01' AS s, DATE '2025-04-01' AS e UNION ALL SELECT 1, DATE '2026-03-01', DATE '2026-04-01') p ON f.event_date >= p.s AND f.event_date < p.e
		WHERE g.set_id = 2 AND g.deleted_at IS NULL
		GROUP BY p.n, f.entity_id) q GROUP BY n ORDER BY n$q$),
	('or_year_over_year', $q$SELECT CASE WHEN f.event_date >= DATE '2026-03-01' THEN 'cur' ELSE 'prev' END AS period, count(*), avg((f.metrics->>'score')::int)
		FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 AND g.deleted_at IS NULL
		AND ((f.event_date BETWEEN '2026-03-01' AND '2026-03-31') OR (f.event_date BETWEEN '2025-03-01' AND '2025-03-31')) GROUP BY 1 ORDER BY 1$q$),
	('or_case_splits_arm', $q$SELECT CASE WHEN f.event_date >= DATE '2025-03-15' THEN 'cur' ELSE 'prev' END AS period, count(*)
		FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 AND g.deleted_at IS NULL
		AND ((f.event_date BETWEEN '2026-03-01' AND '2026-03-31') OR (f.event_date BETWEEN '2025-03-01' AND '2025-03-31')) GROUP BY 1 ORDER BY 1$q$),
	('or_arms_meet', $q$SELECT CASE WHEN f.event_date >= DATE '2025-05-01' THEN 'cur' ELSE 'prev' END AS period, count(*)
		FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 AND g.deleted_at IS NULL
		AND ((f.event_date BETWEEN '2025-03-01' AND '2025-04-30') OR (f.event_date BETWEEN '2025-04-01' AND '2025-05-31')) GROUP BY 1 ORDER BY 1$q$),
	('lookup_filtered', $q$SELECT count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id JOIN dim_a l ON l.id = f.dim_a_id AND l.enabled IS TRUE
		WHERE g.set_id = 2 AND g.deleted_at IS NULL$q$),
	('lookup_and_parent', $q$SELECT count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id JOIN dim_a l ON l.id = f.dim_a_id AND l.enabled IS TRUE
		JOIN dim_b b ON b.id = f.entity_id WHERE g.set_id = 2 AND g.deleted_at IS NULL$q$),
	('lookup_disabled_only', $q$SELECT count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id JOIN dim_a l ON l.id = f.dim_a_id AND l.enabled IS FALSE
		AND l.id <= 1024 WHERE g.set_id = 2 AND g.deleted_at IS NULL$q$),
	('semi_and_join', $q$SELECT g.set_id, count(*), avg((f.metrics->>'score')::int) FROM facts f JOIN members g ON g.entity_id = f.entity_id AND g.deleted_at IS NULL AND g.set_id IN (1, 2)
		WHERE f.entity_id IN (SELECT entity_id FROM members WHERE deleted_at IS NULL AND set_id IN (1, 2)) GROUP BY g.set_id ORDER BY 1$q$),
	('semi_narrower', $q$SELECT g.set_id, count(*) FROM facts f JOIN members g ON g.entity_id = f.entity_id AND g.deleted_at IS NULL AND g.set_id IN (1, 2)
		WHERE f.entity_id IN (SELECT entity_id FROM members WHERE deleted_at IS NULL AND set_id IN (1, 2) AND entity_id <= 50) GROUP BY g.set_id ORDER BY 1$q$),
	('semi_wider', $q$SELECT g.set_id, count(*) FROM facts f JOIN members g ON g.entity_id = f.entity_id AND g.deleted_at IS NULL AND g.set_id IN (1, 2)
		WHERE f.entity_id IN (SELECT entity_id FROM members WHERE deleted_at IS NULL) GROUP BY g.set_id ORDER BY 1$q$),
	('semi_exists_other_set', $q$SELECT g.set_id, count(*) FROM facts f JOIN members g ON g.entity_id = f.entity_id AND g.deleted_at IS NULL AND g.set_id IN (1, 2)
		WHERE EXISTS (SELECT FROM members m WHERE m.entity_id = f.entity_id AND m.deleted_at IS NULL AND m.set_id = 3) GROUP BY g.set_id ORDER BY 1$q$);

SELECT name, pg_temp.answer(q) AS answer, pg_temp.same(q) AS same FROM cases ORDER BY name;

-- the periods after edits the summary has not folded: a row moved across periods, a deleted row, a member that left the key
UPDATE facts SET event_date = DATE '2026-03-15' WHERE id IN (SELECT f.id FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 AND f.event_date = DATE '2025-03-05');
DELETE FROM facts WHERE id IN (SELECT f.id FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 AND f.event_date = DATE '2026-03-20');
UPDATE members SET deleted_at = TIMESTAMP '2026-01-01' WHERE entity_id = 40;
SELECT name, pg_temp.answer(q) AS answer, pg_temp.same(q) AS same FROM cases WHERE name ~ '^(values|or)_' ORDER BY name;

DROP TABLE cases, facts, dim_a, dim_b, members;

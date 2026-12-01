\pset format unaligned
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET TimeZone = 'UTC';
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 100;
SET random_page_cost = 100;

CREATE TABLE key_sets (parent_id int, tenant_id int, PRIMARY KEY (parent_id, tenant_id));
INSERT INTO key_sets SELECT i, 1 + i % 4 FROM generate_series(1, 40) i;
CREATE INDEX key_sets_col ON key_sets USING sift_col (parent_id, tenant_id) WITH (track_changes = 'ctid');

CREATE TABLE events (id int, parent_id int, created_at timestamp NOT NULL, deleted_at timestamp, value_num int) PARTITION BY RANGE (created_at);
CREATE TABLE facts (LIKE events) PARTITION BY RANGE (created_at);
CREATE TABLE events_a PARTITION OF events FOR VALUES FROM ('2030-01-01') TO ('2030-02-15');
CREATE TABLE events_b PARTITION OF events FOR VALUES FROM ('2030-02-15') TO ('2030-04-01');
CREATE TABLE facts_a PARTITION OF facts FOR VALUES FROM ('2030-01-01') TO ('2030-02-15') USING sift_table;
CREATE TABLE facts_b PARTITION OF facts FOR VALUES FROM ('2030-02-15') TO ('2030-04-01') USING sift_table;

SELECT sift.table_set_option(rel, 'scope', 'tenant_id: parent_id -> key_sets(parent_id, tenant_id) cols(value_num)')
FROM (VALUES ('facts_a'::regclass), ('facts_b'::regclass)) AS parts(rel);
INSERT INTO events
SELECT i, 1 + i % 40, timestamp '2030-01-01' + (i % 90) * interval '1 day', NULL, CASE WHEN i % 17 <> 0 THEN i % 43 END
FROM generate_series(1, 1600) i;
INSERT INTO facts SELECT * FROM events;
CREATE INDEX events_a_col ON events_a USING sift_col (id, parent_id, created_at, deleted_at, value_num)
WITH (key_order = 'parent_id, created_at', scope = 'tenant_id: parent_id -> key_sets(parent_id, tenant_id) cols(value_num)', track_changes = 'ctid');
CREATE INDEX events_b_col ON events_b USING sift_col (id, parent_id, created_at, deleted_at, value_num)
WITH (key_order = 'parent_id, created_at', scope = 'tenant_id: parent_id -> key_sets(parent_id, tenant_id) cols(id, value_num)', track_changes = 'ctid');
CREATE INDEX ON events (id);
CREATE INDEX ON facts (id);
VACUUM (FREEZE, ANALYZE) key_sets, events, facts;

CREATE FUNCTION check_result(q text, expected_plan text, expected_source text DEFAULT '') RETURNS bool LANGUAGE plpgsql AS $$
DECLARE plan text; a jsonb; b jsonb; rows_sql text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
	IF expected_plan <> '' AND position(expected_plan IN plan) = 0 OR expected_plan = '' AND plan LIKE '%Sift Scope%' OR position(expected_source IN plan) = 0 THEN
		RAISE EXCEPTION 'Unexpected plan for %: %', q, plan;
	END IF;
	rows_sql := 'SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (' || q || ') r';
	EXECUTE rows_sql INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE rows_sql INTO b;
	IF a IS DISTINCT FROM b THEN
		RAISE EXCEPTION 'Result mismatch for %', q;
	END IF;
	RETURN true;
END $$;

CREATE FUNCTION check_scopes(fact regclass, source text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE members text := ' WHERE parent_id IN (SELECT parent_id FROM key_sets WHERE tenant_id = 2)';
BEGIN
	RETURN check_result(format('SELECT count(*), sum(value_num), avg(value_num) FROM %s', fact) || members, 'Sift Scope Summary', source)
		AND check_result(format('SELECT count(*), sum(value_num) FROM %s', fact) || members ||
			' AND created_at >= timestamp ''2030-02-10'' AND created_at < timestamp ''2030-02-20''', 'Sift Scope Summary', source)
		AND check_result(format('SELECT date_trunc(''month'', created_at), count(*), sum(value_num) FROM %s', fact) || members ||
			' GROUP BY 1', 'Sift Scope Summary')
		AND check_result(format($q$SELECT tenant_id, date_trunc('month', created_at), count(*), sum(value_num) FROM %s
			JOIN key_sets USING (parent_id) WHERE tenant_id = 2 GROUP BY 1, 2$q$, fact), 'Sift Scope Summary');
END $$;

SELECT check_result(format($q$SELECT parent_id, count(*) FROM %s WHERE deleted_at IS NULL
	AND created_at >= timestamp '2030-02-15' AND created_at < timestamp '2030-04-01' GROUP BY 1$q$, fact), 'Sift Aggregate') AS pruned
FROM (VALUES ('events'::regclass), ('facts'::regclass)) AS engines(fact);
SET random_page_cost = 4;
SELECT check_result(format($q$SELECT count(*) FROM %s WHERE id = 44
	AND created_at >= timestamp '2030-01-01' AND created_at < timestamp '2030-02-15'$q$, fact), 'Index Scan') AS point_lookup
FROM (VALUES ('events'::regclass), ('facts'::regclass)) AS engines(fact);
SET random_page_cost = 100;
SELECT check_scopes(fact, 'Stored summary') AS scoped
FROM (VALUES ('events'::regclass), ('facts'::regclass)) AS engines(fact);

BEGIN;
INSERT INTO events VALUES (1601, 1, '2030-02-10', NULL, 200), (1602, 5, '2030-03-01', NULL, 300);
INSERT INTO facts SELECT * FROM events WHERE id > 1600;
UPDATE events SET value_num = 99, created_at = '2030-03-10' WHERE id = 4;
UPDATE facts SET value_num = 99, created_at = '2030-03-10' WHERE id = 4;
UPDATE events SET deleted_at = created_at WHERE id = 8;
UPDATE facts SET deleted_at = created_at WHERE id = 8;
DELETE FROM events WHERE id = 12;
DELETE FROM facts WHERE id = 12;
SELECT check_scopes(fact, '') AS overlay
FROM (VALUES ('events'::regclass), ('facts'::regclass)) AS engines(fact);
DELETE FROM key_sets WHERE parent_id = 1 AND tenant_id = 2;
INSERT INTO key_sets VALUES (2, 2), (6, 2);

SELECT check_scopes(fact, '') AS edited
FROM (VALUES ('events'::regclass), ('facts'::regclass)) AS engines(fact);
SELECT check_result(format($q$SELECT value_num %% 3, count(*), sum(value_num) FROM %s
	WHERE deleted_at IS NULL AND parent_id IN (SELECT parent_id FROM key_sets WHERE tenant_id = 2) GROUP BY 1$q$, fact), 'Sift Scope Scan', 'Member scan') AS live_scan
FROM (VALUES ('events'::regclass), ('facts'::regclass)) AS engines(fact);
ROLLBACK;

CREATE TABLE events_c PARTITION OF events FOR VALUES FROM ('2030-04-01') TO ('2030-05-01');
CREATE TABLE facts_c PARTITION OF facts FOR VALUES FROM ('2030-04-01') TO ('2030-05-01') USING sift_table;
INSERT INTO events VALUES (1603, 1, '2030-04-01', NULL, 400);
INSERT INTO facts SELECT * FROM events WHERE id = 1603;
SELECT check_result(format($q$SELECT count(*), sum(value_num) FROM %s
	WHERE parent_id IN (SELECT parent_id FROM key_sets WHERE tenant_id = 2)$q$, fact), '') AS missing_scope
FROM (VALUES ('events'::regclass), ('facts'::regclass)) AS engines(fact);
SELECT check_result(format($q$SELECT count(*), sum(value_num) FROM %s WHERE created_at >= timestamp '2030-02-15'
	AND created_at < timestamp '2030-04-01' AND parent_id IN (SELECT parent_id FROM key_sets WHERE tenant_id = 2)$q$, fact),
	'Sift Scope Summary', 'Stored summary') AS pruned_scope
FROM (VALUES ('events'::regclass), ('facts'::regclass)) AS engines(fact);

DROP FUNCTION check_scopes(regclass, text), check_result(text, text, text);
DROP TABLE facts, events, key_sets;
DROP EXTENSION pg_sift;

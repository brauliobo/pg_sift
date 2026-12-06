-- The newest rows of a scope key within a window of the time leaf come out of the ring of the summary when the rows it reads from the newest down reach the window's lower bound or hold the
-- limit inside it; when the rows above the window are more than a read takes, the join answers. A statement that returns columns no leaf holds (SELECT f.*) fetches each row of the ring
-- by its unique key, one heap fetch a row, and runs the join when the fetched row is not the one the ring names. Every answer equals the heap's, row for row, before and after edits.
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
CREATE TABLE dim_b (id int PRIMARY KEY, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_b SELECT d, 'b' || d FROM generate_series(1, 120) d;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL REFERENCES dim_b (id), event_date date NOT NULL, amount float8, body text, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i % 120), DATE '2025-01-01' + (i % 700), (i % 41) * 0.5, 'body ' || i, jsonb_build_object('n', i % 13) FROM generate_series(1, 12000) i;
CREATE INDEX facts_scope ON facts USING sift_col (id, entity_id, event_date, amount)
	WITH (key_order = 'entity_id, event_date', scope = 'set_id: entity_id -> members(entity_id, set_id)', track_changes = 'ctid');
CREATE TABLE events (id bigint PRIMARY KEY, entity_id int NOT NULL, ts timestamptz NOT NULL, qty int, note text) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT g, 1 + (g % 120), TIMESTAMPTZ '2025-01-01 00:00+00' + (g * 37) * interval '1 minute', g % 7, 'n' || g FROM generate_series(1, 12000) g;
CREATE INDEX events_scope ON events USING sift_col (id, entity_id, ts, qty)
	WITH (key_order = 'entity_id, ts', scope = 'set_id: entity_id -> members(entity_id, set_id)', track_changes = 'ctid');
ANALYZE members, dim_b, facts, events;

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

-- where the rows came from, and the heap fetches of a Stored Top-N
CREATE FUNCTION pg_temp.answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE p jsonb := pg_temp.plan_of(q);
BEGIN
	RETURN coalesce((SELECT x #>> '{}' FROM jsonb_path_query(p, '$.**."Scope Source"') x LIMIT 1), 'no scope node')
		|| coalesce(', ' || (SELECT x #>> '{}' FROM jsonb_path_query(p, '$.**."Heap Fetches"') x LIMIT 1) || ' heap fetches', '');
END $$;

CREATE TABLE cases (name text, q text);
INSERT INTO cases VALUES
	('window_newest', $q$SELECT f.id, f.event_date, f.amount FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 AND g.deleted_at IS NULL
		AND f.event_date BETWEEN '2025-01-01' AND '2026-12-31' ORDER BY f.event_date DESC, f.id DESC LIMIT 20$q$),
	('window_recent', $q$SELECT f.id, f.event_date FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 AND g.deleted_at IS NULL
		AND f.event_date BETWEEN '2026-06-01' AND '2026-10-31' ORDER BY f.event_date DESC, f.id LIMIT 20$q$),
	('window_after_rows', $q$SELECT f.id, f.event_date FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 AND g.deleted_at IS NULL
		AND f.event_date >= '2027-01-01' ORDER BY f.event_date DESC, f.id DESC LIMIT 20$q$),
	('window_below_reach', $q$SELECT f.id, f.event_date FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 AND g.deleted_at IS NULL
		AND f.event_date BETWEEN '2025-01-01' AND '2025-01-03' ORDER BY f.event_date DESC, f.id DESC LIMIT 20$q$),
	('star', $q$SELECT f.* FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 AND g.deleted_at IS NULL ORDER BY f.event_date DESC, f.id DESC LIMIT 20$q$),
	('star_window_key', $q$SELECT f.*, g.set_id FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 3 AND g.deleted_at IS NULL
		AND f.event_date < '2026-09-01' ORDER BY f.event_date DESC, f.id LIMIT 7$q$),
	('star_parent', $q$SELECT f.* FROM facts f JOIN members g ON g.entity_id = f.entity_id JOIN dim_b b ON b.id = f.entity_id WHERE g.set_id = 2 AND g.deleted_at IS NULL
		ORDER BY f.event_date DESC, f.id DESC LIMIT 20$q$),
	('ts_window_star', $q$SELECT e.* FROM events e JOIN members g ON g.entity_id = e.entity_id WHERE g.set_id = 3 AND g.deleted_at IS NULL
		AND e.ts >= '2025-07-01' AND e.ts < '2025-08-01 12:00+00' ORDER BY e.ts DESC, e.id LIMIT 15$q$);

SELECT name, pg_temp.answer(q) AS answer, pg_temp.same(q) AS same FROM cases ORDER BY name;

-- edits the summary has not folded: updated payloads, a newest row moved back in time, deleted rows, a row moved to another entity, a member that left the key, new rows
UPDATE facts SET body = 'changed', amount = amount + 1 WHERE id IN (SELECT f.id FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 ORDER BY f.event_date DESC, f.id DESC LIMIT 5 OFFSET 2);
UPDATE facts SET event_date = event_date - 400 WHERE id IN (SELECT f.id FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 ORDER BY f.event_date DESC, f.id DESC LIMIT 2);
DELETE FROM facts WHERE id IN (SELECT f.id FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 ORDER BY f.event_date DESC, f.id DESC LIMIT 3);
UPDATE facts SET entity_id = 95 WHERE id IN (SELECT f.id FROM facts f JOIN members g ON g.entity_id = f.entity_id WHERE g.set_id = 2 ORDER BY f.event_date DESC, f.id DESC LIMIT 2 OFFSET 4);
UPDATE members SET deleted_at = TIMESTAMP '2026-01-01' WHERE entity_id = 40;
INSERT INTO facts VALUES (900001, 31, DATE '2026-11-20', 1.5, 'new', '{"n": 1}'), (900002, 32, DATE '2026-07-15', 2.5, 'new old', NULL);
SELECT name, pg_temp.answer(q) AS answer, pg_temp.same(q) AS same FROM cases ORDER BY name;
-- the same rows inside the transaction that made the edits: the join answers
BEGIN;
DELETE FROM facts WHERE id = 900001;
SELECT name, pg_temp.answer(q) AS answer, pg_temp.same(q) AS same FROM cases WHERE name ~ '^star' ORDER BY name;
ROLLBACK;

DROP TABLE cases, facts, events, dim_b, members;

-- The members whose pairs changed since the scope summary are found by member key, and a text, varchar or uuid member is found as an integer one is, a long one (249 bytes) too: the read of the key
-- takes them as the changes since the summary (Summary Coverage: Corrected with changes). Every read returns the rows of the join, through the scope node, through sift with sift.agg_scope off and through the normal plan.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
-- the scope summary is Format 2.0 (its key store holds a member of up to 255 bytes); the testing library builds new indexes in Format 1.0 when told to
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

-- 400 members, 100 facts each, one member for each day. The same data with an integer, text, varchar and uuid member, and with a text member of 249 bytes
CREATE TABLE i_events (id int PRIMARY KEY, m int, at date, kind int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO i_events SELECT i, 1 + (i - 1) / 100, date '2024-01-01' + (i - 1) / 100, i % 4, i % 100 FROM generate_series(1, 40000) i;
CREATE TABLE i_pairs (m int NOT NULL, k int NOT NULL, PRIMARY KEY (m, k)) WITH (autovacuum_enabled = false);
INSERT INTO i_pairs SELECT m, 1 + m % 10 FROM generate_series(1, 400) m;
CREATE TABLE t_events (id int PRIMARY KEY, m text, at date, kind int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO t_events SELECT id, 'acct-' || lpad(m::text, 4, '0'), at, kind, amount FROM i_events;
CREATE TABLE t_pairs (m text NOT NULL, k int NOT NULL, PRIMARY KEY (m, k)) WITH (autovacuum_enabled = false);
INSERT INTO t_pairs SELECT 'acct-' || lpad(m::text, 4, '0'), k FROM i_pairs;
CREATE TABLE v_events (id int PRIMARY KEY, m varchar(400), at date, kind int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO v_events SELECT id, m, at, kind, amount FROM t_events;
CREATE TABLE u_events (id int PRIMARY KEY, m uuid, at date, kind int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO u_events SELECT id, md5('acct-' || m)::uuid, at, kind, amount FROM i_events;
CREATE TABLE u_pairs (m uuid NOT NULL, k int NOT NULL, PRIMARY KEY (m, k)) WITH (autovacuum_enabled = false);
INSERT INTO u_pairs SELECT md5('acct-' || m)::uuid, k FROM i_pairs;
CREATE TABLE l_events (id int PRIMARY KEY, m text, at date, kind int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO l_events SELECT id, repeat('long-', 49) || lpad(m::text, 4, '0'), at, kind, amount FROM i_events;
CREATE TABLE l_pairs (m text NOT NULL, k int NOT NULL, PRIMARY KEY (m, k)) WITH (autovacuum_enabled = false);
INSERT INTO l_pairs SELECT repeat('long-', 49) || lpad(m::text, 4, '0'), k FROM i_pairs;
-- the events of the last 50 days with members of 249 bytes, the others short
CREATE TABLE x_events (id int PRIMARY KEY, m text, at date, kind int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO x_events SELECT id, CASE WHEN m > 350 THEN repeat('long-', 49) || lpad(m::text, 4, '0') ELSE 'acct-' || lpad(m::text, 4, '0') END, at, kind, amount FROM i_events;
CREATE TABLE x_pairs (m text NOT NULL, k int NOT NULL, PRIMARY KEY (m, k)) WITH (autovacuum_enabled = false);
INSERT INTO x_pairs SELECT CASE WHEN m > 350 THEN repeat('long-', 49) || lpad(m::text, 4, '0') ELSE 'acct-' || lpad(m::text, 4, '0') END, k FROM i_pairs;

CREATE INDEX i_pairs_j ON i_pairs USING sift_col (m, k) WITH (track_changes = 'ctid');
CREATE INDEX i_events_col ON i_events USING sift_col (id, m, at, kind, amount) WITH (key_cut = 'at', scope = 'k: m -> i_pairs(m, k)');
REINDEX INDEX i_events_col;
CREATE INDEX t_pairs_j ON t_pairs USING sift_col (m, k) WITH (track_changes = 'ctid');
CREATE INDEX t_events_col ON t_events USING sift_col (id, m, at, kind, amount) WITH (key_cut = 'at', scope = 'k: m -> t_pairs(m, k)');
REINDEX INDEX t_events_col;
CREATE INDEX u_pairs_j ON u_pairs USING sift_col (m, k) WITH (track_changes = 'ctid');
CREATE INDEX u_events_col ON u_events USING sift_col (id, m, at, kind, amount) WITH (key_cut = 'at', scope = 'k: m -> u_pairs(m, k)');
REINDEX INDEX u_events_col;
CREATE INDEX l_pairs_j ON l_pairs USING sift_col (m, k) WITH (track_changes = 'ctid');
CREATE INDEX l_events_col ON l_events USING sift_col (id, m, at, kind, amount) WITH (key_cut = 'at', scope = 'k: m -> l_pairs(m, k)');
REINDEX INDEX l_events_col;
CREATE INDEX x_pairs_j ON x_pairs USING sift_col (m, k) WITH (track_changes = 'ctid');
CREATE INDEX x_events_col ON x_events USING sift_col (id, m, at, kind, amount) WITH (key_cut = 'at', scope = 'k: m -> x_pairs(m, k)');
REINDEX INDEX x_events_col;
-- a varchar fact column of the text pairs
CREATE INDEX v_events_col ON v_events USING sift_col (id, m, at, kind, amount) WITH (key_cut = 'at', scope = 'k: m -> t_pairs(m, k)');
REINDEX INDEX v_events_col;
VACUUM (FREEZE, ANALYZE) i_events, i_pairs, t_events, t_pairs, v_events, u_events, u_pairs, l_events, l_pairs, x_events, x_pairs;

-- pairs of key 11 for ten members that are 40 apart
INSERT INTO i_pairs SELECT m, 11 FROM generate_series(7, 400, 40) m;
INSERT INTO t_pairs SELECT 'acct-' || lpad(m::text, 4, '0'), 11 FROM generate_series(7, 400, 40) m;
INSERT INTO u_pairs SELECT md5('acct-' || m)::uuid, 11 FROM generate_series(7, 400, 40) m;
INSERT INTO l_pairs SELECT repeat('long-', 49) || lpad(m::text, 4, '0'), 11 FROM generate_series(7, 400, 40) m;
INSERT INTO x_pairs SELECT CASE WHEN m > 350 THEN repeat('long-', 49) || lpad(m::text, 4, '0') ELSE 'acct-' || lpad(m::text, 4, '0') END, 11 FROM generate_series(7, 400, 40) m;

-- the read of key 11 as planned, the rows through every plan, the Scope Source and the Summary Coverage of the node
CREATE FUNCTION patch_read(events text, pairs text, key int, OUT same boolean, OUT route text, OUT cube text)
LANGUAGE plpgsql AS $$
DECLARE
	q text := format('SELECT count(*), sum(amount), min(id), max(id) FROM %I e JOIN %I p ON p.m = e.m WHERE p.k = %s', events, pairs, key);
	p jsonb;
	a text;
	b text;
	c text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE 'SELECT coalesce(json_agg(t)::text, '''') FROM (' || q || ') t' INTO a;
	SET LOCAL sift.agg_scope = off;
	EXECUTE 'SELECT coalesce(json_agg(t)::text, '''') FROM (' || q || ') t' INTO b;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(json_agg(t)::text, '''') FROM (' || q || ') t' INTO c;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.agg_scope = on;
	same := a = b AND b = c;
	route := jsonb_path_query_first(p, '$.**."Scope Source"') #>> '{}';
	cube := jsonb_path_query_first(p, '$.**."Summary Coverage"') #>> '{}';
END $$;

SELECT label, r.* FROM (VALUES
	('integer member', 'i_events', 'i_pairs'),
	('text member', 't_events', 't_pairs'),
	('varchar facts, text pairs', 'v_events', 't_pairs'),
	('uuid member', 'u_events', 'u_pairs'),
	('text member of 249 bytes', 'l_events', 'l_pairs'),
	('text member, 50 days of 249 bytes', 'x_events', 'x_pairs')
) v (label, events, pairs), LATERAL patch_read(events, pairs, 11) r;

-- a member with a pair now and no fact, and a member whose last pair ended
INSERT INTO t_pairs VALUES ('acct-9999', 11), ('acct-0100', 11);
DELETE FROM t_pairs WHERE m = 'acct-0007' AND k = 11;
SELECT * FROM patch_read('t_events', 't_pairs', 11);

-- the member read by the statement (a count of its distinct values)
CREATE FUNCTION distinct_same(events text, pairs text, key int) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	q text := format('SELECT count(DISTINCT m), count(*) FROM %I e WHERE e.m IN (SELECT m FROM %I WHERE k = %s)', events, pairs, key);
	a text;
	b text;
BEGIN
	EXECUTE 'SELECT row(t.*)::text FROM (' || q || ') t' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT row(t.*)::text FROM (' || q || ') t' INTO b;
	SET LOCAL sift.enable_agg = on;
	RETURN a = b;
END $$;
SELECT label, distinct_same(events, pairs, 11) FROM (VALUES
	('integer member', 'i_events', 'i_pairs'),
	('text member', 't_events', 't_pairs'),
	('varchar facts, text pairs', 'v_events', 't_pairs'),
	('uuid member', 'u_events', 'u_pairs'),
	('text member of 249 bytes', 'l_events', 'l_pairs'),
	('text member, 50 days of 249 bytes', 'x_events', 'x_pairs')
) v (label, events, pairs);

DROP FUNCTION distinct_same(text, text, int);
DROP FUNCTION patch_read(text, text, int);
DROP TABLE i_events, i_pairs, t_events, t_pairs, v_events, u_events, u_pairs, l_events, l_pairs, x_events, x_pairs CASCADE;
DROP EXTENSION pg_sift;

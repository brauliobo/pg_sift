-- The scope summary and the router count the facts as the index heard of their deletes: a read takes them only while the index heard of every delete the snapshot sees
-- (sift_f2_deletes_heard). The deletes made while the tracking trigger is disabled, and those of the statement a BEFORE DELETE trigger runs in (their tracking events are pending), are
-- not heard: every scoped count, average and top-N then answers as stock PostgreSQL does. The trigger fires for a replica session too, whose deletes are heard; once the trigger is
-- back, tracked deletes are heard and the summary answers again.
-- the scope summary is Format 2.0; the testing library builds new indexes in Format 1.0 when told to
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
\ir test/common/sql/col/scope/base.sql

CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO tenant_scope SELECT i, 1 + i % 10 FROM generate_series(1, 360) i;
CREATE INDEX tenant_scope_journal ON tenant_scope USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE TABLE events (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, v int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, 1 + (i * 7919) % 400, timestamptz '2026-01-01' + (i % 2880) * interval '1 minute', i % 10 FROM generate_series(1, 20000) i;
CREATE INDEX events_col ON events USING sift_col (id, dim_a_id, created_at, v) WITH (key_order = 'off', scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id)');
REINDEX INDEX events_col;
VACUUM (FREEZE, ANALYZE) events, tenant_scope;

CREATE TABLE shapes (n int, label text, q text);
INSERT INTO shapes VALUES
	(1, 'count and sum', 'SELECT count(*), sum(v) FROM events e WHERE @'),
	(2, 'average',       'SELECT avg(v) FROM events e WHERE @'),
	(3, 'by v',          'SELECT v, count(*) FROM events e WHERE @ GROUP BY v'),
	(4, 'latest 20',     'SELECT id, created_at FROM events e WHERE @ ORDER BY created_at DESC, id DESC LIMIT 20');

CREATE FUNCTION probe() RETURNS TABLE (n int, label text, verdict text, route text) LANGUAGE sql AS $$
	SELECT s.n, s.label, CASE r.same WHEN true THEN 'same' ELSE 'DIFFERENT' END, coalesce(r.route, 'no scope read')
	FROM shapes s, LATERAL scope_read(replace(s.q, '@', 'dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id = 3)')) r
	ORDER BY s.n
$$;

\echo clean
SELECT * FROM probe();

-- deletes with the tracking trigger disabled
BEGIN;
ALTER TABLE events DISABLE TRIGGER ALL;
DELETE FROM events WHERE dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id = 3) AND id % 2 = 0;
SELECT * FROM probe();
ROLLBACK;

-- a replica session deletes facts of the tenant: the trigger fires for it too
BEGIN;
SET LOCAL session_replication_role = replica;
DELETE FROM events WHERE dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id = 3) AND id % 2 = 0;
SELECT * FROM probe();
ROLLBACK;

-- a BEFORE DELETE trigger reads the tenant while the deletes before it in its statement wait for their tracking events
CREATE TABLE seen (n int, same boolean, route text);
CREATE FUNCTION look() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
	INSERT INTO seen SELECT p.n, p.verdict = 'same', p.route FROM probe() p;
	RETURN OLD;
END $$;
CREATE TRIGGER events_look BEFORE DELETE ON events FOR EACH ROW EXECUTE FUNCTION look();
DELETE FROM events WHERE id IN (SELECT id FROM events WHERE dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id = 3) ORDER BY id LIMIT 4);
SELECT n, count(*) AS reads, bool_and(same) AS same FROM seen GROUP BY n ORDER BY n;
DROP TRIGGER events_look ON events;

-- tracked deletes of the origin role are heard: the summary answers again
DELETE FROM events WHERE dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id = 3) AND id % 5 = 0;
SELECT * FROM probe();
SELECT sift.col_verify('events_col', true);

DROP TABLE seen, shapes, events, tenant_scope;
DROP FUNCTION look(), probe(), scope_read(text), scope_run(text, text), scope_group_run(text), scope_reason_ok(text);

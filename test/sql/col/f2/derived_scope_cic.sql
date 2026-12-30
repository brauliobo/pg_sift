\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
\ir test/common/sql/col/f2/derived.sql
CREATE SCHEMA derived_scope_cic;
SET search_path = derived_scope_cic, public;

CREATE TABLE tenants (id int PRIMARY KEY);
CREATE TABLE org_members (org_id int NOT NULL, member_id int NOT NULL, tenant_id int NOT NULL);
CREATE UNIQUE INDEX org_members_one ON org_members (tenant_id, member_id);
CREATE UNIQUE INDEX org_members_two ON org_members (org_id, member_id);
CREATE INDEX org_members_col ON org_members USING sift_col (org_id, member_id, tenant_id) WITH (track_changes = 'ctid');

CREATE TABLE tenant_grants (tenant_id int, org_id int, member_id int);
CREATE INDEX tenant_grants_direct ON tenant_grants (tenant_id, member_id);
CREATE INDEX tenant_grants_org ON tenant_grants (tenant_id, org_id);
CREATE INDEX tenant_grants_col ON tenant_grants USING sift_col (tenant_id, org_id, member_id) WITH (track_changes = 'ctid');

INSERT INTO tenants VALUES (1), (2), (3);
INSERT INTO org_members SELECT i % 6, i, 1 + i % 3 FROM generate_series(1, 48) i;
INSERT INTO tenant_grants VALUES (1, 3, NULL), (1, 4, NULL), (1, NULL, 3), (1, NULL, 11), (2, 0, NULL);

CREATE TABLE events (id int, member_id int, event_date date, kind int, amount int, archived_at date)
	WITH (autovacuum_enabled = off);
INSERT INTO events
SELECT i, i % 48 + 1, DATE '2025-01-01' + i, i % 5, i % 23,
	CASE WHEN i % 7 = 0 THEN DATE '2025-01-01' END
FROM generate_series(1, 20000) i;
VACUUM (FREEZE, ANALYZE) events, org_members, tenant_grants;
CREATE FUNCTION pg_temp.wait_cic_gate(gate int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE deadline timestamptz := clock_timestamp() + interval '10 seconds';
BEGIN
	WHILE clock_timestamp() < deadline LOOP
		IF EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory'
			AND classid = x'51F7'::int AND objid = gate AND objsubid = 2 AND NOT granted) THEN
			RETURN;
		END IF;
		PERFORM pg_sleep(0.01);
	END LOOP;
	RAISE EXCEPTION 'validation did not reach gate %', gate;
END $$;
CREATE FUNCTION pg_temp.wait_old_snapshots(tab regclass, cmd text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE deadline timestamptz := clock_timestamp() + interval '10 seconds';
BEGIN
	WHILE clock_timestamp() < deadline LOOP
		PERFORM pg_stat_clear_snapshot();
		IF EXISTS (SELECT FROM pg_stat_progress_create_index WHERE relid = tab
			AND command = cmd AND phase = 'waiting for old snapshots') THEN
			RETURN;
		END IF;
		PERFORM pg_sleep(0.01);
	END LOOP;
	RAISE EXCEPTION '% did not reach the old-snapshot wait', cmd;
END $$;
CREATE FUNCTION pg_temp.track_seal(regclass, OUT track_xid xid, OUT heard bool) RETURNS record
LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_track_xid';
CREATE FUNCTION pg_temp.unsealed(index_oid regclass) RETURNS bool LANGUAGE sql AS $$
	SELECT i.indisready AND NOT i.indisvalid AND NOT t.complete AND NOT t.heap_free
		AND NOT s.heard AND s.track_xid = '0'::xid
	FROM pg_index i, sift.col_tracking(i.indexrelid) t, pg_temp.track_seal(i.indexrelid) s
	WHERE i.indexrelid = index_oid
$$;
SELECT dblink_connect('build', format('host=%L port=%L dbname=%L user=%L',
	current_setting('unix_socket_directories'), current_setting('port'), current_database(), current_user)) AS connected \gset
SELECT dblink_exec('build', $$SET search_path = derived_scope_cic, public; SET sift.test_create_format1 = off; SET sift.test_build_gate = on$$) AS configured \gset
CREATE INDEX CONCURRENTLY events_col ON events USING sift_col (id, member_id, event_date, kind, amount, archived_at)
	WITH (key_order = 'member_id, event_date', preagg = 'basic', track_changes = 'ctid');

CREATE INDEX CONCURRENTLY events_direct ON events USING sift_scope (member_id, event_date)
	WITH (pairs = 'org_members(member_id, tenant_id) using org_members_one',
		dims = 'kind', measures = 'amount', topk = '32', ring_cols = 'id, kind, amount')
	WHERE archived_at IS NULL;
CREATE INDEX CONCURRENTLY events_via ON events USING sift_scope (member_id, event_date)
	WITH (pairs = 'tenant_grants(member_id, tenant_id) using tenant_grants_direct | tenant_grants(org_id, tenant_id) using tenant_grants_org via org_members(org_id, member_id) using org_members_two',
		dims = 'kind', measures = 'amount', topk = '32', ring_cols = 'id, kind, amount')
	WHERE archived_at IS NULL;

SELECT $$SELECT kind, count(*), sum(amount), min(amount), max(amount)
FROM events WHERE archived_at IS NULL AND member_id IN (SELECT member_id FROM org_members WHERE tenant_id = 1)
GROUP BY kind$$ AS direct_q,
$$SELECT kind, count(*), sum(amount)
FROM events WHERE archived_at IS NULL AND member_id IN (
	SELECT member_id FROM tenant_grants WHERE tenant_id = 1
	UNION ALL
	SELECT m.member_id FROM tenant_grants g JOIN org_members m USING (org_id) WHERE g.tenant_id = 1
) GROUP BY kind$$ AS via_q \gset
SELECT 'sealed', triggers AND complete AND heap_free FROM sift.col_tracking('events_col');
SELECT label, pg_temp.derived_same(q), pg_temp.derived_uses(p, idx),
	jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")')
FROM (VALUES ('direct', :'direct_q', 'events_direct'), ('two-hop', :'via_q', 'events_via')) v(label, q, idx)
CROSS JOIN LATERAL pg_temp.derived_plan(q) p;
BEGIN;
INSERT INTO events VALUES (20001, 3, date '2025-02-01', 1, 42, NULL);
SELECT 'staged', pg_temp.derived_same(:'direct_q');
ROLLBACK;
DELETE FROM events WHERE id IN (2, 50, 98);
SELECT 'delete', pg_temp.derived_same(:'direct_q'), pg_temp.derived_same(:'via_q');
SELECT pg_advisory_lock(x'51F7'::int, 20) IS NULL AS locked \gset
SELECT dblink_send_query('build', $$
	CREATE INDEX CONCURRENTLY events_cancelled ON events USING sift_col (id, member_id, event_date)
	WITH (key_order = 'member_id, event_date', preagg = 'basic', track_changes = 'ctid')$$) AS sent \gset
SELECT pg_temp.wait_cic_gate(20) IS NULL AS at_gate \gset
SELECT dblink_cancel_query('build') AS cancelled \gset
SELECT count(*) AS cancelled_results FROM dblink_get_result('build', false) AS r(outcome text) \gset
SELECT pg_advisory_unlock(x'51F7'::int, 20) AS unlocked \gset
SELECT dblink_disconnect('build') AS disconnected \gset
SELECT 'cancelled validation', pg_temp.unsealed('events_cancelled'), pg_temp.derived_same(:'direct_q');
DROP INDEX events_cancelled;

SELECT dblink_connect('build', format('host=%L port=%L dbname=%L user=%L',
	current_setting('unix_socket_directories'), current_setting('port'), current_database(), current_user)) AS connected \gset
SELECT dblink_exec('build', 'SET sift.test_create_format1 = off') AS configured \gset
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SELECT count(*) AS pinned FROM events \gset
SELECT dblink_send_query('build', $$
	CREATE INDEX CONCURRENTLY events_cancelled ON derived_scope_cic.events USING sift_col (id, member_id, event_date)
	WITH (key_order = 'member_id, event_date', preagg = 'basic', track_changes = 'ctid')$$) AS sent \gset
SELECT pg_temp.wait_old_snapshots('events', 'CREATE INDEX CONCURRENTLY') IS NULL AS waiting \gset
SELECT dblink_cancel_query('build') AS cancelled \gset
SELECT count(*) AS cancelled_results FROM dblink_get_result('build', false) AS r(outcome text) \gset
COMMIT;
SELECT 'cancelled old snapshots', pg_temp.unsealed('events_cancelled'), pg_temp.derived_same(:'direct_q');
DROP INDEX CONCURRENTLY events_cancelled;
CREATE INDEX CONCURRENTLY events_cancelled ON events USING sift_col (id, member_id, event_date)
	WITH (key_order = 'member_id, event_date', preagg = 'basic', track_changes = 'ctid')
\bind
\g
SELECT 'rebuilt', i.indisvalid AND t.complete AND t.heap_free AND s.heard AND s.track_xid = i.xmin
FROM pg_index i, sift.col_tracking(i.indexrelid) t, pg_temp.track_seal(i.indexrelid) s
WHERE i.indexrelid = 'events_cancelled'::regclass;
DROP INDEX events_cancelled;

CREATE TABLE reindex_events AS SELECT id, member_id, event_date FROM events;
VACUUM (FREEZE, ANALYZE) reindex_events;
CREATE INDEX reindex_col ON reindex_events USING sift_col (id, member_id, event_date)
	WITH (key_order = 'member_id, event_date', preagg = 'basic', track_changes = 'ctid');
ALTER TABLE reindex_events DISABLE TRIGGER ALL;
SELECT count(*) AS drained FROM dblink_get_result('build', false) AS r(outcome text) \gset
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SELECT count(*) AS pinned FROM reindex_events \gset
SELECT dblink_send_query('build', 'REINDEX INDEX CONCURRENTLY derived_scope_cic.reindex_col') AS sent \gset
SELECT pg_temp.wait_old_snapshots('reindex_events', 'REINDEX CONCURRENTLY') IS NULL AS waiting \gset
SELECT dblink_cancel_query('build') AS cancelled \gset
SELECT count(*) AS cancelled_results FROM dblink_get_result('build', false) AS r(outcome text) \gset
COMMIT;
SELECT 'cancelled reindex', pg_temp.unsealed('reindex_col_ccnew'), NOT t.triggers
FROM sift.col_tracking('reindex_col_ccnew') t;
DROP INDEX CONCURRENTLY reindex_col_ccnew;
DROP TABLE reindex_events;
SELECT dblink_disconnect('build') AS disconnected \gset
ALTER INDEX events_col SET (track_changes = 'off');
ALTER INDEX events_col SET (track_changes = 'ctid');
SELECT 'unsealed', EXISTS (SELECT FROM sift.explain_why(:'direct_q')
	WHERE arm = 'sift_scope' AND slug = 'tracking_unsealed' AND NOT used), pg_temp.derived_same(:'direct_q');
DROP TABLE events, tenant_grants, org_members, tenants;
DROP SCHEMA derived_scope_cic;
DROP EXTENSION dblink, pg_sift_test;
DROP EXTENSION pg_sift;

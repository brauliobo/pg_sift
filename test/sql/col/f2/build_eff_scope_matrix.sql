\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_walinspect;
\ir test/common/sql/col/f2/derived.sql

CREATE TABLE members (member_id int NOT NULL, tenant int NOT NULL, PRIMARY KEY (member_id, tenant));
INSERT INTO members SELECT g, g % 128 FROM generate_series(1, 2048) g;
CREATE INDEX members_col ON members USING sift_col (member_id, tenant) WITH (track_changes = 'ctid');

CREATE TABLE org_members (org int NOT NULL, member uuid NOT NULL, tenant text NOT NULL);
CREATE INDEX org_members_org ON org_members (org, member);
INSERT INTO org_members
SELECT g % 256, md5(g::text)::uuid, 'tenant-' || g % 128 FROM generate_series(1, 2048) g;

CREATE TABLE tenant_grants (tenant text NOT NULL, org int, member uuid);
CREATE INDEX tenant_grants_direct ON tenant_grants (member, tenant);
CREATE INDEX tenant_grants_org ON tenant_grants (org, tenant);
INSERT INTO tenant_grants
SELECT 'tenant-' || g % 128, g, NULL FROM generate_series(0, 255) g
UNION ALL
SELECT DISTINCT 'tenant-' || g % 128, NULL::int, md5(g::text)::uuid FROM generate_series(1, 64) g;

CREATE TABLE events (id int, member_id int, member uuid, day date, kind text, amount int, active bool)
WITH (parallel_workers = 2, autovacuum_enabled = off);
CREATE INDEX events_base ON events USING sift_col (id, member_id, member, day, kind, amount, active)
WITH (key_order = 'member_id, day', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('events_base', 1, NULL, 7, 256) AS splits \gset
INSERT INTO events
SELECT g, g % 2048 + 1, md5((g % 2048 + 1)::text)::uuid, date '2025-01-01' + g % 180, 'kind-' || g % 4, g % 97, g % 7 <> 0
FROM generate_series(1, 65536) g; -- Eight populated base partitions give both workers claims.
VACUUM (FREEZE, ANALYZE) events, members, org_members, tenant_grants;

CREATE FUNCTION pg_temp.scope_build_wal(relations regclass[], begin_lsn pg_lsn, end_lsn pg_lsn)
RETURNS bigint LANGUAGE sql AS $$
	SELECT coalesce(sum(record_length), 0)::bigint
	FROM (
		SELECT DISTINCT start_lsn, record_length
		FROM pg_get_wal_block_info(begin_lsn, end_lsn, false)
		WHERE relfilenode IN (SELECT pg_relation_filenode(rel) FROM unnest(relations) r(rel))
			AND reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
	) records
$$;
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '64MB';
SET sift.agg_force = on;
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_stat_reset_single_table_counters('events'::regclass) \g /dev/null
SELECT pg_current_wal_insert_lsn() AS start_lsn \gset
SET sift.test_par_workers = 0;
CREATE INDEX events_direct ON events USING sift_scope (member_id, day)
WITH (base = 'events_base', pairs = 'members(member_id, tenant) using members_pkey',
	dims = 'kind', measures = 'amount', ring_cols = 'id, amount', topk = 16, refresh = 'manual')
WHERE active;
SELECT pg_logical_emit_message(true, 'events', 'direct') AS end_lsn \gset
SELECT 'direct build', current_setting('sift.test_par_workers')::int >= 2 AND (sift._test_f2_scope_build_stats(false)).last_mode = 'parallel',
	(SELECT count(*) BETWEEN 1 AND 64 FROM sift.parts('events_direct')),
	pg_relation_size('events_direct') <= 1.60 * pg_relation_size('events_base'),
	pg_temp.scope_build_wal(ARRAY['events_direct']::regclass[], :'start_lsn', :'end_lsn') BETWEEN 1 AND 1.60 * pg_relation_size('events_direct');

SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_stat_reset_single_table_counters(i)
FROM unnest(ARRAY['tenant_grants_direct', 'tenant_grants_org', 'org_members_org']::regclass[]) u(i) \g /dev/null
SELECT pg_current_wal_insert_lsn() AS start_lsn \gset
SET sift.test_par_workers = 0;
CREATE INDEX events_via ON events USING sift_scope (member, day)
WITH (base = 'events_base', pairs = 'tenant_grants(member, tenant) using tenant_grants_direct | tenant_grants(org, tenant) using tenant_grants_org via org_members(org, member) using org_members_org',
	dims = 'kind', measures = 'amount', ring_cols = 'id, amount', topk = 16, refresh = 'manual')
WHERE active;
SELECT pg_logical_emit_message(true, 'events', 'via') AS end_lsn \gset
SELECT 'two-hop build', current_setting('sift.test_par_workers')::int >= 2 AND (sift._test_f2_scope_build_stats(false)).last_mode = 'parallel',
	(SELECT count(*) BETWEEN 1 AND 64 FROM sift.parts('events_via')),
	pg_relation_size('events_via') <= 1.60 * pg_relation_size('events_base'),
	pg_temp.scope_build_wal(ARRAY['events_via', 'tenant_grants_tenant_sift_values', 'tenant_grants_member_sift_values']::regclass[], :'start_lsn', :'end_lsn') BETWEEN 1 AND 1.60 * pg_relation_size('events_via');
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT 'build scans', (SELECT seq_scan = 0 FROM pg_stat_user_tables WHERE relid = 'events'::regclass),
	count(*) = 3 AND bool_and(idx_scan = 1) FROM pg_stat_user_indexes
WHERE indexrelid IN ('tenant_grants_direct'::regclass, 'tenant_grants_org'::regclass, 'org_members_org'::regclass);

SELECT $$SELECT kind, count(*), sum(amount) FROM events WHERE active
AND member_id IN (SELECT member_id FROM members WHERE tenant = 1) GROUP BY kind$$ AS q1,
$$SELECT kind, count(*), sum(amount) FROM events WHERE active AND member IN (
	SELECT member FROM tenant_grants WHERE tenant = 'tenant-1'
	UNION ALL
	SELECT m.member FROM tenant_grants g JOIN org_members m USING (org) WHERE g.tenant = 'tenant-1'
) GROUP BY kind$$ AS q2,
$$SELECT id, day, amount FROM events WHERE active
AND member_id IN (SELECT member_id FROM members WHERE tenant = 1) ORDER BY day DESC, id DESC LIMIT 16$$ AS top_q \gset
SELECT 'two-hop parity', pg_temp.derived_same(:'q2'), pg_temp.derived_uses(pg_temp.derived_plan(:'q2'), 'events_via');
SELECT 'two-hop check', pg_temp.derived_clean('events_via');

CREATE FUNCTION pg_temp.require_compat(regclass, bigint) RETURNS void
AS 'pg_sift', 'sift_test_f2_require_compat' LANGUAGE C STRICT;
DO $$
DECLARE
	flags bigint;
BEGIN
	SELECT compat_flags INTO STRICT flags FROM sift._test_f2_meta_caps('events_via');
	PERFORM pg_temp.require_compat('events_via', flags & ~(1::bigint << 19));
	RAISE EXCEPTION 'a reader without COW directory v2 support accepted the index';
EXCEPTION WHEN feature_not_supported THEN
	NULL;
END $$;
SELECT 'COW directory v2', format_minor >= 1 AND (compat_flags & (1::bigint << 19)) <> 0
FROM sift._test_f2_meta_caps('events_via');
-- A second build appends new keys to the existing store. The final build reuses both batches.
INSERT INTO tenant_grants VALUES
	('tenant-extra-category', NULL, md5('1')::uuid),
	('tenant-extra-category', NULL, md5('2')::uuid);
SET sift.test_limits = 'string_bytes=32';
REINDEX INDEX events_via;
CREATE INDEX events_reused ON events USING sift_scope (member, day)
WITH (base = 'events_base', pairs = 'tenant_grants(member, tenant) using tenant_grants_direct | tenant_grants(org, tenant) using tenant_grants_org via org_members(org, member) using org_members_org',
	dims = 'kind', measures = 'amount', refresh = 'manual')
WHERE active;
RESET sift.test_limits;
DROP INDEX events_via;
SELECT replace(:'q2', 'tenant-1', 'tenant-extra-category') AS reused_q \gset
SELECT 'keystore batches', pg_temp.derived_clean('events_reused'), pg_temp.derived_same(:'q2'), pg_temp.derived_same(:'reused_q'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'reused_q'), 'events_reused');
DROP INDEX events_reused;
SELECT 'direct parity', pg_temp.derived_same(:'q1'), pg_temp.derived_uses(pg_temp.derived_plan(:'q1'), 'events_direct');
SELECT 'ring parity', pg_temp.derived_same(:'top_q', true), pg_temp.derived_uses(pg_temp.derived_plan(:'top_q'), 'events_direct');
SELECT 'check', pg_temp.derived_clean('events_direct');

-- Sparse values leave the parts without string dictionaries, including past granule 64.
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE samples (id int, member_id int, day date, label text, amount int);
INSERT INTO samples
SELECT g, 1, date '2025-01-01', CASE g WHEN 1 THEN 'on' WHEN 4224 THEN 'off' END, g % 97
FROM generate_series(1, 4224) g;
CREATE INDEX samples_base ON samples USING sift_col (id, member_id, day, label, amount)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) samples;
CREATE INDEX samples_scope ON samples USING sift_scope (member_id, day)
WITH (base = 'samples_base', pairs = 'members(member_id, tenant) using members_pkey', measures = 'amount', refresh = 'manual');
SELECT $$SELECT label, count(*), sum(amount) FROM samples
WHERE member_id IN (SELECT member_id FROM members WHERE tenant = 1) GROUP BY label$$ AS inferred_q \gset
SELECT 'inferred text', (SELECT count(*) > 64 FROM sift.col_granules('samples_base')),
	jsonb_path_exists(pg_temp.derived_plan(:'inferred_q'), '$.**."Scope Source" ? (@ == "Stored summary")'),
	pg_temp.derived_same(:'inferred_q');
RESET sift.test_limits;

SET sift.test_create_format1 = on;
SET sift.test_conn_fill = 1;
CREATE FUNCTION pg_temp.f1_twohop(member_type regtype) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	ok boolean;
BEGIN
	EXECUTE format('CREATE TABLE f1_pairs (member %s, group_id int, scope_key int)', member_type);
	EXECUTE format('CREATE TABLE f1_members (group_id int, member %s)', member_type);
	EXECUTE format('CREATE TABLE f1_facts (id int, member %s)', member_type);
	CREATE INDEX f1_direct ON f1_pairs (member, scope_key);
	CREATE INDEX f1_joined ON f1_pairs (group_id, scope_key);
	CREATE INDEX f1_via ON f1_members (group_id, member);
	EXECUTE format('INSERT INTO f1_pairs VALUES (md5(''1'')::%s, NULL, 1), (NULL, 1, 1)', member_type);
	EXECUTE format('INSERT INTO f1_members SELECT 1, md5(g::text)::%s FROM generate_series(1, 2) g', member_type);
	EXECUTE format('INSERT INTO f1_facts SELECT g, md5(g::text)::%s FROM generate_series(1, 3) g', member_type);
	CREATE INDEX f1_scope ON f1_facts USING sift_col (id, member)
	WITH (scope = 'scope_key: member -> f1_pairs(member, scope_key) using f1_direct | f1_pairs(group_id, scope_key) using f1_joined via f1_members(group_id, member) using f1_via');
	SELECT (SELECT format_major = 1 FROM sift.status('f1_scope'))
		AND array_agg(ARRAY[e.key, f.id] ORDER BY e.key, f.id) = ARRAY[[1, 1], [1, 2]]::bigint[] INTO ok
	FROM sift._test_col_scope_entries('f1_scope') e JOIN f1_facts f ON f.ctid = e.tid;
	DROP TABLE f1_facts, f1_members, f1_pairs;
	RETURN ok;
END $$;
SELECT 'Format 1 two-hop', member_type, pg_temp.f1_twohop(member_type)
FROM unnest(ARRAY['text'::regtype, 'varchar'::regtype, 'uuid'::regtype]) t(member_type);
RESET sift.test_conn_fill;
RESET sift.test_create_format1;

DROP TABLE samples, events, tenant_grants, org_members, members;
DROP EXTENSION pg_walinspect, pg_sift_test, pg_sift;

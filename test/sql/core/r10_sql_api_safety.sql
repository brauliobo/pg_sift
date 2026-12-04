-- The SQL entry points stay inside their arrays and their rights: the paths of a jsonb column past attribute 128, an index whose scope or connection leaves pass the leaf limit, a scope
-- key read after its store view left the cache, a row-type result in a target list, functions that write refused in a read-only transaction, an interval past int64 microseconds, a journal
-- made in a rolled back savepoint, and relations that are gone or not readable.
SET client_min_messages = warning;
\set VERBOSITY terse
CREATE FUNCTION r10_state(q text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN EXECUTE q; RETURN 'ok'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE; END $$;

-- a Format 1.0 sift_table whose jsonb column is attribute 132, after 130 dropped ones: its paths are checked, declared and read
SET sift.test_create_format1 = on;
CREATE TABLE r10_wide (c1 int, v0 jsonb) USING sift_table;
DO $$ BEGIN FOR i IN 1..129 LOOP EXECUTE format('ALTER TABLE r10_wide ADD COLUMN d%s int', i); EXECUTE format('ALTER TABLE r10_wide DROP COLUMN d%s', i); END LOOP; END $$;
ALTER TABLE r10_wide DROP COLUMN v0, ADD COLUMN v jsonb;
SELECT attnum AS v_attnum FROM pg_attribute WHERE attrelid = 'r10_wide'::regclass AND attname = 'v';
SELECT r10_state($$SELECT sift.table_paths_check('r10_wide', 'v', 'v.m int')$$) AS paths_checked;
SELECT r10_state($$SELECT sift.table_set_paths('r10_wide', 'v', 'v.m int')$$) AS paths_declared;
INSERT INTO r10_wide VALUES (1, '{"m": 7}');
SELECT c1, v->>'m' AS m FROM r10_wide;

-- a Format 1.0 index of 128 leaves has no room for the leaf of a scope or of a connection: refused before the leaf is written
CREATE TABLE r10_parents (ent int NOT NULL, parent int NOT NULL, PRIMARY KEY (ent, parent));
CREATE INDEX r10_parents_journal ON r10_parents USING sift_col (parent, ent) WITH (track_changes = 'ctid');
CREATE TABLE r10_dim (id int PRIMARY KEY);
CREATE INDEX r10_dim_col ON r10_dim USING sift_col (id);
CREATE TABLE r10_ev (id int, ent int, doc jsonb);
SELECT string_agg(format('doc.k%s int', i), ', ') AS paths FROM generate_series(1, 126) i \gset
CREATE INDEX r10_ev_scope ON r10_ev USING sift_col (id, ent, doc) WITH (paths = :'paths', scope = 'parent: ent -> r10_parents(ent, parent)');
CREATE INDEX r10_ev_conn ON r10_ev USING sift_col (id, ent, doc) WITH (paths = :'paths', connect = 'ent -> r10_dim(id)');
SET sift.test_create_format1 = off;

-- a text and a uuid scope key read and written after their store views left a 64 kB cache
CREATE TABLE r10_tscope (ent int NOT NULL, tenant text NOT NULL, PRIMARY KEY (ent, tenant));
INSERT INTO r10_tscope SELECT i, 'tenant-' || i % 7 FROM generate_series(1, 300) i;
CREATE INDEX r10_tscope_journal ON r10_tscope USING sift_col (ent, tenant) WITH (track_changes = 'ctid');
CREATE TABLE r10_uscope (ent int NOT NULL, tenant uuid NOT NULL, PRIMARY KEY (ent, tenant));
INSERT INTO r10_uscope SELECT ent, md5(tenant)::uuid FROM r10_tscope;
CREATE INDEX r10_uscope_journal ON r10_uscope USING sift_col (ent, tenant) WITH (track_changes = 'ctid');
CREATE TABLE r10_tev (id int PRIMARY KEY, ent int, amount int);
INSERT INTO r10_tev SELECT i, 1 + i % 300, i % 10 FROM generate_series(1, 3000) i;
CREATE TABLE r10_uev (LIKE r10_tev INCLUDING ALL);
INSERT INTO r10_uev SELECT * FROM r10_tev;
CREATE INDEX r10_tev_col ON r10_tev USING sift_col (id, ent, amount) WITH (scope = 'tenant: ent -> r10_tscope(ent, tenant)');
CREATE INDEX r10_uev_col ON r10_uev USING sift_col (id, ent, amount) WITH (scope = 'tenant: ent -> r10_uscope(ent, tenant)');
VACUUM (ANALYZE) r10_tev, r10_uev, r10_tscope, r10_uscope;
SET sift.backend_cache_kb = 64;
SELECT s.tenant, count(*) AS n FROM r10_tev e JOIN r10_tscope s ON s.ent = e.ent WHERE s.tenant IN ('tenant-1', 'tenant-2') GROUP BY s.tenant ORDER BY 1;
SELECT count(*) AS n FROM r10_uev e JOIN r10_uscope s ON s.ent = e.ent WHERE s.tenant = md5('tenant-1')::uuid;
INSERT INTO r10_tscope VALUES (1, 'tenant-new'), (2, 'tenant-1');
INSERT INTO r10_uscope VALUES (1, md5('tenant-new')::uuid);
SELECT s.tenant, count(*) AS n FROM r10_tev e JOIN r10_tscope s ON s.ent = e.ent WHERE s.tenant IN ('tenant-1', 'tenant-new') GROUP BY s.tenant ORDER BY 1;
SELECT count(*) AS n FROM r10_uev e JOIN r10_uscope s ON s.ent = e.ent WHERE s.tenant = md5('tenant-new')::uuid;
RESET sift.backend_cache_kb;

-- the row of a connection state is a row type a target list takes
SELECT (sift.col_connection_state('r10_tscope_journal')).stamp IS NOT NULL AS stamp_in_target_list;

-- a read-only transaction writes nothing: every function that changes a relation refuses, before any lock
CREATE TABLE r10_ro (id int, at timestamptz NOT NULL) USING sift_table;
INSERT INTO r10_ro VALUES (1, '2030-01-01');
SET default_transaction_read_only = on;
SELECT * FROM sift.drop_parts_before('r10_ro', now());
SELECT sift.set_ttl('r10_ro', 'at', '1 day');
SELECT sift.clear_tier_policy('r10_ro');
SELECT sift.create_projection('r10_ro', 'p', 'ORDER BY id');
SELECT sift.drop_projection('r10_ro', 'p');
SELECT sift.upgrade_table('r10_ro');
SELECT sift.table_set_option('r10_ro', 'key_order', 'id');
SELECT sift.table_reset_option('r10_ro', 'key_order');
SELECT sift.set_tier_policy('r10_ro', 'file:///nonexistent', '30 days');
SELECT sift.promote('r10_dim_col');
SELECT sift.merge('r10_dim_col');
SELECT * FROM sift.col_refresh('r10_dim_col');
SELECT sift.col_track_convert();
SELECT sift._col_value_store_drop_unused();
RESET default_transaction_read_only;
SELECT sift.set_ttl('r10_ro', 'at', '-400000 years');
SELECT sift.set_ttl('r10_ro', 'at', '295000 years');
SELECT sift.set_ttl('r10_ro', 'at', '-1 day');
SELECT count(*) AS rows_kept FROM r10_ro;

-- a journal made in a savepoint that rolls back is forgotten: the DDL and the reads after it see none
CREATE TABLE r10_sp (ent int NOT NULL, tenant int NOT NULL, PRIMARY KEY (ent, tenant));
CREATE TABLE r10_spev (id int, ent int);
BEGIN;
SAVEPOINT a;
CREATE INDEX r10_spev_col ON r10_spev USING sift_col (id, ent) WITH (scope = 'tenant: ent -> r10_sp(ent, tenant)');
ROLLBACK TO SAVEPOINT a;
CREATE INDEX r10_sp_col ON r10_sp USING sift_col (ent, tenant);
INSERT INTO r10_sp VALUES (1, 1);
SELECT count(*) AS pairs FROM r10_sp;
COMMIT;
SELECT count(*) AS journals FROM pg_class WHERE relname LIKE 'r10_sp%journal%';

-- a relation that is gone or that the caller may not read
SELECT r10_state('SELECT sift._require_select(0)') AS zero_oid, r10_state('SELECT sift._require_select(4294967000)') AS dropped_oid;
CREATE ROLE r10_reader;
GRANT USAGE ON SCHEMA sift, sift_internal TO r10_reader;
SET ROLE r10_reader;
SELECT r10_state($$SELECT sift._require_select('r10_ro')$$) AS no_select;
SELECT r10_state($$SELECT sift.clear_tier_policy('r10_ro')$$) AS no_maintain;
SELECT r10_state($$SELECT sift.create_projection('r10_ro', 'p', 'ORDER BY id')$$) AS no_maintain_projection;
SELECT sift_internal.table_options_unapplied('r10_ro') AS unapplied_unreadable;
RESET ROLE;
SELECT sift_internal.table_options_unapplied(4294967000) AS unapplied_gone;
SELECT r10_state('SELECT sift.clear_tier_policy(4294967000)') AS tier_gone, r10_state($$SELECT sift.create_projection(4294967000, 'p', 'ORDER BY id')$$) AS projection_gone;

REVOKE USAGE ON SCHEMA sift, sift_internal FROM r10_reader;
DROP ROLE r10_reader;
DROP TABLE r10_wide, r10_ev, r10_dim, r10_parents, r10_tev, r10_uev, r10_tscope, r10_uscope, r10_ro, r10_spev, r10_sp;
DROP FUNCTION r10_state(text);

-- sift.col_scope_verify: the scope index against the plain join for a sample of scope keys. A clean index gives no row; state the journal did not hear of (the testing mutant
-- sift.test_no_track: the statement triggers of the pairs' journal write no record, as a bug of the tracking would) gives 'differs' for the keys whose answer changed and for those only;
-- a rebuild repairs it; a key not read from the stored units (a CREATE INDEX CONCURRENTLY makes unstamped segments) is 'unverified' with the reason, not clean.
-- One path (plain and soft deleted pairs) and two paths are verified; the keys are drawn from the pairs or named.
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
-- the scope summary is Format 2.0; the testing library builds new indexes in Format 1.0 when told to
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

-- one path, unique pairs, 12 tenants of 50 members; member m is in (m % 4) of them
CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO tenant_scope SELECT m, 1 + (m * 5 + j * 3) % 12 FROM generate_series(1, 200) m, generate_series(0, 2) j WHERE j < m % 4;
CREATE INDEX tenant_scope_journal ON tenant_scope USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE TABLE events (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, kind int NOT NULL, value_num int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, 1 + i % 200, timestamptz '2026-01-01' + i * interval '7 minutes', i % 7, i % 1000 FROM generate_series(1, 4000) i;
CREATE INDEX events_col ON events USING sift_col (id, dim_a_id, created_at, kind, value_num) WITH (scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id) max_multiplicity(8)');
VACUUM (FREEZE, ANALYZE) events, tenant_scope;

SELECT 'clean, every key' AS state, scope, scope_key, problem, detail FROM sift.col_scope_verify('events_col', 100) ORDER BY scope_key;
SELECT 'clean, default sample' AS state, count(*) AS rows FROM sift.col_scope_verify('events_col');

-- a pair deleted and a pair moved while the journal writes nothing: the stored entries still hold the old keys
SET sift.test_no_track = on;
DELETE FROM tenant_scope WHERE tenant_id = 3 AND dim_a_id = (SELECT min(dim_a_id) FROM tenant_scope WHERE tenant_id = 3);
UPDATE tenant_scope SET tenant_id = 12 WHERE tenant_id = 5 AND dim_a_id = (SELECT min(dim_a_id) FROM tenant_scope WHERE tenant_id = 5);
RESET sift.test_no_track;
SELECT 'mutant, every key' AS state, scope_key, problem, scope_rows, join_rows, detail FROM sift.col_scope_verify('events_col', 100) ORDER BY scope_key;
SELECT 'mutant, other keys' AS state, count(*) AS rows FROM sift.col_scope_verify('events_col', keys => ARRAY['1', '2', '4', '6', '7', '99']);
SELECT 'mutant, named key' AS state, scope_key, problem FROM sift.col_scope_verify('events_col', keys => ARRAY['3']);
REINDEX INDEX events_col;
SELECT 'after REINDEX' AS state, count(*) AS rows FROM sift.col_scope_verify('events_col', 100);

-- the pairs soft deleted: the pairs are the rows of a partial unique btree
CREATE TABLE memberships (dim_a_id int NOT NULL, group_id int NOT NULL, deleted_at timestamptz, PRIMARY KEY (dim_a_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO memberships SELECT m, 1 + (m * 5 + j * 3) % 12, CASE WHEN j = 2 THEN now() END FROM generate_series(1, 200) m, generate_series(0, 2) j WHERE j < m % 4;
CREATE UNIQUE INDEX memberships_active ON memberships (dim_a_id, group_id) WHERE deleted_at IS NULL;
CREATE INDEX memberships_journal ON memberships USING sift_col (dim_a_id, group_id) WITH (track_changes = 'ctid');
CREATE INDEX events_soft ON events USING sift_col (id, dim_a_id, created_at, kind, value_num) WITH (scope = 'group_id: dim_a_id -> memberships(dim_a_id, group_id) max_multiplicity(8)');
SELECT 'soft, clean' AS state, count(*) AS rows FROM sift.col_scope_verify('events_soft', 100);
SET sift.test_no_track = on;
DELETE FROM memberships WHERE group_id = 4 AND deleted_at IS NULL AND dim_a_id = (SELECT min(dim_a_id) FROM memberships WHERE group_id = 4 AND deleted_at IS NULL);
RESET sift.test_no_track;
SELECT 'soft, mutant' AS state, scope_key, problem, detail FROM sift.col_scope_verify('events_soft', 100) ORDER BY scope_key;
REINDEX INDEX events_soft;
SELECT 'soft, after REINDEX' AS state, count(*) AS rows FROM sift.col_scope_verify('events_soft', 100);

-- two paths: the grants of a member, the grants of a group and the memberships of the groups
CREATE TABLE grants (id int PRIMARY KEY, tenant_id int NOT NULL, dim_a_id int, group_id int, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX grants_direct ON grants (dim_a_id, tenant_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX grants_group ON grants (group_id, tenant_id) WHERE deleted_at IS NULL;
CREATE TABLE group_members (id serial PRIMARY KEY, group_id int NOT NULL, dim_a_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX group_members_active ON group_members (group_id, dim_a_id) WHERE deleted_at IS NULL;
INSERT INTO group_members (group_id, dim_a_id) SELECT 1 + (m - 1) / 10, m FROM generate_series(1, 60) m;
INSERT INTO grants VALUES (1, 1, NULL, 1, NULL), (2, 1, 25, NULL, NULL), (3, 2, NULL, 2, NULL), (4, 2, NULL, 3, NULL), (5, 3, 41, NULL, NULL), (6, 3, NULL, 6, now());
CREATE INDEX grants_by_member ON grants USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX grants_by_group ON grants USING sift_col (group_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX group_members_by_member ON group_members USING sift_col (dim_a_id, group_id) WITH (track_changes = 'ctid');
CREATE TABLE facts (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, amount int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i * 7) % 60, timestamptz '2026-01-01' + i * interval '9 minutes', i % 10 FROM generate_series(1, 3000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, created_at, amount)
	WITH (scope = 'tenant_id: dim_a_id -> grants(dim_a_id, tenant_id) | grants(group_id, tenant_id) via group_members(group_id, dim_a_id) max_multiplicity(8)');
VACUUM (FREEZE, ANALYZE) facts, grants, group_members;
SELECT 'two paths, clean' AS state, scope, scope_key, problem, detail FROM sift.col_scope_verify('facts_col', 100, ARRAY['1', '2', '3', '4']) ORDER BY scope_key;
SET sift.test_no_track = on;
DELETE FROM group_members WHERE group_id = 2 AND dim_a_id = 12;
DELETE FROM grants WHERE id = 5;
RESET sift.test_no_track;
SELECT 'two paths, mutant' AS state, scope_key, problem, scope_rows, join_rows, detail FROM sift.col_scope_verify('facts_col', 100, ARRAY['1', '2', '3', '4']) ORDER BY scope_key;
REINDEX INDEX facts_col;
SELECT 'two paths, after REINDEX' AS state, count(*) AS rows FROM sift.col_scope_verify('facts_col', 100, ARRAY['1', '2', '3', '4']);

-- the first scope index of a relation of pairs made concurrently is stamped at the end of its build: the verifier compares its keys with the join, as for any index
CREATE TABLE tenant_pairs (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO tenant_pairs SELECT m, 1 + (m * 5 + j * 3) % 12 FROM generate_series(1, 200) m, generate_series(0, 2) j WHERE j < m % 4;
CREATE INDEX tenant_pairs_journal ON tenant_pairs USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX CONCURRENTLY events_concurrent ON events USING sift_col (id, dim_a_id, created_at, kind, value_num) WITH (scope = 'tenant_id: dim_a_id -> tenant_pairs(dim_a_id, tenant_id) max_multiplicity(8)');
-- the summary is read once the maintenance step seals the tracking of the concurrent build (sift_f2_deletes_heard)
SELECT sift._test_f2_track_seal_step('events_concurrent', true, NULL) AS sealed;
SELECT 'concurrent' AS state, problem, detail, count(*) AS keys FROM sift.col_scope_verify('events_concurrent', 4) GROUP BY problem, detail;

-- a text and a uuid key: the keys are drawn from the pairs, and named as text
CREATE TABLE text_pairs (dim_a_id int NOT NULL, tenant_id text NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO text_pairs SELECT m, 'tenant-' || (1 + (m * 5 + j * 3) % 12) FROM generate_series(1, 200) m, generate_series(0, 2) j WHERE j < m % 4;
CREATE INDEX text_pairs_journal ON text_pairs USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX events_text ON events USING sift_col (id, dim_a_id, created_at, kind, value_num) WITH (scope = 'tenant_id: dim_a_id -> text_pairs(dim_a_id, tenant_id) max_multiplicity(8)');
CREATE TABLE uuid_pairs (dim_a_id int NOT NULL, tenant_id uuid NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO uuid_pairs SELECT m, md5('tenant-' || (1 + (m * 5 + j * 3) % 12))::uuid FROM generate_series(1, 200) m, generate_series(0, 2) j WHERE j < m % 4;
CREATE INDEX uuid_pairs_journal ON uuid_pairs USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX events_uuid ON events USING sift_col (id, dim_a_id, created_at, kind, value_num) WITH (scope = 'tenant_id: dim_a_id -> uuid_pairs(dim_a_id, tenant_id) max_multiplicity(8)');
VACUUM (FREEZE, ANALYZE) events, text_pairs, uuid_pairs;
SELECT 'text, clean' AS state, count(*) AS rows FROM sift.col_scope_verify('events_text', 100);
SELECT 'uuid, clean' AS state, count(*) AS rows FROM sift.col_scope_verify('events_uuid', 100);
SET sift.test_no_track = on;
DELETE FROM text_pairs WHERE tenant_id = 'tenant-3' AND dim_a_id = (SELECT min(dim_a_id) FROM text_pairs WHERE tenant_id = 'tenant-3');
DELETE FROM uuid_pairs WHERE tenant_id = md5('tenant-3')::uuid AND dim_a_id = (SELECT min(dim_a_id) FROM uuid_pairs WHERE tenant_id = md5('tenant-3')::uuid);
RESET sift.test_no_track;
SELECT 'text, mutant' AS state, scope_key, problem FROM sift.col_scope_verify('events_text', 100, ARRAY['tenant-3', 'tenant-4', 'nobody']) ORDER BY scope_key;
SELECT 'uuid, mutant' AS state, scope_key = md5('tenant-3') AS the_key, problem FROM sift.col_scope_verify('events_uuid', 100, ARRAY[md5('tenant-3'), md5('tenant-4')]) ORDER BY scope_key;
SELECT 'text, mutant, every key' AS state, scope_key, problem FROM sift.col_scope_verify('events_text', 100) ORDER BY scope_key;
REINDEX INDEX events_text;
REINDEX INDEX events_uuid;
SELECT 'text and uuid, after REINDEX' AS state, (SELECT count(*) FROM sift.col_scope_verify('events_text', 100)) + (SELECT count(*) FROM sift.col_scope_verify('events_uuid', 100)) AS rows;

-- the caller's settings stay as they were
SET sift.enable_agg = off;
SELECT count(*) AS rows FROM sift.col_scope_verify('events_col', 2);
SHOW sift.enable_agg;
SHOW sift.agg_force;

-- what it refuses
CREATE INDEX events_plain ON events USING sift_col (id, kind);
SELECT * FROM sift.col_scope_verify('events_plain');
SELECT * FROM sift.col_scope_verify('events_pkey');

DROP TABLE facts, grants, group_members, events, memberships, tenant_pairs, tenant_scope, text_pairs, uuid_pairs;
DROP EXTENSION pg_sift_test;

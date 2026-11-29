-- What a text, varchar or uuid scope key does not take, and the reason each refusal names (docs/COL-SCOPE.md "Key types"): a column of another type, a nondeterministic collation
-- (equal values may differ in their bytes, which the btree, the store and the codes agree on); the same for a member (a text member qualifies, a char(n), a domain, a nondeterministic collation,
-- an integer paired with a string do not); a scope of two paths takes a text key or member when its three journals and its group column are integers or of one type; a condition under a nondeterministic collation keeps the join as written.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;
-- the scope summary is Format 2.0; the testing library builds new indexes in Format 1.0 when told to
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE DOMAIN dom_text AS text;
CREATE TABLE events (id int PRIMARY KEY, dim_a_id int, member_text text, member_char char(8), member_ci text COLLATE ci, created_at date, amount int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, 1 + i % 50, 'm' || (1 + i % 50), 'm' || (1 + i % 50), 'm' || (1 + i % 50), date '2025-01-01' + i % 100, i % 10 FROM generate_series(1, 2000) i;

-- pairs relations, each with its journal index: a text key (the one that qualifies), and what does not
CREATE TABLE pairs_text (dim_a_id int NOT NULL, tenant_id text NOT NULL, PRIMARY KEY (dim_a_id, tenant_id));
CREATE TABLE pairs_ci (dim_a_id int NOT NULL, tenant_id text COLLATE ci NOT NULL, PRIMARY KEY (dim_a_id, tenant_id));
CREATE TABLE pairs_char (dim_a_id int NOT NULL, tenant_id char(8) NOT NULL, PRIMARY KEY (dim_a_id, tenant_id));
CREATE TABLE pairs_bytea (dim_a_id int NOT NULL, tenant_id bytea NOT NULL, PRIMARY KEY (dim_a_id, tenant_id));
CREATE TABLE pairs_member_text (member_text text NOT NULL, tenant_id text NOT NULL, PRIMARY KEY (member_text, tenant_id));
CREATE TABLE pairs_member_char (member_char char(8) NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (member_char, tenant_id));
CREATE TABLE pairs_member_ci (member_ci text COLLATE ci NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (member_ci, tenant_id));
CREATE TABLE pairs_member_dom (member_dom dom_text NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (member_dom, tenant_id));
INSERT INTO pairs_text SELECT i, 't' || (1 + i % 5) FROM generate_series(1, 50) i;
INSERT INTO pairs_ci SELECT i, 't' || (1 + i % 5) FROM generate_series(1, 50) i;
INSERT INTO pairs_char SELECT i, 't' || (1 + i % 5) FROM generate_series(1, 50) i;
INSERT INTO pairs_bytea SELECT i, ('t' || (1 + i % 5))::bytea FROM generate_series(1, 50) i;
INSERT INTO pairs_member_text SELECT 'm' || i, 't' || (1 + i % 5) FROM generate_series(1, 50) i;
INSERT INTO pairs_member_char SELECT 'm' || i, 1 + i % 5 FROM generate_series(1, 50) i;
INSERT INTO pairs_member_ci SELECT 'm' || i, 1 + i % 5 FROM generate_series(1, 50) i;
INSERT INTO pairs_member_dom SELECT 'm' || i, 1 + i % 5 FROM generate_series(1, 50) i;
CREATE INDEX pairs_text_j ON pairs_text USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX pairs_ci_j ON pairs_ci USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX pairs_char_j ON pairs_char USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX pairs_bytea_j ON pairs_bytea USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX pairs_member_text_j ON pairs_member_text USING sift_col (member_text, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX pairs_member_char_j ON pairs_member_char USING sift_col (member_char, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX pairs_member_ci_j ON pairs_member_ci USING sift_col (member_ci, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX pairs_member_dom_j ON pairs_member_dom USING sift_col (member_dom, tenant_id) WITH (track_changes = 'ctid');

-- two paths with a text key: a grant on a member and on a group, the members of a group
CREATE TABLE grants_direct (dim_a_id int NOT NULL, tenant_id text NOT NULL, PRIMARY KEY (dim_a_id, tenant_id));
CREATE TABLE grants_group (group_id int NOT NULL, tenant_id text NOT NULL, PRIMARY KEY (group_id, tenant_id));
CREATE TABLE memberships (group_id int NOT NULL, dim_a_id int NOT NULL, PRIMARY KEY (group_id, dim_a_id));
CREATE TABLE grants_direct_text (member_text text NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (member_text, tenant_id));
CREATE TABLE grants_group_int (group_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (group_id, tenant_id));
CREATE TABLE memberships_text (group_id int NOT NULL, member_text text NOT NULL, PRIMARY KEY (group_id, member_text));

CREATE INDEX grants_direct_j ON grants_direct USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX grants_group_j ON grants_group USING sift_col (group_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX memberships_j ON memberships USING sift_col (dim_a_id, group_id) WITH (track_changes = 'ctid');
CREATE INDEX grants_direct_text_j ON grants_direct_text USING sift_col (member_text, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX grants_group_int_j ON grants_group_int USING sift_col (group_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX memberships_text_j ON memberships_text USING sift_col (member_text, group_id) WITH (track_changes = 'ctid');

CREATE TABLE refusals (n int, what text, opt text);
INSERT INTO refusals VALUES
	(1, 'text key', 'tenant_id: dim_a_id -> pairs_text(dim_a_id, tenant_id)'),
	(2, 'nondeterministic collation', 'tenant_id: dim_a_id -> pairs_ci(dim_a_id, tenant_id)'),
	(3, 'char(n) key', 'tenant_id: dim_a_id -> pairs_char(dim_a_id, tenant_id)'),
	(4, 'bytea key', 'tenant_id: dim_a_id -> pairs_bytea(dim_a_id, tenant_id)'),
	(5, 'text member, text key', 'tenant_id: member_text -> pairs_member_text(member_text, tenant_id)'),
	(6, 'text key, two paths (qualifies)', 'tenant_id: dim_a_id -> grants_direct(dim_a_id, tenant_id) | grants_group(group_id, tenant_id) via memberships(group_id, dim_a_id)'),
	(7, 'char(n) member', 'tenant_id: member_char -> pairs_member_char(member_char, tenant_id)'),
	(8, 'nondeterministic collation, member', 'tenant_id: member_ci -> pairs_member_ci(member_ci, tenant_id)'),
	(9, 'domain member', 'tenant_id: member_text -> pairs_member_dom(member_dom, tenant_id)'),
	(10, 'text fact column, integer member', 'tenant_id: member_text -> pairs_text(dim_a_id, tenant_id)'),
	(11, 'integer fact column, text member', 'tenant_id: dim_a_id -> pairs_member_text(member_text, tenant_id)'),
	(12, 'text member, two paths (qualifies)', 'tenant_id: member_text -> grants_direct_text(member_text, tenant_id) | grants_group_int(group_id, tenant_id) via memberships_text(group_id, member_text)'),
	(13, 'char(n) fact column, text member', 'tenant_id: member_char -> pairs_member_text(member_text, tenant_id)'),
	(14, 'nondeterministic collation, fact column', 'tenant_id: member_ci -> pairs_member_text(member_text, tenant_id)'),
	(15, 'two paths, the member of the second path is another type', 'tenant_id: member_text -> grants_direct_text(member_text, tenant_id) | grants_group_int(group_id, tenant_id) via memberships(group_id, dim_a_id)');
SELECT n, what, sift_helpers.try_sql(format('CREATE INDEX events_col_%s ON events USING sift_col (id, dim_a_id, member_text, member_char, member_ci, created_at, amount) WITH (scope = %L)', n, opt)) AS result FROM refusals ORDER BY n;

-- the text key that qualifies reads like the join, and a condition under a nondeterministic collation does not take the scope
REINDEX INDEX events_col_1;
VACUUM (FREEZE, ANALYZE) events, pairs_text;
CREATE FUNCTION plan_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; plan text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP plan := plan || l || E'\n'; END LOOP;
	RETURN CASE WHEN plan ~ 'Custom Scan \(Sift Scope (Scan|Summary)\)' THEN 'scope read' WHEN plan ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN 'SiftAgg, the join' ELSE 'normal plan' END;
END $$;
SELECT plan_of(format('SELECT count(*) FROM events e JOIN pairs_text p ON p.dim_a_id = e.dim_a_id WHERE p.tenant_id = %L %s', 't2', coll)) AS plan, coll
	FROM (VALUES (''), ('COLLATE "C"'), ('COLLATE ci')) c (coll);
INSERT INTO pairs_text VALUES (7, 'T2');
CREATE FUNCTION ci_count() RETURNS bigint LANGUAGE sql AS
$$ SELECT count(*) FROM events e WHERE e.dim_a_id IN (SELECT dim_a_id FROM pairs_text WHERE tenant_id = 't2' COLLATE ci) $$;
SELECT ci_count() AS ci, (SELECT count(*) FROM events e WHERE e.dim_a_id IN (SELECT dim_a_id FROM pairs_text WHERE tenant_id = 't2')) AS bytes;
SET sift.enable_agg = off;
SELECT ci_count() AS ci_without_sift;
RESET sift.enable_agg;
DROP FUNCTION ci_count();

DROP INDEX events_col_1;
DROP FUNCTION plan_of(text);
DROP TABLE refusals, events, pairs_text, pairs_ci, pairs_char, pairs_bytea, pairs_member_text, pairs_member_char, pairs_member_ci, pairs_member_dom, grants_direct, grants_group, memberships, grants_direct_text, grants_group_int, memberships_text CASCADE;
DROP DOMAIN dom_text;
DROP COLLATION ci;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift;

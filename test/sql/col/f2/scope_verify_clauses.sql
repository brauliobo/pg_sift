-- sift.col_scope_verify reads a scope declaration with the clauses that follow its legs in either order, cols(...) and max_multiplicity(...), and names in double quotes.
-- A clause may follow the ')' of the last leg without a blank; the relation after via is a leg even when it is called cols or max_multiplicity; an unquoted name is folded
-- to lower case as the declaration reads it; a name in double quotes may hold a ';' or a '.'.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\set VERBOSITY terse

CREATE TABLE sv_pairs ("Member" int NOT NULL, "tenant id" int NOT NULL, PRIMARY KEY ("Member", "tenant id"));
INSERT INTO sv_pairs SELECT i, 1 + i % 5 FROM generate_series(1, 400) i;
CREATE INDEX sv_pairs_journal ON sv_pairs USING sift_col ("Member", "tenant id") WITH (track_changes = 'ctid');
CREATE TABLE sv_events (id int PRIMARY KEY, "Member" int NOT NULL, kind int NOT NULL, amount int NOT NULL);
INSERT INTO sv_events SELECT i, 1 + i % 400, i % 7, i FROM generate_series(1, 3000) i;
CREATE INDEX sv_scope_a ON sv_events USING sift_col (amount, "Member", kind)
	WITH (scope = 'tenant: "Member" -> sv_pairs("Member", "tenant id") using sv_pairs_pkey cols(kind) max_multiplicity(3)');
CREATE INDEX sv_scope_b ON sv_events USING sift_col (amount, "Member", kind)
	WITH (scope = 'tenant: "Member" -> sv_pairs("Member", "tenant id") using sv_pairs_pkey max_multiplicity(3) cols(kind)');
CREATE INDEX sv_scope_tight ON sv_events USING sift_col (amount, "Member", kind)
	WITH (scope = 'tenant: "Member" -> sv_pairs("Member", "tenant id")cols(kind, amount)max_multiplicity(3)');
SELECT c.relname, o FROM pg_class c, unnest(c.reloptions) o WHERE c.relname IN ('sv_scope_a', 'sv_scope_b', 'sv_scope_tight') AND o LIKE 'scope=%' ORDER BY 1;
SELECT 'a' AS idx, * FROM sift.col_scope_verify('sv_scope_a', keys => ARRAY['1', '2', '3']);
SELECT 'b' AS idx, * FROM sift.col_scope_verify('sv_scope_b', keys => ARRAY['1', '2', '3']);
SELECT 'tight' AS idx, * FROM sift.col_scope_verify('sv_scope_tight', keys => ARRAY['1', '2', '3']);

-- two paths whose via relation is called cols, or max_multiplicity
CREATE TABLE sv_grants (id int PRIMARY KEY, tenant_id int NOT NULL, member_id int, group_id int);
CREATE UNIQUE INDEX sv_grants_direct ON sv_grants (member_id, tenant_id);
CREATE UNIQUE INDEX sv_grants_group ON sv_grants (group_id, tenant_id);
INSERT INTO sv_grants SELECT i, 1 + i % 5, CASE WHEN i <= 200 THEN i END, CASE WHEN i > 200 THEN i - 200 END FROM generate_series(1, 300) i;
CREATE INDEX sv_grants_by_member ON sv_grants USING sift_col (member_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX sv_grants_by_group ON sv_grants USING sift_col (group_id, tenant_id) WITH (track_changes = 'ctid');
CREATE TABLE cols (group_id int NOT NULL, member_id int NOT NULL, PRIMARY KEY (group_id, member_id));
CREATE TABLE max_multiplicity (group_id int NOT NULL, member_id int NOT NULL, PRIMARY KEY (group_id, member_id));
INSERT INTO cols SELECT 1 + i % 100, 200 + i FROM generate_series(1, 200) i;
INSERT INTO max_multiplicity SELECT group_id, member_id FROM cols;
CREATE INDEX cols_journal ON cols USING sift_col (member_id, group_id) WITH (track_changes = 'ctid');
CREATE INDEX max_multiplicity_journal ON max_multiplicity USING sift_col (member_id, group_id) WITH (track_changes = 'ctid');
CREATE TABLE sv_facts (id int PRIMARY KEY, member_id int NOT NULL, amount int NOT NULL);
INSERT INTO sv_facts SELECT i, 1 + i % 400, i FROM generate_series(1, 3000) i;
CREATE INDEX sv_facts_cols ON sv_facts USING sift_col (amount, member_id)
	WITH (scope = 'tenant_id: member_id -> sv_grants(member_id, tenant_id) | sv_grants(group_id, tenant_id) via cols(group_id, member_id) max_multiplicity(8)');
CREATE INDEX sv_facts_mm ON sv_facts USING sift_col (amount, member_id)
	WITH (scope = 'tenant_id: member_id -> sv_grants(member_id, tenant_id) | sv_grants(group_id, tenant_id) via max_multiplicity(group_id, member_id)');
SELECT 'via cols' AS idx, * FROM sift.col_scope_verify('sv_facts_cols', keys => ARRAY['1', '2', '3']);
SELECT 'via max_multiplicity' AS idx, * FROM sift.col_scope_verify('sv_facts_mm', keys => ARRAY['1', '2', '3']);

-- unquoted names in capitals, and quoted names that hold ';' and '.'
CREATE TABLE sv_up (member_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (member_id, tenant_id));
INSERT INTO sv_up SELECT i, 1 + i % 5 FROM generate_series(1, 400) i;
CREATE INDEX sv_up_journal ON sv_up USING sift_col (member_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX sv_scope_upper ON sv_facts USING sift_col (amount, member_id) WITH (scope = 'Tenant_Id: Member_Id -> SV_Up(Member_Id, Tenant_Id) max_multiplicity(3)');
CREATE TABLE "sv.pairs" ("member;id" int NOT NULL, "tenant.id" int NOT NULL, PRIMARY KEY ("member;id", "tenant.id"));
INSERT INTO "sv.pairs" SELECT i, 1 + i % 5 FROM generate_series(1, 400) i;
CREATE INDEX sv_dot_journal ON "sv.pairs" USING sift_col ("member;id", "tenant.id") WITH (track_changes = 'ctid');
CREATE INDEX sv_scope_dot ON sv_facts USING sift_col (amount, member_id) WITH (scope = 't: member_id -> "sv.pairs"("member;id", "tenant.id") using "sv.pairs_pkey" max_multiplicity(3)');
SELECT 'upper' AS idx, * FROM sift.col_scope_verify('sv_scope_upper', keys => ARRAY['1', '2', '3']);
SELECT 'quoted ; and .' AS idx, * FROM sift.col_scope_verify('sv_scope_dot', keys => ARRAY['1', '2', '3']);

DROP TABLE sv_events, sv_pairs, sv_facts, sv_grants, cols, max_multiplicity, sv_up, "sv.pairs";

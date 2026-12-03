-- sift.col_scope_verify reads a scope declaration with the clauses that follow its legs in either order, cols(...) and max_multiplicity(...), and names in double quotes.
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
SELECT c.relname, o FROM pg_class c, unnest(c.reloptions) o WHERE c.relname IN ('sv_scope_a', 'sv_scope_b') AND o LIKE 'scope=%' ORDER BY 1;
SELECT 'a' AS idx, * FROM sift.col_scope_verify('sv_scope_a', keys => ARRAY['1', '2', '3']);
SELECT 'b' AS idx, * FROM sift.col_scope_verify('sv_scope_b', keys => ARRAY['1', '2', '3']);

DROP TABLE sv_events, sv_pairs;

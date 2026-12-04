-- A join of the scope member under a nondeterministic collation ('m1' equals 'M1') is not the member equality the scope keys its pairs by: the statement keeps the join, and its rows are
-- those of the normal plan. The same join under the column's collation reads the scope.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
-- the scope summary is Format 2.0; the testing library builds new indexes in Format 1.0 when told to
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE events (id int PRIMARY KEY, member_text text, amount int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, CASE WHEN i % 3 = 0 THEN 'M' ELSE 'm' END || (1 + i % 50), i % 10 FROM generate_series(1, 2000) i;
CREATE TABLE pairs (member_text text NOT NULL, tenant_id text NOT NULL, PRIMARY KEY (member_text, tenant_id));
INSERT INTO pairs SELECT 'm' || i, 't' || (1 + i % 5) FROM generate_series(1, 50) i;
CREATE INDEX pairs_j ON pairs USING sift_col (member_text, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX events_col ON events USING sift_col (id, member_text, amount) WITH (scope = 'tenant_id: member_text -> pairs(member_text, tenant_id)');
REINDEX INDEX events_col;
VACUUM (FREEZE, ANALYZE) events, pairs;

CREATE FUNCTION scope_read(q text) RETURNS TABLE (scope bool, answer text) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	scope := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP scope := scope OR l ~ 'Custom Scan \(Sift Scope (Scan|Summary)\)'; END LOOP;
	EXECUTE 'SELECT row(t.*)::text FROM (' || q || ') t' INTO answer;
	RETURN NEXT;
END $$;
CREATE TABLE cases (n int, q text);
INSERT INTO cases VALUES
	(1, $q$SELECT count(*), sum(amount) FROM events e JOIN pairs p ON p.member_text = e.member_text COLLATE ci WHERE p.tenant_id = 't2'$q$),
	(2, $q$SELECT count(*), sum(amount) FROM events e WHERE e.member_text COLLATE ci IN (SELECT member_text FROM pairs WHERE tenant_id = 't2')$q$),
	(3, $q$SELECT count(*), sum(amount) FROM events e JOIN pairs p ON p.member_text = e.member_text WHERE p.tenant_id = 't2'$q$);
CREATE TABLE answers AS SELECT n, s.* FROM cases, scope_read(q) s;
SET sift.enable_agg = off;
SELECT a.n, a.scope, a.answer, a.answer = o.answer AS same FROM answers a JOIN cases c USING (n), scope_read(c.q) o ORDER BY a.n;
RESET sift.enable_agg;

DROP FUNCTION scope_read(text);
DROP TABLE answers, cases, events, pairs;
DROP COLLATION ci;

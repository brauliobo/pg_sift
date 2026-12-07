-- A statement of the keys of a scope over keys of 3 to 80 ids: the planner prices the scope read (the scan of the facts of the members of the keys) against the plans of the facts with
-- the pairs as a lookup, the star (a filter of the member column by the pairs the scan tests) and the push (the members as an IN list of the member column), and runs the one priced cheapest.
-- The members of every key are spread over every granule, so the scope read scans what the star and the push scan and also pays the members of each key: it loses on cost (sift.explain_why
-- says cost, never a refusal) for one small key as for every key. Every answer is the normal plan's.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET default_statistics_target = 1000;

-- 120 ids of 500 events each; the key 23 holds 80 of them, the keys 21 and 22 thirty each, the keys 1 to 20 three each
CREATE TABLE events (id int PRIMARY KEY, dim_a_id int, created_at date, kind text, amount int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, 1 + i % 120, date '2025-01-01' + i % 300, 'k' || i % 4, i % 100 FROM generate_series(1, 60000) i;
CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO tenant_scope SELECT 1 + (t * 7 + k * 5) % 120, t FROM generate_series(1, 20) t, generate_series(1, 3) k ON CONFLICT DO NOTHING;
INSERT INTO tenant_scope SELECT 1 + (t * 11 + k * 3) % 120, t FROM generate_series(21, 22) t, generate_series(1, 30) k ON CONFLICT DO NOTHING;
INSERT INTO tenant_scope SELECT k, 23 FROM generate_series(1, 80) k;
CREATE INDEX tenant_pairs_journal ON tenant_scope USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX events_col ON events USING sift_col (id, dim_a_id, created_at, kind, amount) WITH (key_order = 'off', scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id)');
REINDEX INDEX events_col;
VACUUM (FREEZE, ANALYZE) events, tenant_scope;

CREATE FUNCTION small_key_sql(keys text) RETURNS text LANGUAGE sql AS
$$ SELECT 'SELECT kind, sum(amount) AS total, count(*) AS n FROM events e WHERE e.dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id IN (' || keys || ')) GROUP BY kind' $$;

-- the node that answers (a scope read, with the reason of a run that took its join; the push or the star of the facts; the normal plan) and why the scope arm did not, as sift.explain_why says
CREATE FUNCTION small_key_arm(keys text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; p text := ''; why text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || small_key_sql(keys) LOOP
		p := p || l || E'\n';
	END LOOP;
	SELECT coalesce(w.slug, 'read') INTO why FROM sift.explain_why(small_key_sql(keys)) w WHERE w.arm = 'scope';
	RETURN CASE WHEN p ~ 'Scope Fallback' THEN 'scope read, join: ' || substring(p from 'Scope Fallback: ([^\n]*)') WHEN p ~ 'Scope Index' THEN 'scope read'
				WHEN p ~ 'Sift Join Key Aggregate' THEN 'push' WHEN p ~ 'Lookup Joins:' THEN 'star' ELSE 'normal plan' END || ' (scope: ' || coalesce(why, 'not offered') || ')';
END $$;

CREATE FUNCTION small_key_rows(keys text, enable_agg text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', enable_agg, false);
	EXECUTE 'SELECT md5(string_agg(t::text, ''|'' ORDER BY t::text)) FROM (' || small_key_sql(keys) || ') t' INTO r;
	PERFORM set_config('sift.enable_agg', 'on', false);
	RETURN r;
END $$;

SELECT label, keys, small_key_arm(keys) AS arm, small_key_rows(keys, 'on') = small_key_rows(keys, 'off') AS same_rows
FROM (VALUES ('a key of 3 ids', '1'), ('three keys of 3 ids', '1, 2, 3'), ('a key of 30 ids', '21'),
             ('the key of 80 ids', '23'), ('every key', '1, 5, 10, 15, 20, 21, 22, 23')) AS v(label, keys)
ORDER BY keys;

DROP FUNCTION small_key_sql(text), small_key_arm(text), small_key_rows(text, text);
DROP TABLE events, tenant_scope;

-- ============================================================================
-- Sift Scope Scan join-fallback (Scope Fallback: join is cheaper for 1 key)
-- with SUM(CASE WHEN ... THEN 1 ELSE 0 END) and related rewrites
-- ============================================================================
CREATE TABLE fb_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (member_id, key_id))
	WITH (autovacuum_enabled = false);
CREATE INDEX fb_pairs_key ON fb_pairs (key_id, member_id);
INSERT INTO fb_pairs SELECT i, 1 FROM generate_series(1, 5) i;
INSERT INTO fb_pairs SELECT 1 + ((k * 100 + i) % 50000), k
	FROM generate_series(2, 100) k, generate_series(1, 100) i ON CONFLICT DO NOTHING;

CREATE TABLE fb_facts (id int PRIMARY KEY, member_id int NOT NULL, v int NOT NULL, s2 int2 NOT NULL, note text NOT NULL)
	WITH (autovacuum_enabled = false);
INSERT INTO fb_facts
SELECT i, 1 + (i % 50000), ((i / 50000) * 5) % 20, (i % 7)::int2, 'n' || (i % 5)
FROM generate_series(1, 400000) i; -- large fact table makes single-key join fallback cheaper than scope scan
CREATE INDEX fb_bt ON fb_facts (member_id);
CREATE INDEX fb_idx ON fb_facts USING sift_col (id, member_id, v, s2, note)
	WITH (key_order = 'off', scope = 'key_id: member_id -> fb_pairs(member_id, key_id)');
REINDEX INDEX fb_idx;
VACUUM (FREEZE, ANALYZE) fb_facts, fb_pairs;

SET plan_cache_mode = force_generic_plan;
PREPARE fb_q_all(int) AS
SELECT
	SUM(CASE WHEN f.v > 10 THEN 1 ELSE 0 END) AS s_case_1_0,
	SUM(CASE WHEN f.v > 5 THEN 1 ELSE 0 END) AS s_case_gt5,
	COUNT(*) AS cnt_all,
	COUNT(CASE WHEN f.v > 10 THEN 1 END) AS c_case_const,
	COUNT(CASE WHEN f.v > 10 THEN f.v END) AS c_case_col,
	SUM(CASE WHEN f.v > 10 THEN f.v ELSE 0 END) AS s_case_col_0,
	SUM(CASE WHEN f.v > 10 THEN f.v ELSE NULL END) AS s_case_col_null,
	AVG(CASE WHEN f.v > 10 THEN f.v ELSE 0 END)::numeric(12,4) AS avg_case,
	SUM(f.s2 + 1) AS sum_offset
FROM fb_facts f JOIN fb_pairs p ON p.member_id = f.member_id
WHERE p.key_id = $1 AND f.note = 'n1';

PREPARE fb_q_alone(int) AS
SELECT SUM(CASE WHEN f.v > 10 THEN 1 ELSE 0 END) AS s_case
FROM fb_facts f JOIN fb_pairs p ON p.member_id = f.member_id
WHERE p.key_id = $1 AND f.note = 'n1';

PREPARE fb_q_having(int) AS
SELECT COUNT(*) AS cnt_all, SUM(CASE WHEN f.v > 10 THEN 1 ELSE 0 END) AS s_case
FROM fb_facts f JOIN fb_pairs p ON p.member_id = f.member_id
WHERE p.key_id = $1 AND f.note = 'n1'
HAVING SUM(CASE WHEN f.v > 10 THEN 1 ELSE 0 END) > 1;

CREATE FUNCTION pg_temp.fb_check(stmt text, ref text) RETURNS TABLE (fallback text, same_rows boolean) LANGUAGE plpgsql AS $$
DECLARE j jsonb; a text; b text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || stmt INTO j;
	fallback := coalesce(jsonb_path_query_first(j, '$.**."Scope Fallback"') #>> '{}', 'none');
	EXECUTE 'CREATE TEMP TABLE r_on AS ' || stmt;
	SELECT md5(string_agg(t::text, '|' ORDER BY t::text)) INTO a FROM r_on t;
	PERFORM set_config('sift.enable_agg', 'off', false);
	EXECUTE 'SELECT md5(string_agg(t::text, ''|'' ORDER BY t::text)) FROM (' || ref || ') t' INTO b;
	PERFORM set_config('sift.enable_agg', 'on', false);
	DROP TABLE r_on;
	same_rows := a = b;
	RETURN NEXT;
END $$;

SELECT 'all' AS q, * FROM pg_temp.fb_check(
	'EXECUTE fb_q_all(1)',
	'SELECT SUM(CASE WHEN f.v > 10 THEN 1 ELSE 0 END), SUM(CASE WHEN f.v > 5 THEN 1 ELSE 0 END), COUNT(*), COUNT(CASE WHEN f.v > 10 THEN 1 END), COUNT(CASE WHEN f.v > 10 THEN f.v END), SUM(CASE WHEN f.v > 10 THEN f.v ELSE 0 END), SUM(CASE WHEN f.v > 10 THEN f.v ELSE NULL END), AVG(CASE WHEN f.v > 10 THEN f.v ELSE 0 END)::numeric(12,4), SUM(f.s2 + 1) FROM fb_facts f JOIN fb_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.note = ''n1''')
UNION ALL
SELECT 'alone', * FROM pg_temp.fb_check(
	'EXECUTE fb_q_alone(1)',
	'SELECT SUM(CASE WHEN f.v > 10 THEN 1 ELSE 0 END) FROM fb_facts f JOIN fb_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.note = ''n1''')
UNION ALL
SELECT 'having', * FROM pg_temp.fb_check(
	'EXECUTE fb_q_having(1)',
	'SELECT COUNT(*), SUM(CASE WHEN f.v > 10 THEN 1 ELSE 0 END) FROM fb_facts f JOIN fb_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.note = ''n1'' HAVING SUM(CASE WHEN f.v > 10 THEN 1 ELSE 0 END) > 1')
ORDER BY q;

EXECUTE fb_q_all(1);
EXECUTE fb_q_alone(1);
EXECUTE fb_q_having(1);

DEALLOCATE ALL;
RESET plan_cache_mode;
DROP TABLE fb_facts, fb_pairs;

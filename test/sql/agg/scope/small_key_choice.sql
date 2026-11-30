-- A statement of the keys of a scope over keys of 3 to 80 ids: the planner prices the scope read (the scan of the facts of the members of the keys) against the plans of the facts with
-- the pairs as a lookup, the star (a filter of the member column by the pairs the scan tests) and the push (the members as an IN list of the member column), and runs the one priced cheapest.
-- The members of every key are spread over every granule, so the scope read scans what the star and the push scan and also pays the members of each key: it loses on cost (sift.explain_why
-- says cost, never a refusal) for one small key as for every key. Every answer is the normal plan's.
CREATE EXTENSION pg_sift;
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
DROP EXTENSION pg_sift;

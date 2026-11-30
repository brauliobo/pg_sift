-- A table of keys (IN (SELECT tenant_id FROM user_keys ..)) is planned as the keys as constants are: the scope read of the members of the keys is priced against the star and the push of
-- the facts with the pairs as a lookup, and the one priced cheapest runs. The members of the keys are spread over every granule, so the scope read scans what they scan and also pays the
-- members of each key: it loses on cost (sift.explain_why says cost) for the small keys as for the 30 largest, from a table or as constants. Every answer is the normal plan's.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET default_statistics_target = 1000;

-- 5,000 ids of 60 events each in 50 tenants of 8 to 316 ids (the pairs 4,999), user 1 holds the 10 largest, user 2 three small, user 3 one of the middle and user 4 the 30 largest
CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO tenant_scope SELECT i, 1 + floor(50 * power(i / 5000.0, 2))::int FROM generate_series(1, 4999) i;
CREATE TABLE events (id int PRIMARY KEY, dim_a_id int NOT NULL, created_at date NOT NULL, kind int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, 1 + ((i::bigint * 7919) % 5000), date '2025-01-01' + i % 365, i % 8, i % 100 FROM generate_series(1, 300000) i;
CREATE TABLE user_keys (user_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (user_id, tenant_id));
INSERT INTO user_keys SELECT 1, t FROM generate_series(1, 10) t;
INSERT INTO user_keys VALUES (2, 48), (2, 49), (2, 50), (3, 25);
INSERT INTO user_keys SELECT 4, t FROM generate_series(1, 30) t;
CREATE INDEX tenant_pairs_journal ON tenant_scope USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX events_col ON events USING sift_col (id, dim_a_id, created_at, kind, amount) WITH (key_order = 'off', scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id)');
REINDEX INDEX events_col;
VACUUM (FREEZE, ANALYZE) events, tenant_scope, user_keys;

CREATE FUNCTION key_table_sql(keys text) RETURNS text LANGUAGE sql AS
$$ SELECT 'SELECT kind, sum(amount) AS total, count(*) AS n FROM events e WHERE e.dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id IN ' || keys || ') GROUP BY kind' $$;

-- the node that answers (a scope read, with the reason of a run that took its join; the push or the star of the facts; the normal plan) and why the scope arm did not, as sift.explain_why says
CREATE FUNCTION key_table_arm(keys text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; p text := ''; why text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || key_table_sql(keys) LOOP
		p := p || l || E'\n';
	END LOOP;
	SELECT coalesce(w.slug, 'read') INTO why FROM sift.explain_why(key_table_sql(keys)) w WHERE w.arm = 'scope';
	RETURN CASE WHEN p ~ 'Scope Fallback' THEN 'scope read, join: ' || substring(p from 'Scope Fallback: ([^\n]*)') WHEN p ~ 'Scope Index' THEN 'scope read'
				WHEN p ~ 'Sift Join Key Aggregate' THEN 'push' WHEN p ~ 'Lookup Joins:' THEN 'star' ELSE 'normal plan' END || ' (scope: ' || coalesce(why, 'not offered') || ')';
END $$;

CREATE FUNCTION key_table_rows(keys text, enable_agg text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', enable_agg, false);
	EXECUTE 'SELECT md5(string_agg(t::text, ''|'' ORDER BY t::text)) FROM (' || key_table_sql(keys) || ') t' INTO r;
	PERFORM set_config('sift.enable_agg', 'on', false);
	RETURN r;
END $$;

SELECT label, key_table_arm(keys) AS arm, key_table_rows(keys, 'on') = key_table_rows(keys, 'off') AS same_rows
FROM (VALUES ('the 10 largest keys, from a table', '(SELECT tenant_id FROM user_keys WHERE user_id = 1)'),
             ('the 30 largest keys, from a table', '(SELECT tenant_id FROM user_keys WHERE user_id = 4)'),
             ('a key of the middle, from a table', '(SELECT tenant_id FROM user_keys WHERE user_id = 3)'),
             ('3 small keys, from a table', '(SELECT tenant_id FROM user_keys WHERE user_id = 2)'),
             ('the 30 largest keys, as constants', '(' || (SELECT string_agg(i::text, ', ') FROM generate_series(1, 30) i) || ')')) AS v(label, keys)
ORDER BY label;

DROP FUNCTION key_table_sql(text), key_table_arm(text), key_table_rows(text, text);
DROP TABLE events, tenant_scope, user_keys;
DROP EXTENSION pg_sift;

-- A scope read and the plans of the facts with the pairs as a lookup (the star: a filter of the member column by the pairs the scan tests; the push: the members of the keys as an IN list
-- of the member column) are ways to answer one statement, and the planner runs the one it prices cheapest for the keys it knows (a constant list, the parameter of a custom plan, ten keys for a
-- generic one). The members of these keys are spread over every granule: the scope read scans what the star and the push scan and also pays the members of each key, so it is priced above them
-- (sift.explain_why: cost) but for the top ids, which the star does not group. A scope read that a plan holds prices its run for the keys it has and runs its child, the join as written, where
-- that costs less (EXPLAIN: Scope Fallback). The rows are those of the join and of the normal plan in every form, key count, plan mode and state of the pairs.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = off;
SET default_statistics_target = 1000;

-- 1200 items, one of 40 tenants each, 100 events each
CREATE TABLE events (id int PRIMARY KEY, dim_a_id int, created_at date, kind text, amount int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, 1 + i % 1200, date '2025-01-01' + i % 300, 'k' || i % 4, i % 100 FROM generate_series(1, 120000) i;
CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO tenant_scope SELECT i, 1 + i % 40 FROM generate_series(1, 1200) i;
-- the user u has the tenants 1 to u
CREATE TABLE my_keys (user_id int, tenant_id int);
INSERT INTO my_keys SELECT u, g FROM unnest(ARRAY[1, 10, 30]) u, generate_series(1, 30) g WHERE g <= u;
CREATE INDEX tenant_pairs_journal ON tenant_scope USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
CREATE INDEX events_col ON events USING sift_col (id, dim_a_id, created_at, kind, amount) WITH (key_order = 'off', scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id)');
REINDEX INDEX events_col;
VACUUM (FREEZE, ANALYZE) events, tenant_scope, my_keys;

-- a prepared statement: its name, parameter types and body
CREATE TABLE cforms (name text PRIMARY KEY, types text, body text);
INSERT INTO cforms VALUES
 ('IN, ANY ($1)', 'int[]', $q$SELECT kind, sum(amount) AS total, count(*) AS n FROM events e WHERE e.dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id = ANY ($1)) GROUP BY kind$q$),
 ('IN, table of keys, a plan of its own', 'int', $q$SELECT kind, sum(amount) AS total, count(*) AS n FROM events e WHERE e.dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id IN (SELECT tenant_id FROM my_keys WHERE user_id = $1)) GROUP BY kind$q$),
 ('join, ANY ($1), a row for each pair', 'int[]', $q$SELECT kind, sum(amount) AS total, count(*) AS n FROM events e JOIN tenant_scope s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = ANY ($1) GROUP BY kind$q$),
 ('join, table of keys, a row for each pair', 'int', $q$SELECT kind, sum(amount) AS total, count(*) AS n FROM events e JOIN tenant_scope s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id IN (SELECT tenant_id FROM my_keys WHERE user_id = $1) GROUP BY kind$q$),
 ('top 5 ids, ANY ($1)', 'int[]', $q$SELECT e.dim_a_id, sum(amount) AS total FROM events e WHERE e.dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id = ANY ($1)) GROUP BY e.dim_a_id ORDER BY total DESC, e.dim_a_id LIMIT 5$q$),
 ('latest 5, ANY ($1)', 'int[]', $q$SELECT id, created_at FROM events e WHERE e.dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id = ANY ($1)) ORDER BY created_at DESC, id LIMIT 5$q$);

CREATE FUNCTION prepared(f cforms, stmt text) RETURNS text LANGUAGE sql AS
$$ SELECT 'PREPARE ' || quote_ident(stmt) || '(' || f.types || ') AS ' || f.body $$;
CREATE FUNCTION called(stmt text, args text) RETURNS text LANGUAGE sql AS $$ SELECT 'EXECUTE ' || quote_ident(stmt) || '(' || args || ')' $$;
-- the argument of the keys 1 to k, and of the keys given
CREATE FUNCTION karg(f cforms, k int) RETURNS text LANGUAGE sql AS
$$ SELECT CASE f.types WHEN 'int' THEN k::text ELSE quote_literal((SELECT '{' || string_agg(g::text, ',') || '}' FROM generate_series(1, k) g)) END $$;
CREATE FUNCTION karg(keys int[]) RETURNS text LANGUAGE sql AS $$ SELECT quote_literal(keys::text) $$;

-- the node of a plan: a scope read (once or per pair, and in a run that took its join, why), the push or the star of the facts, or the normal plan
CREATE FUNCTION node_of(plan text) RETURNS text LANGUAGE sql AS $$
	SELECT CASE WHEN plan ~ 'Scope Fallback' THEN 'scope read, join: ' || substring(plan from 'Scope Fallback: ([^\n]*)')
				WHEN plan ~ 'Scope Index' THEN 'scope read, ' || substring(plan from 'Scope Row Matching: ([^\n]*)')
				WHEN plan ~ 'Sift Join Key Aggregate' THEN 'push' WHEN plan ~ 'Lookup Joins:' THEN 'star' WHEN plan ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN 'scan' ELSE 'normal plan' END
$$;
-- what the run did
CREATE FUNCTION run_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; p text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		p := p || l || E'\n';
	END LOOP;
	RETURN node_of(p);
END $$;
-- why the scope arm did not answer, as sift.explain_why says ('read': it did)
CREATE FUNCTION scope_why(q text) RETURNS text LANGUAGE sql AS $$
	SELECT coalesce((SELECT coalesce(w.slug, 'read') FROM sift.explain_why(q) w WHERE w.arm = 'scope'), 'not offered')
$$;

CREATE FUNCTION rows_md5(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	DROP TABLE IF EXISTS choice_rows;
	EXECUTE 'CREATE TEMP TABLE choice_rows AS ' || q;
	SELECT md5(coalesce(string_agg(t::text, '|' ORDER BY t::text), '')) INTO r FROM choice_rows t;
	DROP TABLE choice_rows;
	RETURN r;
END $$;

-- the rows of a statement prepared under the settings given: the plan of its first execution is the one that runs
CREATE FUNCTION rows_of(f cforms, mode text, agg_scope text, enable_agg text, args text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('plan_cache_mode', mode, false);
	PERFORM set_config('sift.agg_scope', agg_scope, false);
	PERFORM set_config('sift.enable_agg', enable_agg, false);
	DEALLOCATE ALL;
	EXECUTE prepared(f, 'q');
	r := rows_md5(called('q', args));
	DEALLOCATE ALL;
	PERFORM set_config('sift.agg_scope', 'on', false);
	PERFORM set_config('sift.enable_agg', 'on', false);
	RETURN r;
END $$;

-- the node of one run and why the scope arm did not answer, and whether its rows are those of the join (sift.agg_scope off) and of the normal plan (sift.enable_agg off)
CREATE FUNCTION outcome(f cforms, mode text, args text, OUT chosen text, OUT why text, OUT same_rows boolean) LANGUAGE plpgsql AS $$
DECLARE a text;
BEGIN
	PERFORM set_config('plan_cache_mode', mode, false);
	DEALLOCATE ALL;
	EXECUTE prepared(f, 'q');
	chosen := run_of(called('q', args));
	why := scope_why(called('q', args));
	DEALLOCATE ALL;
	a := rows_of(f, mode, 'on', 'on', args);
	same_rows := a = rows_of(f, mode, 'off', 'on', args) AND a = rows_of(f, mode, 'on', 'off', args);
END $$;

-- the generic plan of a statement
CREATE FUNCTION label(f cforms) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; plan text := '';
BEGIN
	PERFORM set_config('plan_cache_mode', 'force_generic_plan', false);
	DEALLOCATE ALL;
	EXECUTE prepared(f, 'q');
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) EXECUTE q(NULL)' LOOP
		plan := plan || l || E'\n';
	END LOOP;
	DEALLOCATE ALL;
	RETURN node_of(plan);
END $$;
SELECT name, label(f) AS plan FROM cforms f ORDER BY name COLLATE "C";

-- every form at 1, 10 and 30 keys, with the generic plan (the keys are estimated at 10) and the custom plan (the keys of the call): the node priced cheapest
SELECT f.name, k.n AS keys, m.mode, o.chosen, o.why, o.same_rows
FROM cforms f, (VALUES (1), (10), (30)) k(n), (VALUES ('force_generic_plan'), ('force_custom_plan')) m(mode), LATERAL outcome(f, m.mode, karg(f, k.n)) o
ORDER BY f.name COLLATE "C", k.n, m.mode;
RESET plan_cache_mode;

-- one cached generic plan run with other keys each time: a scope read in it makes the choice of each run again
CREATE FUNCTION cached_keys(f cforms, counts int[]) RETURNS TABLE (n int, chosen text, same_rows boolean) LANGUAGE plpgsql AS $$
DECLARE a text;
BEGIN
	PERFORM set_config('plan_cache_mode', 'force_generic_plan', false);
	DEALLOCATE ALL;
	EXECUTE prepared(f, 'q');
	FOREACH n IN ARRAY counts LOOP
		chosen := run_of(called('q', karg(f, n)));
		a := rows_md5(called('q', karg(f, n)));
		PERFORM set_config('sift.enable_agg', 'off', false);
		EXECUTE prepared(f, 'plain');
		same_rows := a = rows_md5(called('plain', karg(f, n)));
		DEALLOCATE "plain";
		PERFORM set_config('sift.enable_agg', 'on', false);
		RETURN NEXT;
	END LOOP;
	DEALLOCATE ALL;
END $$;
SELECT f.name, c.* FROM cforms f, cached_keys(f, ARRAY[1, 30, 10, 30, 1, 20, 2]) c WHERE f.name IN ('IN, ANY ($1)', 'join, ANY ($1), a row for each pair') ORDER BY f.name COLLATE "C";
RESET plan_cache_mode;

-- the node as the inner side of a nested loop runs more than once, and the rows are the normal plan's
CREATE FUNCTION rescanned(k int) RETURNS TABLE (n int, run text, same_rows boolean) LANGUAGE plpgsql AS $$
DECLARE q text; a text;
BEGIN
	q := 'SELECT k.n, x.kind, x.total FROM generate_series(1, 3) k(n) LEFT JOIN (SELECT kind, sum(amount) AS total FROM events e WHERE e.dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id = ANY (ARRAY['
		|| (SELECT string_agg(g::text, ',') FROM generate_series(1, k) g) || '])) GROUP BY kind) x ON true';
	n := k;
	PERFORM set_config('enable_material', 'off', false);
	PERFORM set_config('enable_hashjoin', 'off', false);
	PERFORM set_config('enable_mergejoin', 'off', false);
	PERFORM set_config('enable_memoize', 'off', false);
	run := run_of(q);
	a := rows_md5(q);
	PERFORM set_config('sift.enable_agg', 'off', false);
	same_rows := a = rows_md5(q);
	PERFORM set_config('sift.enable_agg', 'on', false);
	RESET enable_material; RESET enable_hashjoin; RESET enable_mergejoin; RESET enable_memoize;
	RETURN NEXT;
END $$;
SELECT * FROM rescanned(1) UNION ALL SELECT * FROM rescanned(30) ORDER BY n;

-- the pairs change: the keys of a tenant leave and return (the changed pairs of its items), the items of many tenants do, the items have
-- pairs of other tenants (a row for each pair is then several rows of the member). The keys of the run: one tenant, four tenants, thirty.
CREATE FUNCTION churn(n int, only_tenant int DEFAULT NULL) RETURNS void LANGUAGE sql AS $$
	WITH d AS (DELETE FROM tenant_scope WHERE ctid IN (SELECT ctid FROM (SELECT ctid, row_number() OVER (PARTITION BY tenant_id ORDER BY dim_a_id) r FROM tenant_scope
													  WHERE only_tenant IS NULL OR tenant_id = only_tenant) x WHERE r <= n) RETURNING dim_a_id, tenant_id)
	INSERT INTO tenant_scope SELECT * FROM d
$$;
CREATE FUNCTION states(note text) RETURNS TABLE (state text, form text, tenants text, chosen text, why text, same_rows boolean) LANGUAGE plpgsql AS $$
DECLARE f cforms; kt text; k int[]; o record;
BEGIN
	FOR f IN SELECT * FROM cforms c WHERE c.name IN ('IN, ANY ($1)', 'join, ANY ($1), a row for each pair', 'latest 5, ANY ($1)') ORDER BY c.name COLLATE "C" LOOP
		FOR kt IN SELECT unnest(ARRAY['{22}', '{1,2,3,4}', (SELECT '{' || string_agg(g::text, ',') || '}' FROM generate_series(1, 30) g)]) LOOP
			k := kt::int[];
			SELECT * INTO o FROM outcome(f, 'force_generic_plan', karg(k));
			state := note;
			form := f.name;
			tenants := cardinality(k) || CASE WHEN k = ARRAY[22] THEN ' (22)' ELSE '' END;
			chosen := o.chosen;
			why := o.why;
			same_rows := o.same_rows;
			RETURN NEXT;
		END LOOP;
	END LOOP;
END $$;
SELECT * FROM states('built');
SELECT churn(20, 22);
SELECT * FROM states('20 of 30 items of a tenant changed');
SELECT churn(30);
SELECT * FROM states('every pair of every tenant changed');
INSERT INTO tenant_scope SELECT dim_a_id, 1 + tenant_id % 40 FROM tenant_scope WHERE dim_a_id % 3 = 0 ON CONFLICT DO NOTHING;
SELECT * FROM states('items of two tenants');
RESET plan_cache_mode;

-- the keys by the rows of a table, and several keys of a row for each pair, over the pairs changed
SELECT f.name, o.* FROM cforms f, LATERAL outcome(f, 'force_generic_plan', karg(f, 10)) o WHERE f.name IN ('IN, table of keys, a plan of its own', 'join, table of keys, a row for each pair', 'join, ANY ($1), a row for each pair') ORDER BY f.name COLLATE "C";
RESET plan_cache_mode;

-- the switch: with sift.agg_scope off the join runs as written
SET sift.agg_scope = off;
SELECT name, label(f) AS plan FROM cforms f ORDER BY name COLLATE "C";
RESET sift.agg_scope;
RESET plan_cache_mode;

DROP FUNCTION states(text), churn(int, int), rescanned(int), cached_keys(cforms, int[]), label(cforms), outcome(cforms, text, text), rows_of(cforms, text, text, text, text), rows_md5(text),
	scope_why(text), run_of(text), node_of(text), karg(int[]), karg(cforms, int), called(text, text), prepared(cforms, text);
DROP TABLE cforms, events, tenant_scope, my_keys;
DROP EXTENSION pg_sift;

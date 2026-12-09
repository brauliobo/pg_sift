-- The library of 6.0 under the SQL of an earlier release, before ALTER EXTENSION UPDATE: the result rows of 5.1 (sift.explain_why without action, sift.refusal_slugs without action)
-- and of the 6.0 release candidate (sift.status without dirty_granules) are written column by column, and a row of another shape is refused with the hint to update. The older shapes
-- are declared here as functions of their own on the same symbols, so the installed SQL stays as it is.
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
\set VERBOSITY terse

CREATE TABLE ra_events (id int, grp int, amount int);
INSERT INTO ra_events SELECT i, i % 5, i FROM generate_series(1, 2000) i;
CREATE INDEX ra_events_col ON ra_events USING sift_col (id, grp, amount);
CREATE TABLE ra_plain (id int, grp int);
ANALYZE ra_events, ra_plain;

CREATE FUNCTION pg_temp.explain_why_51(query text, OUT arm text, OUT used bool, OUT slug text, OUT reason text, OUT scan_cost float8, OUT normal_cost float8)
	RETURNS SETOF record AS 'pg_sift', 'sift_agg_explain_why' LANGUAGE C STRICT VOLATILE;
CREATE FUNCTION pg_temp.refusal_slugs_51(OUT slug text, OUT class text, OUT reason text)
	RETURNS SETOF record AS 'pg_sift', 'sift_agg_refusal_slugs' LANGUAGE C STRICT VOLATILE;
CREATE FUNCTION pg_temp.explain_why_bad(query text, OUT arm text, OUT used bool, OUT slug text, OUT reason text, OUT scan_cost float8)
	RETURNS SETOF record AS 'pg_sift', 'sift_agg_explain_why' LANGUAGE C STRICT VOLATILE;
CREATE FUNCTION pg_temp.refusal_slugs_bad(OUT slug text, OUT class int4)
	RETURNS SETOF record AS 'pg_sift', 'sift_agg_refusal_slugs' LANGUAGE C STRICT VOLATILE;

-- explain_why: a used arm and a refused one; the costs stay float8 values (the action column of 6.0 was written into scan_cost)
SELECT o.arm, o.used, o.slug, o.reason IS NOT DISTINCT FROM n.reason AS same_reason, o.scan_cost IS NOT DISTINCT FROM n.scan_cost AS same_scan, o.normal_cost IS NOT DISTINCT FROM n.normal_cost AS same_normal
FROM pg_temp.explain_why_51('SELECT grp, sum(amount) FROM ra_events GROUP BY grp') o JOIN sift.explain_why('SELECT grp, sum(amount) FROM ra_events GROUP BY grp') n USING (arm)
ORDER BY 1;
SELECT o.arm, o.used, o.slug, o.reason IS NOT DISTINCT FROM n.reason AS same_reason, o.scan_cost IS NOT DISTINCT FROM n.scan_cost AS same_scan
FROM pg_temp.explain_why_51('SELECT grp, count(*) FROM ra_plain GROUP BY grp') o JOIN sift.explain_why('SELECT grp, count(*) FROM ra_plain GROUP BY grp') n USING (arm)
ORDER BY 1;

-- refusal_slugs: the three columns of 5.1, the same rows as the four of 6.0
SELECT count(*) > 0 AS rows, count(*) = (SELECT count(*) FROM sift.refusal_slugs()) AS same_count,
	   bool_and(o.reason = n.reason AND o.class = n.class) AS same_rows
FROM pg_temp.refusal_slugs_51() o JOIN sift.refusal_slugs() n USING (slug);
\set VERBOSITY default
SELECT * FROM pg_temp.refusal_slugs_bad();
SELECT * FROM pg_temp.explain_why_bad('SELECT grp, sum(amount) FROM ra_events GROUP BY grp');
\set VERBOSITY terse

-- status: the 44 columns of the release candidate (no dirty_granules, no stale_scopes), and what sift.health and sift.indexes read of them
SELECT format('CREATE FUNCTION pg_temp.status_rc(rel regclass DEFAULT NULL) RETURNS TABLE (%s) AS %L, %L LANGUAGE C STABLE',
			  string_agg(format('%I %s', a.name, a.type), ', ' ORDER BY a.n), 'pg_sift', 'sift_status')
FROM unnest((SELECT proargnames FROM pg_proc WHERE oid = 'sift.status(regclass)'::regprocedure)[2:45],
			(SELECT array_agg(format_type(t, NULL) ORDER BY o) FROM unnest((SELECT proallargtypes FROM pg_proc WHERE oid = 'sift.status(regclass)'::regprocedure)[2:45]) WITH ORDINALITY u(t, o)))
	 WITH ORDINALITY a(name, type, n) \gexec
SELECT cardinality(proallargtypes) - 1 AS rc_columns FROM pg_proc WHERE proname = 'status_rc';
SELECT relation, am, state, live_rows FROM pg_temp.status_rc('ra_events_col');
SELECT to_jsonb(r) - ARRAY['shm_hit_pct', 'shm_manifest_cached', 'shm_manifest_bytes']
	   = (SELECT to_jsonb(s) - ARRAY['dirty_granules', 'stale_scopes', 'struct_pending_blocks', 'shm_hit_pct', 'shm_manifest_cached', 'shm_manifest_bytes'] FROM sift.status('ra_events_col') s) AS same_columns
FROM pg_temp.status_rc('ra_events_col') r;
SELECT count(*) AS health_checks FROM sift_internal.health_over((SELECT jsonb_agg(to_jsonb(s) || jsonb_build_object('relation', s.relation::oid, 'table_name', s.table_name::oid))
																 FROM pg_temp.status_rc('ra_events_col') s), 'ra_events_col') WHERE severity = 'error';

DROP TABLE ra_events, ra_plain;
DROP EXTENSION pg_sift CASCADE;

-- The memory of an index build is bounded the way PostgreSQL bounds the memory of a sort or a GIN accumulator: it follows maintenance_work_mem (here the budget of a run is scaled down to 128 kB with
-- sift.test_col_segment_kb, so that tables of a few tens of thousands of rows fill many runs, as a table of hundreds of millions fills them at the default) and not the rows of the table.
-- sift.test_col_build_peak_kb is the most the contexts of the backend held above what they held when the build began (the plain index, a scope of 1 and of 3 entries a row; CREATE INDEX, REINDEX
-- and CREATE INDEX CONCURRENTLY). For each kind the peak stays within the working set (a few superblocks of rows, their dictionaries and the encoded segment) above 1.25 times maintenance_work_mem, and the
-- peak of the larger table exceeds that of the smaller by at most a few MB once the rows fill the budget (the two largest sizes; the concurrent scope of 3 entries a row is also built with 8 MB): nothing is kept for each row, entry or run in a context that outlives the run that made it.
-- The answers of the scope index built this way are the join's (the entries are the multiset of (address, scope key) of the heap and the pairs), and the index is verified.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET client_min_messages = warning;
SET maintenance_work_mem = '1MB';
SET sift.test_col_segment_kb = 128;
SET sift.test_limits = 'f2_granule_rows=1024';

CREATE TABLE peaks (kind text, mwm_kb int, nrows int, kb int);

-- events with a member in 1..nrows/20; every member is in per_member keys of 40, so a row has per_member entries
CREATE FUNCTION lab(nrows int, per_member int) RETURNS void LANGUAGE plpgsql AS
$$ BEGIN
	DROP TABLE IF EXISTS events, tenant_scope CASCADE;
	CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
	INSERT INTO tenant_scope SELECT m, 1 + (m * 31 + j * 13) % 40 FROM generate_series(1, nrows / 20) m, generate_series(0, per_member - 1) j;
	CREATE TABLE events (id bigint PRIMARY KEY, dim_a_id int, created_at timestamptz, kind int NOT NULL, value_num int NOT NULL, d2 date, region text, status text, name text,
						 amt numeric(12,2), flag boolean, doc jsonb) WITH (autovacuum_enabled = false);
	INSERT INTO events
		SELECT i, 1 + ((i::bigint * 7919) % (nrows / 20))::int, timestamptz '2026-01-01' + (i % 100000) * interval '1 minute', i % 7, i % 1000, date '2025-01-01' + i % 700,
			   'r' || i % 40, (ARRAY['new', 'paid', 'void', 'late'])[1 + i % 4], 'name-' || i % 5000, (i % 100000) / 100.0, i % 3 = 0,
			   jsonb_build_object('a', 'loc' || i % 30, 'b', i % 90, 'c', 'k' || i % 500)
		FROM generate_series(1, nrows) i;
	ANALYZE events;
	ANALYZE tenant_scope;
END $$;

-- every build is a statement of its own after its tables are committed, as the build of an application is: the steps are rows that \gexec runs in order. The builds on
-- the same rows and pairs share their tables (a plain index reads the tables of the scope of 3 entries); the last build is the CREATE INDEX of that scope on the most rows.
CREATE TABLE plan (n serial, kind text, mwm_kb int, nrows int, per_member int, scoped boolean, how text);
INSERT INTO plan (kind, mwm_kb, nrows, per_member, scoped, how)
SELECT * FROM (
	SELECT k.kind, 1024, r.n, k.per_member, k.scoped, k.how
	FROM (VALUES ('plain', 3, false, 'create'), ('scope 1 entry', 1, true, 'create'), ('scope 3 entries', 3, true, 'create'), ('reindex scope 3', 3, true, 'reindex'),
				 ('concurrently plain', 3, false, 'concurrently'), ('concurrently scope 3', 3, true, 'concurrently')) k(kind, per_member, scoped, how),
		 (VALUES (5000), (10000)) r(n)
	WHERE r.n = 10000 OR k.kind NOT IN ('scope 3 entries', 'concurrently scope 3')
	UNION ALL
	SELECT 'concurrently scope 3', 8192, r.n, 3, true, 'concurrently' FROM (VALUES (25000), (50000)) r(n)
	UNION ALL
	SELECT 'concurrently scope 3', 1024, 20000, 3, true, 'concurrently'
	UNION ALL
	SELECT 'scope 3 entries', 1024, 20000, 3, true, 'create') u(kind, mwm_kb, nrows, per_member, scoped, how)
ORDER BY kind = 'scope 3 entries' AND nrows = 20000, nrows, per_member, kind = 'scope 3 entries', mwm_kb DESC, kind;

CREATE FUNCTION steps(p plan, fresh boolean) RETURNS SETOF text LANGUAGE sql AS
$$ SELECT format('SET maintenance_work_mem = %s', p.mwm_kb)
   UNION ALL
   SELECT CASE WHEN p.mwm_kb = 1024 THEN 'SET sift.test_col_segment_kb = 128' ELSE 'RESET sift.test_col_segment_kb' END
   UNION ALL
   SELECT CASE WHEN fresh THEN format('SELECT lab(%s, %s)', p.nrows, p.per_member) ELSE 'DROP INDEX events_col' END
   UNION ALL
   SELECT format('CREATE INDEX %s events_col ON events USING sift_col (id, dim_a_id, created_at, kind, value_num, d2, region, status, name, amt, flag, doc) WITH (paths = %L%s)',
				 CASE WHEN p.how = 'concurrently' THEN 'CONCURRENTLY' ELSE '' END, 'doc->a text, doc->b int, doc->c text',
				 CASE WHEN p.scoped THEN ', scope = ' || quote_literal('tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id)') ELSE '' END ||
				 CASE WHEN p.mwm_kb = 8192 THEN ', key_cut = ''dim_a_id''' ELSE '' END)
   UNION ALL
   SELECT 'REINDEX INDEX events_col' WHERE p.how = 'reindex'
   UNION ALL
   SELECT format('INSERT INTO peaks VALUES (%L, %s, %s, current_setting(%L)::int)', p.kind, p.mwm_kb, p.nrows, 'sift.test_col_build_peak_kb') $$;

SELECT s FROM (SELECT p, (p.nrows, p.per_member) IS DISTINCT FROM lag((p.nrows, p.per_member)) OVER (ORDER BY p.n) AS fresh FROM plan p) x, LATERAL steps(x.p, x.fresh) s
ORDER BY (x.p).n \gexec

\set WORK_KB 40960
\set SLOPE_KB 8192
WITH r AS (SELECT kind, mwm_kb, kb, dense_rank() OVER (PARTITION BY kind, mwm_kb ORDER BY nrows DESC) AS larger FROM peaks)
SELECT kind, mwm_kb, bool_and(kb <= mwm_kb * 5 / 4 + :WORK_KB) AS within_budget_and_working_set,
	   max(kb) FILTER (WHERE larger = 1) - max(kb) FILTER (WHERE larger = 2) <= :SLOPE_KB AS flat_in_rows
FROM r GROUP BY kind, mwm_kb ORDER BY mwm_kb, kind;

-- what the last build wrote (CREATE INDEX of the scope of 3 entries a row) answers as the join does for every key (read by sift with sift.enable_agg on, by the heap with it off),
-- and the index is sound
CREATE FUNCTION keys_md5(agg boolean) RETURNS text LANGUAGE plpgsql AS
$$ BEGIN
	PERFORM set_config('sift.enable_agg', agg::text, true);
	RETURN (SELECT md5(string_agg(k || ':' || n || ':' || ids, ',' ORDER BY k)) FROM (SELECT s.tenant_id AS k, count(*) AS n, sum(e.id) AS ids
		FROM events e JOIN tenant_scope s ON s.dim_a_id = e.dim_a_id GROUP BY s.tenant_id) t);
END $$;
SELECT keys_md5(true) = keys_md5(false) AS keys_are_the_join, (SELECT rows FROM sift.col_index_info('events_col')) = (SELECT count(*) FROM events) AS rows_once;
SELECT sift.col_verify('events_col', true);

DROP FUNCTION keys_md5(boolean);
DROP FUNCTION steps(plan, boolean);
DROP FUNCTION lab(int, int);
DROP TABLE plan, peaks, events, tenant_scope;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

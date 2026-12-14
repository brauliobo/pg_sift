-- Of two journal indexes of a scope relation, a scope takes the one whose records are tagged by its scope key, else an untagged one over one tagged by another column: the scope of the region
-- gets a journal of its own (the first journal is the tenant scope's, tagged by tenant_id), so that a read of a region whose pairs did not change reads no changes. The rows are the join's.
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
-- the journals are Format 1 sift_col indexes made by hand (only the testing library builds one), the scope summaries Format 2.0

CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, region_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO tenant_scope SELECT d, 1 + (d + j * 3) % 8, 1 + (d + j) % 3 FROM generate_series(1, 64) d, generate_series(0, 1) j;
CREATE UNIQUE INDEX tenant_scope_by_region ON tenant_scope (dim_a_id, region_id);
SET sift.test_create_format1 = on;
CREATE INDEX tenant_scope_journal ON tenant_scope USING sift_col (dim_a_id, tenant_id, region_id) WITH (track_changes = 'ctid');
CREATE TABLE events (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, amount int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, 1 + (i * 7) % 64, timestamptz '2026-01-01' + i * interval '9 minutes', i % 10 FROM generate_series(1, 4000) i;
SET sift.test_create_format1 = off;
CREATE INDEX events_col ON events USING sift_col (id, dim_a_id, created_at, amount) WITH (scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id)');
-- a second journal, made after the first one is tagged by tenant_id
SET sift.test_create_format1 = on;
CREATE INDEX tenant_scope_region_journal ON tenant_scope USING sift_col (dim_a_id, region_id) WITH (track_changes = 'ctid');
SET sift.test_create_format1 = off;
CREATE TABLE events_region (LIKE events) WITH (autovacuum_enabled = false);
INSERT INTO events_region SELECT * FROM events;
CREATE INDEX events_region_col ON events_region USING sift_col (id, dim_a_id, created_at, amount) WITH (scope = 'region_id: dim_a_id -> tenant_scope(dim_a_id, region_id)');
VACUUM (FREEZE, ANALYZE) events, events_region;
VACUUM (ANALYZE) tenant_scope;

-- the journal each scope index took
CREATE VIEW journals AS
	SELECT d.objid::regclass AS scope_index, d.refobjid::regclass AS journal FROM pg_depend d
	WHERE d.refobjid IN ('tenant_scope_journal'::regclass, 'tenant_scope_region_journal'::regclass) AND d.objid IN ('events_col'::regclass, 'events_region_col'::regclass)
	ORDER BY d.objid::regclass::text;
SELECT * FROM journals;
SELECT count(*) AS journals_made FROM pg_class WHERE relname LIKE '%sift_journal';

-- one read of the keys of the scope column col over the events tbl: the rows against the heap (sift.enable_agg off) and the Summary Coverage of the node (d: with changes, c: current)
CREATE FUNCTION read_keys(tbl text, col text, keys int8[], OUT same boolean, OUT cube text) LANGUAGE plpgsql AS $$
DECLARE
	q text := format('SELECT count(*), sum(amount) FROM %I f JOIN tenant_scope s ON s.dim_a_id = f.dim_a_id WHERE s.%I = ANY (%L::int8[])', tbl, col, keys);
	p jsonb;
	a text;
	b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE 'SELECT row(t.*)::text FROM (' || q || ') t' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT row(t.*)::text FROM (' || q || ') t' INTO b;
	SET LOCAL sift.enable_agg = on;
	same := a = b;
	cube := CASE jsonb_path_query_first(p, '$.**."Summary Coverage"') #>> '{}' WHEN 'Corrected with changes' THEN 'd' WHEN 'Current' THEN 'c' ELSE '-' END;
END $$;
CREATE FUNCTION state_line(OUT same boolean, OUT tenant_cubes text, OUT region_cubes text) LANGUAGE sql AS $$
	SELECT bool_and(t.same AND r.same), string_agg(t.cube, '' ORDER BY k), string_agg(CASE WHEN k <= 3 THEN r.cube ELSE '' END, '' ORDER BY k)
	FROM generate_series(1, 8) k, LATERAL read_keys('events', 'tenant_id', ARRAY[k]::int8[]) t, LATERAL read_keys('events_region', 'region_id', ARRAY[least(k, 3)]::int8[]) r
$$;
SELECT * FROM state_line();

-- a pair moves from tenant 1 to tenant 2 in its region: the tenant reads of 1 and 2 read the changes, while the region membership is unchanged (exact pair checkpoint proves no region moved)
UPDATE tenant_scope SET tenant_id = 2 WHERE dim_a_id = 8 AND tenant_id = 1;
SELECT region_id FROM tenant_scope WHERE dim_a_id = 8 AND tenant_id = 2;
SELECT * FROM state_line();
-- a pair moves to another region
UPDATE tenant_scope SET region_id = 3 WHERE dim_a_id = 9 AND region_id = 2;
SELECT * FROM state_line();

-- a rebuild takes the same journals, now each tagged by its scope key
REINDEX INDEX events_region_col;
REINDEX INDEX events_col;
SELECT * FROM journals;
SELECT count(*) AS journals_made FROM pg_class WHERE relname LIKE '%sift_journal';
SELECT * FROM state_line();
SELECT sift.col_verify('events_col', true), sift.col_verify('events_region_col', true);

DROP VIEW journals;
DROP FUNCTION state_line(), read_keys(text, text, int8[]);
DROP TABLE events, events_region, tenant_scope;

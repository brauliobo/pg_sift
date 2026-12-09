-- Derived projections of a sift_table against DDL and transactions: a metadata-only ALTER TABLE (ADD, DROP or ALTER COLUMN TYPE) changes the base layout, so the answers stay the table's;
-- CREATE INDEX and DROP INDEX USING sift_proj follow ROLLBACK, ROLLBACK TO SAVEPOINT and PREPARE TRANSACTION. Every check prints t.
-- requires: build col
DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE t (a int, b int, c text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO t SELECT i, (i * 7919) % 1000, 'c' || i FROM generate_series(1, 5000) i;
VACUUM t;
CREATE INDEX by_b ON t USING sift_proj (b) WITH (include = 'all');

CREATE FUNCTION same_rows(a text, b text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE x text; y text;
BEGIN
	EXECUTE format('SELECT string_agg(r::text, '';'' ORDER BY r::text) FROM (%s) r', a) INTO x;
	EXECUTE format('SELECT string_agg(r::text, '';'' ORDER BY r::text) FROM (%s) r', b) INTO y;
	RETURN x = y;
END $$;
CREATE FUNCTION uses_projection(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l LIKE '%Sift Projection Scan%' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
CREATE FUNCTION projections() RETURNS TABLE (name text, state text) LANGUAGE sql AS
$$ SELECT s.relation::text, s.state FROM sift.status() s JOIN pg_index i ON i.indexrelid = s.relation WHERE i.indrelid = 't'::regclass AND s.am IN ('sift_proj', 'sift_preagg') ORDER BY 1 $$;

SELECT * FROM projections();
SELECT uses_projection('SELECT * FROM t ORDER BY b LIMIT 5') AS served;

-- ADD COLUMN: the answers stay the table's; maintain refreshes the derived index
ALTER TABLE t ADD COLUMN d int DEFAULT 42;
INSERT INTO t SELECT 5000 + i, i % 1000, 'n' || i, i FROM generate_series(1, 200) i;
SELECT same_rows('SELECT * FROM t ORDER BY b, a LIMIT 50', 'SELECT * FROM t ORDER BY b + 0, a LIMIT 50') AS add_column_same;
VACUUM t;
SELECT count(*) >= 0 AS maintained FROM sift.maintain('by_b');
SELECT same_rows('SELECT * FROM t ORDER BY b, a LIMIT 50', 'SELECT * FROM t ORDER BY b + 0, a LIMIT 50') AS add_column_vacuumed_same;
SELECT * FROM projections();
SELECT uses_projection('SELECT * FROM t ORDER BY b LIMIT 5') AS served_again;

-- DROP COLUMN of a column in the middle of the layout
ALTER TABLE t DROP COLUMN a;
INSERT INTO t SELECT i % 1000, 'm' || i, i FROM generate_series(1, 200) i;
SELECT same_rows('SELECT * FROM t ORDER BY b, c LIMIT 50', 'SELECT * FROM t ORDER BY b + 0, c LIMIT 50') AS drop_column_same;
VACUUM t;
SELECT count(*) >= 0 AS maintained FROM sift.maintain('by_b');
SELECT same_rows('SELECT * FROM t ORDER BY b, c LIMIT 50', 'SELECT * FROM t ORDER BY b + 0, c LIMIT 50') AS drop_column_vacuumed_same;
SELECT * FROM projections();
SELECT uses_projection('SELECT * FROM t ORDER BY b LIMIT 5') AS served_after_drop;

-- ALTER COLUMN TYPE
ALTER TABLE t ALTER COLUMN d TYPE bigint;
VACUUM t;
SELECT count(*) >= 0 AS maintained FROM sift.maintain('by_b');
SELECT same_rows('SELECT * FROM t ORDER BY b, c LIMIT 50', 'SELECT * FROM t ORDER BY b + 0, c LIMIT 50') AS alter_type_same;
SELECT * FROM projections();
SELECT uses_projection('SELECT * FROM t ORDER BY b LIMIT 5') AS served_after_type;

-- a rolled-back create leaves no projection
BEGIN;
CREATE INDEX p_rb ON t USING sift_proj (c);
ROLLBACK;
VACUUM t;
SELECT * FROM projections();
BEGIN;
SAVEPOINT sp;
CREATE INDEX p_sp ON t USING sift_proj (d);
ROLLBACK TO sp;
COMMIT;
VACUUM t;
SELECT * FROM projections();

-- a rolled-back drop leaves the projection whole and serving
BEGIN;
DROP INDEX by_b;
ROLLBACK;
SELECT * FROM projections();
SELECT uses_projection('SELECT * FROM t ORDER BY b LIMIT 5') AS served_after_rolled_back_drop;
BEGIN;
SAVEPOINT sp;
DROP INDEX by_b;
ROLLBACK TO sp;
COMMIT;
SELECT * FROM projections();
SELECT uses_projection('SELECT * FROM t ORDER BY b LIMIT 5') AS served_after_rolled_back_savepoint;

-- a drop that commits takes the projection with it at once, inside a transaction block too
BEGIN;
DROP INDEX by_b;
COMMIT;
SELECT * FROM projections();

-- a transaction that dropped a projection is prepared like any other, and ROLLBACK PREPARED leaves the projection whole
CREATE INDEX by_c ON t USING sift_proj (c) WITH (include = 'all');
BEGIN;
DROP INDEX by_c;
PREPARE TRANSACTION 'p98_proj';
ROLLBACK;
SELECT format('ROLLBACK PREPARED %L', gid) FROM pg_prepared_xacts WHERE gid = 'p98_proj' \gexec
SELECT * FROM projections();
DROP INDEX by_c;

-- Derived preagg on an old-schema base part after ADD COLUMN + DELETE
CREATE TABLE t_agg (g int, v int, pad text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO t_agg SELECT i % 16, i * 3, 'p' || i FROM generate_series(1, 2000) i;
VACUUM t_agg;
CREATE INDEX by_g ON t_agg USING sift_preagg (g) INCLUDE (v) WITH (measures = 'count(*), sum(v)', granularity = 'granule');
ALTER TABLE t_agg ADD COLUMN d int DEFAULT 42;
SELECT count(*) >= 0 AS agg_maintained FROM sift.maintain('by_g');
DO $$
DECLARE l text; hit bool := false;
BEGIN
	FOR l IN EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT g, count(*), sum(v) FROM t_agg GROUP BY g LOOP
		IF l LIKE '%Derived Index: by_g%' THEN hit := true; END IF;
	END LOOP;
	IF NOT hit THEN RAISE EXCEPTION 'expected Derived Index: by_g'; END IF;
END $$;
DELETE FROM t_agg WHERE v <= 300;
SELECT same_rows('SELECT g, count(*), sum(v) FROM t_agg GROUP BY g', 'SELECT g, count(*), sum(v + 0) FROM t_agg GROUP BY g') AS agg_overlay_add_col_same;
DROP TABLE t_agg;

DROP TABLE t;
DROP FUNCTION same_rows(text, text), uses_projection(text), projections();

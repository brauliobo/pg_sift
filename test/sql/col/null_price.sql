-- A test of IS [NOT] NULL on a column of a sift_col index is a bit test of each row, priced as a comparison. Priced as a pattern (18 times a comparison), a scan of a
-- table of 200,000 rows cost as much as the bitmap scan of a b-tree that reads every tenth heap page, and the b-tree won: 14 ms against the 0.6 ms of the column scan.
CREATE EXTENSION pg_sift;
SET default_statistics_target = 10000;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE nullp (id int, parent_id int NOT NULL, kind int NOT NULL, deleted_at timestamptz, body text DEFAULT repeat('x', 40)) WITH (autovacuum_enabled = false);
INSERT INTO nullp SELECT i, 1 + ((((i * 7919) % 200000)::float8 / 200000) ^ 2 * 99)::int, i % 10,
	CASE WHEN i % 500 = 0 OR ((((i * 7919) % 200000)::float8 / 200000) ^ 2 * 99)::int = 6 AND i % 4 = 0 THEN now() END FROM generate_series(1, 200000) i;
CREATE INDEX nullp_parent ON nullp (parent_id, kind);
SET client_min_messages = warning;
CREATE INDEX nullp_col ON nullp USING sift_col (parent_id, deleted_at, kind) WITH (rollup_columns = 'off', key_cut = 'off');
RESET client_min_messages;
ALTER TABLE nullp ALTER COLUMN parent_id SET STATISTICS 1000;
ANALYZE nullp;

CREATE FUNCTION nullp_plan_index(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		r := r || l;
	END LOOP;
	RETURN CASE WHEN r LIKE '%nullp_col%' THEN 'nullp_col' WHEN r LIKE '%nullp_parent%' THEN 'nullp_parent' ELSE r END;
END $$;

-- The compound b-tree answers the selective parent and kind probe. The column scan narrows the rare non-null rows.
SELECT q, nullp_plan_index(q) = expected AS expected_index
FROM (VALUES
	('SELECT id, kind, body FROM nullp WHERE parent_id = 7 AND deleted_at IS NOT NULL', 'nullp_col'),
	('SELECT id, kind, body FROM nullp WHERE parent_id = 7 AND deleted_at IS NULL AND kind = 3', 'nullp_parent'),
	('SELECT id, body FROM nullp WHERE deleted_at IS NOT NULL AND kind = 3', 'nullp_col')
) v(q, expected);

DROP FUNCTION nullp_plan_index(text);
DROP TABLE nullp;
DROP EXTENSION pg_sift CASCADE;

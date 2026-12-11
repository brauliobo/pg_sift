# requires: col
setup
{
	CREATE TABLE iso_lazy_leaf (id int, bump int, body text) WITH (fillfactor = 50);
	ALTER TABLE iso_lazy_leaf ALTER body SET STORAGE EXTERNAL;
	CREATE INDEX iso_lazy_bump ON iso_lazy_leaf (bump);
	CREATE TABLE iso_lazy_stock (LIKE iso_lazy_leaf INCLUDING STORAGE);
	INSERT INTO iso_lazy_leaf SELECT i, 0, repeat(md5(i::text), 100) FROM generate_series(1, 256) i;
	INSERT INTO iso_lazy_stock SELECT * FROM iso_lazy_leaf;
	CREATE INDEX iso_lazy_idx ON iso_lazy_leaf USING sift_col (id, body) WITH (key_order = 'id', track_changes = 'ctid');

	CREATE FUNCTION iso_lazy_parity(OUT rows bigint, OUT bumps bigint, OUT same bool)
	LANGUAGE plpgsql AS $$
	DECLARE
		plan json;
	BEGIN
		PERFORM set_config('enable_seqscan', 'off', true);
		PERFORM set_config('enable_indexscan', 'off', true);
		PERFORM set_config('enable_indexonlyscan', 'off', true);
		EXECUTE 'EXPLAIN (FORMAT JSON) SELECT id, bump, body FROM iso_lazy_leaf WHERE id >= 1' INTO plan;
		IF plan::text NOT LIKE '%"Index Name": "iso_lazy_idx"%' THEN
			RAISE EXCEPTION 'expected sift bitmap index scan: %', plan;
		END IF;
		WITH actual AS MATERIALIZED (SELECT id, bump, body FROM iso_lazy_leaf WHERE id >= 1),
			 expected AS MATERIALIZED (SELECT id, bump, body FROM iso_lazy_stock WHERE id >= 1)
		SELECT count(*), sum(bump), NOT EXISTS (
			(SELECT * FROM actual EXCEPT ALL SELECT * FROM expected)
			UNION ALL
			(SELECT * FROM expected EXCEPT ALL SELECT * FROM actual)
		) INTO rows, bumps, same
		FROM actual;
	END $$;
}

teardown
{
	DROP FUNCTION iso_lazy_parity();
	DROP TABLE iso_lazy_leaf, iso_lazy_stock;
}

session reader
step begin_read { BEGIN ISOLATION LEVEL REPEATABLE READ; }
step before_write { SELECT concat_ws(':', rows, lpad(bumps::text, 3, '0'), same::int) AS snap_rows FROM iso_lazy_parity(); }
step after_write { SELECT concat_ws(':', rows, lpad(bumps::text, 3, '0'), same::int) AS snap_rows FROM iso_lazy_parity(); }
step end_read { COMMIT; }
step after_snapshot { SELECT concat_ws(':', rows, lpad(bumps::text, 3, '0'), same::int) AS snap_rows FROM iso_lazy_parity(); }

session writer
step begin_write { BEGIN; }
step write { UPDATE iso_lazy_leaf SET bump = 1 WHERE id <= 64;
	UPDATE iso_lazy_stock SET bump = 1 WHERE id <= 64;
	INSERT INTO iso_lazy_leaf SELECT id + 256, bump, body FROM iso_lazy_stock WHERE id <= 64;
	INSERT INTO iso_lazy_stock SELECT id + 256, bump, body FROM iso_lazy_stock WHERE id <= 64;
	DELETE FROM iso_lazy_leaf WHERE id >= 241 AND id <= 256;
	DELETE FROM iso_lazy_stock WHERE id >= 241 AND id <= 256; }
step commit_write { COMMIT; }

permutation begin_read before_write begin_write write commit_write after_write end_read begin_read after_snapshot end_read

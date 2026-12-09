# requires: col
setup
{
	SET sift.async_maintenance = off;
	CREATE TABLE orders (id int, kind int, amount int) WITH (autovacuum_enabled = off);
	CREATE INDEX orders_col ON orders USING sift_col (id, kind, amount) WITH (key_order = 'id', preagg = 'off');
}

teardown
{
	DROP FUNCTION orders_snapshot(bool);
	DROP TABLE orders;
}

session reader
setup
{
	SET max_parallel_workers_per_gather = 0;
	SET jit = off;
}
step rr { BEGIN ISOLATION LEVEL REPEATABLE READ; }
step serial { BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY; }
step clean_snapshot { SELECT * FROM orders_snapshot(true); }
step serial_snapshot { SELECT * FROM orders_snapshot(false); }
step snapshot { SELECT * FROM orders_snapshot(); }
step reader_commit { COMMIT; }

session horizon
setup { BEGIN; DO $$ BEGIN PERFORM pg_current_xact_id(); END $$; }
step release_horizon { ROLLBACK; }

session writer
setup
{
	SET sift.async_maintenance = off;
	BEGIN;
	INSERT INTO orders SELECT i, i % 5, 10 FROM generate_series(1, 4096) i;
	COMMIT;
	SELECT sift.promote('orders_col');
	BEGIN;
	INSERT INTO orders SELECT i, i % 5, 10 FROM generate_series(4097, 8192) i;
	COMMIT;
	SELECT sift.promote('orders_col');
	BEGIN;
	INSERT INTO orders SELECT i, i % 5, 10 FROM generate_series(8193, 12288) i;
	COMMIT;
	SELECT sift.promote('orders_col');
	BEGIN;
	INSERT INTO orders SELECT i, i % 5, 10 FROM generate_series(12289, 16384) i;
	COMMIT;
	SELECT sift.promote('orders_col');
	ANALYZE orders;
	CREATE INDEX orders_pa ON orders USING sift_preagg (kind) INCLUDE (amount) WITH (refresh = 'async');

	CREATE FUNCTION orders_snapshot(expect_stored bool DEFAULT NULL, OUT rows bigint, OUT amount bigint, OUT parity boolean)
	LANGUAGE plpgsql SET sift.enable_agg = on SET sift.enable_scan = on SET sift.agg_force = on AS $$
	DECLARE
		q constant text := 'SELECT kind, count(*) AS n, sum(amount) AS total FROM orders GROUP BY kind';
		statement text := format('SELECT jsonb_agg(g ORDER BY kind), sum(n), sum(total) FROM (%s) g', q);
		plan jsonb;
		actual jsonb;
		oracle jsonb;
	BEGIN
		IF expect_stored IS NOT NULL THEN
			EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON) ' || statement INTO plan;
			IF jsonb_path_exists(plan, '$.**."Derived Index" ? (@ == "orders_pa")') <> expect_stored THEN
				RAISE EXCEPTION 'unexpected orders_pa usage at isolation level %', current_setting('transaction_isolation');
			END IF;
		END IF;
		EXECUTE statement INTO actual, rows, amount;
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_scan = off;
		EXECUTE format('SELECT jsonb_agg(g ORDER BY kind) FROM (%s) g', q) INTO oracle;
		parity := actual IS NOT DISTINCT FROM oracle;
	END $$;
}
step write {
	BEGIN;
	INSERT INTO orders VALUES (16385, 0, 35), (16386, 1, 45), (16387, 2, 55);
	UPDATE orders SET amount = amount + 1000 WHERE id = 1;
	DELETE FROM orders WHERE id IN (2, 3);
}
step writer_commit { COMMIT; }

session maintenance
setup { SET sift.async_maintenance = off; SET client_min_messages = warning; }
step compact { DO $$ BEGIN PERFORM sift.merge('orders_col', true); END $$; }
step l2 { SELECT EXISTS (SELECT FROM sift.parts('orders_col') WHERE level = 2) AS compacted; }
step refresh { DO $$ BEGIN PERFORM sift.maintain('orders_pa'); END $$; }
step next_base { CREATE INDEX orders_next ON orders USING sift_col (id, kind, amount) WITH (key_order = 'id', preagg = 'off'); }
step drop_base { DROP INDEX orders_col; }
step drop_last_base { DROP INDEX orders_next; }
step check { SELECT count(*) = 0 AS ok FROM sift.check('orders_pa'); }

permutation rr clean_snapshot write compact snapshot writer_commit l2 refresh snapshot reader_commit release_horizon snapshot check
permutation serial serial_snapshot next_base write snapshot writer_commit refresh snapshot reader_commit release_horizon drop_base drop_last_base refresh snapshot check

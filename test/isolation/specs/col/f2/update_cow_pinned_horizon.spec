# requires: col

setup
{
	CREATE TABLE cow_unrelated (id int);
	INSERT INTO cow_unrelated VALUES (1);
	CREATE TABLE cow_rows (id int PRIMARY KEY, v int NOT NULL, a int[] NOT NULL, payload text NOT NULL)
	WITH (fillfactor = 50, autovacuum_enabled = false);
	INSERT INTO cow_rows SELECT i, i % 100, ARRAY[i, i + 1], repeat('a', 32) FROM generate_series(1, 20000) i;
	CREATE INDEX cow_idx ON cow_rows USING sift_col (id, v, a, payload) WITH (key_order = 'id', track_changes = 'id', paths = 'a[] int4');
	CREATE PROCEDURE cow_churn() LANGUAGE plpgsql AS $$
	BEGIN
		FOR i IN 1..2000 LOOP
			UPDATE cow_rows SET payload = repeat('b', 432) WHERE id = i;
			COMMIT;
		END LOOP;
		FOR i IN 2001..3000 LOOP
			UPDATE cow_rows SET a = ARRAY[0, id] WHERE id = i;
			COMMIT;
		END LOOP;
		FOR i IN 3001..3500 LOOP
			DELETE FROM cow_rows WHERE id = i;
			COMMIT;
		END LOOP;
	END $$;
}

teardown
{
	DROP PROCEDURE cow_churn();
	DROP TABLE cow_rows, cow_unrelated;
}

session s_unrelated
step u_begin {
	BEGIN ISOLATION LEVEL REPEATABLE READ;
	SELECT id FROM cow_unrelated;
}
step u_commit { COMMIT; }

session s_reader
setup { SET sift.agg_force = on; SET max_parallel_workers_per_gather = 0; }
step r_begin {
	BEGIN ISOLATION LEVEL REPEATABLE READ;
	EXPLAIN (COSTS OFF) SELECT count(*), sum(v), length(max(payload)) AS max_length FROM cow_rows;
	SELECT count(*), sum(v), length(max(payload)) AS max_length FROM cow_rows;
}
step r_read { SELECT count(*), sum(v), length(max(payload)) AS max_length FROM cow_rows; }
step r_commit { COMMIT; }

session s_writer
setup { SET sift.async_maintenance = off; SET max_parallel_maintenance_workers = 0; SET max_parallel_workers_per_gather = 0; }
step w_freeze { VACUUM (FREEZE, ANALYZE) cow_rows; }
step w_baseline {
	CREATE TEMP TABLE cow_before AS SELECT relation_blocks FROM sift.space('cow_idx');
}
step w_churn { CALL cow_churn(); }
step w_check {
	SELECT a.relation_blocks <= b.relation_blocks * 2.5 + 256 AS growth_bounded,
	       st.util_pct >= 40.0 AS utilization_ok,
	       st.struct_pending_blocks <= 32 AS structural_bounded,
	       (SELECT count(*) FROM sift.check('cow_idx', true)) AS check_errors
	FROM sift.space('cow_idx') a CROSS JOIN cow_before b CROSS JOIN sift.status('cow_idx') st;

	SET enable_seqscan = off;
	SET enable_indexscan = off;
	SET enable_indexonlyscan = off;
	EXPLAIN (COSTS OFF) SELECT * FROM cow_rows WHERE v >= 0;
	CREATE TEMP TABLE cow_sift AS SELECT * FROM cow_rows WHERE v >= 0;
	SET enable_seqscan = on;
	SET enable_bitmapscan = off;
	CREATE TEMP TABLE cow_heap AS SELECT * FROM cow_rows WHERE v >= 0;
	SELECT count(*) AS row_diff
	FROM ((TABLE cow_sift EXCEPT ALL TABLE cow_heap)
	      UNION ALL
	      (TABLE cow_heap EXCEPT ALL TABLE cow_sift)) d;
}
step w_vacuum { VACUUM cow_rows; }
step w_reclaimed { SELECT pending_blocks = 0 AS drained, struct_pending_blocks FROM sift.space('cow_idx') CROSS JOIN sift.status('cow_idx'); }

permutation w_freeze w_baseline u_begin r_begin w_churn w_check r_read r_commit u_commit w_vacuum w_reclaimed

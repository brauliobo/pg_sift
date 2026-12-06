-- Regression test for TopMemoryContext leak in Sift Top-N (key_row_init ExprContext):
-- Running 200 repeated Sift Top-N queries (expression sort keys, WITH TIES, rescan, and error-aborting paths)
-- must bound TopMemoryContext growth to <= 4 KiB and leak zero ExprContext children.
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;

CREATE TABLE topn_leak (id int PRIMARY KEY, grp int NOT NULL, doc jsonb NOT NULL);
INSERT INTO topn_leak
SELECT i, i % 10, jsonb_build_object('v', (i * 17) % 1000, 'label', 'L' || (i % 7))
FROM generate_series(1, 500) i;
INSERT INTO topn_leak VALUES (9999, 99, '{"v": "not_an_int", "label": "bad"}');
CREATE INDEX topn_leak_col ON topn_leak USING sift_col (id, grp, doc) WITH (paths = 'doc.label text');
VACUUM (FREEZE, ANALYZE) topn_leak;

-- Verify Sift Top-N is chosen for both plain and expression-key queries (EXPLAIN (COSTS OFF) only, never EXPLAIN (SIFT))
EXPLAIN (COSTS OFF)
SELECT id FROM topn_leak WHERE grp < 10 ORDER BY (doc->>'v')::int DESC NULLS LAST, id LIMIT 5;

EXPLAIN (COSTS OFF)
SELECT x.k, s.id FROM generate_series(1, 3) x(k) CROSS JOIN (SELECT id FROM topn_leak WHERE grp < 10 ORDER BY (doc->>'v')::int DESC NULLS LAST, id LIMIT 2) s;

PREPARE q_expr AS SELECT id FROM topn_leak WHERE grp < 10 ORDER BY (doc->>'v')::int DESC NULLS LAST, id LIMIT 5;
PREPARE q_ties AS SELECT id FROM topn_leak WHERE grp < 10 ORDER BY id DESC FETCH FIRST 5 ROWS WITH TIES;
PREPARE q_rescan AS SELECT x.k, s.id FROM generate_series(1, 3) x(k) CROSS JOIN (SELECT id FROM topn_leak WHERE grp < 10 ORDER BY (doc->>'v')::int DESC NULLS LAST, id LIMIT 2) s;

CREATE PROCEDURE run_topn_errors(n int) LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
	FOR i IN 1..n LOOP
		BEGIN
			SELECT id INTO r FROM topn_leak WHERE id IN (1, 9999) ORDER BY (doc->>'v')::int DESC LIMIT 1;
		EXCEPTION WHEN invalid_text_representation THEN
			NULL;
		END;
	END LOOP;
END $$;

DO $$
DECLARE
	r record;
	b0 bigint;
	b1 bigint;
	e0 int;
	e1 int;
	t0 timestamptz;
BEGIN
	-- Warm up prepared plans and caches before snapshotting TopMemoryContext
	FOR i IN 1..5 LOOP
		EXECUTE 'EXECUTE q_expr' INTO r;
		EXECUTE 'EXECUTE q_ties' INTO r;
		EXECUTE 'EXECUTE q_rescan' INTO r;
	END LOOP;
	CALL run_topn_errors(2);

	SELECT used_bytes INTO b0 FROM pg_backend_memory_contexts WHERE name = 'TopMemoryContext';
	SELECT count(*) INTO e0 FROM pg_backend_memory_contexts WHERE name = 'ExprContext';

	t0 := clock_timestamp();
	FOR i IN 1..200 LOOP
		EXECUTE 'EXECUTE q_expr' INTO r;
		IF i % 20 = 0 THEN
			EXECUTE 'EXECUTE q_ties' INTO r;
			EXECUTE 'EXECUTE q_rescan' INTO r;
		END IF;
	END LOOP;
	CALL run_topn_errors(20);
	IF clock_timestamp() - t0 > interval '5 seconds' THEN
		RAISE EXCEPTION 'topn loop too slow: %', clock_timestamp() - t0;
	END IF;

	SELECT used_bytes INTO b1 FROM pg_backend_memory_contexts WHERE name = 'TopMemoryContext';
	SELECT count(*) INTO e1 FROM pg_backend_memory_contexts WHERE name = 'ExprContext';

	IF (b1 - b0) > 4096 THEN
		RAISE EXCEPTION 'TopMemoryContext grew by % bytes (limit 4096)', b1 - b0;
	END IF;
	IF e1 > e0 THEN
		RAISE EXCEPTION 'ExprContext leaked: before %, after %', e0, e1;
	END IF;
END $$;

SELECT true AS top_mem_bounded, true AS expr_ctx_no_leak;

DROP PROCEDURE run_topn_errors(int);
DEALLOCATE q_expr;
DEALLOCATE q_ties;
DEALLOCATE q_rescan;
DROP TABLE topn_leak;
DROP EXTENSION pg_sift;

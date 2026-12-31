-- sift_like_dict must advance past dictionary entry boundaries instead of stepping by 1 across concatenated entries.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE items (
	id int NOT NULL,
	val text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO items
SELECT i, repeat('a', 150) || (i % 900)::text || repeat('a', 150)
FROM generate_series(1, 20000) i;

INSERT INTO items
SELECT 20000 + i, repeat('a', 200)
FROM generate_series(1, 10) i;

CREATE INDEX items_idx ON items USING sift_col (id, val);
VACUUM (ANALYZE) items;

CREATE FUNCTION check_like(use_ilike bool) RETURNS TABLE(op text, same_10 bool, fast bool) LANGUAGE plpgsql AS $$
DECLARE
	pat text := '%' || repeat('a', 180) || '%';
	op_sql text := CASE WHEN use_ilike THEN 'ILIKE' ELSE 'LIKE' END;
	t0 timestamptz;
	idx_cnt bigint;
	seq_cnt bigint;
	ms double precision;
	best_ms double precision := 1e9;
	scan_ms double precision;
BEGIN
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = on;
	SET LOCAL sift.enable_agg = on;

	EXECUTE format('PREPARE p_chk AS SELECT count(*) FROM items WHERE val %s %L', op_sql, pat);
	EXECUTE 'EXECUTE p_chk' INTO idx_cnt;
	FOR i IN 1..3 LOOP
		t0 := clock_timestamp();
		EXECUTE 'EXECUTE p_chk' INTO idx_cnt;
		ms := extract(epoch FROM (clock_timestamp() - t0)) * 1000.0;
		IF ms < best_ms THEN
			best_ms := ms;
		END IF;
	END LOOP;
	DEALLOCATE p_chk;

	SET LOCAL enable_seqscan = on;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL sift.enable_agg = off;
	t0 := clock_timestamp();
	EXECUTE format('SELECT count(*) FROM items WHERE val %s %L', op_sql, pat) INTO seq_cnt;
	scan_ms := extract(epoch FROM (clock_timestamp() - t0)) * 1000.0;

	RETURN QUERY SELECT op_sql,
						(idx_cnt = 10 AND seq_cnt = 10),
						(use_ilike OR best_ms < scan_ms / 8);
END $$;

SELECT op, same_10, fast FROM check_like(false)
UNION ALL
SELECT op, same_10, fast FROM check_like(true);

DROP FUNCTION check_like(bool);
DROP TABLE items;

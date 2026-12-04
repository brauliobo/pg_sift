-- A GROUP BY on a generic key of wide values (bytea) at a small work_mem: the values of a batch are taken a slice at a time, so the groups spill between slices and the memory of
-- the statement stays within its budget (the test library fails a statement over it); the groups are those of the normal plan.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET hash_mem_multiplier = 1;
SET sift.agg_force = on;

CREATE TABLE wide_keys (id int, k bytea, v int) WITH (autovacuum_enabled = false);
INSERT INTO wide_keys SELECT i, decode(repeat(lpad(to_hex(i % 2500), 8, '0'), 1000), 'hex'), i % 7 FROM generate_series(1, 3000) i;
CREATE INDEX wide_keys_col ON wide_keys USING sift_col (id, k, v);
VACUUM (FREEZE, ANALYZE) wide_keys;

CREATE FUNCTION wide_case(wm text) RETURNS TABLE (spilled boolean, groups bigint, differ bigint) LANGUAGE plpgsql AS $$
DECLARE l text; sp boolean := false; q text := 'SELECT md5(k) AS k, count(*) AS n, sum(v) AS s FROM wide_keys GROUP BY k';
BEGIN
	PERFORM set_config('work_mem', wm, true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		sp := sp OR l ~ 'I/O and Memory: .* [1-9][0-9]* spills?';
	END LOOP;
	DROP TABLE IF EXISTS got;
	DROP TABLE IF EXISTS want;
	EXECUTE 'CREATE TEMP TABLE got AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE want AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	RETURN QUERY SELECT sp, (SELECT count(*) FROM got),
		(SELECT count(*) FROM ((TABLE got EXCEPT ALL TABLE want) UNION ALL (TABLE want EXCEPT ALL TABLE got)) d);
END $$;

SELECT * FROM wide_case('128kB');
SELECT * FROM wide_case('256kB');
DROP FUNCTION wide_case(text);
DROP TABLE wide_keys;

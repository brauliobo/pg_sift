-- COUNT(DISTINCT) beside other aggregates on the Vulkan path against the CPU: the scan sends its chunks in several batches, and the count of distinct values of each group is folded
-- once, whatever the batches of the job that folds the other aggregates. The test prints what the CPU gives and whether the device agrees, so the output is the same on a build
-- without the backend, on one without a device, and on one with a device.
SET client_min_messages = error;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE vd (k int, a bigint, b bigint) USING sift_table WITH (autovacuum_enabled = false);
-- a million rows: the chunks of the scan pass the stage of the GPU worker, so the jobs of the scan run in several batches
INSERT INTO vd SELECT i % 4, (i::bigint * 2654435761) % 100000007, (i::bigint * 40503) % 9973 FROM generate_series(1, 1000000) i;
VACUUM (FREEZE, ANALYZE) vd;

CREATE FUNCTION outcome(q text, gpu text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.gpu', gpu, true);
	PERFORM set_config('sift.gpu_min_rows', '1', true);
	EXECUTE q INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN 'error ' || SQLSTATE;
END $$;

CREATE FUNCTION cpu(q text) RETURNS text LANGUAGE sql AS $$ SELECT outcome(q, 'off') $$;
CREATE FUNCTION device(q text) RETURNS bool LANGUAGE sql AS $$ SELECT outcome(q, 'on') = outcome(q, 'off') $$;

CREATE TABLE vq (n int, q text);
INSERT INTO vq VALUES
	(1, 'SELECT count(DISTINCT b) || '' '' || sum(a) || '' '' || count(*) FROM vd'),
	(2, 'SELECT string_agg(c, '','' ORDER BY k) FROM (SELECT k, count(DISTINCT b) || ''/'' || sum(a) AS c FROM vd GROUP BY k) g'),
	(3, 'SELECT string_agg(c, '','' ORDER BY k) FROM (SELECT k, count(DISTINCT b) || ''/'' || count(*) AS c FROM vd WHERE a % 3 = 0 GROUP BY k) g'),
	(4, 'SELECT count(DISTINCT b) FROM vd');
SELECT n, cpu(q) AS cpu, device(q) AS same FROM vq ORDER BY n;

DROP FUNCTION device(text), cpu(text), outcome(text, text);
DROP TABLE vd, vq;

-- One statement probes the unique index for each input row without accumulating executor memory.
CREATE EXTENSION pg_sift_test;
CREATE TABLE codes (code text);
CREATE UNIQUE INDEX codes_idx ON codes USING sift (code);
INSERT INTO codes SELECT 'code' || i FROM generate_series(0, 99) i;
SELECT sift._test_guard(27, arg => 'codes_idx'::regclass::oid::int4) AS state_dropped_once;

CREATE TABLE seen (n int, bytes numeric);
CREATE FUNCTION look(n int) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO seen SELECT n, sum(used_bytes) FROM pg_backend_memory_contexts WHERE name = 'ExecutorState';
    RETURN 'code1';
END $$;
SELECT look(0) IS NOT NULL;
SELECT current_setting('server_version_num')::int >= 180000 AS pg18 \gset
SET sift.enable_scan = off;
SET enable_seqscan = off;
INSERT INTO codes
SELECT probe FROM (
    SELECT CASE WHEN i IN (1000, 2000, 4000) THEN look(i) ELSE 'code' || i % 100 END AS probe
    FROM generate_series(1, 4000) i
) probes
\if :pg18
ON CONFLICT (code) DO NOTHING
\else
WHERE NOT EXISTS (SELECT FROM codes WHERE code @@> probe)
\endif
\g
SELECT max(bytes) - min(bytes) AS more_bytes FROM seen WHERE n >= 2000;
SELECT count(*) FROM codes;

DROP TABLE codes, seen;
DROP FUNCTION look(int);
DROP EXTENSION pg_sift_test;

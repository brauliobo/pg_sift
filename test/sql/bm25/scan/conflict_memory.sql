-- One statement starts an index scan for each ON CONFLICT row: none of them leaves memory behind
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
INSERT INTO codes SELECT CASE WHEN i IN (1000, 2000, 4000) THEN look(i) ELSE 'code' || i % 100 END
FROM generate_series(1, 4000) i ON CONFLICT (code) DO NOTHING;
SELECT max(bytes) - min(bytes) AS more_bytes FROM seen WHERE n >= 2000;
SELECT count(*) FROM codes;

DROP TABLE codes, seen;
DROP FUNCTION look(int);
DROP EXTENSION pg_sift_test;

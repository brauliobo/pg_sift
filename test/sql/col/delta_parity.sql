-- requires: build col
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
CREATE TABLE oracle (id int, g int, v bigint);
INSERT INTO oracle SELECT i, i % 7, nullif(i % 17, 0) FROM generate_series(1, 4096) i;
CREATE TABLE a AS TABLE oracle;
CREATE TABLE b AS TABLE oracle;
SET sift.test_create_format1 = on;
CREATE INDEX a_col ON a USING sift_col (id, g, v);
SET sift.test_create_format1 = off;
CREATE INDEX b_col ON b USING sift_col (id, g, v) WITH (key_order = 'id', track_changes = 'id');
VACUUM (FREEZE, ANALYZE) a, b;
CREATE FUNCTION parity() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    t text;
    expected jsonb;
    actual jsonb;
BEGIN
    FOREACH t IN ARRAY ARRAY['oracle','a','b'] LOOP
        EXECUTE format('SELECT jsonb_agg(r ORDER BY g) FROM
            (SELECT g, count(*), count(v) AS nn, sum(v), min(v), max(v) FROM %I GROUP BY g) r', t) INTO actual;
        IF t = 'oracle' THEN expected := actual;
        ELSIF actual IS DISTINCT FROM expected THEN RETURN false;
        END IF;
    END LOOP;
    RETURN true;
END $$;
SELECT parity();
BEGIN;
DO $$
DECLARE
    t text;
BEGIN
    FOR k IN 1..8 LOOP
        FOREACH t IN ARRAY ARRAY['oracle','a','b'] LOOP
            EXECUTE format('UPDATE %I SET v = nullif(id %% 11, 0) - $1, g = (g + $1) %% 9
                WHERE (id * 7919 + $1) %% 103 = 0', t) USING k;
            EXECUTE format('DELETE FROM %I WHERE (id * 53 + $1) %% 257 = 0', t) USING k;
            EXECUTE format('INSERT INTO %I VALUES (4096 + $1, $1, -$1)', t) USING k;
        END LOOP;
        IF NOT parity() THEN RAISE EXCEPTION 'step %', k; END IF;
    END LOOP;
END $$;
SAVEPOINT s;
UPDATE b SET v = 9 WHERE id = 40;
DELETE FROM a;
DELETE FROM b;
ROLLBACK TO s;
SELECT parity();
COMMIT;
SELECT parity();
VACUUM (INDEX_CLEANUP ON) a, b;
SELECT parity();
SELECT bool_and(backend_visits > 0) AND count(*) = 4 AS visited
FROM sift._test_phases()
WHERE phase_id = 'col.delta.snapshot' AND unit = 'count' AND resource_id IN
    ('reader_open.visits', 'reader_next.visits', 'reader_changes.visits', 'subxact.visits');
DROP FUNCTION parity();
DROP TABLE a, b, oracle;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

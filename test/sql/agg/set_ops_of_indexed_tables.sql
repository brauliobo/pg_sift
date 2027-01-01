-- UNION, INTERSECT and EXCEPT over indexed tables, alone, joined to a fact and beside a text search, whose trial plans are
-- freed before the next one is made: PostgreSQL offers the paths of a set operation with no input relation
\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE setop_fact (id int, k int, score int, body text) WITH (autovacuum_enabled = off);
CREATE TABLE setop_dim (id int, k int) WITH (autovacuum_enabled = off);
INSERT INTO setop_fact SELECT i, i % 7, i % 11, CASE WHEN i % 2 = 0 THEN 'alpha' ELSE 'beta' END FROM generate_series(1, 2000) i;
INSERT INTO setop_dim SELECT i, i + 2 FROM generate_series(1, 4) i;
CREATE INDEX ON setop_fact USING sift_col (id, k, score);
CREATE INDEX ON setop_fact USING sift (body);
CREATE INDEX ON setop_dim USING sift_col (id, k);
VACUUM ANALYZE setop_fact;
VACUUM ANALYZE setop_dim;

CREATE FUNCTION setop_answers() RETURNS TABLE (op text, alone bigint, joined bigint, searched bigint) LANGUAGE plpgsql AS $$
DECLARE arms text;
BEGIN
    FOREACH op IN ARRAY ARRAY['UNION', 'INTERSECT', 'EXCEPT'] LOOP
        arms := format('SELECT id AS k FROM setop_dim %s SELECT k FROM setop_dim', op);
        EXECUTE format('SELECT count(*) FROM (%s) d', arms) INTO alone;
        EXECUTE format('WITH fact AS MATERIALIZED (SELECT * FROM setop_fact)
                        SELECT count(*) FROM fact JOIN (%s) d USING (k)
                        WHERE NOT EXISTS (SELECT 1 FROM setop_dim p WHERE p.k = fact.k AND p.id > 3)', arms) INTO joined;
        EXECUTE format('SELECT sum(f.score) FROM setop_fact f JOIN (%s) d USING (k)
                        WHERE f.body @@> ''alpha''', arms) INTO searched;
        RETURN NEXT;
    END LOOP;
END $$;

SELECT * FROM setop_answers();
SET sift.agg_force = on;
SELECT * FROM setop_answers();
SET sift.agg_force = off;
SET sift.enable_agg = off;
SELECT * FROM setop_answers();
RESET sift.enable_agg;
RESET sift.agg_force;
DROP FUNCTION setop_answers();
DROP TABLE setop_fact, setop_dim;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;

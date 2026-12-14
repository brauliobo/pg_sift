\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
\ir test/common/sql/col/f2/work_bounds.sql
\ir test/common/sql/col/f2/lifecycle.sql
CALL pg_temp.exercise_tiers();
SET sift.agg_force = on;
CREATE PROCEDURE pg_temp.light_cycles() LANGUAGE plpgsql AS $$
DECLARE result record; generation bigint;
BEGIN
    FOR i IN 1..3 LOOP
        SELECT max(part_gen) INTO generation FROM sift.parts('facts_col') WHERE part_id <> 1;
        SELECT * INTO STRICT result FROM sift._test_f2_compact('facts_col', 1, NULL,
            ARRAY(SELECT part_gen FROM sift.parts('facts_col') WHERE part_id = 1));
        PERFORM pg_temp.require(result.done AND result.bytes_out > 0, 'published compacted part');
        PERFORM pg_temp.require(generation = (SELECT max(part_gen) FROM sift.parts('facts_col') WHERE part_id <> 1),
            'unrelated ranges unchanged');
        INSERT INTO facts VALUES (2048 + i, 0, i, 0);
        COMMIT;
        PERFORM sift._test_f2_slab_flush('facts_col', 1, NULL);
        COMMIT;
        PERFORM pg_temp.require(pg_temp.derived_same('SELECT entity_id,sum(v) FROM facts GROUP BY entity_id'),
            'compact parity');
    END LOOP;
END $$;
CALL pg_temp.light_cycles();
SELECT 'tiers', array_agg(DISTINCT level ORDER BY level), sum(rows) FROM sift.parts('facts_col');
SELECT pg_temp.derived_clean('facts_col');
DROP TABLE facts, dim_pairs, entities;
DROP EXTENSION pg_sift_test, pg_sift;

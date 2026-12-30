-- A scan that a text match restricts reads the TIDs and the dead rows of each granule before it filters them. When that read fails, the query fails:
-- it never counts deleted rows as live.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
CREATE FUNCTION part_corrupt(rel regclass, target text) RETURNS int8 AS 'pg_sift', 'sift_test_part_corrupt' LANGUAGE C STRICT;
CREATE FUNCTION pg_temp.outcome(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ DECLARE r text; BEGIN EXECUTE stmt INTO r; RETURN r; EXCEPTION WHEN data_corrupted OR index_corrupted THEN RETURN SQLERRM; END $$;
CREATE FUNCTION pg_temp.is_pushed(stmt text) RETURNS boolean LANGUAGE plpgsql AS
$$ DECLARE l text; BEGIN FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || stmt LOOP IF l ~ 'Custom Scan \(Sift ' THEN RETURN true; END IF; END LOOP; RETURN false; END $$;

CREATE TABLE br (id int PRIMARY KEY, grp int NOT NULL, amount bigint NOT NULL, body text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO br SELECT g, g % 3, abs(hashint8extended(g, 0) % 1000003), CASE WHEN g % 10 = 0 THEN 'match base' ELSE 'base' END FROM generate_series(1, 40000) g;
CREATE INDEX br_text ON br USING sift (body);
CREATE INDEX br_col ON br USING sift_col (grp, amount);
VACUUM (FREEZE, ANALYZE) br;
DELETE FROM br WHERE id % 20 = 0;
VACUUM (ANALYZE) br;

\set q 'SELECT count(*) || '' '' || sum(amount) FROM br WHERE body @@> ''match'' AND grp < 3'
SELECT pg_temp.is_pushed(:'q') AS pushed;
SELECT pg_temp.outcome(:'q') AS before_damage;
SELECT part_corrupt('br_col', 'granule_tids') IS NOT NULL AS corrupted;
SELECT pg_temp.outcome(:'q') AS after_damage;
SELECT pg_temp.outcome('SELECT count(*) FROM br WHERE grp < 3') AS without_tids;

SET sift.enable_agg = off;
SELECT pg_temp.outcome(:'q') AS postgresql;

DROP TABLE br;
DROP FUNCTION part_corrupt(regclass, text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

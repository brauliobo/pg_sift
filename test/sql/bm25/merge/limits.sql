CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ml AS
SELECT g AS k, 'alpha ' || g || ' term' || g AS t FROM generate_series(1, 4000) g;
CREATE INDEX ml_idx ON ml USING sift (t) WITH (build_segments = 2);

SELECT count(*) = 2 AS two_segments FROM sift.segments('ml_idx');
SET sift.test_blob_max = 10000;
SELECT sift.merge('ml_idx', true) = 0 AS blob_limit;
RESET sift.test_blob_max;
SET sift.test_dict_max = 10000;
SELECT sift.merge('ml_idx', true) = 0 AS dict_limit;
RESET sift.test_dict_max;
SELECT count(*) = 2 AS still_two FROM sift.segments('ml_idx');
SELECT sift.merge('ml_idx', true) = 1 AS merged;
SELECT count(*) = 4000 AS all_rows FROM ml WHERE t @@> 'alpha';

DROP TABLE ml;
DROP EXTENSION pg_sift;

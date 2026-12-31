-- A TTL on the second time column of a sift_table: a part that holds expired and live rows is cut at the retention and only its expired rows leave, as for the first time column. A second VACUUM has nothing left to cut.
-- The parts are frozen by VACUUM (FREEZE), as a new cluster does not age a row to the freeze limit.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
CREATE TABLE by_first (id int8, seen timestamp NOT NULL, made timestamp NOT NULL, pad text) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE by_second (id int8, seen timestamp NOT NULL, made timestamp NOT NULL, pad text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO by_first SELECT i, localtimestamp - (i % 60) * interval '1 day', localtimestamp, md5(i::text) FROM generate_series(1, 6000) i;
INSERT INTO by_second SELECT i, localtimestamp, localtimestamp - (i % 60) * interval '1 day', md5(i::text) FROM generate_series(1, 6000) i;
VACUUM (FREEZE) by_first;
VACUUM (FREEZE) by_second;
SELECT (SELECT count(*) FROM sift.parts('by_first')) AS parts_first, (SELECT count(*) FROM sift.parts('by_second')) AS parts_second;
SELECT sift.set_ttl('by_first', 'seen', interval '29 days 12 hours') AS first_set, sift.set_ttl('by_second', 'made', interval '29 days 12 hours') AS second_set;
VACUUM by_first;
VACUUM by_second;
SELECT count(*) AS rows, count(*) FILTER (WHERE id % 60 >= 30) AS expired, count(DISTINCT pad) AS pads FROM by_first;
SELECT count(*) AS rows, count(*) FILTER (WHERE id % 60 >= 30) AS expired, count(DISTINCT pad) AS pads FROM by_second;
SELECT array_agg(part_gen ORDER BY part_gen) AS gens FROM sift.parts('by_second') \gset
VACUUM by_second;
SELECT array_agg(part_gen ORDER BY part_gen) = :'gens' AS nothing_rewritten FROM sift.parts('by_second');
SELECT (SELECT count(*) FROM sift.check('by_first')) AS problems_first, (SELECT count(*) FROM sift.check('by_second')) AS problems_second;
DROP TABLE by_first, by_second;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

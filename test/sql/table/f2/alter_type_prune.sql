-- The predicates of a plain scan of a sift_table refuse rows on the raw cells of a part only where the part holds the column as the table reads it now: after ALTER COLUMN TYPE kept the
-- parts (a binary-coercible change, a widening), a part written before reads its cells through the cast, and every row a heap twin returns is returned (R2-B4-07).
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE atp (id int, c int, s smallint, n numeric(10,2)) USING sift_table;
CREATE TABLE atp_h (id int, c int, s smallint, n numeric(10,2));
INSERT INTO atp SELECT g, CASE WHEN g % 2 = 0 THEN -g ELSE g END, (g % 1000)::smallint, g + 0.25 FROM generate_series(1, 6000) g;
INSERT INTO atp_h SELECT * FROM atp;
ALTER TABLE atp ALTER COLUMN c TYPE oid;
ALTER TABLE atp_h ALTER COLUMN c TYPE oid;
ALTER TABLE atp ALTER COLUMN s TYPE bigint;
ALTER TABLE atp_h ALTER COLUMN s TYPE bigint;
ALTER TABLE atp ALTER COLUMN n TYPE numeric(12,2);
ALTER TABLE atp_h ALTER COLUMN n TYPE numeric(12,2);
INSERT INTO atp SELECT g, g, (g % 1000)::smallint, g + 0.5 FROM generate_series(6001, 7000) g;
INSERT INTO atp_h SELECT g, g, (g % 1000)::smallint, g + 0.5 FROM generate_series(6001, 7000) g;
SELECT (SELECT count(*) FROM atp WHERE c > 100) AS sift, (SELECT count(*) FROM atp_h WHERE c > 100) AS heap;
SELECT (SELECT count(*) FROM atp WHERE s BETWEEN 10 AND 20) AS sift, (SELECT count(*) FROM atp_h WHERE s BETWEEN 10 AND 20) AS heap;
SELECT (SELECT count(*) FROM atp WHERE n > 6500) AS sift, (SELECT count(*) FROM atp_h WHERE n > 6500) AS heap;

DROP TABLE atp, atp_h;

-- the declarations of PostgreSQL the library is built with (rust/crates/sift-pg-sys) read a heap table as SQL does: rows, nulls, compressed and stored-apart text,
-- pages through the buffer manager, the catalog, lists and nodes
CREATE EXTENSION pg_sift_test;
CREATE TABLE pgb_t (n int4, t text, extra int8);
INSERT INTO pgb_t SELECT CASE WHEN g % 7 = 0 THEN NULL ELSE g - 500 END, CASE WHEN g % 5 = 0 THEN NULL ELSE repeat('x', g % 200) END, g FROM generate_series(1, 2000) g;
INSERT INTO pgb_t VALUES (1, repeat('compressed ', 5000), 1);
ALTER TABLE pgb_t ALTER t SET STORAGE EXTERNAL;
INSERT INTO pgb_t VALUES (2, repeat('stored apart ', 3000), 2);
CREATE INDEX ON pgb_t (n);
CREATE INDEX ON pgb_t (extra);
SELECT sift._test_pg_bindings('pgb_t');
SELECT sift._test_pg_bindings('pgb_t') = format('rows=%s nulls=%s sum=%s bytes=%s tuples=%s page_sum=%s indexes=2 checks=2', count(*), count(*) * 2 - count(n) - count(t), sum(n),
	sum(octet_length(t)), count(*), sum(n)) AS same_as_sql FROM pgb_t;
CREATE TABLE pgb_empty (n int4, t text);
SELECT sift._test_pg_bindings('pgb_empty');
DROP TABLE pgb_t, pgb_empty;
DROP EXTENSION pg_sift_test;

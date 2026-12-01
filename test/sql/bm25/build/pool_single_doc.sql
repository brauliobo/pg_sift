-- CREATE INDEX with a single 50 KB document whose distinct terms exceed sift.test_pool_blocks:
-- an empty inverted buffer allocates past pool_max() and spills immediately instead of crashing.
CREATE EXTENSION pg_sift;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '64MB';

CREATE TABLE docs (id serial, body text);
INSERT INTO docs (body)
SELECT (SELECT string_agg(substr(md5(g::text), 1, 9), ' ') FROM generate_series(1, 5000) g);
SELECT octet_length(body) BETWEEN 49000 AND 51000 AS doc_is_50kb FROM docs;

CREATE INDEX docs_ref ON docs USING sift (body) WITH (prefix_index = 8);
CREATE TABLE ref AS
SELECT (SELECT count(*) FROM docs WHERE body @@> substr(md5('1'), 1, 9)) AS c1,
       (SELECT count(*) FROM docs WHERE body @@> substr(md5('4999'), 1, 9)) AS c2,
       (SELECT count(*) FROM docs WHERE body @@> 'zzzzzzzzz') AS c0;
DROP INDEX docs_ref;

SET sift.test_pool_blocks = 4;
CREATE INDEX docs_idx ON docs USING sift (body) WITH (prefix_index = 8);
SELECT sift.verify('docs_idx', true);
SELECT (SELECT count(*) FROM docs WHERE body @@> substr(md5('1'), 1, 9)) = c1
   AND (SELECT count(*) FROM docs WHERE body @@> substr(md5('4999'), 1, 9)) = c2
   AND (SELECT count(*) FROM docs WHERE body @@> 'zzzzzzzzz') = c0 AS single_doc_same
FROM ref;

INSERT INTO docs (body)
SELECT (SELECT string_agg(substr(md5((10000 + g)::text), 1, 9), ' ') FROM generate_series(1, 5000) g);
DROP INDEX docs_idx;
CREATE INDEX docs_two_idx ON docs USING sift (body) WITH (prefix_index = 8);
SELECT sift.verify('docs_two_idx', true);
SELECT count(*) = 2 AS two_docs_indexed FROM docs WHERE body @@> (substr(md5('1'), 1, 9) || ' OR ' || substr(md5('10001'), 1, 9));

DROP TABLE docs, ref;
DROP EXTENSION pg_sift;

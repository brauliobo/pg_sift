-- CREATE INDEX keeps segment count within max_segments when lim.df allows, spills into wide
-- chained directories beyond max_segments (and > 1024) when lim.blob/lim.dict requires it,
-- and repetitive-token positions=on merges verify cleanly.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE docs (id serial, body text);
INSERT INTO docs (body)
SELECT 'common w' || (i % 50) || ' u' || i || ' ' || repeat('rep ', 1 + (i % 7))
FROM generate_series(1, 2200) i;

CREATE INDEX docs_ref ON docs USING sift (body);
CREATE TABLE ref AS
SELECT (SELECT count(*) FROM docs WHERE body @@> 'common') AS n_common,
       (SELECT count(*) FROM docs WHERE body @@> '"rep rep"') AS n_phrase,
       (SELECT md5(string_agg(id::text, ',' ORDER BY id)) FROM docs WHERE body @@> 'w3 OR u777') AS ids;
DROP INDEX docs_ref;

-- max_segments=4 respected when only lim.df is tight
SET sift.test_limits = 'max_segments=4';
SET sift.test_run_docs = 50;
SET sift.test_segment_postings = 10;
CREATE INDEX docs_policy_idx ON docs USING sift (body);
RESET sift.test_segment_postings;
SELECT count(*) <= 4 AS within_policy FROM sift.segments('docs_policy_idx');
SELECT sift.verify('docs_policy_idx', true);
DROP INDEX docs_policy_idx;

-- blob limit forces > 4 segments under sift.test_limits = 'max_segments=4'
SET sift.test_run_docs = 200;
SET sift.test_blob_max = 4000;
CREATE INDEX docs_blob_idx ON docs USING sift (body);
RESET sift.test_blob_max;
SELECT count(*) > 4 AS spilled_past_policy FROM sift.segments('docs_blob_idx');
SELECT sift.verify('docs_blob_idx', true);
SELECT (SELECT count(*) FROM docs WHERE body @@> 'common') = n_common
   AND (SELECT md5(string_agg(id::text, ',' ORDER BY id)) FROM docs WHERE body @@> 'w3 OR u777') = ids AS blob_same
FROM ref;
DROP INDEX docs_blob_idx;

-- dict limit forces > 4 segments under sift.test_limits = 'max_segments=4'
SET sift.test_dict_max = 8000;
CREATE INDEX docs_dict_idx ON docs USING sift (body);
RESET sift.test_dict_max;
SELECT count(*) > 4 AS dict_spilled_past_policy FROM sift.segments('docs_dict_idx');
SELECT sift.verify('docs_dict_idx', true);
SELECT (SELECT count(*) FROM docs WHERE body @@> 'common') = n_common
   AND (SELECT md5(string_agg(id::text, ',' ORDER BY id)) FROM docs WHERE body @@> 'w3 OR u777') = ids AS dict_same
FROM ref;
DROP INDEX docs_dict_idx;

-- > 1024 segments (SIFT_DIR_POLICY_MAX) spills into wide chained directory
SET sift.test_run_docs = 2;
SET sift.test_blob_max = 16;
CREATE INDEX docs_chain_idx ON docs USING sift (body);
RESET sift.test_blob_max;
RESET sift.test_run_docs;
RESET sift.test_limits;
SELECT count(*) > 1024 AS wide_chained_build FROM sift.segments('docs_chain_idx');
SELECT sift.verify('docs_chain_idx', true);
SELECT (SELECT count(*) FROM docs WHERE body @@> 'common') = n_common AS chained_same FROM ref;
DROP INDEX docs_chain_idx;

-- repetitive-token positions=on merge + sift.verify()
SET sift.async_maintenance = off;
SET sift.grouped_min_df = 64;
CREATE TABLE items (id serial, body text) WITH (autovacuum_enabled = off);
INSERT INTO items (body)
SELECT repeat('rep ', 20 + (i % 40)) || 'k' || (i % 10) FROM generate_series(1, 500) i;
CREATE INDEX items_pos_idx ON items USING sift (body) WITH (positions = on, write_buffer_limit = 64);
INSERT INTO items (body)
SELECT repeat('rep ', 30 + (i % 30)) || 'k' || (i % 10) FROM generate_series(1, 500) i;
SELECT sift.promote('items_pos_idx') >= 0 AS promoted;
SELECT sift.merge('items_pos_idx', true) >= 0 AS merged;
SELECT sift.verify('items_pos_idx', true);
SELECT count(*) = 1000 AS phrase_all_match FROM items WHERE body @@> '"rep rep rep"';

DROP TABLE items, docs, ref;
DROP EXTENSION pg_sift;

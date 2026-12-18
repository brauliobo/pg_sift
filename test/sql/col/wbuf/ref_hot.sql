-- sift.col_wbuf_ref: the root of a HOT chain whose first version is pruned is a line pointer that redirects to the live version. A HOT update changes no column of the index,
-- so the values the reader fetches from the live member of the chain are the values the record stood for; the answers are the heap's, before and after the promotion.
CREATE EXTENSION pg_sift;
-- Format 1: the write buffer is a Format 1 structure; Format 2.0 ignores write_buffer_limit.
SET sift.test_create_format1 = on;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET check_function_bodies = off;
\ir test/common/sql/col/wbuf/ref_parity.sql

CREATE TABLE wbuf_ref (id int PRIMARY KEY, g int NOT NULL, v int, pad text) WITH (autovacuum_enabled = false, fillfactor = 50);
CREATE INDEX wbuf_ref_ix ON wbuf_ref USING sift_col (id, g, v);
INSERT INTO wbuf_ref SELECT i, i % 10, i, 'x' FROM generate_series(1, 2000) i;
SELECT rows AS buffered FROM sift.col_segments('wbuf_ref_ix') WHERE kind = 'buffer';

-- a HOT update of a column the index does not hold (every new version stays on its page), then the prune that turns the roots into redirects
BEGIN;
UPDATE wbuf_ref SET pad = 'y';
SELECT pg_stat_get_xact_tuples_hot_updated('wbuf_ref'::regclass) AS hot_updates;
COMMIT;
VACUUM (INDEX_CLEANUP off) wbuf_ref;
SELECT same_as_heap() AS same_redirected;
SELECT sift.col_verify('wbuf_ref_ix', true);

-- a second version behind the redirect, and an update of an indexed column in the middle of the chains: its new tuple has its own record
UPDATE wbuf_ref SET pad = 'z' WHERE id % 2 = 0;
UPDATE wbuf_ref SET v = v + 1000 WHERE id % 7 = 0;
UPDATE wbuf_ref SET pad = 'w' WHERE id % 5 = 0;
VACUUM (INDEX_CLEANUP off) wbuf_ref;
SELECT same_as_heap() AS same_mixed;
SELECT sift.col_verify('wbuf_ref_ix', true);

SELECT sift.col_promote('wbuf_ref_ix') >= 0 AS promoted;
SELECT same_as_heap() AS same_promoted;
SELECT sift.col_verify('wbuf_ref_ix', true);

DROP FUNCTION same_as_heap();
DROP FUNCTION answers();
DROP TABLE wbuf_ref;
DROP EXTENSION pg_sift CASCADE;

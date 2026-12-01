-- Format 2.0 sift_table virtual block boundaries and lease efficiency:
-- 1. MaxBlockNumber - 2 boundary: tuple_tid_valid, TABLESAMPLE, vblocks_left == 0 (not -1), clean 54000.
-- 2. sift_lease_take tail (got < min) without losing tail or tripping Assert.
-- 3. sift_tbl_f2_tid_ensure consumes left before refilling.
-- 4. 50 alternating VACUUM + 1-row INSERT cycles do not burn 1024 vblocks per cycle.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;

CREATE FUNCTION pg_temp.set_next_vblock(regclass, int8) RETURNS void AS 'pg_sift', 'sift_test_tbl_set_next_vblock' LANGUAGE C STRICT;
CREATE FUNCTION pg_temp.state_of(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ BEGIN EXECUTE stmt; RETURN 'ok'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE; END $$;

-- 1. MaxBlockNumber - 2 (4294967292): two vblocks left (4294967292 and 4294967293), 291 rows each = 582 rows.
CREATE TABLE items (id int, val text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO items VALUES (1, 'seed');
SELECT pg_temp.set_next_vblock('items', 4294967292);
INSERT INTO items SELECT g, 'row' FROM generate_series(2, 583) g;
SELECT count(*) AS rows, count(DISTINCT ctid) AS addrs,
       max((ctid::text::point)[0])::bigint AS max_vblk,
       max((ctid::text::point)[0])::bigint < 4294967294 AS below_max
FROM items;

-- tuple_tid_valid accepts 4294967293 and rejects 4294967294
SET enable_seqscan = off;
SELECT count(*) AS valid_fetch FROM items WHERE ctid = '(4294967293,1)';
SELECT count(*) AS invalid_fetch FROM items WHERE ctid = '(4294967294,1)';
RESET enable_seqscan;

-- TABLESAMPLE sees every row including the last two vblocks
SET sift.enable_agg = off;
SELECT count(*) AS sampled_rows FROM items TABLESAMPLE SYSTEM (100);
RESET sift.enable_agg;

-- vblocks_left must be 0, never -1
SELECT vblocks_left FROM sift.space('items');

-- Inserting past MaxBlockNumber fails cleanly with ERRCODE_PROGRAM_LIMIT_EXCEEDED (54000)
SELECT pg_temp.state_of('INSERT INTO items VALUES (999, ''over'')') AS single_past_end;
SELECT pg_temp.state_of('INSERT INTO items SELECT g, ''over'' FROM generate_series(1000, 1500) g') AS bulk_past_end;

-- 2. Tail got < min: 2 vblocks left at MaxBlockNumber - 2; bulk COPY needing 4 vblocks fails cleanly with 54000 (no Assert),
-- and a smaller 500-row COPY fitting in 2 vblocks succeeds without losing the tail.
CREATE TABLE docs (id int, body text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO docs VALUES (1, 'seed');
SELECT pg_temp.set_next_vblock('docs', 4294967292);
SELECT pg_temp.state_of($$COPY docs (id, body) FROM PROGRAM 'seq 2 1001 | awk "{print \$1 \"\\tdoc\"}"'$$) AS copy_over_tail;
SELECT vblocks_left = 0 AS tail_exhausted_no_assert FROM sift.space('docs');

CREATE TABLE docs2 (id int, body text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO docs2 VALUES (1, 'seed');
SELECT pg_temp.set_next_vblock('docs2', 4294967292);
COPY docs2 (id, body) FROM PROGRAM 'seq 2 501 | awk "{print \$1 \"\tdoc\"}"';
SELECT count(*) AS docs2_rows, vblocks_left FROM docs2, sift.space('docs2') GROUP BY vblocks_left;

-- 3. sift_tbl_f2_tid_ensure consumes left before refilling (3 pairs of COPY 5000 + COPY 6000 = 33000 rows)
CREATE TABLE facts (id int, val text) USING sift_table WITH (autovacuum_enabled = false);
SELECT format($$COPY facts (id, val) FROM PROGRAM 'seq 1 %s | awk "{print \$1 \"\tv\"}"';$$,
              CASE WHEN g % 2 = 1 THEN 5000 ELSE 6000 END)
FROM generate_series(1, 6) g \gexec
SELECT count(*) AS facts_rows,
       (4294967294 - vblocks_left) < 150 AS no_discarded_left
FROM facts, sift.space('facts') GROUP BY vblocks_left;

-- 4. 50 alternating VACUUM + 1-row INSERT cycles do not burn 1024 vblocks per cycle
CREATE TABLE events (id int, tag text) USING sift_table WITH (autovacuum_enabled = false);
CREATE INDEX events_id_idx ON events (id);
SELECT CASE WHEN g % 2 = 1
       THEN format('INSERT INTO events VALUES (%s, %L);', (g + 1) / 2, 'e' || ((g + 1) / 2))
       ELSE 'VACUUM events;' END
FROM generate_series(1, 100) g \gexec
SELECT count(*) AS events_rows,
       (4294967294 - vblocks_left) < 100 AS no_vacuum_vblock_burn
FROM events, sift.space('events') GROUP BY vblocks_left;
SET enable_seqscan = off;
SELECT count(*) AS idx_rows FROM events WHERE id BETWEEN 1 AND 50;
RESET enable_seqscan;

DROP TABLE items, docs, docs2, facts, events;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

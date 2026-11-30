-- The INCLUDE columns of a sift index are stored per doc in the segments (format 5) and the reader returns what the heap tuple held when the
-- segment was written: after the build, a promotion, a merge, a VACUUM that rewrites a segment and a REINDEX, and for every type that is kept.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;

CREATE TABLE docs (id int, body text, category_id int, created_at date, active bool, label text, counter_a int8, seen_at timestamptz);
INSERT INTO docs
SELECT g, 'dim_a' || g % 7 || ' w' || g % 30, CASE WHEN g % 11 = 0 THEN NULL ELSE g % 97 END, DATE '2026-01-01' + g % 300, g % 3 = 0,
	'label_a' || g % 5, g::int8 * 1000000000, TIMESTAMPTZ '2026-01-01 00:00:00+00' + g * interval '1 minute'
FROM generate_series(1, 30000) g;
CREATE INDEX docs_idx ON docs USING sift (body) INCLUDE (category_id, created_at, active, label, counter_a, seen_at);

-- what the index holds of every doc against the heap: a column of a kept type reads back its value or NULL, the text column has no rows
CREATE FUNCTION mismatches() RETURNS TABLE (col int, state text, n bigint) LANGUAGE sql AS $$
	WITH h AS (
		SELECT (ctid::text::point)[0]::int8 AS blk, (ctid::text::point)[1]::int AS off, category_id, created_at - DATE '2026-01-01' AS created_at,
			active::int AS active, counter_a FROM docs),
	d AS (SELECT * FROM sift._test_attr_dump('docs_idx'))
	SELECT d.col, d.state, count(*) FROM d JOIN h USING (blk, off)
	WHERE d.col <> 3
	  AND d.state IS DISTINCT FROM (CASE WHEN CASE d.col WHEN 0 THEN h.category_id::int8 WHEN 1 THEN h.created_at WHEN 2 THEN h.active WHEN 4 THEN h.counter_a WHEN 5 THEN 1 END IS NULL THEN 'null' ELSE 'value' END)
	GROUP BY 1, 2 ORDER BY 1, 2
$$;
CREATE FUNCTION value_mismatches() RETURNS bigint LANGUAGE sql AS $$
	WITH h AS (
		SELECT (ctid::text::point)[0]::int8 AS blk, (ctid::text::point)[1]::int AS off, category_id, (created_at - DATE '2000-01-01') AS created_at,
			active::int AS active, counter_a, ((extract(epoch FROM seen_at) - 946684800) * 1000000)::int8 AS seen_at FROM docs),
	d AS (SELECT * FROM sift._test_attr_dump('docs_idx') WHERE state = 'value')
	SELECT count(*) FROM d JOIN h USING (blk, off)
	WHERE d.val IS DISTINCT FROM (CASE d.col WHEN 0 THEN h.category_id::int8 WHEN 1 THEN h.created_at WHEN 2 THEN h.active WHEN 4 THEN h.counter_a WHEN 5 THEN h.seen_at END)
$$;
CREATE FUNCTION docs_held() RETURNS TABLE (cols int, docs bigint, formats text) LANGUAGE sql AS $$
	SELECT (SELECT count(DISTINCT col)::int FROM sift._test_attr_dump('docs_idx')), (SELECT count(DISTINCT (blk, off)) FROM sift._test_attr_dump('docs_idx')),
		(SELECT string_agg(DISTINCT format::text, ',') FROM sift._test_segment_formats('docs_idx') WHERE kind = 'immutable')
$$;

SELECT * FROM docs_held();
SELECT * FROM mismatches();
SELECT value_mismatches();
-- the text column has no rows (it passes every test) and the others have
SELECT col, state, count(*) FROM sift._test_attr_dump('docs_idx') WHERE col = 3 GROUP BY 1, 2;

-- a promotion of rows inserted after the build, a merge of the two, a VACUUM that drops dead docs, and a REINDEX
INSERT INTO docs SELECT 30000 + g, 'dim_a' || g % 7 || ' w' || g % 30, g % 53, DATE '2026-02-01' + g % 100, g % 2 = 0, 'label_a' || g % 5, g, TIMESTAMPTZ '2026-03-01+00' + g * interval '1 second'
FROM generate_series(1, 20000) g;
SELECT sift.promote('docs_idx') >= 0 AS promoted;
SELECT * FROM docs_held();
SELECT * FROM mismatches();
SELECT value_mismatches();
SELECT sift.merge('docs_idx') >= 0 AS merged;
SELECT * FROM docs_held();
SELECT value_mismatches();
DELETE FROM docs WHERE id % 4 = 0;
VACUUM docs;
SELECT sift.merge('docs_idx') >= 0 AS merged_again;
SELECT * FROM mismatches();
SELECT value_mismatches();
REINDEX INDEX docs_idx;
SELECT * FROM docs_held();
SELECT value_mismatches();

-- more than 8 INCLUDE columns: the first 8 are held by the index
CREATE TABLE wide_cols (body text, c1 int, c2 int, c3 int, c4 int, c5 int, c6 int, c7 int, c8 int, c9 int);
INSERT INTO wide_cols VALUES ('x', 1, 2, 3, 4, 5, 6, 7, 8, 9);
CREATE INDEX ON wide_cols USING sift (body) INCLUDE (c1, c2, c3, c4, c5, c6, c7, c8, c9);
CREATE INDEX wide_cols_8 ON wide_cols USING sift (body) INCLUDE (c1, c2, c3, c4, c5, c6, c7, c8);
DROP TABLE wide_cols;

DROP FUNCTION mismatches(), value_mismatches(), docs_held();
DROP TABLE docs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

RESET ALL;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION dblink;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;

-- A joined search must ask for at least the SQL limit even when the join filters.
CREATE TABLE cliff_doc (id int, body text, key bigint);
INSERT INTO cliff_doc SELECT i, 'common phrase',
  CASE i % 4 WHEN 0 THEN '-9223372036854775808'::bigint
             WHEN 1 THEN '9223372036854775807'::bigint
             WHEN 2 THEN NULL ELSE 17 END
FROM generate_series(1, 8400) i;
CREATE INDEX cliff_idx ON cliff_doc USING sift (body) INCLUDE (key);
CREATE TABLE cliff_dim (id int PRIMARY KEY, keep bool);
INSERT INTO cliff_dim SELECT i, i <= 8200 FROM generate_series(1, 8400) i;
ANALYZE cliff_doc, cliff_dim;

CREATE FUNCTION cliff_plan(q text, execute_query bool DEFAULT false) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
  EXECUTE 'EXPLAIN (' || CASE WHEN execute_query THEN 'ANALYZE, TIMING OFF, SUMMARY OFF, BUFFERS OFF, ' ELSE '' END ||
    'COSTS OFF, FORMAT JSON) ' || q INTO j;
  RETURN j;
END $$;

SELECT EXISTS (
  SELECT FROM jsonb_path_query(cliff_plan($q$SELECT d.id FROM cliff_doc d JOIN cliff_dim j USING (id)
    WHERE d.body @@> 'common' AND j.keep ORDER BY sift.score(d.ctid) DESC LIMIT 5000$q$), 'strict $.**') n
  WHERE (n->>'Candidate Limit Hint')::int >= 5000
) AS joined_hint_keeps_limit;

SET work_mem = '64kB';
SELECT count(*) = 5000 AS large_limit
FROM (SELECT id FROM cliff_doc WHERE body @@> 'common' ORDER BY sift.score(ctid) DESC LIMIT 5000) s;
SELECT array_agg(id ORDER BY id) = ARRAY[1,2,3,4,5] AS tie_spill
FROM (SELECT id FROM cliff_doc WHERE body @@> 'common' ORDER BY sift.score(ctid) DESC, id LIMIT 5) s;
RESET work_mem;

-- The full bigint domain, NULLs, and post-build rows must compare exactly.
INSERT INTO cliff_doc VALUES (8401, 'common phrase', '9223372036854775807');
SELECT min(val), max(val), count(*) FILTER (WHERE state = 'null')
FROM sift._test_attr_dump('cliff_idx');
SET enable_seqscan = off;
SELECT EXISTS (
  SELECT FROM jsonb_path_query(cliff_plan($q$SELECT count(*) FROM cliff_doc
    WHERE body @@> 'common' AND key > 17$q$), 'strict $.**') n
  WHERE n->>'Custom Plan Provider' = 'Sift BM25 Count'
) AS include_count_scan;
SELECT count(*) = 2101 AS include_count FROM cliff_doc WHERE body @@> 'common' AND key > 17;
SELECT count(*) = 2100 AS include_unordered FROM
  (SELECT id FROM cliff_doc WHERE body @@> 'common' AND key < 0 OFFSET 0) s;
RESET enable_seqscan;

-- A phrase restricted to the first candidates reads only a few checkpoint words.
SELECT count(*) > 0 AS reset FROM sift._test_read_stats(true);
SELECT count(*) = 1 AS phrase_match
FROM (SELECT id FROM cliff_doc WHERE body @@> '"common phrase"' ORDER BY sift.score(ctid) DESC LIMIT 1) s;
SELECT value BETWEEN 4 AND 128 AS checkpoint_window FROM sift._test_read_stats() WHERE key = 'pos_ckpt_bytes';

-- One zone rules out a range before any row of its INCLUDE column is read.
SELECT count(*) > 0 AS reset FROM sift._test_read_stats(true);
SELECT count(*) = 0 AS outside_zone FROM
  (SELECT sift.score(ctid) FROM cliff_doc WHERE body @@> 'common' AND key > '9223372036854775807'::bigint
   ORDER BY sift.score(ctid) DESC LIMIT 1) s;
SELECT value > 0 AS dropped_zone FROM sift._test_read_stats() WHERE key = 'zone_drops';

-- The cache can reuse a snapshot with an active xid. When that xid commits,
-- its newly visible key must be admitted by the next ranked join.
CREATE TABLE cliff_keys (key bigint PRIMARY KEY, keep bool);
INSERT INTO cliff_keys VALUES (17, true), ('9223372036854775807', false);
ANALYZE cliff_keys;
SELECT dblink_connect('writer', format('dbname=%L host=%L port=%s user=%L',
  current_database(), current_setting('unix_socket_directories'), current_setting('port'), current_user));
SELECT dblink_exec('writer', 'BEGIN');
SELECT dblink_exec('writer', 'UPDATE cliff_keys SET keep = true WHERE NOT keep');
SELECT xid FROM dblink('writer', 'SELECT pg_current_xact_id()') AS tx(xid xid8) \gset
INSERT INTO cliff_dim VALUES (9999, false);
SELECT :'xid'::xid8 IN (SELECT pg_snapshot_xip(pg_current_snapshot())) AS writer_is_in_snapshot;
CREATE FUNCTION cliff_join() RETURNS bigint LANGUAGE sql VOLATILE AS $$
  SELECT count(*) FROM (SELECT d.id FROM cliff_doc d JOIN cliff_keys k USING (key)
    WHERE d.body @@> 'common' AND k.keep ORDER BY sift.score(d.ctid) DESC LIMIT 8401) s
$$;
SELECT count(*) > 0 AS reset FROM sift._test_read_stats(true);
SELECT cliff_join() AS before_commit;
SELECT cliff_join() AS reused_snapshot;
SELECT value > 0 AS semi_cache_hit FROM sift._test_read_stats() WHERE key = 'semi_cache_hits';
SELECT dblink_exec('writer', 'COMMIT');
SELECT cliff_join() AS after_commit;
SELECT dblink_disconnect('writer');

DROP FUNCTION cliff_join(), cliff_plan(text, bool);
DROP TABLE cliff_doc, cliff_dim, cliff_keys;
DROP EXTENSION dblink, pg_sift_test, pg_sift;

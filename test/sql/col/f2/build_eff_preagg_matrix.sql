\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
\ir test/common/sql/col/f2/derived.sql
CREATE EXTENSION pg_sift_test;
\ir test/common/sql/col/f2/derived_preagg_wal.sql
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '128MB';
SET sift.agg_force = on;

CREATE TABLE vendors (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE category_map (id int PRIMARY KEY, kind text, raw_key text, category text);
INSERT INTO vendors VALUES (1, 'a'), (2, 'b');
INSERT INTO category_map VALUES (1, 'a', 'x', 'first'), (2, 'b', 'x', 'second');
CREATE INDEX vendors_col ON vendors USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX category_map_col ON category_map USING sift_col (id) WITH (track_changes = 'id');

CREATE TABLE facts (id int, vendor_id int, day date, amount int, item_id int, doc jsonb, payload text)
	WITH (parallel_workers = 2, autovacuum_enabled = off);
WITH docs AS (
	SELECT mod, jsonb_build_object('items', jsonb_agg(jsonb_build_object('key', 'x', 'score', (i + mod) % 11))) AS doc
	FROM generate_series(0, 10) mod CROSS JOIN generate_series(1, 45) i GROUP BY mod
)
INSERT INTO facts
SELECT i, 1 + i % 2, DATE '2025-01-01' + (i - 1) / 8192, i % 97, 8192 - (i - 1) % 8192, doc,
	(SELECT string_agg(md5((i::bigint * 32 + j)::text), '' ORDER BY j) FROM generate_series(1, 24) j)
FROM generate_series(1, 24576) i JOIN docs ON docs.mod = i % 11;
VACUUM (FREEZE, ANALYZE) facts, vendors, category_map;
CREATE INDEX facts_col ON facts USING sift_col (day, id, vendor_id, amount, item_id, doc, payload)
	WITH (key_order = 'day, id', time_slice = '1 day', preagg = 'off',
	      paths = 'doc.items[]{key astext, score float8}');
SELECT count(*) >= 3 AND sum(rows) = 24576, max(granules) >= 2, min(level) >= 2 FROM sift.parts('facts_col') WHERE level > 0;

CREATE TEMP TABLE cases (id int PRIMARY KEY, mode text, opts text, query text, size_cap int);
SELECT $$SELECT vendor_id, count(*), sum(amount) FROM facts GROUP BY 1$$ AS scalar_q,
	$$SELECT vendor_id, count(*), sum(i.score) FROM facts f, jsonb_to_recordset(f.doc->'items') i(key text, score float8)
	  GROUP BY 1$$ AS element_q \gset
INSERT INTO cases VALUES
	(1, 'part', 'granularity = ''part'', measures = ''count(*), sum(amount)''', :'scalar_q', 20),
	(2, 'granule', 'granularity = ''granule'', measures = ''count(*), sum(amount)''', :'scalar_q', 20),
	(3, 'global', 'granularity = ''global'', measures = ''count(*), sum(amount)''', :'scalar_q', 20),
	(4, 'unnest', 'granularity = ''granule'', unnest = ''doc.items'', measures = ''count(*), sum(score)''', :'element_q', 20),
	(5, 'list_lookup', $opts$granularity = 'granule', unnest = 'doc.items', dims = 'category',
		measures = 'count(*), sum(score)', list_lookup = 'vendor_id -> vendors(id, kind) | category_map(kind, raw_key=key) -> (category)'$opts$,
		$$SELECT f.vendor_id, m.category, count(*), sum(i.score)
			FROM facts f JOIN vendors v ON v.id = f.vendor_id
			CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') i(key text, score float8)
			JOIN category_map m ON m.kind = v.kind AND m.raw_key = i.key GROUP BY 1, 2$$, 20),
	(6, 'distinct', 'base = ''facts_scalar_col'', granularity = ''granule'', measures = ''count(DISTINCT item_id)''',
		$$SELECT vendor_id, count(DISTINCT item_id) FROM facts GROUP BY 1$$, 100),
	(7, 'sketches', 'measures = ''count(*), sum(amount)'', sketches = ''hll(item_id), kll(amount)''',
		$$SELECT vendor_id, sift.approx_count_distinct(item_id) FROM facts GROUP BY 1$$, 20),
	(8, 'buckets', 'unnest = ''doc.items'', measures = ''buckets(score, 3, 7)''',
		$$SELECT vendor_id, count(*) FILTER (WHERE i.score < 3), count(*) FILTER (WHERE i.score >= 7)
			FROM facts f, jsonb_to_recordset(f.doc->'items') i(key text, score float8) GROUP BY 1$$, 20),
	(9, 'per_fact', 'unnest = ''doc.items'', measures = ''avg(score), per_fact''',
		$$SELECT vendor_id, round(avg(score)::numeric, 8) FROM
			(SELECT f.id, vendor_id, avg(i.score) AS score FROM facts f, jsonb_to_recordset(f.doc->'items') i(key text, score float8)
			 GROUP BY 1, 2) rows GROUP BY 1$$, 20);

CREATE TEMP TABLE measurements (
	mode text, parts int, bytes bigint, wal bigint, temp bigint, workers int, scans bigint, blocks bigint,
	parts_ok bool, size_ok bool, wal_ok bool, read_ok bool
);
CREATE FUNCTION pg_temp.capture(idx regclass, mode text, size_cap int, lsn pg_lsn, scans bigint, blocks bigint) RETURNS void
LANGUAGE sql AS $$
	INSERT INTO measurements
	SELECT mode, d.parts, d.bytes, w.wal_bytes, s.ambuild_temp_bytes, s.workers_launched, io.scans, io.blocks,
		d.parts <= b.parts, d.bytes * 100 <= b.bytes * size_cap, w.wal_bytes * 100 <= d.bytes * 160,
		CASE WHEN mode = 'list_lookup' THEN io.scans <= 1 + s.workers_launched
		     WHEN mode IN ('part', 'granule', 'global') THEN io.blocks * 4 <= b.bytes / current_setting('block_size')::int
		     ELSE true END
	FROM sift._test_build_stats() s
	CROSS JOIN pg_temp.preagg_wal_stats(idx, lsn) w
	CROSS JOIN (SELECT count(*) FILTER (WHERE mode <> 'global' OR level >= 2) AS parts, pg_relation_size(idx) AS bytes
	            FROM sift.parts(idx)) d
	CROSS JOIN (SELECT count(*) AS parts, pg_relation_size(CASE WHEN mode = 'distinct' THEN 'facts_scalar_col' ELSE 'facts_col' END::regclass) AS bytes
	            FROM sift.parts(CASE WHEN mode = 'distinct' THEN 'facts_scalar_col' ELSE 'facts_col' END::regclass)
	            WHERE level > 0) b
	CROSS JOIN (SELECT pg_stat_get_numscans('category_map'::regclass) - scans AS scans,
	                   pg_stat_get_blocks_fetched(CASE WHEN mode = 'distinct' THEN 'facts_scalar_col' ELSE 'facts_col' END::regclass) - blocks AS blocks) io
$$;

SELECT CASE WHEN mode = 'distinct' THEN 'CREATE INDEX facts_scalar_col ON facts USING sift_col (day, id, vendor_id, amount, item_id)
	WITH (key_order = ''day, id'', time_slice = ''1 day'', preagg = ''off'')' END,
	'DO $$ BEGIN PERFORM pg_stat_force_next_flush(), pg_stat_clear_snapshot(); END $$',
	format('CREATE TEMP TABLE before_build AS SELECT pg_current_wal_insert_lsn() AS lsn,
		pg_stat_get_numscans(''category_map''::regclass) AS scans,
		pg_stat_get_blocks_fetched(%L::regclass) AS blocks', CASE WHEN mode = 'distinct' THEN 'facts_scalar_col' ELSE 'facts_col' END),
	'SET temp_file_limit = 0',
	format('CREATE INDEX facts_pa ON facts USING sift_preagg (vendor_id) WITH (%s)', opts),
	'RESET temp_file_limit',
	'DO $$ BEGIN PERFORM pg_stat_force_next_flush(), pg_stat_clear_snapshot(); END $$',
	format('DO $$ BEGIN PERFORM pg_temp.capture(''facts_pa'', %L, %s, lsn, scans, blocks) FROM before_build; END $$', mode, size_cap),
	format('SELECT %L, pg_temp.derived_same(%L), pg_temp.derived_clean(''facts_pa'')', mode, query),
	CASE WHEN mode = 'unnest' THEN format(
		'SELECT ''unnest coverage'', coalesce((jsonb_path_query_first(pg_temp.derived_plan(%L), ''$.**."Answered From Stored Aggregates"'') #>> ''{}'')::int8, 0) =
			(SELECT sum(granules) FROM sift.parts(''facts_col'') WHERE level > 0)', query) END,
	CASE WHEN mode = 'distinct' THEN format('SELECT ''packed distinct coverage'', pg_temp.derived_uses(pg_temp.derived_plan(%L), ''facts_pa'')', query) END,
	'DROP INDEX facts_pa', 'DROP TABLE before_build', CASE WHEN mode = 'distinct' THEN 'DROP INDEX facts_scalar_col' END
FROM cases ORDER BY id \gexec
SELECT mode, parts_ok, size_ok, wal_ok, temp = 0, workers = 2, read_ok
FROM measurements ORDER BY mode;

CREATE TABLE events (id int, vendor_id int, amount int, duration interval)
	WITH (parallel_workers = 0, autovacuum_enabled = off);
INSERT INTO events
SELECT i, i % 8, i % 97,
	(ARRAY[NULL, '29 days 23 hours', '1 mon', '31 days', '744 hours', '1 mon 1 microsecond']::interval[])[1 + i % 6]
FROM generate_series(1, 1200) i;
VACUUM (FREEZE, ANALYZE) events;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE INDEX events_col ON events USING sift_col (id, vendor_id, duration, amount)
	WITH (key_order = 'id', preagg = 'off');
ALTER TABLE events SET (parallel_workers = 2);
SELECT 'range fixture', count(*) = 1 AND min(granules) = 10 FROM sift.parts('events_col') WHERE level > 0;
SET temp_file_limit = 0;
CREATE INDEX events_pa ON events USING sift_preagg (vendor_id) INCLUDE (amount)
	WITH (granularity = 'granule') WHERE duration >= INTERVAL '1 mon';
RESET temp_file_limit;
SELECT 'range workers', workers_launched = 2, parts_written = 1, ambuild_temp_bytes = 0
FROM sift._test_build_stats();
SELECT $$SELECT vendor_id, count(*), sum(amount) FROM events WHERE duration >= INTERVAL '1 mon' GROUP BY 1$$ AS interval_q \gset
SELECT 'interval predicate', pg_temp.derived_same(:'interval_q'),
	coalesce((jsonb_path_query_first(pg_temp.derived_plan(:'interval_q'), '$.**."Answered From Stored Aggregates"') #>> '{}')::int8, 0) =
		(SELECT sum(granules) FROM sift.parts('events_col') WHERE level > 0);
DROP INDEX events_pa;

SET sift.test_limits = 'preagg_off_max=32';
CREATE INDEX events_pa ON events USING sift_preagg (vendor_id) INCLUDE (amount) WITH (granularity = 'part');
SELECT 'empty ranges', workers_launched = 2, parts_written = 0,
	NOT EXISTS (SELECT FROM sift.parts('events_pa')),
	pg_temp.derived_same('SELECT vendor_id, count(*), sum(amount) FROM events GROUP BY 1')
FROM sift._test_build_stats();
RESET sift.test_limits;

ALTER TABLE facts SET (parallel_workers = 0);
CREATE INDEX facts_pa ON facts USING sift_preagg (vendor_id)
WITH (populate = 'async', granularity = 'granule', unnest = 'doc.items', dims = 'category',
	measures = 'count(*), sum(score)',
	list_lookup = 'vendor_id -> vendors(id, kind) | category_map(kind, raw_key=key) -> (category)');
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT pg_stat_get_numscans('category_map'::regclass) AS serial_lookup_scans \gset
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT 'serial lookup refresh', state = 'ready',
	pg_stat_get_numscans('category_map'::regclass) - :serial_lookup_scans = 1,
	(SELECT count(*) FROM sift.parts('facts_pa')) = (SELECT count(*) FROM sift.parts('facts_col') WHERE level > 0)
FROM sift.status('facts_pa');
DROP INDEX facts_pa;
ALTER TABLE facts SET (parallel_workers = 2);

CREATE INDEX facts_proj ON facts USING sift_proj (amount) INCLUDE (vendor_id);
SELECT 'parallel projection temp', workers_launched = 2, ambuild_temp_files = 2, ambuild_temp_bytes > 0
FROM sift._test_build_stats();

CREATE TABLE typed (id int, vendor_id int, amount int, doc jsonb)
WITH (parallel_workers = 0, autovacuum_enabled = off);
INSERT INTO typed
SELECT i, 1, 1, jsonb_build_object('items', jsonb_build_array(
	jsonb_build_object('key', 'x', 'score', 3, 'spare', CASE WHEN i = 132 THEN '"bad"'::jsonb ELSE '1'::jsonb END)))
FROM generate_series(1, 384) i;
VACUUM (FREEZE, ANALYZE) typed;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE INDEX typed_col ON typed USING sift_col (id, vendor_id, amount, doc)
WITH (key_order = 'id', preagg = 'off', paths = 'doc.items[]{key astext, score float8, spare float8}');
CREATE INDEX typed_pa ON typed USING sift_preagg (vendor_id)
WITH (granularity = 'granule', unnest = 'doc.items', measures = 'count(*), sum(score)');
SELECT $$SELECT t.vendor_id, count(*), sum(x.score) FROM typed t,
	jsonb_to_recordset(doc->'items') x(score float8, spare float8) GROUP BY 1$$ AS typed_q \gset
CREATE FUNCTION pg_temp.invalid_float(q text) RETURNS bool LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE q;
	RETURN false;
EXCEPTION WHEN invalid_text_representation THEN
	RETURN SQLERRM = 'invalid input syntax for type double precision: "bad"';
END $$;
SELECT 'unused typed recordset child', pg_temp.invalid_float(:'typed_q');
DROP INDEX typed_pa;

CREATE INDEX typed_pa ON typed USING sift_preagg (vendor_id)
WITH (granularity = 'granule', unnest = 'doc.items', dims = 'category', measures = 'count(*), sum(score)',
	list_lookup = 'vendor_id -> vendors(id, kind) | category_map(kind, raw_key=key) -> (category)')
WHERE amount > 0;
SELECT $$WITH mapped AS NOT MATERIALIZED (
	SELECT t.id, t.vendor_id, m.category, m.score
	FROM typed t JOIN vendors v ON v.id = t.vendor_id
	JOIN LATERAL (
		SELECT cm.category, i.score
		FROM jsonb_to_recordset(t.doc->'items') i(key text, score float8)
		LEFT JOIN LATERAL (SELECT category FROM category_map
			WHERE kind = v.kind AND raw_key = i.key LIMIT 1) cm ON true
	) m ON true
	WHERE t.amount > 0 AND m.category IS NOT NULL
)
SELECT vendor_id, category, count(DISTINCT id), avg(score)
FROM (SELECT id, vendor_id, category, avg(score) AS score FROM mapped GROUP BY 1, 2, 3) facts
GROUP BY 1, 2$$ AS typed_lookup_q \gset
CREATE FUNCTION pg_temp.lookup_cubes(regclass, OUT part_gen bigint, OUT granules int, OUT covered int,
	OUT keys_ok bool, OUT bytes bigint) RETURNS SETOF record
AS '$libdir/pg_sift', 'sift_test_derived_list_cubes' LANGUAGE C STRICT;
SELECT 'lookup skipped granule', granules = 3, covered = 2, pg_temp.derived_clean('typed_pa'),
	pg_temp.derived_same(:'typed_lookup_q')
FROM pg_temp.lookup_cubes('typed_pa');

CREATE TABLE dv_facts (id int, kind int, amount int) WITH (autovacuum_enabled = off);
INSERT INTO dv_facts SELECT i, i % 4, i FROM generate_series(1, 8192) i;
VACUUM (FREEZE, ANALYZE) dv_facts;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE INDEX dv_col ON dv_facts USING sift_col (id, kind, amount)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
DELETE FROM dv_facts WHERE (id - 1) % 64 = 0;
ALTER INDEX dv_col SET (track_changes = 'off');
VACUUM dv_facts;
CREATE INDEX dv_pa ON dv_facts USING sift_preagg (kind) INCLUDE (amount) WITH (granularity = 'part');
SELECT manifest_version AS dv_before FROM sift._test_f2_meta('dv_col') \gset
SELECT manifest_version AS dv_pa_before FROM sift._test_f2_meta('dv_pa') \gset
SELECT part_id, part_gen FROM sift.parts('dv_col') \gset
DELETE FROM dv_facts WHERE id = 2;
SELECT 'in-place DV append', sift._test_f2_dv_append('dv_col', :part_id, NULL, :part_gen, 0, 1);
SELECT 'DV manifest unchanged', manifest_version = :dv_before,
	(SELECT sum(dead_rows) = 129 FROM sift.parts('dv_col'))
FROM sift._test_f2_meta('dv_col');
SELECT sift.maintain('dv_pa') \g /dev/null
SELECT manifest_version AS dv_pa_after FROM sift._test_f2_meta('dv_pa') \gset
SELECT part_gen AS dv_pa_gen_after FROM sift.parts('dv_pa') \gset
SELECT sift.maintain('dv_pa') \g /dev/null
SELECT manifest_version AS dv_pa_settled FROM sift._test_f2_meta('dv_pa') \gset
SELECT sift.maintain('dv_pa') \g /dev/null
SELECT 'DV refresh', :dv_pa_after > :dv_pa_before,
	(SELECT count(*) = 1 AND bool_and(part_gen = :dv_pa_gen_after) FROM sift.parts('dv_pa'))
	AND manifest_version = :dv_pa_settled,
	pg_temp.derived_same('SELECT kind, count(*), sum(amount) FROM dv_facts GROUP BY kind')
FROM sift._test_f2_meta('dv_pa');

CREATE TABLE patch_facts (id int PRIMARY KEY, kind int, amount int, memo int) USING sift_table
WITH (autovacuum_enabled = off);
SELECT sift.table_set_option('patch_facts', 'preagg', 'off') \g /dev/null
INSERT INTO patch_facts SELECT i, i % 4, i, 0 FROM generate_series(1, 1024) i;
VACUUM (FREEZE, ANALYZE) patch_facts;
UPDATE patch_facts SET memo = 1 WHERE id = 1;
CREATE INDEX patch_pa ON patch_facts USING sift_preagg (kind) INCLUDE (amount) WITH (granularity = 'part');
SELECT manifest_version AS patch_before FROM sift._test_f2_meta('patch_facts') \gset
SELECT manifest_version AS patch_pa_before FROM sift._test_f2_meta('patch_pa') \gset
SELECT part_gen AS patch_pa_gen_before FROM sift.parts('patch_pa') \gset
UPDATE patch_facts SET amount = 994 WHERE id = 2;
SELECT 'tail delta manifest unchanged', manifest_version = :patch_before FROM sift._test_f2_meta('patch_facts');
SELECT sift.maintain('patch_pa') \g /dev/null
SELECT manifest_version AS patch_pa_after FROM sift._test_f2_meta('patch_pa') \gset
SELECT sift.maintain('patch_pa') \g /dev/null
SELECT 'tail delta refresh',
	:patch_pa_after > :patch_pa_before
	AND (SELECT manifest_version = :patch_pa_after FROM sift._test_f2_meta('patch_pa'))
	AND (SELECT count(*) = 2 AND bool_or(part_gen <> :patch_pa_gen_before) AND bool_or(part_gen = :patch_pa_gen_before) FROM sift.parts('patch_pa'))
	AND (SELECT (compat_flags & (1::bigint << 31)) <> 0 FROM sift._test_f2_meta_caps('patch_pa')),
	pg_temp.derived_same('SELECT kind, count(*), sum(amount) FROM patch_facts GROUP BY kind');
DROP TABLE patch_facts, dv_facts;
RESET sift.test_limits;

\set days 1
\set planned 0
\set available 0
\ir test/common/sql/col/f2/derived_daily.sql
SELECT count(*) AS reset FROM sift._test_mem_highwater(true) \gset
\ir test/common/sql/col/f2/derived_daily_build.sql
SELECT 'single part memory', count(*) = 1 FROM sift._test_mem_highwater()
WHERE scope = 'preagg_par_build' AND begins = 1 AND peak BETWEEN 1 AND budget;
DROP TABLE daily, native;

\set days 16
\set planned 2
\set available 1
\ir test/common/sql/col/f2/derived_daily.sql
SET temp_file_limit = 0;
\ir test/common/sql/col/f2/derived_daily_build.sql
RESET temp_file_limit;
DROP TABLE daily, native;

DROP TABLE typed, events;
DROP TABLE facts, vendors, category_map, preagg_wal_mark;
DROP EXTENSION pg_sift_test, pg_walinspect;

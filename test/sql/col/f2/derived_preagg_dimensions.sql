\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET timezone = 'Asia/Kathmandu';

CREATE TABLE observations (id int, t timestamp, d date, z timestamptz, u uuid, b bytea, n numeric(12, 2), amount int);
INSERT INTO observations
SELECT i, t, t::date, t AT TIME ZONE 'UTC',
	CASE WHEN i % 17 <> 0 THEN md5((i % 7)::text)::uuid END,
	CASE WHEN i % 19 <> 0 THEN (ARRAY['\x'::bytea, '\x00', '\x00ff', '\xff00'])[1 + i % 4] END,
	CASE WHEN i % 23 <> 0 THEN (i % 11 - 5) / 100.0 END, i % 19 - 9
FROM generate_series(1, 32000) i
CROSS JOIN LATERAL (SELECT CASE i % 29 WHEN 0 THEN '-infinity'::timestamp WHEN 1 THEN 'infinity'::timestamp
	WHEN 2 THEN NULL ELSE timestamp '1968-12-29 23:59:45' + (i % 80) * interval '9 days 7 hours 19 minutes' END AS t) s;
VACUUM (FREEZE, ANALYZE) observations;
CREATE INDEX observations_base ON observations USING sift_col (id, t, d, z, u, b, n, amount) WITH (key_order = 'id', preagg = 'off');

CREATE FUNCTION pg_temp.check_trunc(source text, stored_unit text, query_units text[], use_index bool DEFAULT true) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	unit text;
	q text;
	ok boolean := true;
BEGIN
	EXECUTE format('CREATE INDEX observations_period ON observations USING sift_preagg (date_trunc(%L, %s)) INCLUDE (amount) WITH (granularity = ''global'')', stored_unit, source);
	FOREACH unit IN ARRAY query_units LOOP
		q := format('SELECT date_trunc(%L, %s), count(*), sum(amount) FROM observations GROUP BY 1 ORDER BY 1', unit, source);
		ok := ok AND pg_temp.derived_same(q, true) AND pg_temp.derived_uses(pg_temp.derived_plan(q), 'observations_period') = use_index;
	END LOOP;
	DROP INDEX observations_period;
	RETURN ok;
END $$;

WITH inputs(source) AS (VALUES ('t'), ('d::timestamp'), ('z AT TIME ZONE ''Etc/UTC''')),
	units(unit) AS (VALUES ('minute'), ('hour'), ('day'), ('week'), ('month'), ('quarter'), ('year'))
SELECT source, bool_and(pg_temp.check_trunc(source, unit, ARRAY[unit]))
FROM inputs CROSS JOIN units GROUP BY source ORDER BY source;
SELECT 'coarser buckets', pg_temp.check_trunc('t', 'hour', ARRAY['day', 'week', 'month', 'quarter', 'year']),
	pg_temp.check_trunc('d::timestamp', 'day', ARRAY['month', 'quarter', 'year']),
	pg_temp.check_trunc('d::timestamp', 'month', ARRAY['quarter', 'year']),
	pg_temp.check_trunc('z AT TIME ZONE ''Etc/UTC''', 'month', ARRAY['quarter', 'year']),
	pg_temp.check_trunc('t', 'quarter', ARRAY['year']);

SET timezone = 'America/St_Johns';
SELECT 'date cast across the epoch', pg_temp.check_trunc('d::timestamp', 'day', ARRAY['day', 'month', 'year']);
CREATE TABLE events (id int, d date, amount int);
INSERT INTO events SELECT id, d, amount FROM observations;
VACUUM (FREEZE, ANALYZE) events;
SET sift.test_create_format1 = on;
CREATE INDEX events_col ON events USING sift_col (id, d, amount);
SET sift.test_create_format1 = off;
SELECT $$SELECT date_trunc('month', d::timestamp), count(*), sum(amount)
	FROM events GROUP BY 1 ORDER BY 1$$ AS format1_q \gset
SELECT 'Format 1 date cast', (SELECT major = 1 FROM sift.index_format('events_col')),
	pg_temp.derived_same(:'format1_q', true), pg_temp.derived_uses(pg_temp.derived_plan(:'format1_q'), 'events_col');
DROP TABLE events;
SET timezone = 'Asia/Kathmandu';

SELECT 'incompatible buckets', pg_temp.check_trunc('t', 'month', ARRAY['week'], false),
	pg_temp.check_trunc('t', 'day', ARRAY['hour'], false),
	pg_temp.check_trunc('t', 'year', ARRAY['quarter'], false);

CREATE INDEX observations_keys ON observations USING sift_preagg (u, b, n)
	WITH (granularity = 'global', measures = 'count(*), sum(amount), count(DISTINCT u), count(DISTINCT b), count(DISTINCT n)', sketches = 'hll(u)');
SELECT $$SELECT u, b, n, count(*), sum(amount) FROM observations GROUP BY 1, 2, 3 ORDER BY 1, 2, 3$$ AS keys_q,
	$$SELECT count(DISTINCT u), count(DISTINCT b), count(DISTINCT n), sift.approx_count_distinct(u) FROM observations$$ AS dist_q \gset
SELECT 'group keys', pg_temp.derived_same(:'keys_q', true), pg_temp.derived_uses(pg_temp.derived_plan(:'keys_q'), 'observations_keys');
SELECT 'distinct and HLL', pg_temp.derived_same(:'dist_q'), pg_temp.derived_uses(pg_temp.derived_plan(:'dist_q'), 'observations_keys');
SELECT 'index integrity', pg_temp.derived_clean('observations_keys');

CREATE TABLE native_samples (unused int, u uuid, b bytea, n numeric(12, 2), amount int) USING sift_table;
INSERT INTO native_samples SELECT id, u, b, n, amount FROM observations;
VACUUM (FREEZE, ANALYZE) native_samples;
ALTER TABLE native_samples DROP COLUMN unused;
CREATE INDEX native_keys ON native_samples USING sift_preagg (u, b, n)
	WITH (granularity = 'global', measures = 'sum(amount), count(DISTINCT b)', sketches = 'hll(u)');
SELECT replace(:'keys_q', 'observations', 'native_samples') AS native_keys_q,
	$$SELECT count(DISTINCT b), sift.approx_count_distinct(u) FROM native_samples$$ AS native_dist_q \gset
SELECT 'native group keys', pg_temp.derived_same(:'native_keys_q', true), pg_temp.derived_uses(pg_temp.derived_plan(:'native_keys_q'), 'native_keys');
SELECT 'native sketches', pg_temp.derived_same(:'native_dist_q'), pg_temp.derived_uses(pg_temp.derived_plan(:'native_dist_q'), 'native_keys');
SELECT 'native index integrity', pg_temp.derived_clean('native_keys');
CREATE FUNCTION pg_temp.derived_scanned(q text) RETURNS boolean LANGUAGE sql AS $$
	SELECT coalesce(bool_or((node #>> '{Sift,Granules,Scanned}')::int > 0), false)
	FROM pg_temp.derived_nodes(pg_temp.derived_plan(q)) AS n(node)
$$;

CREATE TABLE number_samples (id int, n numeric(18, 2), wide_n numeric(25, 2), amount int);
INSERT INTO number_samples
SELECT id, CASE WHEN id = 1 THEN 'NaN'::numeric ELSE n END,
	CASE WHEN id = 2 THEN 12345678901234567890123.45 ELSE n END, amount
FROM observations;
VACUUM (FREEZE, ANALYZE) number_samples;
CREATE INDEX number_base ON number_samples USING sift_col (id, n, wide_n, amount) WITH (key_order = 'id', preagg = 'off');
CREATE INDEX number_keys ON number_samples USING sift_preagg (n) INCLUDE (amount) WITH (granularity = 'granule');
SELECT $$SELECT n, count(*), sum(amount) FROM number_samples GROUP BY 1 ORDER BY 1$$ AS nan_q,
	$$SELECT wide_n, count(*), sum(amount) FROM number_samples GROUP BY 1 ORDER BY 1$$ AS overflow_q \gset
SELECT 'NaN group fallback', pg_temp.derived_same(:'nan_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'nan_q'), 'number_keys'), pg_temp.derived_scanned(:'nan_q');
SELECT 'wide numeric group fallback', pg_temp.derived_same(:'overflow_q', true), pg_temp.derived_scanned(:'overflow_q');

DROP INDEX observations_keys, native_keys, observations_base;
INSERT INTO observations (id, b, amount)
SELECT i * 997, decode(string_agg(md5(i::text || ':' || j), '' ORDER BY j), 'hex'), -100
FROM generate_series(1, 32) i CROSS JOIN generate_series(1, 1250) j GROUP BY i;
INSERT INTO native_samples (b, amount)
SELECT samples.b, samples.amount FROM observations
CROSS JOIN LATERAL (VALUES (observations.b, -100), ('\x00'::bytea, 1)) samples(b, amount)
WHERE observations.amount = -100 ORDER BY id, samples.amount;
VACUUM (FREEZE, ANALYZE) observations, native_samples;
CREATE INDEX observations_base ON observations USING sift_col (id, b, amount) WITH (key_order = 'id', preagg = 'off');
CREATE INDEX observations_partial ON observations USING sift_preagg (b) INCLUDE (amount)
	WITH (granularity = 'global') WHERE amount >= 0;
CREATE INDEX native_partial ON native_samples USING sift_preagg (b) INCLUDE (amount)
	WITH (granularity = 'global') WHERE amount >= 0;
SELECT $$SELECT b, count(*), sum(amount) FROM observations WHERE amount >= 0 GROUP BY 1 ORDER BY 1$$ AS partial_q \gset
SELECT replace(:'partial_q', 'observations', 'native_samples') AS native_partial_q \gset
SELECT 'heap partial bytes', pg_temp.derived_same(:'partial_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'partial_q'), 'observations_partial');
SELECT 'native partial bytes', pg_temp.derived_same(:'native_partial_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'native_partial_q'), 'native_partial');
SELECT 'partial dictionaries stay small', bool_and(data_bytes BETWEEN 1 AND 65535)
FROM (VALUES ('observations_partial'::regclass), ('native_partial'::regclass)) AS indexes(idx)
CROSS JOIN LATERAL sift.status(idx);
SELECT 'partial index integrity', pg_temp.derived_clean('observations_partial', 'native_partial');
DROP INDEX native_partial;
CREATE INDEX native_granule ON native_samples USING sift_preagg (b) INCLUDE (amount) WITH (granularity = 'granule');
SELECT $$SELECT b, count(*), sum(amount) FROM native_samples GROUP BY 1 ORDER BY 1$$ AS wide_bytes_q \gset
SELECT 'native wide bytea fallback', pg_temp.derived_same(:'wide_bytes_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'wide_bytes_q'), 'native_granule'), pg_temp.derived_scanned(:'wide_bytes_q');

DROP INDEX number_keys, native_granule;
CREATE FUNCTION pg_temp.check_group_merge(table_name regclass, key_name name, q text, grain text, used bool) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	ok boolean;
BEGIN
	EXECUTE format('CREATE INDEX orders_rollup ON %s USING sift_preagg (%I) INCLUDE (amount) WITH (granularity = %L)',
		table_name, key_name, grain);
	ok := pg_temp.derived_same(q, true) AND pg_temp.derived_uses(pg_temp.derived_plan(q), 'orders_rollup') = used
		AND pg_temp.derived_scanned(q) AND pg_temp.derived_clean('orders_rollup');
	DROP INDEX orders_rollup;
	RETURN ok;
END $$;
SELECT grain, pg_temp.check_group_merge('number_samples', 'n', :'nan_q', grain, false) AS nan_group,
	pg_temp.check_group_merge('number_samples', 'n', :'overflow_q', grain, false) AS wide_numeric,
	pg_temp.check_group_merge('native_samples', 'b', :'wide_bytes_q', grain, true) AS wide_bytes
FROM (VALUES ('part'), ('global')) AS grains(grain);
DROP TABLE observations, native_samples, number_samples;

SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '1MB';
SET temp_file_limit = 0;

SELECT format('CREATE TABLE image_%s (id int, u uuid, b bytea, keep bool) WITH (autovacuum_enabled = off)', n)
FROM (VALUES (4096), (8192)) AS sizes(n) \gexec
SELECT format($load$
	INSERT INTO image_%s
	SELECT i, CASE WHEN i %% 23 <> 0 THEN md5((i %% 9 + 8 * (i > %s / 2)::int)::text)::uuid END,
		CASE WHEN i %% 29 <> 0 THEN (ARRAY['\xff', '\x', '\x00ff', '\x00']::bytea[])[1 + i %% 4] END,
		i %% 5 <> 0
	FROM generate_series(1, %s) AS i
$load$, n, n, n)
FROM (VALUES (4096), (8192)) AS sizes(n) \gexec
VACUUM (FREEZE, ANALYZE) image_4096, image_8192;

CREATE INDEX base_4096 ON image_4096 USING sift_col (id, u, b, keep)
	WITH (key_order = 'id', track_changes = 'ctid', preagg = 'off');
CREATE INDEX base_8192 ON image_8192 USING sift_col (id, u, b, keep)
	WITH (key_order = 'id', track_changes = 'ctid', preagg = 'off');
DELETE FROM image_4096 WHERE id IN (2, 65);
DELETE FROM image_8192 WHERE id IN (2, 65);
ALTER INDEX base_4096 SET (track_changes = 'off');
ALTER INDEX base_8192 SET (track_changes = 'off');
VACUUM image_4096, image_8192;

CREATE FUNCTION pg_temp.build_images(n int, grain text)
RETURNS TABLE (scanned bigint, temp_bytes bigint, grouped bool, distinct_counts bool) LANGUAGE plpgsql AS $$
DECLARE
	src text := 'image_' || n;
	base text := 'base_' || n;
	idx text := 'pa_' || n;
	q text;
	plan jsonb;
BEGIN
	IF NOT (SELECT sum(rows) = n AND sum(dead_rows) = 2 AND bool_and(has_dv)
		FROM sift.parts(base::regclass)) THEN
		RAISE EXCEPTION 'expected settled deletes in the immutable rows';
	END IF;
	PERFORM sift.stats_reset();
	EXECUTE format('CREATE INDEX %I ON %I USING sift_preagg (u, b)
		WITH (granularity = %L, measures = %L) WHERE keep', idx, src, grain,
		'count(*), count(DISTINCT u), count(DISTINCT b)');
	SELECT value INTO scanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
	SELECT ambuild_temp_bytes INTO temp_bytes FROM sift._test_build_stats();
	FOR q IN VALUES (format('SELECT u, b, count(*) FROM %I WHERE keep GROUP BY u, b', src)),
		(format('SELECT u, count(DISTINCT b) AS nb, count(DISTINCT u) AS nu FROM %I WHERE keep GROUP BY u', src))
	LOOP
		plan := pg_temp.derived_plan(q);
		IF NOT (pg_temp.derived_uses(plan, idx) AND coalesce(
			(jsonb_path_query_first(plan, '$.**."Answered From Stored Aggregates"') #>> '{}')::int > 0, false)) THEN
			RAISE EXCEPTION 'expected a stored aggregate via % for %: %', idx, q, plan;
		END IF;
		EXECUTE 'CREATE TEMP TABLE image_actual ON COMMIT DROP AS ' || q;
		PERFORM set_config('sift.enable_agg', 'off', true), set_config('sift.enable_scan', 'off', true);
		EXECUTE format('SELECT NOT EXISTS ((%s EXCEPT ALL SELECT * FROM image_actual)
			UNION ALL (SELECT * FROM image_actual EXCEPT ALL %s))', q, q) INTO distinct_counts;
		PERFORM set_config('sift.enable_agg', 'on', true), set_config('sift.enable_scan', 'on', true);
		DROP TABLE image_actual;
		grouped := coalesce(grouped, distinct_counts);
	END LOOP;
	IF NOT pg_temp.derived_clean(idx::regclass) THEN
		RAISE EXCEPTION 'invalid preaggregate %', idx;
	END IF;
	EXECUTE format('DROP INDEX %I', idx);
	RETURN NEXT;
END $$;

SELECT n, grain, result.*
FROM (VALUES (4096), (8192)) AS sizes(n)
CROSS JOIN (VALUES ('global'), ('granule')) AS modes(grain)
CROSS JOIN LATERAL pg_temp.build_images(n, grain) AS result
ORDER BY n, grain;
CREATE INDEX image_refresh ON image_8192 USING sift_preagg (u, b)
	WITH (granularity = 'granule', refresh = 'manual', measures = 'count(*), sum(id), count(DISTINCT b)') WHERE keep;
SELECT 'batches', count(*) > 1 FROM sift.parts('image_refresh');
ALTER INDEX base_8192 SET (track_changes = 'ctid');
DELETE FROM image_8192 WHERE id IN (129, 7001);
ALTER INDEX base_8192 SET (track_changes = 'off');
VACUUM image_8192;
SELECT sift.stats_reset() \g /dev/null
SELECT sift.maintain('image_refresh') \g /dev/null
SELECT $$SELECT u, count(DISTINCT b) FROM image_8192 WHERE keep GROUP BY u$$ AS image_q \gset
SELECT 'refresh', value BETWEEN 1 AND 128, pg_temp.derived_clean('image_refresh'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'image_q'), 'image_refresh'), pg_temp.derived_same(:'image_q')
FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';

DROP TABLE image_4096, image_8192;
DROP EXTENSION pg_sift_test, pg_sift;

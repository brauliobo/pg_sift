-- The vectorized expressions, the calendar steps, the streaming aggregate and the compute threads answer as PostgreSQL does. Each case prints whether the rows (or the error) with
-- sift.enable_agg on and off agree, and the Sift node that ran it. IN over a computed numeric is typed by its result (scale, width); a NaN of a numeric counts in count(x) and makes the sum,
-- the average and the max NaN; date_trunc or date_bin of a GROUP BY that is not the last key is no stream; a nested calendar call of a timestamptz on two clocks keeps the inner step; the epoch
-- of a timestamp past 294246 AD, which no 64-bit numeric holds, has 4 decimals as PostgreSQL's numeric division gives. PostgreSQL refuses an infinity in numeric(p, s); a row comparison
-- of two temporal types is the heap's. IN over EXTRACT(YEAR or EPOCH) of an infinite timestamp or date matches an infinite constant and no finite one, a NULL, NaN or an empty list as
-- PostgreSQL does.
-- requires: build col
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET timezone = 'America/Sao_Paulo';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.test_limits = 'f2_granule_rows=1024';
\ir test/common/sql/agg/base.sql
\ir test/common/sql/agg/same.sql
CREATE FUNCTION sift_node(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config(s, 'false', true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
	RETURN (SELECT p #>> '{}' FROM jsonb_path_query(j, 'lax $.**."Custom Plan Provider"') p WHERE p #>> '{}' LIKE 'Sift %' LIMIT 1);
END $$;
CREATE FUNCTION threaded(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO j;
	RETURN coalesce(jsonb_path_query_first(j, '$.**."Folded By Threads"')::bigint, 0) > 0;
END $$;

CREATE TABLE ex (id int, g int, a numeric(10,2), b numeric(10,2), w numeric(30,2), ts timestamp, tz timestamptz) WITH (autovacuum_enabled = false);
INSERT INTO ex SELECT i, i % 7, CASE WHEN i % 97 = 0 THEN 'NaN' ELSE (i % 400) / 4.0 END, (i % 9) / 4.0, (i % 300) / 8.0,
	timestamp '2024-03-01' + make_interval(mins => i * 37), timestamptz '2024-03-01 00:00+00' + make_interval(mins => i * 37)
FROM generate_series(1, 6000) i;
INSERT INTO ex (id, g, b, w, ts) VALUES (6001, 1, 1, 1, timestamp '294270-06-01'), (6002, 2, 1, 1, timestamp '294000-06-01');
CREATE INDEX ex_col ON ex USING sift_col (id, g, a, b, w, ts, tz) WITH (key_order = 'ts, g');
VACUUM (FREEZE, ANALYZE) ex;

CREATE TABLE cases (n serial, label text, q text);
INSERT INTO cases (label, q) VALUES
 ('IN of a sum', 'SELECT date_trunc(''day'', ts) d, count(*) FILTER (WHERE b + b IN (1, 2.5, 4)) FROM ex WHERE ts < ''3000-01-01'' GROUP BY 1 ORDER BY 1'),
 ('IN of abs', 'SELECT date_trunc(''day'', ts) d, count(*) FILTER (WHERE abs(b) IN (1, 1.25)) FROM ex WHERE ts < ''3000-01-01'' GROUP BY 1 ORDER BY 1'),
 ('IN of a negation', 'SELECT date_trunc(''day'', ts) d, count(*) FILTER (WHERE -b IN (-1, -1.25)) FROM ex WHERE ts < ''3000-01-01'' GROUP BY 1 ORDER BY 1'),
 ('IN of a CASE', 'SELECT date_trunc(''day'', ts) d, count(*) FILTER (WHERE CASE WHEN g > 3 THEN b ELSE b + 1 END IN (1, 2.25)) FROM ex WHERE ts < ''3000-01-01'' GROUP BY 1 ORDER BY 1'),
 ('IN of a COALESCE', 'SELECT date_trunc(''day'', ts) d, count(*) FILTER (WHERE coalesce(b, w) IN (1, 1.25)) FROM ex WHERE ts < ''3000-01-01'' GROUP BY 1 ORDER BY 1'),
 ('IN of a wide product', 'SELECT date_trunc(''day'', ts) d, count(*) FILTER (WHERE w * b IN (0, 1.5, 3.125)) FROM ex WHERE ts < ''3000-01-01'' GROUP BY 1 ORDER BY 1'),
 ('stream NaN aggregates', 'SELECT date_trunc(''day'', ts) d, count(a), sum(a), min(a), max(a), avg(a) FROM ex WHERE ts < ''3000-01-01'' GROUP BY 1 ORDER BY 1'),
 ('stream date_trunc key first', 'SELECT date_trunc(''day'', ts) d, g, count(*) FROM ex WHERE ts < ''3000-01-01'' GROUP BY 1, 2 ORDER BY 1, 2'),
 ('nested calendar on two clocks', 'SELECT g, count(*) FROM ex WHERE date_trunc(''day'', date_trunc(''hour'', tz, ''UTC'')) = timestamptz ''2024-03-05 00:00-03'' GROUP BY g'),
 ('nested calendar on one clock', 'SELECT g, count(*) FROM ex WHERE date_trunc(''day'', date_trunc(''hour'', tz)) = timestamptz ''2024-03-05 00:00-03'' GROUP BY g'),
 ('epoch of a timestamp', 'SELECT date_trunc(''day'', ts) d, count(*) FILTER (WHERE extract(epoch FROM ts) > 0) FROM ex WHERE ts < ''3000-01-01'' GROUP BY 1 ORDER BY 1');
SELECT n, label, same(q), sift_node(q) FROM cases ORDER BY n;
SELECT same(q), sift_node(q) FROM (VALUES ('SELECT date_trunc(''day'', ts) d, count(*) FILTER (WHERE extract(epoch FROM ts) > 0) FROM ex GROUP BY 1 ORDER BY 1')) v(q);

-- numeric(p, s): PostgreSQL refuses an infinity whatever the path, and a NaN answers alike on a narrow and a wide leaf
CREATE TABLE nh (id int, g int, n numeric(10,2), w numeric(30,2)) WITH (autovacuum_enabled = false);
INSERT INTO nh SELECT i, i % 5, CASE WHEN i % 50 = 0 THEN 'NaN' ELSE i / 4.0 END, CASE WHEN i % 60 = 0 THEN 'NaN' ELSE i / 8.0 END FROM generate_series(1, 3000) i;
CREATE INDEX nh_col ON nh USING sift_col (id, g, n, w);
CREATE TABLE nt USING sift_table AS SELECT * FROM nh;
VACUUM (FREEZE, ANALYZE) nh, nt;
CREATE FUNCTION refusal(stmt text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE stmt;
	RETURN 'stored';
EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE;
END $$;
SELECT s, refusal(s) FROM (VALUES ('INSERT INTO nh VALUES (1, 1, ''Infinity'', 1)'), ('INSERT INTO nh VALUES (1, 1, 1, ''-Infinity'')'), ('UPDATE nh SET w = ''Infinity'' WHERE id = 1'),
	('INSERT INTO nt VALUES (1, 1, ''-Infinity'', 1)'), ('INSERT INTO nt VALUES (1, 1, 1, ''Infinity'')')) v(s);
DELETE FROM cases;
INSERT INTO cases (label, q) VALUES
 ('narrow NaN compare', 'SELECT g, count(*) FROM nh WHERE n > 100 GROUP BY g'),
 ('narrow NaN equal', 'SELECT g, count(*) FROM nh WHERE n = ''NaN'' GROUP BY g'),
 ('wide NaN compare', 'SELECT g, count(*) FROM nh WHERE w > 100 GROUP BY g'),
 ('wide NaN equal', 'SELECT g, count(*), max(w) FROM nh WHERE w = ''NaN'' OR w < 3 GROUP BY g'),
 ('table wide NaN', 'SELECT g, count(*) FROM nt WHERE w >= 50 GROUP BY g');
SELECT n, label, same(q), sift_node(q) FROM cases ORDER BY n;

-- IN and NOT IN over EXTRACT(YEAR or EPOCH) of a timestamp, a timestamptz and a date with infinite rows: an infinity in the list, a finite constant at the int64 bounds the infinite rows
-- are computed as, NULL, NaN and an empty list, in the FILTER of a streaming aggregate
CREATE TABLE xi (id int, ts timestamp, tz timestamptz, d date) WITH (autovacuum_enabled = false);
INSERT INTO xi SELECT i, CASE i % 50 WHEN 0 THEN 'infinity' WHEN 1 THEN '-infinity' WHEN 2 THEN NULL ELSE timestamp '2020-01-01' + make_interval(days => i) END,
	CASE i % 50 WHEN 0 THEN 'infinity' WHEN 1 THEN '-infinity' WHEN 2 THEN NULL ELSE timestamptz '2020-01-01 00:00+00' + make_interval(days => i) END,
	CASE i % 50 WHEN 0 THEN 'infinity' WHEN 1 THEN '-infinity' WHEN 2 THEN NULL ELSE date '2020-01-01' + i END
FROM generate_series(1, 3000) i;
CREATE INDEX xi_col ON xi USING sift_col (id, ts, tz, d) WITH (key_order = 'ts');
VACUUM (FREEZE, ANALYZE) xi;
DELETE FROM cases;
INSERT INTO cases (label, q) SELECT replace(f, '@', e), format('SELECT date_trunc(''day'', ts) d, count(*) FILTER (WHERE %s) FROM xi GROUP BY 1 ORDER BY 1', replace(f, '@', e)) FROM (VALUES
 ('extract(year FROM ts)'), ('extract(epoch FROM ts)'), ('extract(year FROM tz)'), ('extract(epoch FROM d)'), ('extract(year FROM d)')) x(e), (VALUES
 ('@ IN (2020, 2021)'),
 ('@ IN (''Infinity'', 2021)'),
 ('@ IN (''-Infinity'')'),
 ('@ IN (9223372036854775807, -9223372036854775808)'),
 ('@ IN (9223372036854.775807, -9223372036854.775808)'),
 ('@ NOT IN (2021, 2022)'),
 ('@ NOT IN (''Infinity'', ''-Infinity'')'),
 ('@ NOT IN (2021, NULL)'),
 ('@ IN (2021, NULL)'),
 ('@ IN (2021, ''NaN'')'),
 ('@ NOT IN (''NaN'')'),
 ('@ = ANY (''{}''::numeric[])'),
 ('@ <> ALL (''{}''::numeric[])')) v(f);
SELECT n, label, same(q), sift_node(q) FROM cases ORDER BY n;

-- a row comparison of a date key against a timestamp, of a timestamptz key against a timestamp
CREATE TABLE rx (tz timestamptz, d date, id int4) WITH (autovacuum_enabled = false);
INSERT INTO rx SELECT t, t::date, i FROM generate_series(1, 3000) i, LATERAL (SELECT timestamp '2020-01-01' + make_interval(hours => i * 7)) x(t);
CREATE INDEX rx_d ON rx USING sift_col (d, id) WITH (key_order = 'd, id');
CREATE INDEX rx_tz ON rx USING sift_col (tz, id) WITH (key_order = 'tz, id');
VACUUM (ANALYZE) rx;
CREATE FUNCTION colq(q text, col bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_col_scan', col::text, true);
	PERFORM set_config('sift.enable_agg', col::text, true);
	PERFORM set_config('enable_seqscan', (NOT col)::text, true);
	EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t))::text, ''[]'') FROM (%s) t', q) INTO r;
	RETURN r;
END $$;
SELECT k, colq(q, true) = colq(q, false) AS same FROM (VALUES
 (1, 'SELECT d, id FROM rx WHERE (d, id) > (timestamp ''2021-03-01 12:00'', 5) ORDER BY d, id LIMIT 20'),
 (2, 'SELECT tz, id FROM rx WHERE (tz, id) > (timestamp ''2021-03-01 00:00'', 5) ORDER BY tz, id LIMIT 20'),
 (3, 'SELECT count(*), max(id) FROM rx WHERE (d, id) <= (timestamptz ''2021-03-01 12:00+00'', 5)'),
 (4, 'SELECT tz, id FROM rx WHERE (tz, id) >= (date ''2021-03-01'', 5) ORDER BY tz, id LIMIT 20'),
 (5, 'SELECT d, id FROM rx WHERE (d, id) > (date ''2021-03-01'', 5) ORDER BY d, id LIMIT 20')) v(k, q) ORDER BY k;

-- the compute threads fold the leaves of plain integer columns; a numeric(p, 0), whose NaN in every granule the leaf holds out of line, is read by the scan alone (par_plain_col, as pin_begin);
-- a float4 path read with a test of its JSON type keeps the normal plan, as a float8 one does (a string the test leaves out raises in the cast)
RESET sift.test_limits;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 10000000;
SET parallel_tuple_cost = 10000000;
SET sift.agg_force = on;
SET max_parallel_workers = 8;
SET work_mem = '128MB';
CREATE TABLE px (id int, k int, n0 numeric(12,0)) WITH (autovacuum_enabled = false);
-- 160,000 rows: the planner offers the threads only for 16 granules of the default 8192 rows (SIFT_PAR_ITEMS_MIN), which sift.test_limits does not lower
INSERT INTO px SELECT i, (i * 37) % 300, CASE WHEN i % 89 = 0 THEN 'NaN' ELSE (i % 500)::numeric END FROM generate_series(1, 160000) i;
CREATE INDEX px_col ON px USING sift_col (id, k, n0);
CREATE TABLE jx (id int, g int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO jx SELECT i, i % 5, CASE WHEN i % 10 = 0 THEN jsonb_build_object('v', 'x') ELSE jsonb_build_object('v', (i % 13) / 4.0) END FROM generate_series(1, 3000) i;
CREATE INDEX jx_col ON jx USING sift_col (id, g, doc) WITH (paths = 'doc.v float4');
VACUUM (FREEZE, ANALYZE) px, jx;
SELECT q, same(q), threaded(q) FROM (VALUES ('SELECT k, count(id), sum(id) FROM px GROUP BY k'), ('SELECT k, count(n0) FROM px GROUP BY k'),
	('SELECT k, count(id), count(n0) FROM px GROUP BY k'), ('SELECT k, count(DISTINCT n0) FROM px GROUP BY k')) v(q);
SELECT k, same(q), sift_node(q) FROM (VALUES
 (1, 'SELECT count(n0), count(DISTINCT n0), max(n0) FROM px'),
 (2, 'SELECT g, sum((doc->>''v'')::float4) FILTER (WHERE jsonb_typeof(doc->''v'') = ''number'') FROM jx GROUP BY g'),
 (3, 'SELECT g, max((doc->>''v'')::float4) FROM jx GROUP BY g')) v(k, q) ORDER BY k;

-- the epoch of a timestamp and a timestamptz around the int64 of microseconds since 1970 (294247-01-10 04:00:54.775807), at the ends of the range and infinite
CREATE TABLE el (id int, ts timestamp, tz timestamptz) WITH (autovacuum_enabled = false);
INSERT INTO el SELECT i, timestamp '2024-03-01' + make_interval(mins => i * 37), NULL FROM generate_series(1, 3000) i;
INSERT INTO el (id, ts) SELECT 3000 + row_number() OVER (), t::timestamp FROM unnest(ARRAY['294246-12-31 23:59:59', '294247-01-10 04:00:54.775806', '294247-01-10 04:00:54.775807',
	'294247-01-10 04:00:54.775849', '294247-01-10 04:00:54.77585', '294276-12-31 23:59:59.999949', '294276-12-31 23:59:59.999999', '4714-11-24 00:00:00 BC', '1969-12-31 23:59:59.999999',
	'infinity', '-infinity', NULL]) t;
UPDATE el SET tz = ts AT TIME ZONE 'UTC' WHERE ts < '294276-12-31' OR ts IN ('infinity', '-infinity');
CREATE INDEX el_col ON el USING sift_col (id, ts, tz) WITH (key_order = 'ts');
VACUUM (FREEZE, ANALYZE) el;
DELETE FROM cases;
INSERT INTO cases (label, q) SELECT replace(f, '@', e), format('SELECT date_trunc(''day'', ts) d, count(*) FILTER (WHERE %s) FROM el GROUP BY 1 ORDER BY 1', replace(f, '@', e)) FROM (VALUES
 ('extract(epoch FROM ts)'), ('extract(epoch FROM tz)')) x(e), (VALUES
 ('@ > 0'),
 ('@ >= 9224318016000'),
 ('@ = 9223372036854.775807'),
 ('@ IN (9223372036854.7758, 9223372036854.775806, 9223372036854.7759, 9224318015999.9999)'),
 ('@ < -210000000000'),
 ('@ = ''Infinity'''),
 ('@ = ''-Infinity'''),
 ('@ IS NULL')) v(f);
INSERT INTO cases (label, q) VALUES ('sum, min and max of the epoch', 'SELECT id % 5, sum(extract(epoch FROM ts)) FILTER (WHERE ts > ''-infinity'' AND ts < ''infinity''), min(extract(epoch FROM ts)), max(extract(epoch FROM tz)) FROM el GROUP BY 1 ORDER BY 1');
SELECT n, label, same(q), sift_node(q) FROM cases ORDER BY n;

DROP TABLE ex, el, cases, xi, nh, nt, rx, px, jx;
DROP FUNCTION sift_node(text), threaded(text), refusal(text), colq(text, bool), same(text), runq(text, bool), outcome(text, bool), runs_in_scan(text), pushed(text);

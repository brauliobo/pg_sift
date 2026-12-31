-- Updates of all rows of a table with sift_col and sift BM25 indexes under small work_mem (256 kB) and
-- maintenance_work_mem (1 MB). Both UPDATE txt and UPDATE title stay bounded in decoded records per lookup, and
-- repeated updates plus a rolled-back savepoint in one transaction over >4 column-delta pages match a heap scan.
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET work_mem = '256kB';
SET maintenance_work_mem = '1MB';

CREATE FUNCTION lookup_work() RETURNS int8[] LANGUAGE sql AS $$
	SELECT ARRAY[max(backend_visits) FILTER (WHERE resource_id = 'col_delta_point.visits'), max(backend_visits) FILTER (WHERE resource_id = 'visit_page.records')]
	FROM sift._test_phases() WHERE phase_id = 'table.delta.lookup' $$;
CREATE TEMP TABLE runs (kind text, lookups int8, records int8);
CREATE FUNCTION run_update(kind text, stmt text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE a int8[]; b int8[];
BEGIN
	DROP TABLE IF EXISTS m;
	CREATE TABLE m WITH (autovacuum_enabled = false) AS
	SELECT g AS id, g AS k_hi, g % 5000 AS k_mid, g % 10 AS k_lo,
		(array['DE','FR','US','BR','JP','AR','CL','PE'])[1 + g % 8] AS cat,
		'name' || (g::bigint * 7919) % 1000000 AS txt,
		((g::bigint * 7919) % 29500)::numeric / 100 AS amount,
		(g::bigint * 7919 % 29500)::float8 / 100 AS fl,
		timestamp '2025-01-01' + (g::bigint * 311 % 31536000) * interval '1 second' AS ts,
		(array['wireless','portable','compact','premium','rugged','slim','smart','classic'])[1 + g % 8] || ' ' ||
		(array['charger','speaker','headphones','keyboard','lamp','monitor','camera'])[1 + (g / 8) % 7] || ' w' || (g % 20000) AS title
	FROM generate_series(1, 24576) g;
	ALTER TABLE m ADD PRIMARY KEY (id);
	CREATE INDEX m_col ON m USING sift_col (k_hi, k_mid, k_lo, cat, txt, amount, fl, ts);
	CREATE INDEX m_bm ON m USING sift (title);
	a := lookup_work();
	EXECUTE stmt;
	b := lookup_work();
	INSERT INTO runs VALUES (kind, b[1] - a[1], b[2] - a[2]);
END $$;

SELECT run_update('txt', 'UPDATE m SET txt = txt || ''x''');
SELECT run_update('title', 'UPDATE m SET title = title || '' extra''');
SELECT kind, lookups > 0 AS looked_up, records <= 8 * lookups AS few_records_per_lookup FROM runs ORDER BY 1;

CREATE TABLE mc WITH (autovacuum_enabled = false) AS
SELECT g AS id, g % 10 AS k_lo, 'name' || g AS txt, (g % 100)::int AS amt, 'wireless w' || g AS title
FROM generate_series(1, 16384) g;
ALTER TABLE mc ADD PRIMARY KEY (id);
CREATE INDEX mc_col ON mc USING sift_col (id, k_lo, txt, amt);
CREATE INDEX mc_bm ON mc USING sift (title);
BEGIN;
UPDATE mc SET txt = txt || '_a', amt = amt + 1;
SAVEPOINT sp1;
UPDATE mc SET txt = txt || '_bad', amt = amt + 100 WHERE id % 3 = 0;
ROLLBACK TO SAVEPOINT sp1;
UPDATE mc SET txt = txt || '_b', amt = amt + 2 WHERE id % 2 = 0;
UPDATE mc SET title = title || ' extra' WHERE id % 4 = 0;
COMMIT;

SELECT meta_bytes > 4 * 8192 AS over_four_pages FROM sift.status('mc_col');
SET sift.enable_agg = on;
CREATE TEMP TABLE with_sift AS SELECT k_lo, count(*) AS n, sum(amt) AS s, min(txt) AS mn, max(txt) AS mx FROM mc GROUP BY 1;
SET sift.enable_agg = off;
CREATE TEMP TABLE without_sift AS SELECT k_lo, count(*) AS n, sum(amt) AS s, min(txt) AS mn, max(txt) AS mx FROM mc GROUP BY 1;
SELECT count(*) AS different FROM ((TABLE with_sift EXCEPT TABLE without_sift) UNION ALL (TABLE without_sift EXCEPT TABLE with_sift)) d;

DROP FUNCTION run_update(text, text);
DROP FUNCTION lookup_work();
DROP TABLE m, mc;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;

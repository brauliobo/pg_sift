-- A unit answers from its stored kind-and-date rollup (Format 1) or skips its row addresses (Format 2) only while nothing changed its rows. The heap interleaves every date and kind, so
-- every unit holds rows of every page of the heap, and 5% of the pages updated at the end of the table or spread over it leave no unit clean. The count of a month (300,000
-- rows) took 0.2 ms clean against 0.7 ms dirty on Format 1, 15.6 against 24.7 million instructions on Format 2 (each row's address decoded), and was priced the same in all
-- three states: each dirty state now costs more.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE events (id int PRIMARY KEY, kind_id int NOT NULL, ts date NOT NULL, amount float8 NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT g, 1 + (g::bigint * 7919) % 12, date '2024-01-01' + (g * 37 % 700), (g * 31 % 1000)::float8 FROM generate_series(1, 300000) g;
SELECT current_setting('sift.test_create_format1', true) IS NOT DISTINCT FROM 'on' AS format1 \gset
\if :format1
CREATE INDEX events_col ON events USING sift_col (kind_id, ts, amount) WITH (key_cut = 'ts', rollup_columns = 'kind_id, ts');
\else
CREATE INDEX events_col ON events USING sift_col (kind_id, ts, amount) WITH (key_cut = 'ts');
\endif
VACUUM (FREEZE, ANALYZE) events;

CREATE FUNCTION month_cost(format1 bool) RETURNS float8 LANGUAGE sql AS
$$ SELECT scan_cost FROM sift.explain_why(
    'SELECT count(*) FROM events WHERE ts >= ''2025-03-01'' AND ts < ''2025-04-01''' ||
    CASE WHEN format1 THEN ' AND kind_id = 1' ELSE '' END) $$;
CREATE TABLE costs AS SELECT 'clean' AS state, month_cost(:'format1') AS cost;

-- the last 5% of the pages: the first row of each updated
UPDATE events SET amount = amount WHERE (ctid::text::point)[0]::int >= (SELECT relpages * 0.95 FROM pg_class WHERE relname = 'events') AND (ctid::text::point)[1]::int = 1;
ANALYZE events;
INSERT INTO costs SELECT 'dirt at the end', month_cost(:'format1');

-- 1 page in 20 anywhere
UPDATE events SET amount = amount WHERE (ctid::text::point)[0]::int % 20 = 0 AND (ctid::text::point)[1]::int = 1;
ANALYZE events;
INSERT INTO costs SELECT 'dirt spread', month_cost(:'format1');

SELECT (SELECT cost FROM costs WHERE state = 'dirt at the end') > 1.5 * (SELECT cost FROM costs WHERE state = 'clean') AS dirt_at_the_end_reads_the_rows,
	(SELECT cost FROM costs WHERE state = 'dirt spread') > 1.5 * (SELECT cost FROM costs WHERE state = 'clean') AS spread_dirt_reads_the_rows;

DROP FUNCTION month_cost(bool);
DROP TABLE costs, events;
DROP EXTENSION pg_sift;

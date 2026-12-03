-- Track P1-B: column-projected post-pruning prefetch on both sift_col and sift_table.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;

CREATE FUNCTION pg_temp.pf_metrics(q text, OUT batches bigint, OUT blocks bigint, OUT pruned_zone bigint, OUT parity bool)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	n jsonb;
	a text;
	b text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	SELECT x INTO n FROM jsonb_path_query(j, 'lax $.** ? (exists(@."Sift"))') x LIMIT 1;
	IF n IS NULL THEN
		RAISE EXCEPTION 'Expected Sift plan node in EXPLAIN JSON: %', j;
	END IF;
	batches := coalesce((n->'Sift'->'I/O and Memory'->>'Async Read Batches')::bigint, 0);
	blocks := coalesce((n->'Sift'->'I/O and Memory'->>'Async Read Blocks')::bigint, 0);
	pruned_zone := coalesce((n->'Sift'->'Granules'->>'Pruned By Zone Map')::bigint, 0);
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	parity := a = b;
END $$;

-- 1. sift_col index with 16 columns: projecting 2 columns must still activate async prefetch AND read fewer blocks than all-column scan.
CREATE TABLE dims (
	id int NOT NULL,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metric_a int NOT NULL,
	metric_b int NOT NULL,
	p01 text NOT NULL,
	p02 text NOT NULL,
	p03 text NOT NULL,
	p04 text NOT NULL,
	p05 text NOT NULL,
	p06 text NOT NULL,
	p07 text NOT NULL,
	p08 text NOT NULL,
	p09 text NOT NULL,
	p10 text NOT NULL,
	p11 text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO dims
SELECT
	g,
	(g * 7919) % 20000,
	DATE '2025-01-01' + ((g - 1) / 400),
	g % 1000,
	(g * 3) % 1000,
	md5((g + 1)::text) || md5((g + 2)::text),
	md5((g + 3)::text) || md5((g + 4)::text),
	md5((g + 5)::text) || md5((g + 6)::text),
	md5((g + 7)::text) || md5((g + 8)::text),
	md5((g + 9)::text) || md5((g + 10)::text),
	md5((g + 11)::text) || md5((g + 12)::text),
	md5((g + 13)::text) || md5((g + 14)::text),
	md5((g + 15)::text) || md5((g + 16)::text),
	md5((g + 17)::text) || md5((g + 18)::text),
	md5((g + 19)::text) || md5((g + 20)::text),
	md5((g + 21)::text) || md5((g + 22)::text)
FROM generate_series(1, 32000) g;

CREATE INDEX dims_col ON dims USING sift_col (id, entity_id, event_date, metric_a, metric_b, p01, p02, p03, p04, p05, p06, p07, p08, p09, p10, p11)
	WITH (key_order = 'event_date, entity_id');
VACUUM (FREEZE, ANALYZE) dims;

SELECT blocks AS col_full_blocks
FROM pg_temp.pf_metrics(
	'SELECT count(*), sum(id), sum(entity_id), sum(metric_a), sum(metric_b), max(p01), max(p02), max(p03), max(p04), max(p05), max(p06), max(p07), max(p08), max(p09), max(p10), max(p11) FROM dims WHERE metric_a >= 0') \gset

SELECT
	parity AS col_proj_parity,
	batches > 0 AS col_proj_prefetch_active,
	blocks > 0 AS col_proj_prefetch_blocks_gt0,
	blocks < :col_full_blocks AS col_proj_fewer_blocks_than_full
FROM pg_temp.pf_metrics(
	'SELECT entity_id % 4, count(*), sum(metric_a) FROM dims WHERE metric_a >= 0 GROUP BY entity_id % 4');

-- 2. sift_table with 16 columns: prefetch must respect zone pruning AND column projection.
CREATE TABLE facts (
	id int NOT NULL,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metric_a int NOT NULL,
	metric_b int NOT NULL,
	p01 text NOT NULL,
	p02 text NOT NULL,
	p03 text NOT NULL,
	p04 text NOT NULL,
	p05 text NOT NULL,
	p06 text NOT NULL,
	p07 text NOT NULL,
	p08 text NOT NULL,
	p09 text NOT NULL,
	p10 text NOT NULL,
	p11 text NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

SELECT sift.table_set_option('facts', 'key_order', 'event_date, entity_id') IS NOT NULL AS tbl_key_order_set;
SET work_mem = '64MB';
INSERT INTO facts SELECT * FROM dims;
RESET work_mem;
VACUUM (FREEZE, ANALYZE) facts;

-- All granules zone-pruned: must issue ZERO prefetch batches/blocks.
SELECT
	parity AS tbl_pruned_parity,
	pruned_zone > 0 AS tbl_pruned_by_zone,
	batches = 0 AS tbl_pruned_zero_prefetch_batches,
	blocks = 0 AS tbl_pruned_zero_prefetch_blocks
FROM pg_temp.pf_metrics(
	'SELECT count(*), sum(metric_a) FROM facts WHERE metric_a > 999999');

-- Full-column scan vs projected 2-column scan on sift_table: projected prefetch must be active AND prefetch fewer blocks.
SELECT blocks AS tbl_full_blocks
FROM pg_temp.pf_metrics(
	'SELECT count(*), sum(id), sum(entity_id), sum(metric_a), sum(metric_b), max(p01), max(p02), max(p03), max(p04), max(p05), max(p06), max(p07), max(p08), max(p09), max(p10), max(p11) FROM facts WHERE metric_a >= 0') \gset

SELECT
	parity AS tbl_proj_parity,
	batches > 0 AS tbl_proj_prefetch_active,
	blocks > 0 AS tbl_proj_prefetch_blocks_gt0,
	blocks < :tbl_full_blocks AS tbl_proj_fewer_blocks_than_full
FROM pg_temp.pf_metrics(
	'SELECT entity_id % 4, count(*), sum(metric_a) FROM facts WHERE metric_a >= 0 GROUP BY entity_id % 4');

DROP TABLE facts, dims;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET client_min_messages;

-- Pillar 5 regression gate: Later Read Performance Guarantees (T0 SeqScan vs T1 post-build vs T2 post-maintenance)
-- and Read Invariants I1-I8 (L2 overlap, parts/partition, granule fill, zone/tstride selectivity,
-- dictionary efficiency, preagg/visibility coverage, scope clustering & summary hit rate, pin cache & pool isolation).
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE dim_a (
	tenant_id int NOT NULL,
	grp_id int NOT NULL,
	PRIMARY KEY (tenant_id, grp_id)
) WITH (autovacuum_enabled = false);

-- 400 tenants clustered into 20 groups (20 consecutive tenants per group).
INSERT INTO dim_a
SELECT t, 1 + (t - 1) / 20 FROM generate_series(1, 400) t;
CREATE INDEX dim_a_journal ON dim_a USING sift_col (tenant_id, grp_id) WITH (track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) dim_a;

CREATE TABLE events (
	id int PRIMARY KEY,
	tenant_id int NOT NULL,
	event_date date NOT NULL,
	event_ts timestamptz NOT NULL,
	status text NOT NULL,
	code text NOT NULL,
	value_num float8 NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

-- 40000 rows (~80-160 granules at f2_granule_rows=512), 400 tenants x 100 rows each across 180 dates.
-- Unique event_ts ensures deterministic Top-K tie-free parity vs SeqScan.
INSERT INTO events
SELECT i,
       1 + ((i - 1) * 773) % 400,
       date '2025-01-01' + ((i * 29) % 180),
       timestamptz '2025-01-01 00:00:00+00' + ((i * 29) % 180) * interval '1 day' + i * interval '1 second',
       (ARRAY['new', 'open', 'closed', 'paused'])[1 + i % 4],
       'code-val-' || lpad((i % 16)::text, 4, '0'),
       (i % 1000) / 10.0,
       jsonb_build_object(
           'kind', 'k-' || (i % 12),
           'val', i % 100,
           'items', jsonb_build_array(
               jsonb_build_object('type', 't-' || (i % 8)),
               jsonb_build_object('type', 't-' || ((i + 3) % 8))
           ),
           'pad', repeat('p' || (i % 32), 20)
       )
FROM generate_series(1, 40000) i;
VACUUM (FREEZE, ANALYZE) events;

-- Extract total shared buffers touched (hit + read) from EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON).
CREATE FUNCTION query_buffers(q text, force_seq bool DEFAULT false) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	IF force_seq THEN
		PERFORM set_config('sift.enable_agg', 'off', true);
		PERFORM set_config('enable_seqscan', 'on', true);
		PERFORM set_config('enable_bitmapscan', 'off', true);
		PERFORM set_config('enable_indexscan', 'off', true);
		PERFORM set_config('enable_indexonlyscan', 'off', true);
	ELSE
		PERFORM set_config('sift.enable_agg', 'on', true);
		PERFORM set_config('enable_seqscan', 'off', true);
		PERFORM set_config('enable_bitmapscan', 'on', true);
		PERFORM set_config('enable_indexscan', 'on', true);
	END IF;
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
	RETURN coalesce((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
	     + coalesce((j->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
END $$;

CREATE TEMP TABLE baselines (
	q1_t0 bigint, q2_t0 bigint, q3_t0 bigint, q4_t0 bigint, q5a_t0 bigint, q5b_t0 bigint,
	q5a_t1 bigint, q5b_t1 bigint, refusals_t0 bigint
);

-- T0: Baseline SeqScan buffers for Q1..Q5 and cluster-wide SHM pool refusals prior to this test.
INSERT INTO baselines (q1_t0, q2_t0, q3_t0, q4_t0, q5a_t0, q5b_t0, refusals_t0) VALUES (
	query_buffers('SELECT count(*), sum(value_num) FROM events WHERE tenant_id = 42', true),
	query_buffers('SELECT tenant_id, count(*), sum(value_num) FROM events WHERE tenant_id BETWEEN 40 AND 44 AND event_date >= date ''2025-03-01'' AND event_date < date ''2025-04-01'' GROUP BY tenant_id', true),
	query_buffers('SELECT doc->>''kind'', count(*) FROM events WHERE (doc->>''val'')::int BETWEEN 10 AND 19 GROUP BY 1', true),
	query_buffers('SELECT status, count(*), sum(value_num) FROM events GROUP BY status', true),
	query_buffers('SELECT count(*), sum(e.value_num) FROM events e JOIN dim_a d ON d.tenant_id = e.tenant_id WHERE d.grp_id = 3', true),
	query_buffers('SELECT e.id, e.event_ts FROM events e JOIN dim_a d ON d.tenant_id = e.tenant_id WHERE d.grp_id = 3 ORDER BY e.event_ts DESC LIMIT 10', true),
	(SELECT coalesce(sum(refusals), 0) FROM sift.shared_memory_pools())
);
SELECT q1_t0 > 100 AND q2_t0 > 100 AND q3_t0 > 100 AND q4_t0 > 100 AND q5a_t0 > 100 AS t0_measured
FROM baselines;

-- Build F2 index with preagg covering status, shredded JSONB scalar & array paths, and clustered scope.
SET sift.test_limits = 'f2_granule_rows=512';
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '4MB';
CREATE INDEX events_idx ON events USING sift_col (id, tenant_id, event_date, event_ts, status, code, value_num, doc)
	WITH (key_order = 'tenant_id, event_ts',
	      paths = 'doc.kind text, doc.val int, doc.items[]{type text}',
	      preagg = 'cube(status)',
	      scope = 'g: tenant_id -> dim_a(tenant_id, grp_id)',
	      track_changes = 'ctid');
SET maintenance_work_mem = '16MB';
VACUUM (FREEZE, ANALYZE) events;

-- Helper verifying Read Invariants I1-I8 and Q1-Q5 at a lifecycle point (tag = 'T1' or 'T2').
CREATE FUNCTION check_lifecycle(tag text) RETURNS TABLE(check_name text, ok bool) LANGUAGE plpgsql AS $$
DECLARE
	base record;
	q1_buf bigint; q2_buf bigint; q3_buf bigint; q4_buf bigint; q5a_buf bigint; q5b_buf bigint;
	q1_buf_warm bigint;
	c1 int8[]; p1 int8[];
	c2 int8[]; p2 int8[];
	p_q3 text; p_q4 text; p_q5a text; p_q5b text;
	preagg_ans int; gran_scan int; q4_rows bigint; total_grans int;
	i1_ok bool; i2_ok bool; i3_ok bool; i4_tstride bool; i5_ok bool; i6_ok bool; i7_ok bool; i8_ok bool;
	st record;
BEGIN
	SELECT * INTO base FROM baselines;
	SELECT sum(granules)::int INTO total_grans FROM sift.parts('events_idx') WHERE kind = 'immutable';

	-- Layout & status checks (fresh build util_pct >= 80%, post-churn util_pct >= 70% with 0% dead rows)
	SELECT * INTO st FROM sift.status('events_idx');
	check_name := tag || '_layout_health';
	ok := st.compression_ratio >= 2.0
	  AND st.util_pct >= CASE WHEN tag = 'T1' THEN 80 ELSE 70 END
	  AND st.dead_pct = 0;
	RETURN NEXT;

	-- I1: L2 Key Overlap = 0 within each partition and disjoint across partitions.
	WITH l2 AS (
		SELECT p.part_id, p.key_lo AS part_lo, d.part_gen, d.key_lo, d.key_hi
		FROM sift._test_f2_partitions('events_idx') p,
		     LATERAL sift._test_f2_parts('events_idx', p.part_id, p.key_lo) d
		WHERE d.level = 2
	), within_ov AS (
		SELECT count(*) AS n
		FROM l2 a JOIN l2 b ON a.part_id = b.part_id AND a.part_gen < b.part_gen
		WHERE a.key_lo <= b.key_hi AND b.key_lo <= a.key_hi
	), part_span AS (
		SELECT part_id, min(key_lo) AS lo, max(key_hi) AS hi,
		       lag(max(key_hi)) OVER (ORDER BY part_lo NULLS FIRST) AS prev_hi
		FROM l2 GROUP BY part_id, part_lo
	)
	SELECT (SELECT n = 0 FROM within_ov)
	   AND (SELECT coalesce(bool_and(prev_hi < lo), true) FROM part_span WHERE prev_hi IS NOT NULL)
	INTO i1_ok;
	check_name := tag || '_I1_zero_l2_overlap'; ok := i1_ok; RETURN NEXT;

	-- I2: <= 2 L2 parts/partition and <= 4 L0/L1 parts/partition.
	SELECT coalesce(max(l2_cnt), 0) <= 2 AND coalesce(max(l01_cnt), 0) <= 4 INTO i2_ok
	FROM (
		SELECT part_id,
		       count(*) FILTER (WHERE level = 2) AS l2_cnt,
		       count(*) FILTER (WHERE level < 2) AS l01_cnt
		FROM sift.parts('events_idx') WHERE kind = 'immutable'
		GROUP BY part_id
	) s;
	check_name := tag || '_I2_parts_per_partition'; ok := i2_ok; RETURN NEXT;

	-- I3: Granule fill >= 75% of fixed array-adjusted granule cap (256 = 512 / 2 items) on non-tail granules, <= 1 tail granule per part, max <= 512.
	WITH g AS (
		SELECT part_id, part_gen, granule, nrows,
		       max(granule) OVER (PARTITION BY part_id, part_gen) AS last_g
		FROM sift.col_granules('events_idx')
	)
	SELECT coalesce(avg(nrows) FILTER (WHERE granule < last_g), 0) >= 256 * 0.75
	   AND coalesce(max(nrows), 0) <= 512
	   AND coalesce((SELECT max(tails) FROM (SELECT count(*) FILTER (WHERE nrows < 256) AS tails FROM g GROUP BY part_id, part_gen) t), 0) <= 1
	INTO i3_ok FROM g;
	check_name := tag || '_I3_granule_fill'; ok := i3_ok; RETURN NEXT;

	-- I4 (structural): every L2 granule has time-stride metadata.
	SELECT coalesce(bool_and(g.has_tstride), false) INTO i4_tstride
	FROM sift.col_granules('events_idx') g
	JOIN sift.parts('events_idx') p USING (part_id, part_gen)
	WHERE p.level = 2;
	check_name := tag || '_I4_tstride_present'; ok := i4_tstride; RETURN NEXT;

	-- I5: Dictionary efficiency (dicts retained on low-card text leaf, non-empty dicts share bounded).
	SELECT (SELECT count(*) >= 1 FROM sift.col_leaves('events_idx') WHERE path IN ('status', 'code') AND dict_bytes > 0)
	   AND coalesce((SELECT pct_of_total < 25 FROM sift.index_size_breakdown('events_idx') WHERE category = 'dicts'), false)
	INTO i5_ok;
	check_name := tag || '_I5_dict_efficiency'; ok := i5_ok; RETURN NEXT;

	-- I6: >= 99% of live rows in L2 carry SEC_PREAGG and all_frozen.
	SELECT coalesce(sum(g.nrows) FILTER (WHERE g.has_preagg AND g.all_frozen), 0)::float8
	     / nullif(sum(g.nrows), 0) >= 0.99
	INTO i6_ok
	FROM sift.col_granules('events_idx') g
	JOIN sift.parts('events_idx') p USING (part_id, part_gen)
	WHERE p.level = 2;
	check_name := tag || '_I6_preagg_and_frozen_l2'; ok := i6_ok; RETURN NEXT;

	-- I7: Scope clustered & zero dirty keys.
	SELECT clustered AND dirty_keys = 0 INTO i7_ok FROM sift.scope_stats('events_idx');
	check_name := tag || '_I7_scope_clustered_clean'; ok := i7_ok; RETURN NEXT;

	-- Q1 (Point): run cold before parity checks so I8 measures real cold-vs-warm cache hit.
	-- parts_read <= 2, granules_scanned <= 2 out of >= 60 total (>95% pruned), buffers <= 0.15 * T0, heap_rereads = 0.
	PERFORM sift._test_f2_scan_counters(true);
	PERFORM sift._test_f2_prune_counters(true);
	q1_buf := query_buffers('SELECT count(*), sum(value_num) FROM events WHERE tenant_id = 42');
	c1 := sift._test_f2_scan_counters(true);
	p1 := sift._test_f2_prune_counters(true);
	check_name := tag || '_Q1_point_prune_and_buffers';
	ok := p1[1] <= 2
	  AND c1[4] <= 2
	  AND total_grans >= 60
	  AND q1_buf <= (base.q1_t0 * 15) / 100
	  AND sift_helpers.plan_heap_rereads_forced_on('SELECT count(*), sum(value_num) FROM events WHERE tenant_id = 42') = 0;
	RETURN NEXT;

	-- I8: Repeated Q1 hits backend/SHM caches with strictly fewer buffers and zero new SHM pool refusals.
	q1_buf_warm := query_buffers('SELECT count(*), sum(value_num) FROM events WHERE tenant_id = 42');
	SELECT q1_buf_warm < q1_buf
	   AND (SELECT count(*) > 0 AND coalesce(sum(refusals), -1) = base.refusals_t0 FROM sift.shared_memory_pools())
	INTO i8_ok;
	check_name := tag || '_I8_pin_cache_and_pools'; ok := i8_ok; RETURN NEXT;

	-- Exact parity across Q1..Q5 (including shredded array unnest) vs SeqScan.
	check_name := tag || '_parity_q1_q5';
	ok := sift_helpers.agg_check('SELECT count(*) AS n, round(sum(value_num)::numeric, 2) AS s FROM events WHERE tenant_id = 42') = 0
	  AND sift_helpers.agg_check('SELECT tenant_id, count(*) AS n, round(sum(value_num)::numeric, 2) AS s FROM events WHERE tenant_id BETWEEN 40 AND 44 AND event_date >= date ''2025-03-01'' AND event_date < date ''2025-04-01'' GROUP BY tenant_id') = 0
	  AND sift_helpers.agg_check('SELECT doc->>''kind'' AS k, count(*) AS n FROM events WHERE (doc->>''val'')::int BETWEEN 10 AND 19 GROUP BY 1') = 0
	  AND sift_helpers.agg_check('SELECT it.type, count(*) AS n FROM events e CROSS JOIN LATERAL jsonb_to_recordset(e.doc->''items'') AS it(type text) WHERE it.type = ''t-3'' GROUP BY 1') = 0
	  AND sift_helpers.agg_check('SELECT status, count(*) AS n, round(sum(value_num)::numeric, 2) AS s FROM events GROUP BY status') = 0
	  AND sift_helpers.agg_check('SELECT count(*) AS n, round(sum(e.value_num)::numeric, 2) AS s FROM events e JOIN dim_a d ON d.tenant_id = e.tenant_id WHERE d.grp_id = 3') = 0
	  AND sift_helpers.agg_check('SELECT e.id, e.event_ts FROM events e JOIN dim_a d ON d.tenant_id = e.tenant_id WHERE d.grp_id = 3 ORDER BY e.event_ts DESC LIMIT 10') = 0;
	RETURN NEXT;

	-- Q2 (Range + Date): parts_read <= 2, <= 6 granules scanned (>90% pruned), buffers <= 0.20 * T0, heap_rereads = 0.
	PERFORM sift._test_f2_scan_counters(true);
	PERFORM sift._test_f2_prune_counters(true);
	q2_buf := query_buffers('SELECT tenant_id, count(*), sum(value_num) FROM events WHERE tenant_id BETWEEN 40 AND 44 AND event_date >= date ''2025-03-01'' AND event_date < date ''2025-04-01'' GROUP BY tenant_id');
	c2 := sift._test_f2_scan_counters(true);
	p2 := sift._test_f2_prune_counters(true);
	check_name := tag || '_Q2_range_date_prune_and_buffers';
	ok := p2[1] <= 2
	  AND c2[4] <= 6
	  AND q2_buf <= (base.q2_t0 * 20) / 100
	  AND sift_helpers.plan_heap_rereads_forced_on('SELECT tenant_id, count(*), sum(value_num) FROM events WHERE tenant_id BETWEEN 40 AND 44 AND event_date >= date ''2025-03-01'' AND event_date < date ''2025-04-01'' GROUP BY tenant_id') = 0;
	RETURN NEXT;

	-- Q3 (JSONB shredded scalar + array): uses Sift Aggregate, heap_rereads = 0, buffers <= 0.35 * T0.
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('enable_seqscan', 'off', true);
	p_q3 := sift_helpers.plan_text('SELECT doc->>''kind'', count(*) FROM events WHERE (doc->>''val'')::int BETWEEN 10 AND 19 GROUP BY 1', true);
	q3_buf := query_buffers('SELECT doc->>''kind'', count(*) FROM events WHERE (doc->>''val'')::int BETWEEN 10 AND 19 GROUP BY 1');
	check_name := tag || '_Q3_jsonb_shredded_buffers';
	ok := sift_helpers.plan_pushed(p_q3)
	  AND sift_helpers.plan_heap_rereads_forced_on('SELECT doc->>''kind'', count(*) FROM events WHERE (doc->>''val'')::int BETWEEN 10 AND 19 GROUP BY 1') = 0
	  AND q3_buf <= (base.q3_t0 * 35) / 100;
	RETURN NEXT;

	-- Q4 (Preagg rollup): >= 90% granules answered from stored aggregates, rows_decoded <= 1024, buffers <= 0.10 * T0.
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('enable_seqscan', 'off', true);
	p_q4 := sift_helpers.plan_text('SELECT status, count(*), sum(value_num) FROM events GROUP BY status', true);
	q4_rows := sift_helpers.rows_decoded('SELECT status, count(*), sum(value_num) FROM events GROUP BY status');
	q4_buf := query_buffers('SELECT status, count(*), sum(value_num) FROM events GROUP BY status');
	preagg_ans := coalesce(substring(p_q4 from '([0-9]+) answered from stored aggregates')::int, 0);
	gran_scan := coalesce(substring(p_q4 from 'Granules: ([0-9]+) scanned')::int, 0);
	check_name := tag || '_Q4_preagg_rollup';
	ok := preagg_ans > 0
	  AND preagg_ans::float8 / nullif(preagg_ans + gran_scan, 0) >= 0.90
	  AND q4_rows <= 1024
	  AND q4_buf <= (base.q4_t0 * 10) / 100;
	RETURN NEXT;

	-- Q5 (Scope-agg & Scope Top-K): Stored summary / Stored Top-N, buffers <= 0.05 * T0 (and T2 <= 1.5 * T1).
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('enable_seqscan', 'off', true);
	p_q5a := sift_helpers.plan_text('SELECT count(*), sum(e.value_num) FROM events e JOIN dim_a d ON d.tenant_id = e.tenant_id WHERE d.grp_id = 3', true);
	p_q5b := sift_helpers.plan_text('SELECT e.id, e.event_ts FROM events e JOIN dim_a d ON d.tenant_id = e.tenant_id WHERE d.grp_id = 3 ORDER BY e.event_ts DESC LIMIT 10', true);
	q5a_buf := query_buffers('SELECT count(*), sum(e.value_num) FROM events e JOIN dim_a d ON d.tenant_id = e.tenant_id WHERE d.grp_id = 3');
	q5b_buf := query_buffers('SELECT e.id, e.event_ts FROM events e JOIN dim_a d ON d.tenant_id = e.tenant_id WHERE d.grp_id = 3 ORDER BY e.event_ts DESC LIMIT 10');
	IF tag = 'T1' THEN
		UPDATE baselines SET q5a_t1 = q5a_buf, q5b_t1 = q5b_buf;
	END IF;
	check_name := tag || '_Q5_scope_summary_and_topk';
	ok := p_q5a LIKE '%Scope Source: Stored summary%'
	  AND p_q5b LIKE '%Scope Source: Stored Top-N%'
	  AND q5a_buf <= greatest((base.q5a_t0 * 5) / 100, 10)
	  AND q5b_buf <= greatest((base.q5b_t0 * 10) / 100, 15)
	  AND (tag = 'T1' OR (q5a_buf <= greatest((base.q5a_t1 * 15) / 10, base.q5a_t1 + 4) AND q5b_buf <= greatest((base.q5b_t1 * 15) / 10, base.q5b_t1 + 4)));
	RETURN NEXT;
END $$;

-- T1: Freshly built F2 index.
SELECT * FROM check_lifecycle('T1');

-- Heavy churn: 20% DELETE + 15% UPDATE + 15% INSERT across 6 batches + 5 pair edits in dim_a.
DELETE FROM events WHERE id % 5 = 0;
UPDATE events SET value_num = value_num + 1.5, status = 'closed' WHERE id % 7 = 1;
DO $$
BEGIN
	FOR b IN 0 .. 5 LOOP
		INSERT INTO events
		SELECT 50000 + b * 1000 + g,
		       1 + ((b * 1000 + g) * 773) % 400,
		       date '2025-01-01' + (((b * 1000 + g) * 29) % 180),
		       timestamptz '2025-01-01 00:00:00+00' + (((b * 1000 + g) * 29) % 180) * interval '1 day' + (50000 + b * 1000 + g) * interval '1 second',
		       (ARRAY['new', 'open', 'closed', 'paused'])[1 + g % 4],
		       'c-' || (g % 16),
		       (g % 1000) / 10.0,
		       jsonb_build_object(
		           'kind', 'k-' || (g % 12),
		           'val', g % 100,
		           'items', jsonb_build_array(
		               jsonb_build_object('type', 't-' || (g % 8)),
		               jsonb_build_object('type', 't-' || ((g + 3) % 8))
		           ),
		           'pad', repeat('p' || (g % 32), 20)
		       )
		FROM generate_series(1, 1000) g;
	END LOOP;
END $$;
INSERT INTO dim_a VALUES (1, 21), (2, 21), (3, 21), (4, 21), (5, 21);

-- Post-churn maintenance recovery: VACUUM FREEZE + sift.merge(force => true) + scope refresh + maintain + tail relocate/shrink.
VACUUM (FREEZE, ANALYZE) events;
SELECT sift.merge('events_idx', force => true) >= 0 AS merged_all;
SELECT sift._test_f2_scope_refresh('events_idx') >= 0 AS scope_refreshed;
SELECT (sift.maintain('events_idx')).busy = false AS maintained_1;
SELECT sift._test_f2_tail_relocate('events_idx') >= 0 AS relocated_tail;
SELECT (sift._test_f2_tail_shrink('events_idx')).lock_skipped = false AS shrank_tail;
SELECT (sift.maintain('events_idx')).busy = false AS maintained_2;

-- T2: Post-maintenance read guarantees & I1-I8 recovery.
SELECT * FROM check_lifecycle('T2');
SELECT count(*) = 0 AS final_check_clean FROM sift.check('events_idx', true);

RESET sift.test_limits;
RESET maintenance_work_mem;
DROP FUNCTION check_lifecycle(text), query_buffers(text, bool);
DROP TABLE events, dim_a;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
RESET jit;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;

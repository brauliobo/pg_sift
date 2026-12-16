-- Automatic quarantine of unreadable optional derived child indexes (sift_preagg, sift_proj)
-- under sift.on_corruption = quarantine, while preserving strictness under on_corruption = error
-- and sift.check(), and keeping rc10 recoverable V3 watermarks usable and unquarantined.
\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE FUNCTION pg_temp.v3_root_blk(rel regclass) RETURNS int8 LANGUAGE sql AS $$
	SELECT b FROM generate_series(0, pg_relation_size(rel) / 8192 - 1) b,
		LATERAL sift._test_page(rel, b) p
	WHERE p.type = 50 ORDER BY p.gen DESC, b DESC LIMIT 1;
$$;

CREATE FUNCTION pg_temp.fails_xx002(stmt text) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE stmt;
	RETURN false;
EXCEPTION WHEN index_corrupted THEN
	RETURN true;
END;
$$;

CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

-- =====================================================================
-- 1. Multi-CTE grouped lookup-joined aggregation on PART-grain list_lookup
--    sift_preagg with genuinely invalid sealed V3 validation watermark.
-- =====================================================================
CREATE TABLE receivers (id int PRIMARY KEY, firmware text NOT NULL);
CREATE TABLE dictionary (
	id int PRIMARY KEY, firmware text, lead text, pin text, circuit text, socket text,
	UNIQUE (firmware, lead, pin)
);
CREATE TABLE bursts (
	seq int PRIMARY KEY, receiver int NOT NULL, stamp date NOT NULL, payload jsonb NOT NULL
);
INSERT INTO receivers SELECT i, 'v' || i % 2 FROM generate_series(1, 6) i;
INSERT INTO dictionary
SELECT 3 * j + i, 'v' || j, 'w' || i, 'p' || i, 'c' || j, 's' || i
FROM generate_series(0, 1) j CROSS JOIN generate_series(1, 3) i;
INSERT INTO bursts
SELECT i, 1 + i % 6, DATE '2011-03-01' + (i / 6) % 92,
	jsonb_build_object('ticks', jsonb_build_array(
		jsonb_build_object('a', 'w' || (1 + i % 3), 'b', 'p' || (1 + i % 3), 'amp', i % 17),
		jsonb_build_object('a', 'w2', 'b', 'p2', 'amp', 2 + i % 19)
	)) || CASE WHEN i % 13 = 0 THEN '{"native":true}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(0, 4095) i;

CREATE INDEX recv_log ON receivers USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX wire_log ON dictionary USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX burst_col ON bursts USING sift_col (seq, receiver, stamp, payload)
WITH (key_order = 'receiver, stamp', paths = 'payload.native astext, payload.ticks[]{a astext, b astext, amp float8}',
	buckets = 'payload.ticks[].amp: [6.0, 12.0]', preagg = 'off');
VACUUM (FREEZE, ANALYZE) bursts, dictionary, receivers;

CREATE INDEX mapped_broken ON bursts USING sift_preagg (receiver, date_trunc('month', stamp::timestamp))
WITH (base = 'burst_col', unnest = 'payload.ticks', dims = 'circuit, socket',
	measures = 'avg(amp), count(amp), buckets(amp, 6.0, 12.0), per_fact', granularity = 'part', refresh = 'manual',
	list_lookup = 'receiver -> receivers(id, firmware) | dictionary(firmware, lead=a, pin=b) -> (circuit, socket) where circuit IS NOT NULL bypass payload.native');
CREATE INDEX mapped_sibling ON bursts USING sift_preagg (receiver)
WITH (base = 'burst_col', granularity = 'part', measures = 'count(*)', refresh = 'manual');

\set q_cte 'WITH mux AS NOT MATERIALIZED (SELECT id, firmware, ''u''::text AS bank FROM receivers WHERE id < 5 UNION ALL SELECT id, firmware, ''v''::text FROM receivers WHERE id > 3), events AS NOT MATERIALIZED (SELECT b.seq, b.receiver, b.payload, r.firmware, r.bank, date_trunc(''month'', b.stamp::timestamp)::date AS axis FROM bursts b JOIN mux r ON r.id = b.receiver WHERE b.stamp BETWEEN ''2011-03-01'' AND ''2011-05-31''), decoded AS NOT MATERIALIZED (SELECT e.seq, e.receiver, e.axis, e.bank, t.amp, CASE WHEN e.payload ? ''native'' THEN t.a ELSE d.circuit END AS lane, CASE WHEN e.payload ? ''native'' THEN t.b ELSE d.socket END AS tap FROM events e CROSS JOIN LATERAL jsonb_to_recordset(e.payload -> ''ticks'') t(a text, b text, amp float8) LEFT JOIN LATERAL (SELECT circuit, socket FROM dictionary w WHERE w.firmware = e.firmware AND w.lead = t.a AND w.pin = t.b AND w.circuit IS NOT NULL AND NOT (e.payload ? ''native'') LIMIT 1) d ON true), strata AS (SELECT seq, receiver, bank, axis, lane, tap, avg(amp) AS v, count(*) AS n FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6) SELECT count(*) || '':'' || sum(ns) FROM (SELECT bank, lane, tap, count(*) AS groups, sum(n) AS ns FROM strata GROUP BY 1, 2, 3) s'

-- Heap reference answer
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE ref_cte AS SELECT (:'q_cte')::text AS q;
DROP TABLE ref_cte;
CREATE FUNCTION pg_temp.run_text(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE q INTO r;
	RETURN r;
END;
$$;
SELECT pg_temp.run_text(:'q_cte') AS cte_ref \gset
RESET sift.enable_agg;
RESET sift.enable_scan;

-- Warm cached_derived_header + verify derived acceleration before corruption
SELECT 'cte_before', pg_temp.run_text(:'q_cte') = :'cte_ref';

-- Prepare plan before corruption (exercises cached/prepared execution path)
SET plan_cache_mode = force_generic_plan;
PREPARE p_cte AS
WITH mux AS NOT MATERIALIZED (
	SELECT id, firmware, 'u'::text AS bank FROM receivers WHERE id < 5
	UNION ALL
	SELECT id, firmware, 'v'::text FROM receivers WHERE id > 3
), events AS NOT MATERIALIZED (
	SELECT b.seq, b.receiver, b.payload, r.firmware, r.bank, date_trunc('month', b.stamp::timestamp)::date AS axis
	FROM bursts b JOIN mux r ON r.id = b.receiver
	WHERE b.stamp BETWEEN '2011-03-01' AND '2011-05-31'
), decoded AS NOT MATERIALIZED (
	SELECT e.seq, e.receiver, e.axis, e.bank, t.amp,
		CASE WHEN e.payload ? 'native' THEN t.a ELSE d.circuit END AS lane,
		CASE WHEN e.payload ? 'native' THEN t.b ELSE d.socket END AS tap
	FROM events e
	CROSS JOIN LATERAL jsonb_to_recordset(e.payload -> 'ticks') t(a text, b text, amp float8)
	LEFT JOIN LATERAL (
		SELECT circuit, socket FROM dictionary w
		WHERE w.firmware = e.firmware AND w.lead = t.a AND w.pin = t.b
		  AND w.circuit IS NOT NULL AND NOT (e.payload ? 'native')
		LIMIT 1
	) d ON true
), strata AS (
	SELECT seq, receiver, bank, axis, lane, tap, avg(amp) AS v, count(*) AS n
	FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
)
SELECT count(*) || ':' || sum(ns) FROM (
	SELECT bank, lane, tap, count(*) AS groups, sum(n) AS ns FROM strata GROUP BY 1, 2, 3
) s;
SELECT 'cte_prep_before', pg_temp.run_text('EXECUTE p_cte') = :'cte_ref';

-- Inject genuinely invalid sealed V3 validation watermark (validated.version=0, validated.count=5)
SELECT pg_temp.v3_root_blk('mapped_broken') AS rblk \gset
SELECT sift._test_f2_poke_sealed('mapped_broken', :rblk, 24 + 64 + 0, 0, 8) \g /dev/null
SELECT sift._test_f2_poke_sealed('mapped_broken', :rblk, 24 + 64 + 12, 5, 4) \g /dev/null

-- Strictness: sift.on_corruption = error MUST raise XX002 and leave sift.quarantine empty
SET sift.on_corruption = error;
SELECT 'cte_error_strict', pg_temp.fails_xx002('EXECUTE p_cte'),
	(SELECT count(*) FROM sift.quarantine) = 0;

-- Strictness: sift.check() MUST stay strict (report corruption / raise XX002) and NOT quarantine even under on_corruption = quarantine
SET sift.on_corruption = quarantine;
SELECT 'check_strict_no_quar',
	(SELECT count(*) > 0 FROM sift.check('mapped_broken')),
	pg_temp.fails_xx002('SELECT sift_internal.check_raise(''mapped_broken'', false)'),
	(SELECT count(*) FROM sift.quarantine) = 0;

-- First ordinary SELECT + prepared EXECUTE inside the SAME transaction:
-- must emit WARNING, quarantine ONLY mapped_broken, and return exact heap-equivalent results.
BEGIN;
SELECT 'cte_same_tx_1', pg_temp.run_text('EXECUTE p_cte') = :'cte_ref';
SELECT 'cte_same_tx_2', pg_temp.run_text(:'q_cte') = :'cte_ref';
COMMIT;

SELECT 'cte_quar_row', index::text, error_code, reason LIKE '%Format 2.3 derived validation watermark%', detections
FROM sift.quarantine;
SELECT 'cte_status', relation::text, state, quarantined
FROM sift.status()
WHERE relation IN ('burst_col'::regclass, 'mapped_broken'::regclass, 'mapped_sibling'::regclass)
ORDER BY relation::text;

-- Base writes (INSERT/UPDATE/DELETE) + VACUUM + sift.maintain() stay clean while child is quarantined
INSERT INTO bursts VALUES (90001, 1, DATE '2011-04-01', '{"ticks":[{"a":"w1","b":"p1","amp":5}]}');
UPDATE bursts SET stamp = DATE '2011-04-02' WHERE seq = 90001;
DELETE FROM bursts WHERE seq = 90001;
VACUUM bursts;
SELECT 'maint_while_quar',
	(SELECT count(*) FROM sift.maintain('mapped_broken') WHERE NOT busy) = 1,
	(SELECT skipped_vacuums >= 1 FROM sift.quarantine WHERE index = 'mapped_broken'::regclass),
	(SELECT state = 'ready' FROM sift.status('burst_col')),
	(SELECT state = 'ready' FROM sift.status('mapped_sibling'));

-- Recovery on REINDEX clears quarantine and restores derived acceleration
REINDEX INDEX mapped_broken;
SELECT 'cte_recovered',
	(SELECT count(*) FROM sift.quarantine) = 0,
	(SELECT state = 'ready' AND NOT quarantined FROM sift.status('mapped_broken')),
	pg_temp.run_text(:'q_cte') = :'cte_ref';
DEALLOCATE p_cte;

-- =====================================================================
-- 2. Cold planning + prepared execution on simple sift_preagg & sift_proj
-- =====================================================================
CREATE TABLE metrics (id bigint PRIMARY KEY, k bigint NOT NULL, grp int NOT NULL, val int NOT NULL);
CREATE INDEX metrics_base ON metrics USING sift_col (id, k, grp, val)
WITH (key_order = 'k', preagg = 'off', track_changes = 'ctid');
INSERT INTO metrics SELECT i, i, i % 8, i % 100 FROM generate_series(1, 2000) i;
VACUUM (FREEZE, ANALYZE) metrics;
SELECT sift.promote('metrics_base') \g /dev/null

CREATE INDEX metrics_pa ON metrics USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX metrics_proj ON metrics USING sift_proj (val, id)
WITH (base = 'metrics_base', refresh = 'manual');

\set q_pa 'SELECT string_agg(grp || '':'' || c || '':'' || s, '','' ORDER BY grp) FROM (SELECT grp, count(*) c, sum(val) s FROM metrics GROUP BY grp) x'
\set q_proj 'SELECT string_agg(id::text, '','' ORDER BY val, id) FROM (SELECT id, val FROM metrics ORDER BY val, id LIMIT 10) x'

SET sift.enable_agg = off;
SET sift.enable_scan = off;
SELECT pg_temp.run_text(:'q_pa') AS pa_ref \gset
SELECT pg_temp.run_text(:'q_proj') AS proj_ref \gset
RESET sift.enable_agg;
RESET sift.enable_scan;

-- Cold planning test on metrics_pa (corrupt before any query inspects metrics_pa)
SELECT pg_temp.v3_root_blk('metrics_pa') AS pa_rblk \gset
SELECT sift._test_f2_poke_sealed('metrics_pa', :pa_rblk, 24 + 64 + 0, 0, 8) \g /dev/null
SELECT sift._test_f2_poke_sealed('metrics_pa', :pa_rblk, 24 + 64 + 12, 5, 4) \g /dev/null

SET sift.on_corruption = error;
SELECT 'pa_cold_error_strict', pg_temp.fails_xx002(:'q_pa'), (SELECT count(*) FROM sift.quarantine) = 0;

SET sift.on_corruption = quarantine;
BEGIN;
SELECT 'pa_cold_quar_1', pg_temp.run_text(:'q_pa') = :'pa_ref';
SELECT 'pa_cold_quar_2', pg_temp.run_text(:'q_pa') = :'pa_ref';
COMMIT;
SELECT 'pa_cold_quar_row', index::text, error_code, detections FROM sift.quarantine;
REINDEX INDEX metrics_pa;
SELECT 'pa_reindexed', (SELECT count(*) FROM sift.quarantine) = 0, pg_temp.run_text(:'q_pa') = :'pa_ref';

-- Prepared + cold test on sift_proj
SET enable_sort = off;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
PREPARE p_proj AS SELECT id, val FROM metrics ORDER BY val, id;
SELECT 'proj_prep_before', (SELECT count(*) FROM metrics) = 2000;
EXECUTE p_proj \g /dev/null

SELECT pg_temp.v3_root_blk('metrics_proj') AS pr_rblk \gset
SELECT sift._test_f2_poke_sealed('metrics_proj', :pr_rblk, 24 + 64 + 0, 0, 8) \g /dev/null
SELECT sift._test_f2_poke_sealed('metrics_proj', :pr_rblk, 24 + 64 + 12, 5, 4) \g /dev/null

SET sift.on_corruption = error;
SELECT 'proj_error_strict', pg_temp.fails_xx002('EXECUTE p_proj'), (SELECT count(*) FROM sift.quarantine) = 0;

SET sift.on_corruption = quarantine;
BEGIN;
EXECUTE p_proj \g /dev/null
SELECT 'proj_quar_1', (SELECT count(*) FROM sift.quarantine WHERE index = 'metrics_proj'::regclass) = 1;
SELECT 'proj_quar_2', pg_temp.run_text(:'q_proj') = :'proj_ref';
COMMIT;
RESET enable_bitmapscan;
RESET enable_indexscan;
RESET enable_seqscan;
RESET enable_sort;
SELECT 'proj_quar_row', index::text, error_code, detections FROM sift.quarantine;
REINDEX INDEX metrics_proj;
SELECT 'proj_reindexed', (SELECT count(*) FROM sift.quarantine) = 0, pg_temp.run_text(:'q_proj') = :'proj_ref';
DEALLOCATE p_proj;

-- =====================================================================
-- 3. rc10 recoverable stale-count V3 watermark MUST stay usable and
--    NEVER be marked corrupt or quarantined under on_corruption=quarantine.
-- =====================================================================
CREATE TABLE rc10_t (id bigint PRIMARY KEY, k bigint NOT NULL, grp int NOT NULL, val int NOT NULL);
CREATE INDEX rc10_base ON rc10_t USING sift_col (id, k, grp, val)
WITH (key_order = 'k', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('rc10_base', 1, NULL, 3, 1000) \g /dev/null
INSERT INTO rc10_t
SELECT p * 1000 + i, p * 1000 + i, i % 4, i
FROM generate_series(0, 2) p CROSS JOIN generate_series(1, 64) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) rc10_t;
SELECT count(*) FROM sift._test_f2_partitions('rc10_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('rc10_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('rc10_base') p
CROSS JOIN LATERAL sift._test_f2_compact('rc10_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('rc10_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

-- Add a 2nd L1 part in partition 0 -> 4 L1 parts total
INSERT INTO rc10_t SELECT 200 + i, 200 + i, i % 4, i FROM generate_series(1, 32) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) rc10_t;
SELECT count(*) FROM sift._test_f2_partitions('rc10_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('rc10_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('rc10_base') p
CROSS JOIN LATERAL sift._test_f2_compact('rc10_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('rc10_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

CREATE INDEX rc10_pa ON rc10_t USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'part', refresh = 'manual');

-- Compact partition 0 (2->1) and add 1 new L1 part in partition 2, then step with tiny budget
SELECT count(*) FROM sift._test_f2_partitions('rc10_base') p
CROSS JOIN LATERAL sift._test_f2_compact('rc10_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('rc10_base', p.part_id, p.key_lo))) c
WHERE p.part_id = 0 AND c.done \g /dev/null
INSERT INTO rc10_t SELECT 2500 + i, 2500 + i, i % 4, i FROM generate_series(1, 32) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) rc10_t;
SELECT count(*) FROM sift._test_f2_partitions('rc10_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('rc10_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('rc10_base') p
CROSS JOIN LATERAL sift._test_f2_compact('rc10_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('rc10_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

SELECT more FROM pg_temp.step('rc10_pa', 10, 67108863) \g /dev/null
-- Construct exact rc8/rc9 recoverable stale-count V3 root (clear HAS_RESUME & resume.src_gen)
SELECT pg_temp.v3_root_blk('rc10_pa') AS rc10_rblk \gset
SELECT sift._test_f2_poke_sealed('rc10_pa', :rc10_rblk, 24 + 64 + 16, 0, 8) \g /dev/null
SELECT sift._test_f2_poke_sealed('rc10_pa', :rc10_rblk, 24 + 64 + 64, 1, 4) \g /dev/null

\set q_rc10 'SELECT string_agg(grp || '':'' || c || '':'' || s, '','' ORDER BY grp) FROM (SELECT grp, count(*) c, sum(val) s FROM rc10_t GROUP BY grp) x'
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SELECT pg_temp.run_text(:'q_rc10') AS rc10_ref \gset
RESET sift.enable_agg;
RESET sift.enable_scan;

SET sift.on_corruption = quarantine;
SELECT 'rc10_recoverable_ok',
	pg_temp.run_text(:'q_rc10') = :'rc10_ref',
	(SELECT count(*) FROM sift.quarantine) = 0,
	(SELECT state = 'ready' AND NOT quarantined FROM sift.status('rc10_pa'));
SELECT 'rc10_heals_clean',
	(SELECT NOT busy FROM sift.maintain('rc10_pa')),
	(SELECT count(*) FROM sift.quarantine) = 0,
	pg_temp.run_text(:'q_rc10') = :'rc10_ref';

DROP TABLE rc10_t, metrics, bursts, dictionary, receivers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;

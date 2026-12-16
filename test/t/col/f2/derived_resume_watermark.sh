#!/usr/bin/env bash
# Lane M2-C: Finite target watermark & keyed dirty-range resume for derived refresh.
# Proves concurrent writes (earlier-part edits + new base L1 appends) during a
# multi-quantum yielded derived refresh do not cause resume churn, starvation, or
# redundant rescanning, and preserve exact EXCEPT ALL parity and sift.check = 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

done_testing
node_init drw 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=64'
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_maintenance_workers = 2
statement_timeout = '60s'"
node_start drw || bail "start failed"

sql drw <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;

CREATE FUNCTION public.drw_step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION public.drw_v3_state(
	regclass,
	OUT v3 bool, OUT levels int, OUT nleaves int,
	OUT validated_version bigint, OUT validated_count int,
	OUT resume_src_gen bigint, OUT resume_granule int)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_derived_v3_state';

CREATE PROCEDURE public.drw_flush_l1(idx regclass)
LANGUAGE plpgsql AS $$
DECLARE
	p record;
	gens bigint[];
BEGIN
	PERFORM sift._test_f2_stage_flush(idx);
	FOR p IN SELECT part_id, key_lo, has_slab FROM sift._test_f2_partitions(idx) LOOP
		IF p.has_slab THEN
			PERFORM sift._test_f2_slab_flush(idx, p.part_id, p.key_lo);
		END IF;
		SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] INTO gens
		FROM sift._test_f2_parts(idx, p.part_id, p.key_lo) WHERE level = 0;
		IF gens IS NOT NULL AND cardinality(gens) > 0 THEN
			PERFORM sift._test_f2_compact(idx, p.part_id, p.key_lo, gens);
		END IF;
	END LOOP;
END $$;

CREATE FUNCTION public.drw_exact_parity(q text)
RETURNS boolean LANGUAGE plpgsql SET sift.enable_agg = on SET sift.enable_scan = on AS $$
DECLARE
	diff_count bigint;
BEGIN
	DROP TABLE IF EXISTS _sift_res, _pg_res;
	CREATE TEMP TABLE _sift_res (row_text text) ON COMMIT DROP;
	CREATE TEMP TABLE _pg_res (row_text text) ON COMMIT DROP;
	EXECUTE format('INSERT INTO _sift_res SELECT r::text FROM (%s) r', q);
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	EXECUTE format('INSERT INTO _pg_res SELECT r::text FROM (%s) r', q);
	SELECT count(*) INTO diff_count FROM (
		(SELECT row_text FROM _sift_res EXCEPT ALL SELECT row_text FROM _pg_res)
		UNION ALL
		(SELECT row_text FROM _pg_res EXCEPT ALL SELECT row_text FROM _sift_res)
	) d;
	RETURN diff_count = 0 AND (SELECT count(*) FROM _pg_res) > 0;
END $$;

CREATE TABLE facts (id bigint PRIMARY KEY, grp int, val int);
CREATE INDEX facts_col ON facts USING sift_col (id, grp, val)
	WITH (key_order = 'id', preagg = 'off');
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 4, 1000);

INSERT INTO facts
SELECT p * 1000 + i, (p * 1000 + i) % 7, (i % 19) + 1
FROM generate_series(0, 3) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
CALL public.drw_flush_l1('facts_col');

CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (val)
	WITH (granularity = 'granule', refresh = 'manual');
SELECT busy FROM sift.maintain('facts_pa');
SQL

# Case 1: Continuous concurrent appends + earlier-part writes during multi-quantum refresh.
# Finite target watermark must bound Cycle 1 to the initial 4 L1 parts (max gen = g4),
# never scan appended parts > g4 before Cycle 1 completes and resets resume_src_gen = 0,
# and never rescan already-completed parts in Cycle 1.
c1_target=$(sql drw <<'SQL'
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=64';

-- Dirty all 4 initial L1 parts (1 row per granule across all 4 parts = 16 granules).
DELETE FROM facts WHERE (id % 1000) IN (1, 65, 129, 193);
VACUUM (FREEZE, ANALYZE) facts;

SELECT max(part_gen)
FROM sift._test_f2_partitions('facts_col') p
CROSS JOIN LATERAL sift._test_f2_parts('facts_col', p.part_id, p.key_lo) pt
WHERE pt.level > 0;
SQL
) || bail "case 1 setup failed"

c1_rows_before=$(sql drw "SELECT value FROM sift.stats() WHERE name = 'base_rows_rescanned'") || bail "stats read failed"

c1_steps=0
c1_max_rgen=0
c1_end_rgen=-1
c1_all_ok=t
c1_del_id=2
c1_app_base=10000
while :; do
	c1_steps=$((c1_steps + 1))
	step_out=$(sql drw <<'SQL'
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=64';
SELECT more, busy FROM public.drw_step('facts_pa', 10, 67108863);
SELECT resume_src_gen, resume_granule FROM public.drw_v3_state('facts_pa');
SELECT public.drw_exact_parity('SELECT grp, count(*), sum(val) FROM facts GROUP BY grp');
SELECT count(*) FROM sift.check('facts_pa');
SQL
	) || bail "case 1 step $c1_steps failed"
	IFS='|' read -r s_more s_busy <<<"$(sed -n '1p' <<<"$step_out")"
	IFS='|' read -r s_rgen s_rgran <<<"$(sed -n '2p' <<<"$step_out")"
	s_par=$(sed -n '3p' <<<"$step_out")
	s_errs=$(sed -n '4p' <<<"$step_out")
	if [[ "$s_more" != "t" || "$s_busy" != "f" || "$s_par" != "t" || "$s_errs" != "0" ]]; then
		c1_all_ok=f
	fi
	if (( s_rgen > c1_max_rgen )); then
		c1_max_rgen=$s_rgen
	fi
	c1_end_rgen=$s_rgen
	if (( c1_steps > 1 && s_rgen == 0 )); then
		break
	fi
	if (( c1_steps >= 32 )); then
		bail "Cycle 1 did not converge within 32 steps under concurrent writes"
	fi
	# Concurrent writes between quanta: append a new L1 part (> target) on every step.
	sql drw <<SQL >/dev/null || bail "case 1 concurrent write $c1_steps failed"
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=64';
INSERT INTO facts SELECT $c1_app_base + i, i % 7, (i % 13) + 1 FROM generate_series(1, 64) i;
CALL public.drw_flush_l1('facts_col');
SQL
	c1_del_id=$((c1_del_id + 1))
	c1_app_base=$((c1_app_base + 100))
done

out=$(sql drw <<'SQL'
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET max_parallel_maintenance_workers = 0;

SELECT value FROM sift.stats() WHERE name = 'base_rows_rescanned';

-- Stop concurrent writes and drain Cycle 2 cleanly.
DO $$
DECLARE
	r record;
	s int := 0;
BEGIN
	LOOP
		s := s + 1;
		SELECT * INTO r FROM public.drw_step('facts_pa', 10, 67108863);
		COMMIT;
		IF r.busy THEN
			RAISE EXCEPTION 'unexpected busy on Cycle 2 drain step %', s;
		END IF;
		IF NOT r.more THEN
			EXIT;
		END IF;
		IF s >= 64 THEN
			RAISE EXCEPTION 'Cycle 2 did not drain in 64 steps';
		END IF;
	END LOOP;
END $$;

SELECT resume_src_gen, resume_granule FROM public.drw_v3_state('facts_pa');
SELECT dirty_granules FROM sift.status('facts_pa');
SELECT public.drw_exact_parity('SELECT grp, count(*), sum(val) FROM facts GROUP BY grp');
SELECT count(*) FROM sift.check('facts_pa');
SQL
) || bail "case 1 drain failed"

c1_rows_after=$(sed -n '1p' <<<"$out")
c1_rescanned=$((c1_rows_after - c1_rows_before))
IFS='|' read -r c1_done_rgen c1_done_rgran <<<"$(sed -n '2p' <<<"$out")"
c1_done_dirty=$(sed -n '3p' <<<"$out")
c1_done_parity=$(sed -n '4p' <<<"$out")
c1_done_errs=$(sed -n '5p' <<<"$out")
diag "case1: target=$c1_target steps=$c1_steps max_rgen=$c1_max_rgen end_rgen=$c1_end_rgen all_ok=$c1_all_ok rescanned=$c1_rescanned done=($c1_done_rgen,$c1_done_rgran) dirty=$c1_done_dirty parity=$c1_done_parity errs=$c1_done_errs"

check "case1: Cycle 1 converged under continuous concurrent writes" test "$c1_steps" -ge 2 -a "$c1_steps" -le 20 -a "$c1_end_rgen" -eq 0
check "case1: finite target watermark prevented cursor from exceeding initial target_gen" test "$c1_max_rgen" -gt 0 -a "$c1_max_rgen" -le "$c1_target"
check "case1: every yielded quantum preserved MORE, parity, and sift.check = 0" test "$c1_all_ok" = "t"
check "case1: Cycle 1 rescanned at most the initial 4 parts (<= 1024 rows, zero churn)" test "$c1_rescanned" -le 1024
check "case1: Cycle 2 drained all concurrent deltas cleanly" test "$c1_done_rgen" -eq 0 -a "$c1_done_rgran" -eq 0 -a "$c1_done_dirty" -eq 0 -a "$c1_done_parity" = "t" -a "$c1_done_errs" -eq 0

# Case 2: Mid-granule yield on a single large part with concurrent edits to earlier
# granules + concurrent new L1 append. Keyed resume must advance monotonically without
# resetting granule progress, then Cycle 2 picks up only the dirty prefix granule + append.
out=$(sql drw <<'SQL'
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE big (id int PRIMARY KEY, grp int, val int);
CREATE INDEX big_col ON big USING sift_col (id, grp, val)
	WITH (key_order = 'id', preagg = 'off');
INSERT INTO big SELECT i, i % 5, (i % 17) + 1 FROM generate_series(1, 512) i;
CALL public.drw_flush_l1('big_col');
VACUUM (FREEZE, ANALYZE) big;

CREATE INDEX big_pa ON big USING sift_preagg (grp) INCLUDE (val)
	WITH (granularity = 'granule', refresh = 'manual');
SELECT busy FROM sift.maintain('big_pa');

CREATE TEMP TABLE c2_meta AS
SELECT max(part_gen) AS big_gen
FROM sift._test_f2_partitions('big_col') p
CROSS JOIN LATERAL sift._test_f2_parts('big_col', p.part_id, p.key_lo) pt
WHERE pt.level > 0;

-- Dirty all 8 granules of big_col.
DELETE FROM big WHERE id IN (1, 65, 129, 193, 257, 321, 385, 449);
VACUUM (FREEZE, ANALYZE) big;

SELECT sift.stats_reset() \g /dev/null

-- Step 1: yield mid-granule.
SELECT more, busy FROM public.drw_step('big_pa', 10, 67108863);
SELECT resume_src_gen, resume_granule FROM public.drw_v3_state('big_pa');

-- While yielded mid-granule, dirty granule 0 (< resume_granule) and append a new L1 part (> big_gen).
DELETE FROM big WHERE id = 2;
INSERT INTO big SELECT 10000 + i, i % 5, (i % 11) + 1 FROM generate_series(1, 64) i;
CALL public.drw_flush_l1('big_col');
VACUUM (FREEZE, ANALYZE) big;

-- Finish Cycle 1 (until resume_src_gen resets to 0).
CREATE TEMP TABLE c2_trace (step_no int, rgen bigint, rgran int);
DO $$
DECLARE
	r record;
	st record;
	s int := 0;
BEGIN
	LOOP
		s := s + 1;
		SELECT * INTO r FROM public.drw_step('big_pa', 10, 67108863);
		COMMIT;
		SELECT resume_src_gen, resume_granule INTO st FROM public.drw_v3_state('big_pa');
		INSERT INTO c2_trace VALUES (s, st.resume_src_gen, st.resume_granule);
		COMMIT;
		IF r.busy THEN
			RAISE EXCEPTION 'unexpected busy in case 2 step %', s;
		END IF;
		IF st.resume_src_gen = 0 THEN
			EXIT;
		END IF;
		IF s >= 32 THEN
			RAISE EXCEPTION 'case 2 Cycle 1 did not finish in 32 steps';
		END IF;
	END LOOP;
END $$;

SELECT
	(SELECT big_gen FROM c2_meta) AS big_gen,
	(SELECT coalesce(max(rgen), 0) FROM c2_trace) AS max_rgen,
	(SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned') AS c1_rescanned;

-- Cycle 2: only granule 0 (64 rows) + appended part (64 rows) = <= 128 rows rescanned!
SELECT sift.stats_reset() \g /dev/null
DO $$
DECLARE
	r record;
	s int := 0;
BEGIN
	LOOP
		s := s + 1;
		SELECT * INTO r FROM public.drw_step('big_pa', 10, 67108863);
		COMMIT;
		IF NOT r.more THEN
			EXIT;
		END IF;
		IF s >= 16 THEN
			RAISE EXCEPTION 'case 2 Cycle 2 did not finish in 16 steps';
		END IF;
	END LOOP;
END $$;

SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT dirty_granules FROM sift.status('big_pa');
SELECT public.drw_exact_parity('SELECT grp, count(*), sum(val) FROM big GROUP BY grp');
SELECT count(*) FROM sift.check('big_pa');
SQL
) || bail "case 2 failed"

IFS='|' read -r c2_s1_more c2_s1_busy <<<"$(sed -n '2p' <<<"$out")"
IFS='|' read -r c2_s1_rgen c2_s1_rgran <<<"$(sed -n '3p' <<<"$out")"
IFS='|' read -r c2_big_gen c2_max_rgen c2_c1_rows <<<"$(sed -n '4p' <<<"$out")"
c2_c2_rows=$(sed -n '5p' <<<"$out")
c2_dirty=$(sed -n '6p' <<<"$out")
c2_parity=$(sed -n '7p' <<<"$out")
c2_errs=$(sed -n '8p' <<<"$out")
diag "case2: s1=($c2_s1_more,$c2_s1_busy,$c2_s1_rgen,$c2_s1_rgran) big_gen=$c2_big_gen max_rgen=$c2_max_rgen c1_rows=$c2_c1_rows c2_rows=$c2_c2_rows dirty=$c2_dirty parity=$c2_parity errs=$c2_errs"

check "case2: mid-granule yield records keyed (src_gen, granule) cursor" test "$c2_s1_more" = "t" -a "$c2_s1_busy" = "f" -a "$c2_s1_rgen" = "$c2_big_gen" -a "$c2_s1_rgran" -gt 0
check "case2: Cycle 1 finishes big_gen without jumping to appended part or rescanning prefix" test "$c2_max_rgen" -le "$c2_big_gen" -a "$c2_c1_rows" -le 512
check "case2: Cycle 2 rescans only dirty prefix granule + appended part (<= 128 rows)" test "$c2_c2_rows" -le 128
check "case2: exact EXCEPT ALL parity and sift.check clean after Cycle 2" test "$c2_dirty" -eq 0 -a "$c2_parity" = "t" -a "$c2_errs" -eq 0

# Case 3: Parallel refresh (par.c) with concurrent appends (> target_gen) and before_cursor parts.
out=$(sql drw <<'SQL'
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_maintenance_workers = 2;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE par_t (id bigint PRIMARY KEY, grp int, val int);
CREATE INDEX par_col ON par_t USING sift_col (id, grp, val)
	WITH (key_order = 'id', preagg = 'off');
SELECT sift._test_f2_split_many('par_col', 1, NULL, 4, 1000);

INSERT INTO par_t
SELECT p * 1000 + i, (p * 1000 + i) % 7, (i % 23) + 1
FROM generate_series(0, 3) p CROSS JOIN generate_series(1, 256) i;
CALL public.drw_flush_l1('par_col');
VACUUM (FREEZE, ANALYZE) par_t;

CREATE INDEX par_pa ON par_t USING sift_preagg (grp) INCLUDE (val)
	WITH (granularity = 'granule', refresh = 'manual');
SELECT busy FROM sift.maintain('par_pa');

-- Dirty all 4 parts so parallel refresh splits across workers and defers tail under budget.
DELETE FROM par_t WHERE (id % 1000) IN (1, 65, 129, 193);
VACUUM (FREEZE, ANALYZE) par_t;

SELECT more, busy FROM public.drw_step('par_pa', 10, 67108863);
SELECT workers_launched FROM sift._test_build_stats();
SELECT resume_src_gen, resume_granule FROM public.drw_v3_state('par_pa');

-- Concurrent append + earlier-part edit while parallel refresh cursor is active.
DELETE FROM par_t WHERE id = 2;
INSERT INTO par_t SELECT 20000 + i, i % 7, (i % 19) + 1 FROM generate_series(1, 128) i;
CALL public.drw_flush_l1('par_col');
VACUUM (FREEZE, ANALYZE) par_t;

-- Drain cleanly with parallel workers enabled.
DO $$
DECLARE
	r record;
	s int := 0;
BEGIN
	LOOP
		s := s + 1;
		SELECT * INTO r FROM public.drw_step('par_pa', 10, 67108863);
		COMMIT;
		IF r.busy THEN
			RAISE EXCEPTION 'unexpected busy in case 3 step %', s;
		END IF;
		IF NOT r.more THEN
			EXIT;
		END IF;
		IF s >= 32 THEN
			RAISE EXCEPTION 'case 3 did not drain in 32 steps';
		END IF;
	END LOOP;
END $$;

SELECT resume_src_gen, resume_granule FROM public.drw_v3_state('par_pa');
SELECT dirty_granules FROM sift.status('par_pa');
SELECT public.drw_exact_parity('SELECT grp, count(*), sum(val) FROM par_t GROUP BY grp');
SELECT count(*) FROM sift.check('par_pa');
SQL
) || bail "case 3 failed"

IFS='|' read -r c3_more c3_busy <<<"$(sed -n '3p' <<<"$out")"
c3_workers=$(sed -n '4p' <<<"$out")
IFS='|' read -r c3_mid_rgen c3_mid_rgran <<<"$(sed -n '5p' <<<"$out")"
IFS='|' read -r c3_end_rgen c3_end_rgran <<<"$(sed -n '6p' <<<"$out")"
c3_dirty=$(sed -n '7p' <<<"$out")
c3_parity=$(sed -n '8p' <<<"$out")
c3_errs=$(sed -n '9p' <<<"$out")
diag "case3: s1=($c3_more,$c3_busy) workers=$c3_workers mid=($c3_mid_rgen,$c3_mid_rgran) end=($c3_end_rgen,$c3_end_rgran) dirty=$c3_dirty parity=$c3_parity errs=$c3_errs"

check "case3: parallel refresh launched workers and yielded cleanly" test "$c3_workers" -ge 1 -a "$c3_busy" = "f"
check "case3: parallel refresh drained concurrent appends and edits cleanly" test "$c3_end_rgen" -eq 0 -a "$c3_end_rgran" -eq 0 -a "$c3_dirty" -eq 0
check "case3: exact EXCEPT ALL parity and sift.check clean after parallel drain" test "$c3_parity" = "t" -a "$c3_errs" -eq 0

#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

done_testing
node_init ply 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=64'
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_maintenance_workers = 2
statement_timeout = '60s'"
node_start ply || bail "start failed"

sql ply <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;

CREATE FUNCTION public.ply_step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION public.ply_v3_state(
	regclass,
	OUT v3 bool, OUT levels int, OUT nleaves int,
	OUT validated_version bigint, OUT validated_count int,
	OUT resume_src_gen bigint, OUT resume_granule int)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_derived_v3_state';

CREATE PROCEDURE public.ply_flush_l1(idx regclass)
LANGUAGE plpgsql AS $$
DECLARE
	p record;
	gens bigint[];
BEGIN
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

CREATE FUNCTION public.ply_exact_parity(q text)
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

CREATE TABLE facts (id int PRIMARY KEY, grp int, val int);
CREATE INDEX facts_col ON facts USING sift_col (id, grp, val)
	WITH (key_order = 'id', preagg = 'off');

-- Two overlapping L1 parts so compacting them writes SEC_COMPACT_LINEAGE with non-1:1 granules
-- (check_part_lineage = true, relink_granules = false -> build_part fallback).
INSERT INTO facts SELECT i * 2 - 1, (i * 2 - 1) % 7, i % 19 FROM generate_series(1, 512) i;
CALL public.ply_flush_l1('facts_col');
INSERT INTO facts SELECT i * 2,     (i * 2) % 7,     i % 23 FROM generate_series(1, 512) i;
CALL public.ply_flush_l1('facts_col');
VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (val)
	WITH (granularity = 'granule', refresh = 'manual');
SELECT busy FROM sift.maintain('facts_pa');
SQL

# Case 1: Parallel refresh with 1 dirty L1 part (bisected across parallel workers) + 1 PART_LINEAGE
# fallback part whose build_part yields mid-granule under step budget.
out=$(sql ply <<'SQL'
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_maintenance_workers = 2;
SET sift.test_limits = 'f2_granule_rows=64';

-- Compact the two overlapping L1 parts into one lineage part (16 granules, non-1:1 lineage).
SELECT done FROM sift._test_f2_compact('facts_col', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::bigint[]
	 FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 1));

-- Record the compacted lineage part_gen (level=2).
SELECT part_gen AS lin_gen FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 2;

-- Add a new L1 dirty part with 8 granules so parallel refresh launches workers on it
-- while the compacted part takes the PART_LINEAGE fallback path in the leader.
INSERT INTO facts SELECT 10000 + i, i % 7, i % 13 FROM generate_series(1, 512) i;
CALL public.ply_flush_l1('facts_col');
VACUUM (FREEZE, ANALYZE) facts;

SELECT more, busy FROM public.ply_step('facts_pa', 10, 67108863);
SELECT workers_launched FROM sift._test_build_stats();
SELECT resume_src_gen, resume_granule FROM public.ply_v3_state('facts_pa');
SELECT dirty_granules FROM sift.status('facts_pa');
SELECT public.ply_exact_parity('SELECT grp, count(*), sum(val) FROM facts GROUP BY grp');
SELECT count(*) FROM sift.check('facts_pa');
SQL
) || bail "case 1 step1 failed"

lin_gen=$(sed -n '2p' <<<"$out")
IFS='|' read -r s1_more s1_busy <<<"$(sed -n '3p' <<<"$out")"
s1_workers=$(sed -n '4p' <<<"$out")
IFS='|' read -r s1_rgen s1_rgran <<<"$(sed -n '5p' <<<"$out")"
s1_dirty=$(sed -n '6p' <<<"$out")
s1_parity=$(sed -n '7p' <<<"$out")
s1_errs=$(sed -n '8p' <<<"$out")
diag "case1 step1: lin_gen=$lin_gen more=$s1_more busy=$s1_busy workers=$s1_workers resume=($s1_rgen,$s1_rgran) dirty=$s1_dirty parity=$s1_parity errs=$s1_errs"

check "case1: parallel refresh launched workers alongside lineage fallback" test "$s1_workers" -ge 1
check "case1: mid-granule lineage fallback yield returns MORE" test "$s1_more" = "t" -a "$s1_busy" = "f"
check "case1: durable resume cursor records yielded lineage part and granule" test "$s1_rgen" = "$lin_gen" -a "$s1_rgran" -gt 0
check "case1: status still reports dirty granules while yielded" test "$s1_dirty" -gt 0
check "case1: exact EXCEPT ALL parity holds while yielded" test "$s1_parity" = "t"
check "case1: sift.check clean while yielded" test "$s1_errs" -eq 0

# Resume until done and verify full completion, cleared cursor, exact parity, and sift.check.
out=$(sql ply <<'SQL'
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET max_parallel_maintenance_workers = 2;

DO $$
DECLARE
	r record;
	steps int := 0;
BEGIN
	LOOP
		steps := steps + 1;
		SELECT * INTO r FROM public.ply_step('facts_pa', 10, 67108863);
		COMMIT;
		IF r.busy THEN
			RAISE EXCEPTION 'unexpected busy on resume step %', steps;
		END IF;
		IF NOT r.more THEN
			EXIT;
		END IF;
		IF steps > 64 THEN
			RAISE EXCEPTION 'did not finish lineage yield resume in 64 steps';
		END IF;
	END LOOP;
END $$;

SELECT resume_src_gen, resume_granule FROM public.ply_v3_state('facts_pa');
SELECT dirty_granules FROM sift.status('facts_pa');
SELECT public.ply_exact_parity('SELECT grp, count(*), sum(val) FROM facts GROUP BY grp');
SELECT count(*) FROM sift.check('facts_pa');
SQL
) || bail "case 1 resume failed"

IFS='|' read -r d1_rgen d1_rgran <<<"$(sed -n '1p' <<<"$out")"
d1_dirty=$(sed -n '2p' <<<"$out")
d1_parity=$(sed -n '3p' <<<"$out")
d1_errs=$(sed -n '4p' <<<"$out")
diag "case1 done: resume=($d1_rgen,$d1_rgran) dirty=$d1_dirty parity=$d1_parity errs=$d1_errs"

check "case1: resume cursor cleared after completion" test "$d1_rgen" -eq 0 -a "$d1_rgran" -eq 0
check "case1: zero dirty granules after completion" test "$d1_dirty" -eq 0
check "case1: exact EXCEPT ALL parity after completion" test "$d1_parity" = "t"
check "case1: sift.check clean after completion" test "$d1_errs" -eq 0

# Case 2: Two PART_LINEAGE fallback parts + one parallel PART_DIRTY part.
# First lineage part yields mid-granule; second lineage part must be deferred with
# superseded sources retained, then both complete cleanly on resume.
out=$(sql ply <<'SQL'
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_maintenance_workers = 2;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE facts2 (id int PRIMARY KEY, grp int, val int);
CREATE INDEX facts2_col ON facts2 USING sift_col (id, grp, val)
	WITH (key_order = 'id', preagg = 'off');
SELECT sift._test_f2_split_many('facts2_col', 1, NULL, 2, 5000);

INSERT INTO facts2 SELECT i * 2 - 1,        (i * 2 - 1) % 5, i % 11 FROM generate_series(1, 256) i;
INSERT INTO facts2 SELECT 5000 + i * 2 - 1, (i * 2 - 1) % 5, i % 17 FROM generate_series(1, 256) i;
CALL public.ply_flush_l1('facts2_col');
INSERT INTO facts2 SELECT i * 2,            (i * 2) % 5,     i % 13 FROM generate_series(1, 256) i;
INSERT INTO facts2 SELECT 5000 + i * 2,     (i * 2) % 5,     i % 19 FROM generate_series(1, 256) i;
CALL public.ply_flush_l1('facts2_col');
VACUUM (FREEZE, ANALYZE) facts2;

CREATE INDEX facts2_pa ON facts2 USING sift_preagg (grp) INCLUDE (val)
	WITH (granularity = 'granule', refresh = 'manual');
SELECT busy FROM sift.maintain('facts2_pa');

-- Compact both partitions' L1 pairs into two non-1:1 lineage parts.
DO $$
DECLARE
	p record;
	gens bigint[];
BEGIN
	FOR p IN SELECT part_id, key_lo FROM sift._test_f2_partitions('facts2_col') ORDER BY part_id LOOP
		SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] INTO gens
		FROM sift._test_f2_parts('facts2_col', p.part_id, p.key_lo) WHERE level = 1;
		IF gens IS NOT NULL AND cardinality(gens) >= 2 THEN
			PERFORM sift._test_f2_compact('facts2_col', p.part_id, p.key_lo, gens);
		END IF;
	END LOOP;
END $$;

-- Add a dirty L1 part in the third partition so parallel refresh runs workers + both PART_LINEAGE parts.
INSERT INTO facts2 SELECT 20000 + i, i % 5, i % 29 FROM generate_series(1, 512) i;
CALL public.ply_flush_l1('facts2_col');
VACUUM (FREEZE, ANALYZE) facts2;

SELECT more, busy FROM public.ply_step('facts2_pa', 10, 67108863);
SELECT workers_launched FROM sift._test_build_stats();
SELECT resume_src_gen, resume_granule FROM public.ply_v3_state('facts2_pa');
SELECT public.ply_exact_parity('SELECT grp, count(*), sum(val) FROM facts2 GROUP BY grp');

DO $$
DECLARE
	r record;
	steps int := 0;
BEGIN
	LOOP
		steps := steps + 1;
		SELECT * INTO r FROM public.ply_step('facts2_pa', 10, 67108863);
		COMMIT;
		IF r.busy THEN
			RAISE EXCEPTION 'unexpected busy on case2 resume step %', steps;
		END IF;
		IF NOT r.more THEN
			EXIT;
		END IF;
		IF steps > 64 THEN
			RAISE EXCEPTION 'case2 did not finish in 64 steps';
		END IF;
	END LOOP;
END $$;

SELECT resume_src_gen, resume_granule FROM public.ply_v3_state('facts2_pa');
SELECT dirty_granules FROM sift.status('facts2_pa');
SELECT public.ply_exact_parity('SELECT grp, count(*), sum(val) FROM facts2 GROUP BY grp');
SELECT count(*) FROM sift.check('facts2_pa');
SQL
) || bail "case 2 failed"

IFS='|' read -r c2_more c2_busy <<<"$(sed -n '3p' <<<"$out")"
c2_workers=$(sed -n '4p' <<<"$out")
IFS='|' read -r c2_rgen c2_rgran <<<"$(sed -n '5p' <<<"$out")"
c2_mid_parity=$(sed -n '6p' <<<"$out")
IFS='|' read -r c2_end_rgen c2_end_rgran <<<"$(sed -n '7p' <<<"$out")"
c2_dirty=$(sed -n '8p' <<<"$out")
c2_end_parity=$(sed -n '9p' <<<"$out")
c2_errs=$(sed -n '10p' <<<"$out")
diag "case2: more=$c2_more busy=$c2_busy workers=$c2_workers mid_resume=($c2_rgen,$c2_rgran) mid_parity=$c2_mid_parity end_resume=($c2_end_rgen,$c2_end_rgran) dirty=$c2_dirty end_parity=$c2_end_parity errs=$c2_errs"

check "case2: parallel workers launched with two lineage fallback parts" test "$c2_workers" -ge 1
check "case2: first lineage fallback yields MORE with durable cursor" test "$c2_more" = "t" -a "$c2_busy" = "f" -a "$c2_rgen" -gt 0 -a "$c2_rgran" -gt 0
check "case2: exact EXCEPT ALL parity holds while yielded" test "$c2_mid_parity" = "t"
check "case2: resume drains both lineage parts and clears cursor" test "$c2_end_rgen" -eq 0 -a "$c2_end_rgran" -eq 0 -a "$c2_dirty" -eq 0
check "case2: exact EXCEPT ALL parity and sift.check clean after drain" test "$c2_end_parity" = "t" -a "$c2_errs" -eq 0

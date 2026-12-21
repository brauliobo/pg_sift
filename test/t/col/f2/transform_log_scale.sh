#!/usr/bin/env bash
# Lane M4-E: verify decoded TransformRoot reuse, linear sorted-merge root rewrites,
# batched vacuum publication, clean pruning after derived acks, and exact parity at
# 64 / 256 / 1,024 retained transformation-log events.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

done_testing
node_init tls 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
synchronous_commit = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=32'
statement_timeout = '120s'"
node_start tls || bail "start failed"

sql tls <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;

CREATE TABLE dim_pairs (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id));
INSERT INTO dim_pairs SELECT i, i % 3 FROM generate_series(1, 32) i;

CREATE TABLE facts (id int, entity_id int, event_date date, kind int, amount int);
INSERT INTO facts SELECT i, (i % 32) + 1, date '2025-01-01' + (i % 28), i % 4, (i % 73) + 1
FROM generate_series(1, 64) i;
VACUUM (FREEZE, ANALYZE) facts, dim_pairs;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, kind, amount)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
CREATE INDEX facts_pa_part ON facts USING sift_preagg (kind) INCLUDE (amount)
	WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX facts_pa_gran ON facts USING sift_preagg (kind) INCLUDE (amount)
	WITH (granularity = 'granule', refresh = 'manual');
CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
	WITH (base = 'facts_col', pairs = 'dim_pairs(entity_id, group_id)', dims = 'kind', measures = 'amount', refresh = 'manual');

CREATE FUNCTION public.xform_stats(regclass, bool) RETURNS text
	AS '$libdir/pg_sift', 'sift_test_transform_log_stats' LANGUAGE C;

CREATE PROCEDURE public.append_events(start_b int, end_b int) LANGUAGE plpgsql AS $$
DECLARE
	b int;
	gens bigint[];
BEGIN
	FOR b IN start_b..end_b LOOP
		INSERT INTO facts
		SELECT 10000 + b * 32 + i, ((b * 32 + i) % 32) + 1,
		       date '2025-02-01' + ((b + i) % 28), (b + i) % 4, ((b * 7 + i) % 89) + 1
		FROM generate_series(1, 32) i;
		COMMIT;
		PERFORM bool_or(sift._test_f2_slab_flush('facts_col', part_id, key_lo))
		FROM sift._test_f2_partitions('facts_col') WHERE has_slab;
		SELECT array_agg(part_gen ORDER BY part_gen) INTO gens
		FROM (SELECT part_gen FROM sift._test_f2_parts('facts_col', 1, NULL) ORDER BY part_gen LIMIT 2) s;
		IF array_length(gens, 1) >= 2 THEN
			PERFORM sift._test_f2_compact('facts_col', 1, NULL, gens);
		END IF;
		COMMIT;
	END LOOP;
END $$;

CREATE FUNCTION public.exact_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt bigint;
BEGIN
	EXECUTE format('CREATE TEMP TABLE _sift_accel ON COMMIT DROP AS %s', q);
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE _sift_native ON COMMIT DROP AS %s', q);
	RESET sift.enable_agg;
	EXECUTE 'SELECT count(*) FROM ((TABLE _sift_accel EXCEPT ALL TABLE _sift_native) UNION ALL (TABLE _sift_native EXCEPT ALL TABLE _sift_accel)) d' INTO diff_cnt;
	DROP TABLE _sift_accel, _sift_native;
	RETURN diff_cnt = 0;
END $$;
SQL

# 1. Exercise 64 / 256 / 1,024 retained events in one backend, then derived refresh, parity, and pruning.
out=$(sql tls <<'SQL'
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;

SELECT public.xform_stats(NULL, true) IS NOT NULL;
CALL public.append_events(1, 64);
SELECT public.xform_stats('facts_col', true);

CALL public.append_events(65, 256);
SELECT public.xform_stats('facts_col', true);

CALL public.append_events(257, 1024);
SELECT public.xform_stats('facts_col', true);

VACUUM (FREEZE) facts;
SELECT public.xform_stats(NULL, true) IS NOT NULL;
SELECT * FROM sift.maintain('facts_pa_part') \g /dev/null
SELECT * FROM sift.maintain('facts_pa_gran') \g /dev/null
SELECT * FROM sift.maintain('facts_scope') \g /dev/null
SELECT public.xform_stats('facts_col', true);

SELECT public.exact_parity('SELECT kind, count(*), sum(amount) FROM facts GROUP BY kind'),
       public.exact_parity('SELECT kind, count(*), sum(amount) FROM facts JOIN dim_pairs USING (entity_id) WHERE group_id = 1 GROUP BY kind'),
       (SELECT count(*) = 0 FROM sift.check('facts_col')),
       (SELECT count(*) = 0 FROM sift.check('facts_pa_part')),
       (SELECT count(*) = 0 FROM sift.check('facts_pa_gran')),
       (SELECT count(*) = 0 FROM sift.check('facts_scope'));

SELECT public.xform_stats(NULL, true) IS NOT NULL;
VACUUM (FREEZE) facts;
SELECT public.xform_stats('facts_col', true);

SELECT public.exact_parity('SELECT kind, count(*), sum(amount) FROM facts GROUP BY kind'),
       public.exact_parity('SELECT kind, count(*), sum(amount) FROM facts JOIN dim_pairs USING (entity_id) WHERE group_id = 1 GROUP BY kind'),
       (SELECT count(*) = 0 FROM sift.check('facts_col')),
       (SELECT count(*) = 0 FROM sift.check('facts_pa_part')),
       (SELECT count(*) = 0 FROM sift.check('facts_pa_gran')),
       (SELECT count(*) = 0 FROM sift.check('facts_scope'));
SQL
) || bail "scale scenario failed"

s64=$(sed -n '2p' <<<"$out")
s256=$(sed -n '3p' <<<"$out")
s1024=$(sed -n '4p' <<<"$out")
smaint=$(sed -n '6p' <<<"$out")
sparity1=$(sed -n '7p' <<<"$out")
sprune=$(sed -n '9p' <<<"$out")
sparity2=$(sed -n '10p' <<<"$out")

diag "scale_64=$s64 scale_256=$s256 scale_1024=$s1024 maint=$smaint prune=$sprune"

IFS='|' read -r r64 h64 w64 f64 n64 <<<"$s64"
check "64 retained events recorded" test "$n64" -eq 64
check "64 events: bounded root reads (<=1)" test "$r64" -le 1
check "64 events: decoded root cache hits (>=63)" test "$h64" -ge 63
check "64 events: exact root writes (64)" test "$w64" -eq 64
check "64 events: zero full directory sorts" test "$f64" -eq 0

IFS='|' read -r r256 h256 w256 f256 n256 <<<"$s256"
check "256 retained events recorded" test "$n256" -eq 256
check "256 events: zero root disk reads on append" test "$r256" -eq 0
check "256 events: decoded root cache hits (>=192)" test "$h256" -ge 192
check "256 events: exact root writes (192)" test "$w256" -eq 192
check "256 events: zero full directory sorts" test "$f256" -eq 0

IFS='|' read -r r1024 h1024 w1024 f1024 n1024 <<<"$s1024"
check "1024 retained events recorded" test "$n1024" -eq 1024
check "1024 events: zero root disk reads on append" test "$r1024" -eq 0
check "1024 events: decoded root cache hits (>=768)" test "$h1024" -ge 768
check "1024 events: exact root writes (768)" test "$w1024" -eq 768
check "1024 events: zero full directory sorts" test "$f1024" -eq 0

IFS='|' read -r rm hm wm fm nm <<<"$smaint"
check "1024-event derived refresh: zero root disk reads" test "$rm" -eq 0
check "1024-event derived refresh: reused cached root (hits>0)" test "$hm" -gt 0
check "1024-event derived refresh: zero root writes" test "$wm" -eq 0
check "1024-event derived refresh: exact parity and clean check" test "$sparity1" == "t|t|t|t|t|t"

IFS='|' read -r rp hp wp fp np <<<"$sprune"
check "post-ack prune: all 1024 events pruned (ndir=0)" test "$np" -eq 0
check "post-ack prune: zero root disk reads" test "$rp" -eq 0
check "post-ack prune: zero root writes when fully pruned" test "$wp" -eq 0
check "post-ack prune: exact parity and clean check" test "$sparity2" == "t|t|t|t|t|t"

# 2. Batched vacuum publication on sift_table (multiple chunks -> 1 root write, 0 full sorts).
out_batch=$(sql tls <<'SQL'
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE tbl_batch (id int PRIMARY KEY, entity_id int, event_date date, kind int, amount int) USING sift_table;
INSERT INTO tbl_batch SELECT i, (i % 32) + 1, date '2025-01-01' + (i % 28), i % 4, (i % 61) + 1
FROM generate_series(1, 128) i;
VACUUM (FREEZE, ANALYZE) tbl_batch;

CREATE INDEX tbl_batch_pa ON tbl_batch USING sift_preagg (kind) INCLUDE (amount)
	WITH (granularity = 'granule', refresh = 'manual');
CREATE INDEX tbl_batch_sc ON tbl_batch USING sift_scope (entity_id, event_date)
	WITH (pairs = 'dim_pairs(entity_id, group_id)', dims = 'kind', measures = 'amount', refresh = 'manual');

INSERT INTO tbl_batch SELECT 1000 + i, (i % 32) + 1, date '2025-02-01' + (i % 28), i % 4, (i % 59) + 1
FROM generate_series(1, 128) i;
INSERT INTO tbl_batch SELECT 2000 + i, (i % 32) + 1, date '2025-03-01' + (i % 28), i % 4, (i % 53) + 1
FROM generate_series(1, 128) i;
INSERT INTO tbl_batch SELECT 3000 + i, (i % 32) + 1, date '2025-04-01' + (i % 28), i % 4, (i % 47) + 1
FROM generate_series(1, 128) i;

SELECT public.xform_stats(NULL, true) IS NOT NULL;
VACUUM (FREEZE) tbl_batch;
SELECT public.xform_stats('tbl_batch', true);

SELECT * FROM sift.maintain('tbl_batch_pa') \g /dev/null
SELECT * FROM sift.maintain('tbl_batch_sc') \g /dev/null
SELECT public.exact_parity('SELECT kind, count(*), sum(amount) FROM tbl_batch GROUP BY kind'),
       public.exact_parity('SELECT kind, count(*), sum(amount) FROM tbl_batch JOIN dim_pairs USING (entity_id) WHERE group_id = 1 GROUP BY kind'),
       (SELECT count(*) = 0 FROM sift.check('tbl_batch')),
       (SELECT count(*) = 0 FROM sift.check('tbl_batch_pa')),
       (SELECT count(*) = 0 FROM sift.check('tbl_batch_sc'));
SQL
) || bail "batched vacuum publication failed"

sbatch=$(sed -n '2p' <<<"$out_batch")
sparity_b=$(sed -n '3p' <<<"$out_batch")
diag "vac_batch=$sbatch"
IFS='|' read -r rb hb wb fb nb <<<"$sbatch"
# Commit 30b82e3f74 enabled tail-shrink relocation of lineage event parts in
# sift_transform_move_event(), which writes a second root part when moving an
# event part during VACUUM (1 publication write + 1 tail-relocation write).
check "batched vacuum publication: bounded root writes (<=2)" test "$wb" -le 2
check "batched vacuum publication: zero full sorts" test "$fb" -eq 0
check "batched vacuum publication: exact parity and clean check" test "$sparity_b" == "t|t|t|t|t"

# 3. Fresh backend (cold cache / restart-equivalent visibility) exact parity + clean check.
cold=$(sql tls <<'SQL'
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
SELECT public.exact_parity('SELECT kind, count(*), sum(amount) FROM facts GROUP BY kind'),
       public.exact_parity('SELECT kind, count(*), sum(amount) FROM facts JOIN dim_pairs USING (entity_id) WHERE group_id = 1 GROUP BY kind'),
       (SELECT count(*) = 0 FROM sift.check('facts_col')),
       (SELECT count(*) = 0 FROM sift.check('facts_pa_part')),
       (SELECT count(*) = 0 FROM sift.check('facts_pa_gran')),
       (SELECT count(*) = 0 FROM sift.check('facts_scope'));
SQL
) || bail "cold backend check failed"
check "fresh backend: exact parity and clean check" test "$cold" == "t|t|t|t|t|t"

finish

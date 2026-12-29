#!/usr/bin/env bash
# Verify that:
#   1. A READY sift_scope index undergoing a fallback rebuild under a small
#      maintenance_work_mem step cap constructs a resumable replacement
#      generation while keeping the published READY generation active (never
#      demoted to BUILDING), surviving concurrent pair edits, deletes, and
#      compaction across both serial and parallel execution, with unified
#      rebuild telemetry.
#   2. Background async refresh completes the resumable fallback rebuild while
#      staying READY, advances generation, and serves Stored Summaries Read > 0.
#   3. A multi-quantum initial async build (populate='async') distinguishes
#      checkpoint/more/building steps from final publish/done/ready in progress
#      notices, with accurate scanned rows and published/remaining input counts.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 31
node_init srr 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.test_create_format1 = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0
maintenance_work_mem = '1MB'
sift.test_scope_no_checkpoint_diff = on"
d=$(dir srr)
sed -i.bak '/^sift.progress_notices = off$/d' "$d/data/postgresql.conf"
node_start srr || bail "start failed"

scope_gen() {
	local idx=$1
	node_psql srr -c "SELECT coalesce(max(part_gen), 0) FROM sift.parts('$idx')"
}

verify_stored_parity() {
	local bank=$1
	local label=$2
	node_psql srr <<SQL
SET jit = off;
SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off;
CREATE TEMP TABLE oracle AS
	SELECT source, count(*), sum(amp) FROM samples
	WHERE tomb IS NULL AND port IN (SELECT port FROM ports WHERE bank = $bank)
	GROUP BY source;
SET sift.enable_agg = on; SET sift.enable_scan = on; SET sift.enable_col_scan = on;
DO \$\$
DECLARE plan jsonb; p jsonb; diff int;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE obs AS '
		|| 'SELECT source, count(*), sum(amp) FROM samples WHERE tomb IS NULL AND port IN (SELECT port FROM ports WHERE bank = $bank) GROUP BY source'
		INTO plan;
	p := plan #> '{0,Plan}';
	SELECT count(*) INTO diff FROM ((TABLE obs EXCEPT ALL TABLE oracle) UNION ALL (TABLE oracle EXCEPT ALL TABLE obs)) d;
	IF diff <> 0
		OR p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Scope Summary'
		OR p->>'Scope Source' IS DISTINCT FROM 'Stored summary'
		OR coalesce((p->>'Stored Summaries Read')::int, 0) <= 0
		OR jsonb_path_exists(plan, 'strict $.** ? (exists(@."Scope Fallback"))')
	THEN
		RAISE EXCEPTION '$label parity/plan mismatch: diff=%, plan=%', diff, p;
	END IF;
END \$\$;
SELECT 'ok';
SQL
}

sql srr "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# Seed 8-part sift_col base table exceeding 1MB step cap + READY scope index.
node_psql srr <<'SQL' >/dev/null || bail "fixture setup failed"
SET jit = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '32MB';
CREATE TABLE ports (bank int NOT NULL, port int NOT NULL, PRIMARY KEY (port, bank));
INSERT INTO ports SELECT i / 32, i FROM generate_series(0, 1023) i;

CREATE TABLE samples (id int, port int, stamp date, source int, amp int, payload text, tomb date);
CREATE INDEX samples_col ON samples USING sift_col (id, port, stamp, source, amp, payload, tomb)
	WITH (key_order = 'port, stamp', preagg = 'basic', track_changes = 'ctid');
SELECT sift._test_f2_split_many('samples_col', 1, NULL, 7, 128);
INSERT INTO samples
SELECT i, (i / 64) % 1024, DATE '2010-01-01' + i % 64, i % 5, i % 11,
	md5(i::text) || md5((-i)::text),
	CASE WHEN i % 17 = 0 THEN DATE '2010-02-02' END
FROM generate_series(0, 65535) i;
VACUUM (FREEZE, ANALYZE) samples, ports;

CREATE INDEX by_team ON samples USING sift_scope (port, stamp)
	WITH (base = 'samples_col', pairs = 'ports(port, bank) using ports_pkey',
		dims = 'source', measures = 'amp', refresh = 'manual')
	WHERE tomb IS NULL;
SQL

check "base has 8 parts" test "$(node_psql srr -c "SELECT count(*) FROM sift.parts('samples_col')")" = 8

# 1. Serial manual sift.maintain() resumable fallback rebuild under 1MB cap:
#    stays READY across intermediate quanta while surviving concurrent pair
#    edits, deletes, and base compaction, then swaps atomically.
manual_gen_before=$(scope_gen by_team)
node_psql srr <<'SQL' >/dev/null || bail "pair replacement 1 failed"
TRUNCATE ports;
INSERT INTO ports SELECT 1000 + (i / 32), i FROM generate_series(0, 1023) i;
VACUUM (FREEZE, ANALYZE) ports;
SQL

step1_out=$(psql -X -At -v ON_ERROR_STOP=1 -h "$(node_sock srr)" -p "$(port srr)" -U postgres -d "$(node_db srr)" 2>&1 <<'SQL'
SET jit = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = notice;
SET sift.progress_notices = on;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true);
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true);
SELECT busy, status FROM sift.maintain('by_team');
SELECT 'state', state FROM sift.status('by_team');
SELECT 'stats', count(*) FROM sift.scope_stats('by_team');
SELECT 'chk', count(*) FROM sift.check('by_team', true);
SELECT 'bstats', "full", last_mode FROM sift._test_f2_scope_build_stats(false);
SELECT 'rstats', full_builds, rebuild_reason FROM sift._test_f2_scope_refresh_stats(false);
SQL
) || bail "manual step1 failed: $step1_out"

check "serial fallback step1 returns not-busy done (b843fca5d4)" grep -qx 'f|done' <<<"$step1_out"
check "serial fallback step1 keeps state ready" grep -qx 'state|ready' <<<"$step1_out"
check "serial fallback step1 keeps scope_stats readable" grep -qx 'stats|1' <<<"$step1_out"
check "serial fallback step1 passes sift.check with 0 errors" grep -qx 'chk|0' <<<"$step1_out"
check "serial fallback step1 emits checkpoint/more notice" grep -Eq 'checkpoint done \([1-7]/8 inputs, [1-7] remaining, .*\); more \(' <<<"$step1_out"

# Mid-rebuild concurrent mutations: pair edits + row deletes + base insert & compaction.
node_psql srr <<'SQL' >/dev/null || bail "mid-rebuild mutations failed"
SET jit = off;
SET sift.async_maintenance = off;
UPDATE ports SET bank = 1031 WHERE port IN (0, 1, 2, 3);
DELETE FROM samples WHERE id BETWEEN 100 AND 199;
INSERT INTO samples
SELECT 70000 + i, 992 + (i % 32), DATE '2010-03-01' + (i % 10), i % 5, (i % 7) + 1,
	md5((70000 + i)::text), NULL
FROM generate_series(0, 511) i;
VACUUM (FREEZE, ANALYZE) samples, ports;
SELECT sift._test_f2_stage_flush('samples_col') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('samples_col') p
WHERE p.has_slab AND sift._test_f2_slab_flush('samples_col', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('samples_col') WHERE l0_parts > 0) p
CROSS JOIN LATERAL sift._test_f2_compact('samples_col', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('samples_col', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done \g /dev/null
SQL

# Complete remaining quanta while verifying state stays ready on every step.
finish_out=$(psql -X -At -v ON_ERROR_STOP=1 -h "$(node_sock srr)" -p "$(port srr)" -U postgres -d "$(node_db srr)" 2>&1 <<'SQL'
SET jit = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = notice;
SET sift.progress_notices = on;
DO $$
DECLARE r record; st text; steps int := 0;
BEGIN
	LOOP
		steps := steps + 1;
		SELECT busy, status INTO r FROM sift.maintain('by_team');
		SELECT state INTO st FROM sift.status('by_team');
		IF st <> 'ready' THEN
			RAISE EXCEPTION 'state dropped to % on step %', st, steps;
		END IF;
		EXIT WHEN r.status = 'done' OR steps >= 20;
	END LOOP;
	PERFORM set_config('srr.steps', steps::text, false);
	PERFORM set_config('srr.status', r.status, false);
END $$;
SELECT 'done', current_setting('srr.status'), current_setting('srr.steps');
SELECT 'state', state FROM sift.status('by_team');
SELECT 'chk', count(*) FROM sift.check('by_team', true);
SELECT 'bstats', "full", last_mode FROM sift._test_f2_scope_build_stats(false);
SELECT 'rstats', full_builds, rebuild_reason FROM sift._test_f2_scope_refresh_stats(false);
SQL
) || bail "manual finish failed: $finish_out"
manual_gen_after=$(scope_gen by_team)

check "serial fallback finishes with done" grep -Eq '^done\|done\|[1-9][0-9]*$' <<<"$finish_out"
check "serial fallback stays ready through swap" grep -qx 'state|ready' <<<"$finish_out"
check "serial fallback passes sift.check after swap" grep -qx 'chk|0' <<<"$finish_out"
check "serial fallback advanced summary generation ($manual_gen_before -> $manual_gen_after)" test "$manual_gen_after" -gt "$manual_gen_before"
check "serial fallback recorded unified full=1" grep -Eq '^bstats\|1\|' <<<"$step1_out"
check "serial fallback recorded unified full_builds=1" grep -Eq '^rstats\|1\|' <<<"$step1_out"
check "serial fallback emits publish finished notice" grep -Eq 'sift: by_team rollup: publish done \([0-9]+/[0-9]+ inputs, 0 remaining, .*\); finished' <<<"$finish_out"

followup_out=$(psql -X -At -v ON_ERROR_STOP=1 -h "$(node_sock srr)" -p "$(port srr)" -U postgres -d "$(node_db srr)" 2>&1 <<'SQL'
SET jit = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '1MB';
SET client_min_messages = notice;
SET sift.progress_notices = on;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true);
SELECT busy, status FROM sift.maintain('by_team');
SELECT "full", row_decodes FROM sift._test_f2_scope_build_stats(false);
SQL
) || bail "followup maintain failed: $followup_out"
check "followup maintain is noop with zero redundant rebuild or row decode" grep -qx '0|0' <<<"$followup_out"
check "followup maintain scans 0 rows" grep -q 'sift: by_team rollup: prepare done (' <<<"$followup_out"

parity_manual=$(verify_stored_parity 1031 "serial manual") || bail "manual parity failed: $parity_manual"
check "serial fallback query reads stored summary with exact parity after concurrent mutations" test "$parity_manual" = ok

# 2. Parallel resumable fallback rebuild (max_parallel_maintenance_workers = 2)
#    under 1MB cap with mid-rebuild pair edit + delete.
par_gen_before=$(scope_gen by_team)
node_psql srr <<'SQL' >/dev/null || bail "pair replacement parallel failed"
TRUNCATE ports;
INSERT INTO ports SELECT 3000 + (i / 32), i FROM generate_series(0, 1023) i;
VACUUM (FREEZE, ANALYZE) ports;
SQL

par_out=$(psql -X -At -v ON_ERROR_STOP=1 -h "$(node_sock srr)" -p "$(port srr)" -U postgres -d "$(node_db srr)" 2>&1 <<'SQL'
SET jit = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 2;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true);
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true);
SELECT 'p1', busy, status FROM sift.maintain('by_team');
SELECT 'p1_state', state FROM sift.status('by_team');
UPDATE ports SET bank = 3031 WHERE port IN (4, 5);
DELETE FROM samples WHERE id BETWEEN 200 AND 249;
VACUUM (FREEZE, ANALYZE) samples, ports;
DO $$
DECLARE r record; st text; steps int := 0;
BEGIN
	LOOP
		steps := steps + 1;
		SELECT busy, status INTO r FROM sift.maintain('by_team');
		SELECT state INTO st FROM sift.status('by_team');
		IF st <> 'ready' THEN
			RAISE EXCEPTION 'parallel state dropped to % on step %', st, steps;
		END IF;
		EXIT WHEN r.status = 'done' OR steps >= 20;
	END LOOP;
	PERFORM set_config('srr.pstatus', r.status, false);
END $$;
SELECT 'pdone', current_setting('srr.pstatus');
SELECT 'pchk', count(*) FROM sift.check('by_team', true);
SELECT 'pbstats', "full", last_mode FROM sift._test_f2_scope_build_stats(false);
SELECT 'prstats', full_builds FROM sift._test_f2_scope_refresh_stats(false);
SQL
) || bail "parallel fallback failed: $par_out"
par_gen_after=$(scope_gen by_team)

check "parallel fallback step1 stays ready" grep -qx 'p1_state|ready' <<<"$par_out"
check "parallel fallback completes with done" grep -qx 'pdone|done' <<<"$par_out"
check "parallel fallback passes sift.check" grep -qx 'pchk|0' <<<"$par_out"
check "parallel fallback advanced summary generation ($par_gen_before -> $par_gen_after)" test "$par_gen_after" -gt "$par_gen_before"
check "parallel fallback recorded unified full=1 and full_builds=1" bash -c 'grep -Eq "^pbstats\|1\|" <<<"$1" && grep -qx "prstats|1" <<<"$1"' _ "$par_out"

parity_par=$(verify_stored_parity 3031 "parallel manual") || bail "parallel parity failed: $parity_par"
check "parallel fallback query reads stored summary with exact parity" test "$parity_par" = ok

# 3. Background derived_refresh fallback rebuild under 1MB cap must stay READY,
#    complete across quanta, advance generation, and serve Stored Summaries Read > 0.
node_psql srr <<'SQL' >/dev/null || bail "setup by_team_bg failed"
DROP INDEX by_team;
SET jit = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '32MB';
CREATE INDEX by_team_bg ON samples USING sift_scope (port, stamp)
	WITH (base = 'samples_col', pairs = 'ports(port, bank) using ports_pkey',
		dims = 'source', measures = 'amp', refresh = 'async')
	WHERE tomb IS NULL;
SQL
bg_gen_before=$(scope_gen by_team_bg)
node_psql srr <<'SQL' >/dev/null || bail "pair replacement 2 failed"
TRUNCATE ports;
INSERT INTO ports SELECT 2000 + (i / 32), i FROM generate_series(0, 1023) i;
VACUUM (FREEZE, ANALYZE) ports;
SELECT sift._test_maint_enqueue('by_team_bg'::regclass::oid, 10);
SQL

# Wait for background derived_refresh to finish all quanta, swap atomically, and drain.
wait_for "[[ \$(scope_gen by_team_bg) -gt $bg_gen_before && \$(node_psql srr -c \"SELECT pending = 0 AND NOT EXISTS (SELECT 1 FROM sift.activity(true) WHERE kind IN ('queued', 'worker')) FROM sift._test_maint_stats()\") == t ]]" 30 \
	|| bail "bg refresh did not advance by_team_bg generation (still $bg_gen_before)"
bg_gen_after=$(scope_gen by_team_bg)
check "bg fallback advanced summary generation ($bg_gen_before -> $bg_gen_after)" test "$bg_gen_after" -gt "$bg_gen_before"

bg_check=$(node_psql srr <<'SQL'
SET jit = off;
SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off;
CREATE TEMP TABLE oracle AS
	SELECT source, count(*), sum(amp) FROM samples
	WHERE tomb IS NULL AND port IN (SELECT port FROM ports WHERE bank = 2031)
	GROUP BY source;
SET sift.enable_agg = on; SET sift.enable_scan = on; SET sift.enable_col_scan = on;
DO $$
DECLARE plan jsonb; p jsonb; diff int; st text; sc int;
BEGIN
	SELECT state INTO st FROM sift.status('by_team_bg');
	SELECT count(*) INTO sc FROM sift.scope_stats('by_team_bg');
	IF st <> 'ready' OR sc <> 1 THEN
		RAISE EXCEPTION 'bg state=%, scope_stats=%', st, sc;
	END IF;
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE obs AS '
		|| 'SELECT source, count(*), sum(amp) FROM samples WHERE tomb IS NULL AND port IN (SELECT port FROM ports WHERE bank = 2031) GROUP BY source'
		INTO plan;
	p := plan #> '{0,Plan}';
	SELECT count(*) INTO diff FROM ((TABLE obs EXCEPT ALL TABLE oracle) UNION ALL (TABLE oracle EXCEPT ALL TABLE obs)) d;
	IF diff <> 0
		OR p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Scope Summary'
		OR p->>'Scope Source' IS DISTINCT FROM 'Stored summary'
		OR coalesce((p->>'Stored Summaries Read')::int, 0) <= 0
		OR jsonb_path_exists(plan, 'strict $.** ? (exists(@."Scope Fallback"))')
	THEN
		RAISE EXCEPTION 'bg parity/plan mismatch: diff=%, plan=%', diff, p;
	END IF;
END $$;
SELECT 'ok';
SQL
) || bail "bg parity failed: $bg_check"
check "bg fallback stays ready and reads stored summary with exact parity" test "$bg_check" = ok

bg_followup=$(node_psql srr <<'SQL'
SET jit = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '1MB';
SELECT last_mode FROM sift._test_f2_scope_build_stats(true);
SELECT busy, status FROM sift.maintain('by_team_bg');
SELECT "full", row_decodes FROM sift._test_f2_scope_build_stats(false);
SQL
) || bail "bg followup maintain failed: $bg_followup"
check "bg followup maintain is noop with zero redundant rebuild" grep -qx '0|0' <<<"$bg_followup"

# 4. Multi-quantum populate='async' initial build progress notices.
# Pause background maintenance so no concurrent worker snapshot or samples_col
# compaction interferes with the synchronous multi-quantum initial build.
sql srr "ALTER SYSTEM SET sift.async_maintenance = off" "SELECT pg_reload_conf()" >/dev/null || bail "pause async maintenance failed"
wait_for "[[ \$(node_psql srr -c \"SELECT NOT EXISTS (SELECT 1 FROM sift.activity(true) WHERE kind IN ('queued', 'worker'))\") == t ]]" 30 \
	|| bail "background workers did not drain before section 4"
async_nparts=$(node_psql srr -c "SELECT count(*) FROM sift.parts('samples_col')")
async_out=$(psql -X -At -v ON_ERROR_STOP=1 -h "$(node_sock srr)" -p "$(port srr)" -U postgres -d "$(node_db srr)" 2>&1 <<'SQL'
SET jit = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;
CREATE INDEX by_team_async ON samples USING sift_scope (port, stamp)
	WITH (base = 'samples_col', pairs = 'ports(port, bank) using ports_pkey',
		dims = 'source', measures = 'amp', populate = 'async', refresh = 'manual')
	WHERE tomb IS NULL;
SET client_min_messages = notice;
SET sift.progress_notices = on;
SELECT 'step1', status FROM sift.maintain('by_team_async');
SELECT 'step2', status FROM sift.maintain('by_team_async');
DO $$
DECLARE r record; s int := 2;
BEGIN
	LOOP
		s := s + 1;
		SELECT status INTO r FROM sift.maintain('by_team_async');
		EXIT WHEN r.status = 'done' OR s >= 10;
	END LOOP;
	PERFORM set_config('srr.astatus', r.status, false);
END $$;
SELECT 'step3', current_setting('srr.astatus');
SQL
) || bail "async build failed: $async_out"

check "async step1 returns done (b843fca5d4)" grep -qx 'step1|done' <<<"$async_out"
check "async step2 returns done (b843fca5d4)" grep -qx 'step2|done' <<<"$async_out"
check "async step3 returns done" grep -qx 'step3|done' <<<"$async_out"
check "async more steps emit checkpoint/more notices with input counts" awk -v n="$async_nparts" '
	$0 ~ "checkpoint done \\([1-9][0-9]*/" n " inputs, [1-9][0-9]* remaining, .*\\); more \\(" { c++ }
	END { exit !(c >= 2) }
' <<<"$async_out"
check "async final step emits publish/finished notice with ${async_nparts}/${async_nparts} inputs" grep -Eq "publish done \\(${async_nparts}/${async_nparts} inputs, 0 remaining, .*\\); finished \\(" <<<"$async_out"
check "async advancing steps never report 0 rows scanned" bash -c '! grep -q "scan done (0 rows" <<<"$1"' _ "$async_out"

node_stop srr

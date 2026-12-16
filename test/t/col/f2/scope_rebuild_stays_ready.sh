#!/usr/bin/env bash
# Verify that:
#   1. A READY sift_scope index undergoing a fallback rebuild under a small
#      maintenance_work_mem step cap stays READY (never demoted to BUILDING)
#      for both manual sift.maintain() and background async refresh.
#   2. A multi-quantum initial async build (populate='async') distinguishes
#      checkpoint/more/building steps from final publish/done/ready in progress
#      notices, with accurate scanned rows and published/remaining input counts.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 16
node_init srr 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.test_create_format1 = off
max_worker_processes = 8
max_parallel_workers = 0
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0
maintenance_work_mem = '1MB'"
d=$(dir srr)
sed -i.bak '/^sift.progress_notices = off$/d' "$d/data/postgresql.conf"
node_start srr || bail "start failed"

psql_srr() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock srr)" -p "$(port srr)" -U postgres -d "$(node_db srr)" "$@"
}

sql srr "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# Seed 8-part sift_col base table exceeding 1MB step cap + READY scope indexes.
psql_srr <<'SQL' >/dev/null || bail "fixture setup failed"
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
CREATE INDEX by_team_bg ON samples USING sift_scope (port, stamp)
	WITH (base = 'samples_col', pairs = 'ports(port, bank) using ports_pkey',
		dims = 'source', measures = 'amp', refresh = 'async')
	WHERE tomb IS NULL;
SQL

check "base has 8 parts" test "$(psql_srr -c "SELECT count(*) FROM sift.parts('samples_col')")" = 8

# 1. Manual sift.maintain() fallback rebuild under 1MB cap must stay READY.
# Disjoint pair replacement forces checkpoint_diff_pairs() -> SIFT_SCOPE_REFRESH_REBUILD.
psql_srr <<'SQL' >/dev/null || bail "pair replacement 1 failed"
TRUNCATE ports;
INSERT INTO ports SELECT 1000 + (i / 32), i FROM generate_series(0, 1023) i;
VACUUM (FREEZE, ANALYZE) ports;
SQL

maint_out=$(psql -X -At -v ON_ERROR_STOP=1 -h "$(node_sock srr)" -p "$(port srr)" -U postgres -d "$(node_db srr)" 2>&1 <<'SQL'
SET jit = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '1MB';
SET client_min_messages = notice;
SET sift.progress_notices = on;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true);
SELECT busy, status FROM sift.maintain('by_team');
SELECT state FROM sift.status('by_team');
SELECT count(*) FROM sift.scope_stats('by_team');
SELECT full_cnt FROM (SELECT "full" AS full_cnt FROM sift._test_f2_scope_build_stats(false)) s;
SQL
) || bail "manual maintain failed: $maint_out"

check "manual fallback returns not-busy done" grep -qx 'f|done' <<<"$maint_out"
check "manual fallback keeps state ready" grep -qx 'ready' <<<"$maint_out"
check "manual fallback ran exactly one full rebuild (no wasted partial pass)" awk '/^[0-9]+$/{last=$0} END{exit !(last == 1)}' <<<"$maint_out"
check "manual fallback emits publish finished notice" grep -Eq 'sift: by_team rollup: publish done \(8/8 inputs, 0 remaining, .*\); finished' <<<"$maint_out"
check "manual fallback never emits checkpoint notice" bash -c '! grep -q "checkpoint done" <<<"$1"' _ "$maint_out"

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
check "followup maintain scans 0 rows" grep -q 'sift: by_team rollup: scan done (0 rows' <<<"$followup_out"

parity_manual=$(psql_srr <<'SQL'
SET jit = off;
SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off;
CREATE TEMP TABLE oracle AS
	SELECT source, count(*), sum(amp) FROM samples
	WHERE tomb IS NULL AND port IN (SELECT port FROM ports WHERE bank = 1031)
	GROUP BY source;
SET sift.enable_agg = on; SET sift.enable_scan = on; SET sift.enable_col_scan = on;
DO $$
DECLARE plan jsonb; diff int;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE obs AS '
		|| 'SELECT source, count(*), sum(amp) FROM samples WHERE tomb IS NULL AND port IN (SELECT port FROM ports WHERE bank = 1031) GROUP BY source'
		INTO plan;
	SELECT count(*) INTO diff FROM ((TABLE obs EXCEPT ALL TABLE oracle) UNION ALL (TABLE oracle EXCEPT ALL TABLE obs)) d;
	IF diff <> 0 OR NOT jsonb_path_exists(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') THEN
		RAISE EXCEPTION 'manual parity/plan mismatch: diff=%', diff;
	END IF;
END $$;
SELECT 'ok';
SQL
) || bail "manual parity failed: $parity_manual"
check "manual fallback query uses scope with exact parity" test "$parity_manual" = ok

# 2. Background derived_refresh fallback rebuild under 1MB cap must stay READY.
psql_srr <<'SQL' >/dev/null || bail "pair replacement 2 failed"
TRUNCATE ports;
INSERT INTO ports SELECT 2000 + (i / 32), i FROM generate_series(0, 1023) i;
VACUUM (FREEZE, ANALYZE) ports;
SQL

# Trigger/wait for background async refresh to catch up on by_team_bg.
wait_for "test \"\$(psql_srr -c \"SELECT (SELECT state FROM sift.status('by_team_bg')) = 'ready' AND (SELECT count(*) FROM sift.scope_stats('by_team_bg')) = 1 AND (SELECT count(*) FROM samples WHERE tomb IS NULL AND port IN (SELECT port FROM ports WHERE bank = 2031)) > 0\")\" = t" 20 || bail "bg refresh did not stay ready"
bg_check=$(psql_srr <<'SQL'
SET jit = off;
SET sift.enable_agg = off; SET sift.enable_scan = off; SET sift.enable_col_scan = off;
CREATE TEMP TABLE oracle AS
	SELECT source, count(*), sum(amp) FROM samples
	WHERE tomb IS NULL AND port IN (SELECT port FROM ports WHERE bank = 2031)
	GROUP BY source;
SET sift.enable_agg = on; SET sift.enable_scan = on; SET sift.enable_col_scan = on;
DO $$
DECLARE plan jsonb; diff int; st text;
BEGIN
	SELECT state INTO st FROM sift.status('by_team_bg');
	IF st <> 'ready' THEN RAISE EXCEPTION 'bg state=%', st; END IF;
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE obs AS '
		|| 'SELECT source, count(*), sum(amp) FROM samples WHERE tomb IS NULL AND port IN (SELECT port FROM ports WHERE bank = 2031) GROUP BY source'
		INTO plan;
	SELECT count(*) INTO diff FROM ((TABLE obs EXCEPT ALL TABLE oracle) UNION ALL (TABLE oracle EXCEPT ALL TABLE obs)) d;
	IF diff <> 0 OR NOT jsonb_path_exists(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') THEN
		RAISE EXCEPTION 'bg parity/plan mismatch: diff=%', diff;
	END IF;
END $$;
SELECT 'ok';
SQL
) || bail "bg parity failed: $bg_check"
check "bg fallback stays ready and uses scope with exact parity" test "$bg_check" = ok

# 3. Multi-quantum populate='async' initial build progress notices.
async_out=$(psql -X -At -v ON_ERROR_STOP=1 -h "$(node_sock srr)" -p "$(port srr)" -U postgres -d "$(node_db srr)" 2>&1 <<'SQL'
SET jit = off;
SET sift.async_maintenance = off;
SET maintenance_work_mem = '1MB';
SET client_min_messages = warning;
CREATE INDEX by_team_async ON samples USING sift_scope (port, stamp)
	WITH (base = 'samples_col', pairs = 'ports(port, bank) using ports_pkey',
		dims = 'source', measures = 'amp', populate = 'async', refresh = 'manual')
	WHERE tomb IS NULL;
SET client_min_messages = notice;
SET sift.progress_notices = on;
SELECT 'step1', status FROM sift.maintain('by_team_async');
SELECT 'step2', status FROM sift.maintain('by_team_async');
SELECT 'step3', status FROM sift.maintain('by_team_async');
SQL
) || bail "async build failed: $async_out"

check "async step1 returns more" grep -qx 'step1|more' <<<"$async_out"
check "async step2 returns more" grep -qx 'step2|more' <<<"$async_out"
check "async step3 returns done" grep -qx 'step3|done' <<<"$async_out"
check "async more steps emit checkpoint/more notices with input counts" awk '
	/checkpoint done \([1-7]\/8 inputs, [1-7] remaining, .*\); more \(/ { c++ }
	END { exit !(c == 2) }
' <<<"$async_out"
check "async final step emits publish/finished notice with 8/8 inputs" grep -Eq 'publish done \(8/8 inputs, 0 remaining, .*\); finished \(' <<<"$async_out"
check "async advancing steps never report 0 rows scanned" bash -c '! grep -q "scan done (0 rows" <<<"$1"' _ "$async_out"

node_stop srr

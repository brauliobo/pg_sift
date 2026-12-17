#!/usr/bin/env bash
# tap: pooled
# Production-readiness TAP regression test (Pillar 1, Format 2.0):
# 2-point scale workload crossing PROBE_CACHE_COLLECT_MAX = 65,536:
#   - N  =  25,000 members in group_id = 1 (+ small groups 2..5)
#   - 4N = 100,000 members in group_id = 1 (+ small groups 2..5)
# Measures true high-water private RSS (_test_rss_peak_start/_stop) and exact
# sift._test_mem_highwater in fresh backends with THP disabled under tight
# maintenance_work_mem during BOTH CREATE INDEX and incremental
# sift._test_f2_scope_refresh(), verifies Layer B Sift Scope Summary hits
# (whole-group + monthly GROUP BY, 0 fallback), 1-member INSERT + DELETE +
# fact DML live-overlay reads across the 65,536 boundary, 0 EXCEPT ALL diffs
# vs PG SeqScan, incremental refresh counters, pg_ls_tmpdir() = 0,
# sift.check(idx, true) = 0, and sift.col_scope_verify(idx, 12) = 0.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 25
node_init s100k 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0"
node_start s100k || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock s100k)" -p "$(port s100k)" -U postgres -d "$(node_db s100k)" "$@"
}

sql s100k "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

NO_RSS=0
RSS_SKIP_REASON=""
if [[ ! -r /proc/self/status ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="no /proc/self/status on this platform"
elif [[ $(sql s100k "SHOW debug_assertions") == on ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="debug_assertions = on"
elif [[ -n ${SIFT_PRELOAD:-} ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="sanitizer preload active"
fi

t0=$SECONDS

# Build 2 independent fixtures with identical fact row count (100,160 rows across 12 months)
# isolating the 4x membership jump in group_id = 1:
#   - N  =  25,000 members (below PROBE_CACHE_COLLECT_MAX = 65,536)
#   - 4N = 100,000 members (above PROBE_CACHE_COLLECT_MAX = 65,536, every entity hit)
# Both include small groups 2..5 (40 members each) and a (group_id, entity_id) index so
# probe_keys() in twohop.c genuinely runs across the 65,536 boundary during live overlay.
psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;

CREATE TABLE entity_groups_25k (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups_25k
SELECT e, 1 FROM generate_series(1, 25000) e
UNION ALL
SELECT 200000 + g * 40 + e, 1 + g
FROM generate_series(1, 4) g, generate_series(1, 40) e;
CREATE INDEX entity_groups_25k_grp_idx ON entity_groups_25k (group_id, entity_id);

CREATE TABLE entity_groups_100k (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups_100k
SELECT e, 1 FROM generate_series(1, 100000) e
UNION ALL
SELECT 200000 + g * 40 + e, 1 + g
FROM generate_series(1, 4) g, generate_series(1, 40) e;
CREATE INDEX entity_groups_100k_grp_idx ON entity_groups_100k (group_id, entity_id);

CREATE TABLE facts_25k (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts_25k
SELECT
	i,
	1 + ((i - 1) % 25000),
	timestamptz '2024-01-01 00:00:00+00' + ((i % 360) * interval '1 day'),
	jsonb_build_object('m00', ((i % 16) + 1) * 0.5, 'm01', ((i % 8) + 1) * 0.25)
FROM generate_series(1, 100000) i
UNION ALL
SELECT
	100000 + g * 40 + e,
	200000 + g * 40 + e,
	timestamptz '2024-01-01 00:00:00+00' + (((g * 40 + e) % 360) * interval '1 day'),
	jsonb_build_object('m00', (g + 1) * 1.5, 'm01', (e % 5 + 1) * 0.5)
FROM generate_series(1, 4) g, generate_series(1, 40) e;

CREATE TABLE facts_100k (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts_100k
SELECT
	i,
	i,
	timestamptz '2024-01-01 00:00:00+00' + ((i % 360) * interval '1 day'),
	jsonb_build_object('m00', ((i % 16) + 1) * 0.5, 'm01', ((i % 8) + 1) * 0.25)
FROM generate_series(1, 100000) i
UNION ALL
SELECT
	100000 + g * 40 + e,
	200000 + g * 40 + e,
	timestamptz '2024-01-01 00:00:00+00' + (((g * 40 + e) % 360) * interval '1 day'),
	jsonb_build_object('m00', (g + 1) * 1.5, 'm01', (e % 5 + 1) * 0.5)
FROM generate_series(1, 4) g, generate_series(1, 40) e;

VACUUM (FREEZE, ANALYZE) entity_groups_25k, entity_groups_100k, facts_25k, facts_100k;
SQL

measure_create_index() {
	local tag=$1
	local tbl="facts_${tag}" eg="entity_groups_${tag}" idx="facts_${tag}_idx"
	psql_fresh <<-SQL
		SET TimeZone = 'UTC';
		SET jit = off;
		SET sift.test_create_format1 = off;
		SET sift.async_maintenance = off;
		SET max_parallel_maintenance_workers = 0;
		SET max_parallel_workers_per_gather = 0;
		SET maintenance_work_mem = '4MB';
		SELECT sift._test_thp_disable();
		SELECT count(*) FROM sift._test_mem_highwater(true);
		SELECT 'BASE_RSS|' || sift._test_rss_peak_start();
		CREATE INDEX $idx ON $tbl USING sift_col (
			id, entity_id, event_date, metrics
		) WITH (
			key_order = 'entity_id, event_date',
			paths = 'metrics.* float8',
			scope = 'group_id: entity_id -> $eg(entity_id, group_id)',
			track_changes = 'ctid'
		);
		SELECT 'PEAK_RSS|' || sift._test_rss_peak_stop();
		SELECT 'EXACT|' || coalesce(max(peak), 0) || '|' || coalesce(string_agg(scope || '=' || peak, ','), '')
		FROM sift._test_mem_highwater(false);
		SELECT 'INFO|' || sift._test_f2_scope_info('$idx', 0);
		SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
	SQL
}

verify_queries() {
	local tag=$1
	local mwm=$2
	local tbl="facts_${tag}" eg="entity_groups_${tag}"
	local q_all="SELECT count(*) AS c, sum((f.metrics->>'m00')::float8) AS s0, sum((f.metrics->>'m01')::float8) AS s1 FROM $tbl f JOIN $eg g ON g.entity_id = f.entity_id WHERE g.group_id = 1"
	local q_mon="SELECT date_trunc('month', f.event_date) AS m, count(*) AS c, sum((f.metrics->>'m00')::float8) AS s0, sum((f.metrics->>'m01')::float8) AS s1 FROM $tbl f JOIN $eg g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1 ORDER BY 1"
	local q_clean="SELECT count(*) AS c, sum((f.metrics->>'m00')::float8) AS s0 FROM $tbl f JOIN $eg g ON g.entity_id = f.entity_id WHERE g.group_id = 3"
	psql_fresh <<-SQL | sed -n 's/^QCHK://p' | tail -n 1
		SET TimeZone = 'UTC';
		SET jit = off;
		SET max_parallel_workers_per_gather = 0;
		SET maintenance_work_mem = '$mwm';
		SET sift.enable_agg = on;
		CREATE TEMP TABLE _qres (val text);
		DO \$\$
		DECLARE
			p_all jsonb;
			p_mon jsonb;
			p_clean jsonb;
			ok_all bool;
			ok_mon bool;
			ok_clean bool;
			ov_all bool;
			ov_mon bool;
			d_all bigint;
			d_mon bigint;
			d_clean bigint;
			ntmp bigint;
		BEGIN
			EXECUTE \$q\$EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) $q_all\$q\$ INTO p_all;
			EXECUTE \$q\$EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) $q_mon\$q\$ INTO p_mon;
			EXECUTE \$q\$EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) $q_clean\$q\$ INTO p_clean;

			ok_all := jsonb_path_exists(p_all, '\$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
			   AND jsonb_path_exists(p_all, '\$.**."Scope Source" ? (@ == "Stored summary" || @ like_regex "^Stored summary")')
			   AND NOT jsonb_path_exists(p_all, '\$.**."Scope Fallback"');
			ok_mon := jsonb_path_exists(p_mon, '\$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
			   AND jsonb_path_exists(p_mon, '\$.**."Scope Source" ? (@ == "Stored summary" || @ like_regex "^Stored summary")')
			   AND NOT jsonb_path_exists(p_mon, '\$.**."Scope Fallback"');
			ok_clean := jsonb_path_exists(p_clean, '\$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
			   AND jsonb_path_exists(p_clean, '\$.**."Scope Source" ? (@ == "Stored summary" || @ like_regex "^Stored summary")')
			   AND NOT jsonb_path_exists(p_clean, '\$.**."Scope Fallback"');

			ov_all := jsonb_path_exists(p_all, '\$.**."Summary Coverage" ? (@ like_regex "Corrected with changes")');
			ov_mon := jsonb_path_exists(p_mon, '\$.**."Summary Coverage" ? (@ like_regex "Corrected with changes")');

			EXECUTE \$q\$CREATE TEMP TABLE _a_all ON COMMIT DROP AS $q_all\$q\$;
			EXECUTE \$q\$CREATE TEMP TABLE _a_mon ON COMMIT DROP AS $q_mon\$q\$;
			EXECUTE \$q\$CREATE TEMP TABLE _a_clean ON COMMIT DROP AS $q_clean\$q\$;

			SET LOCAL sift.enable_agg = off;
			SET LOCAL sift.enable_col_scan = off;
			SET LOCAL enable_indexscan = off;
			SET LOCAL enable_bitmapscan = off;
			SET LOCAL enable_indexonlyscan = off;

			EXECUTE \$q\$CREATE TEMP TABLE _b_all ON COMMIT DROP AS $q_all\$q\$;
			EXECUTE \$q\$CREATE TEMP TABLE _b_mon ON COMMIT DROP AS $q_mon\$q\$;
			EXECUTE \$q\$CREATE TEMP TABLE _b_clean ON COMMIT DROP AS $q_clean\$q\$;

			SELECT (SELECT count(*) FROM (SELECT * FROM _a_all EXCEPT ALL SELECT * FROM _b_all) x)
			     + (SELECT count(*) FROM (SELECT * FROM _b_all EXCEPT ALL SELECT * FROM _a_all) y) INTO d_all;
			SELECT (SELECT count(*) FROM (SELECT * FROM _a_mon EXCEPT ALL SELECT * FROM _b_mon) x)
			     + (SELECT count(*) FROM (SELECT * FROM _b_mon EXCEPT ALL SELECT * FROM _a_mon) y) INTO d_mon;
			SELECT (SELECT count(*) FROM (SELECT * FROM _a_clean EXCEPT ALL SELECT * FROM _b_clean) x)
			     + (SELECT count(*) FROM (SELECT * FROM _b_clean EXCEPT ALL SELECT * FROM _a_clean) y) INTO d_clean;
			SELECT count(*) INTO ntmp FROM pg_ls_tmpdir();

			INSERT INTO _qres VALUES (
				ok_all || '|' || ok_mon || '|' || ok_clean || '|' ||
				ov_all || '|' || ov_mon || '|' ||
				d_all || '|' || d_mon || '|' || d_clean || '|' || ntmp
			);
		END \$\$;
		SELECT 'QCHK:' || val FROM _qres;
	SQL
}

apply_dml() {
	local tag=$1
	local del_ent=$2
	local tbl="facts_${tag}" eg="entity_groups_${tag}"
	psql_fresh <<-SQL >/dev/null || bail "dml $tag failed"
		-- 1-member INSERT + 1-member DELETE on group_id = 1 (crossing 65,536 at 100k)
		INSERT INTO $eg VALUES (150001, 1);
		DELETE FROM $eg WHERE entity_id = $del_ent AND group_id = 1;
		-- Small fact DML touching both the newly added member and an existing member
		INSERT INTO $tbl VALUES
			(500001, 150001, timestamptz '2024-06-15 12:00:00+00', jsonb_build_object('m00', 11.5, 'm01', 3.25)),
			(500002, 150001, timestamptz '2024-07-15 12:00:00+00', jsonb_build_object('m00', 7.5,  'm01', 1.75)),
			(500003, 1,      timestamptz '2024-08-15 12:00:00+00', jsonb_build_object('m00', 4.5,  'm01', 0.75));
		DELETE FROM $tbl WHERE id = 2;
	SQL
}

measure_refresh() {
	local tag=$1
	local idx="facts_${tag}_idx"
	psql_fresh <<-SQL
		SET TimeZone = 'UTC';
		SET jit = off;
		SET sift.test_create_format1 = off;
		SET sift.async_maintenance = off;
		SET max_parallel_maintenance_workers = 0;
		SET max_parallel_workers_per_gather = 0;
		SET maintenance_work_mem = '4MB';
		SELECT sift._test_thp_disable();
		SELECT (sift._test_f2_scope_build_stats(true)).full >= 0;
		SELECT (sift._test_f2_scope_pack_stats(true)).total_chunks >= 0;
		SELECT count(*) FROM sift._test_mem_highwater(true);
		SELECT 'BASE_RSS|' || sift._test_rss_peak_start();
		SELECT 'REFRESHED|' || sift._test_f2_scope_refresh('$idx', true);
		SELECT 'PEAK_RSS|' || sift._test_rss_peak_stop();
		SELECT 'EXACT|' || coalesce(max(peak), 0) || '|' || coalesce(string_agg(scope || '=' || peak, ','), '')
		FROM sift._test_mem_highwater(false);
		SELECT 'BSTATS|' || dirty || '|' || "full" || '|' || combined || '|' || last_mode || '|' || peak_live
		FROM sift._test_f2_scope_build_stats(false);
		SELECT 'PSTATS|' || reused_chunks || '|' || total_chunks
		FROM sift._test_f2_scope_pack_stats(false);
		SELECT 'INFO|' || sift._test_f2_scope_info('$idx', 0);
		SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
		SELECT 'CHECK|' || count(*) FROM sift.check('$idx', true);
		SELECT 'VERIFY|' || count(*) FROM sift.col_scope_verify('$idx', 12);
	SQL
}

parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }

# 1. Measure CREATE INDEX on N=25k and 4N=100k in fresh backends.
ci_n=$(measure_create_index 25k) || bail "CREATE INDEX 25k failed"
ci_4n=$(measure_create_index 100k) || bail "CREATE INDEX 100k failed"

ci_base_n=$(parse_val BASE_RSS "$ci_n")
ci_peak_n=$(parse_val PEAK_RSS "$ci_n")
ci_exact_line_n=$(parse_val EXACT "$ci_n")
ci_exact_n=${ci_exact_line_n%%|*}
ci_info_n=$(parse_val INFO "$ci_n")
ci_tmp_n=$(parse_val TMPDIR "$ci_n")

ci_base_4n=$(parse_val BASE_RSS "$ci_4n")
ci_peak_4n=$(parse_val PEAK_RSS "$ci_4n")
ci_exact_line_4n=$(parse_val EXACT "$ci_4n")
ci_exact_4n=${ci_exact_line_4n%%|*}
ci_info_4n=$(parse_val INFO "$ci_4n")
ci_tmp_4n=$(parse_val TMPDIR "$ci_4n")

diag "CREATE INDEX N=25k:  base_rss=${ci_base_n}kB peak_rss=${ci_peak_n}kB exact=${ci_exact_n}B ($ci_exact_line_n) tmp=$ci_tmp_n info=($ci_info_n)"
diag "CREATE INDEX N=100k: base_rss=${ci_base_4n}kB peak_rss=${ci_peak_4n}kB exact=${ci_exact_4n}B ($ci_exact_line_4n) tmp=$ci_tmp_4n info=($ci_info_4n)"

# 2. Verify summarized reads on N=25k and 4N=100k (whole-group + monthly GROUP BY).
q_sum_n=$(verify_queries 25k 4MB) || bail "summarized queries 25k failed"
q_sum_4n=$(verify_queries 100k 4MB) || bail "summarized queries 100k failed"
IFS='|' read -r s_ok_all_n s_ok_mon_n s_ok_cln_n _ _ s_d_all_n s_d_mon_n s_d_cln_n s_tmp_n <<<"$q_sum_n"
IFS='|' read -r s_ok_all_4n s_ok_mon_4n s_ok_cln_4n _ _ s_d_all_4n s_d_mon_4n s_d_cln_4n s_tmp_4n <<<"$q_sum_4n"
diag "SUMMARIZED: N=25k ($q_sum_n) N=100k ($q_sum_4n)"

# 3. Apply 1-member INSERT + 1-member DELETE on group_id = 1 + small fact DML, then verify
# live-overlay reads under tight maintenance_work_mem = '1MB' (exercises spool.h external sort
# and probe_keys() across PROBE_CACHE_COLLECT_MAX = 65,536!).
apply_dml 25k 20000
apply_dml 100k 80000

q_ov_n=$(verify_queries 25k 1MB) || bail "overlay queries 25k failed"
q_ov_4n=$(verify_queries 100k 1MB) || bail "overlay queries 100k failed"
IFS='|' read -r o_ok_all_n o_ok_mon_n o_ok_cln_n o_ov_all_n o_ov_mon_n o_d_all_n o_d_mon_n o_d_cln_n o_tmp_n <<<"$q_ov_n"
IFS='|' read -r o_ok_all_4n o_ok_mon_4n o_ok_cln_4n o_ov_all_4n o_ov_mon_4n o_d_all_4n o_d_mon_4n o_d_cln_4n o_tmp_4n <<<"$q_ov_4n"
diag "LIVE OVERLAY (mwm=1MB): N=25k ($q_ov_n) N=100k ($q_ov_4n)"

# 4. Measure incremental sift._test_f2_scope_refresh() on N=25k and 4N=100k in fresh backends.
rf_n=$(measure_refresh 25k) || bail "refresh 25k failed"
rf_4n=$(measure_refresh 100k) || bail "refresh 100k failed"

rf_base_n=$(parse_val BASE_RSS "$rf_n")
rf_peak_n=$(parse_val PEAK_RSS "$rf_n")
rf_ref_n=$(parse_val REFRESHED "$rf_n")
rf_exact_line_n=$(parse_val EXACT "$rf_n")
rf_exact_n=${rf_exact_line_n%%|*}
rf_bstats_n=$(parse_val BSTATS "$rf_n")
rf_pstats_n=$(parse_val PSTATS "$rf_n")
rf_info_n=$(parse_val INFO "$rf_n")
rf_tmp_n=$(parse_val TMPDIR "$rf_n")
rf_chk_n=$(parse_val CHECK "$rf_n")
rf_ver_n=$(parse_val VERIFY "$rf_n")

rf_base_4n=$(parse_val BASE_RSS "$rf_4n")
rf_peak_4n=$(parse_val PEAK_RSS "$rf_4n")
rf_ref_4n=$(parse_val REFRESHED "$rf_4n")
rf_exact_line_4n=$(parse_val EXACT "$rf_4n")
rf_exact_4n=${rf_exact_line_4n%%|*}
rf_bstats_4n=$(parse_val BSTATS "$rf_4n")
rf_pstats_4n=$(parse_val PSTATS "$rf_4n")
rf_info_4n=$(parse_val INFO "$rf_4n")
rf_tmp_4n=$(parse_val TMPDIR "$rf_4n")
rf_chk_4n=$(parse_val CHECK "$rf_4n")
rf_ver_4n=$(parse_val VERIFY "$rf_4n")

IFS='|' read -r dirty_n full_n comb_n mode_n peak_live_n <<<"$rf_bstats_n"
IFS='|' read -r dirty_4n full_4n comb_4n mode_4n peak_live_4n <<<"$rf_bstats_4n"

diag "REFRESH N=25k:  ref=$rf_ref_n base_rss=${rf_base_n}kB peak_rss=${rf_peak_n}kB exact=${rf_exact_n}B ($rf_exact_line_n) bstats=($rf_bstats_n) pstats=($rf_pstats_n) tmp=$rf_tmp_n chk=$rf_chk_n ver=$rf_ver_n info=($rf_info_n)"
diag "REFRESH N=100k: ref=$rf_ref_4n base_rss=${rf_base_4n}kB peak_rss=${rf_peak_4n}kB exact=${rf_exact_4n}B ($rf_exact_line_4n) bstats=($rf_bstats_4n) pstats=($rf_pstats_4n) tmp=$rf_tmp_4n chk=$rf_chk_4n ver=$rf_ver_4n info=($rf_info_4n)"

# 5. Verify post-refresh summarized reads & parity on N=25k and 4N=100k.
q_post_n=$(verify_queries 25k 4MB) || bail "post-refresh queries 25k failed"
q_post_4n=$(verify_queries 100k 4MB) || bail "post-refresh queries 100k failed"
IFS='|' read -r p_ok_all_n p_ok_mon_n p_ok_cln_n _ _ p_d_all_n p_d_mon_n p_d_cln_n p_tmp_n <<<"$q_post_n"
IFS='|' read -r p_ok_all_4n p_ok_mon_4n p_ok_cln_4n _ _ p_d_all_4n p_d_mon_4n p_d_cln_4n p_tmp_4n <<<"$q_post_4n"
diag "POST-REFRESH: N=25k ($q_post_n) N=100k ($q_post_4n) elapsed=$((SECONDS - t0))s"

parse_field() { sed -n "s/.* $1=\([0-9][0-9]*\).*/\1/p" <<<" $2"; }
ci_bytes_4n=$(parse_field bytes "$ci_info_4n")
rf_bytes_4n=$(parse_field bytes "$rf_info_4n")
ci_packed_4n=$(parse_field chunks_packed "$ci_info_4n")
rf_packed_4n=$(parse_field chunks_packed "$rf_info_4n")
rf_reread_n=$(parse_field reread_granules "$rf_info_n")
rf_reread_4n=$(parse_field reread_granules "$rf_info_4n")

# Assertions (25 total)
check "CREATE INDEX exact mem_highwater bounded across 4x members: 100k ($ci_exact_4n) <= 1.5 * 25k ($ci_exact_n)" \
	test "${ci_exact_n:-0}" -gt 0 -a "${ci_exact_4n:-0}" -gt 0 -a $((ci_exact_4n * 10)) -le $((ci_exact_n * 15))
if (( NO_RSS )); then
	skip 1 "CREATE INDEX RSS peak ratio skipped ($RSS_SKIP_REASON)"
else
	check "CREATE INDEX high-water private RSS ratio <= 1.25 across 4x members (100k=${ci_peak_4n}kB / 25k=${ci_peak_n}kB)" \
		test "${ci_peak_n:-0}" -gt 0 -a "${ci_peak_4n:-0}" -gt 0 -a $((ci_peak_4n * 100)) -le $((ci_peak_n * 125))
fi
check "pg_ls_tmpdir() = 0 after CREATE INDEX on 25k ($ci_tmp_n) and 100k ($ci_tmp_4n)" \
	test "${ci_tmp_n:-9}" -eq 0 -a "${ci_tmp_4n:-9}" -eq 0

check "summarized reads hit Sift Scope Summary (Stored summary, 0 fallback) at 25k (all=$s_ok_all_n mon=$s_ok_mon_n clean=$s_ok_cln_n)" \
	test "$s_ok_all_n" = "true" -a "$s_ok_mon_n" = "true" -a "$s_ok_cln_n" = "true"
check "summarized reads hit Sift Scope Summary (Stored summary, 0 fallback) at 100k (all=$s_ok_all_4n mon=$s_ok_mon_4n clean=$s_ok_cln_4n)" \
	test "$s_ok_all_4n" = "true" -a "$s_ok_mon_4n" = "true" -a "$s_ok_cln_4n" = "true"
check "summarized reads 0 EXCEPT ALL diffs vs PG SeqScan at 25k ($s_d_all_n/$s_d_mon_n/$s_d_cln_n)" \
	test "${s_d_all_n:-9}" -eq 0 -a "${s_d_mon_n:-9}" -eq 0 -a "${s_d_cln_n:-9}" -eq 0
check "summarized reads 0 EXCEPT ALL diffs vs PG SeqScan at 100k ($s_d_all_4n/$s_d_mon_4n/$s_d_cln_4n)" \
	test "${s_d_all_4n:-9}" -eq 0 -a "${s_d_mon_4n:-9}" -eq 0 -a "${s_d_cln_4n:-9}" -eq 0

check "live-overlay reads hit Sift Scope Summary + Corrected with changes (0 fallback) at 25k ($o_ok_all_n/$o_ok_mon_n ov=$o_ov_all_n/$o_ov_mon_n)" \
	test "$o_ok_all_n" = "true" -a "$o_ok_mon_n" = "true" -a "$o_ok_cln_n" = "true" -a "$o_ov_all_n" = "true" -a "$o_ov_mon_n" = "true"
check "live-overlay reads hit Sift Scope Summary + Corrected with changes (0 fallback) across 65,536 boundary at 100k ($o_ok_all_4n/$o_ok_mon_4n ov=$o_ov_all_4n/$o_ov_mon_4n)" \
	test "$o_ok_all_4n" = "true" -a "$o_ok_mon_4n" = "true" -a "$o_ok_cln_4n" = "true" -a "$o_ov_all_4n" = "true" -a "$o_ov_mon_4n" = "true"
check "live-overlay reads 0 EXCEPT ALL diffs vs PG SeqScan at 25k ($o_d_all_n/$o_d_mon_n/$o_d_cln_n) and 100k ($o_d_all_4n/$o_d_mon_4n/$o_d_cln_4n)" \
	test "${o_d_all_n:-9}" -eq 0 -a "${o_d_mon_n:-9}" -eq 0 -a "${o_d_cln_n:-9}" -eq 0 -a "${o_d_all_4n:-9}" -eq 0 -a "${o_d_mon_4n:-9}" -eq 0 -a "${o_d_cln_4n:-9}" -eq 0
check "pg_ls_tmpdir() = 0 after live-overlay spool at 25k ($o_tmp_n) and 100k ($o_tmp_4n)" \
	test "${o_tmp_n:-9}" -eq 0 -a "${o_tmp_4n:-9}" -eq 0

check "sift._test_f2_scope_refresh stayed incremental (full=0, dirty/combined) on 25k (ref=$rf_ref_n mode=$mode_n full=$full_n) and 100k (ref=$rf_ref_4n mode=$mode_4n full=$full_4n)" \
	test "${rf_ref_n:-0}" -eq 1 -a "${full_n:-1}" -eq 0 -a $((dirty_n + comb_n)) -ge 1 -a "${rf_ref_4n:-0}" -eq 1 -a "${full_4n:-1}" -eq 0 -a $((dirty_4n + comb_4n)) -ge 1
check "incremental refresh reread_granules = 0 on 25k ($rf_reread_n) and 100k ($rf_reread_4n)" \
	test "${rf_reread_n:-9}" -eq 0 -a "${rf_reread_4n:-9}" -eq 0
check "REFRESH summary size stayed compact without SEC_SCOPE_MEMBER_KEYS bloat at 100k (after=${rf_bytes_4n}B <= 2 * build=${ci_bytes_4n}B)" \
	test "${ci_bytes_4n:-0}" -gt 0 -a "${rf_bytes_4n:-0}" -gt 0 -a "$rf_bytes_4n" -le $((ci_bytes_4n * 2))
check "REFRESH exact mem_highwater bounded across 4x members: 100k ($rf_exact_4n) <= 1.5 * 25k ($rf_exact_n)" \
	test "${rf_exact_n:-0}" -gt 0 -a "${rf_exact_4n:-0}" -gt 0 -a $((rf_exact_4n * 10)) -le $((rf_exact_n * 15))
if (( NO_RSS )); then
	skip 1 "REFRESH RSS peak ratio skipped ($RSS_SKIP_REASON)"
else
	check "REFRESH high-water private RSS ratio <= 1.25 across 4x members (100k=${rf_peak_4n}kB / 25k=${rf_peak_n}kB)" \
		test "${rf_peak_n:-0}" -gt 0 -a "${rf_peak_4n:-0}" -gt 0 -a $((rf_peak_4n * 100)) -le $((rf_peak_n * 125))
fi
check "pg_ls_tmpdir() = 0 after REFRESH on 25k ($rf_tmp_n) and 100k ($rf_tmp_4n)" \
	test "${rf_tmp_n:-9}" -eq 0 -a "${rf_tmp_4n:-9}" -eq 0

check "post-refresh reads hit Sift Scope Summary (0 fallback) at 25k ($p_ok_all_n/$p_ok_mon_n/$p_ok_cln_n) and 100k ($p_ok_all_4n/$p_ok_mon_4n/$p_ok_cln_4n)" \
	test "$p_ok_all_n" = "true" -a "$p_ok_mon_n" = "true" -a "$p_ok_cln_n" = "true" -a "$p_ok_all_4n" = "true" -a "$p_ok_mon_4n" = "true" -a "$p_ok_cln_4n" = "true"
check "post-refresh reads 0 EXCEPT ALL diffs vs PG SeqScan at 25k ($p_d_all_n/$p_d_mon_n/$p_d_cln_n)" \
	test "${p_d_all_n:-9}" -eq 0 -a "${p_d_mon_n:-9}" -eq 0 -a "${p_d_cln_n:-9}" -eq 0
check "post-refresh reads 0 EXCEPT ALL diffs vs PG SeqScan at 100k ($p_d_all_4n/$p_d_mon_4n/$p_d_cln_4n)" \
	test "${p_d_all_4n:-9}" -eq 0 -a "${p_d_mon_4n:-9}" -eq 0 -a "${p_d_cln_4n:-9}" -eq 0
check "sift.check(idx, true) = 0 on both 25k ($rf_chk_n) and 100k ($rf_chk_4n)" \
	test "${rf_chk_n:-9}" -eq 0 -a "${rf_chk_4n:-9}" -eq 0
check "sift.col_scope_verify(idx, 12) = 0 on both 25k ($rf_ver_n) and 100k ($rf_ver_4n)" \
	test "${rf_ver_n:-9}" -eq 0 -a "${rf_ver_4n:-9}" -eq 0

sql s100k "DROP TABLE facts_25k, facts_100k, entity_groups_25k, entity_groups_100k" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log s100k) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0
check "total runtime under budget (elapsed=${SECONDS}s)" test "$SECONDS" -lt 20
check "packed summary chunks stayed compact at 100k (build=${ci_packed_4n}B refresh=${rf_packed_4n}B <= 28000B)" \
	test "${ci_packed_4n:-0}" -gt 0 -a "${rf_packed_4n:-0}" -gt 0 -a "$ci_packed_4n" -le 28000 -a "$rf_packed_4n" -le 28000

finish

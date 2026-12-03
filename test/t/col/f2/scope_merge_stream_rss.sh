#!/usr/bin/env bash
# tap: pooled
# Regression test for O(1) streaming L1 merge + SiftScopePool-backed EmOut +
# same-origin & Bloom/range L1 coalescing + ent_month budget guard (Format 2.0):
#   1. C unit scenario sift._test_scope_summary('stream_merge', 42):
#      - 1x (128 L1 nodes) vs 4x (512 L1 nodes) skewed key across 4 participants
#        with gidx_shift != 0 & slice_base != 0 + SEC_SCOPE_ENTITY_MONTH:
#        merge_peak_bytes stays O(1) (<= 1.5x + 512 KiB) and < 8 MiB.
#      - EmOut SiftScopePool scale (40k vs 160k entries crossing 2 MiB inline cap):
#        stays bounded <= 6 MiB.
#      - ent_month.c hash/slot budget guard spills before doubling past budget.
#      - Same-origin (64 -> <=4 nodes), Bloom bitwise-OR (2 -> 1 node preserving 64B Bloom),
#        and fragmented mismatched-Bloom range fallback (2 -> 1 range-only node) with 0 FN
#        and exact aggregate + overlay parity.
#   2. End-to-end PostgreSQL staged CREATE INDEX + incremental refresh on a skewed scope key
#      at 1x vs 4x rows (strictly neutral OLAP schema: facts, entity_groups, event_date,
#      excl_col, dims, metrics, UTC):
#      - merge_peak_bytes stays flat (O(1)) across 4x scale
#      - pg_ls_tmpdir() = 0, sift.check(idx, true) = 0, 0 EXCEPT ALL diff vs SeqScan.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 11
node_init smr 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0"
node_start smr || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock smr)" -p "$(port smr)" -U postgres -d "$(node_db smr)" "$@"
}

sql smr "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

t0=$SECONDS

# 1. C unit scenario proving O(1) L1 merge, EmOut pool spill, ent_month budget guard, and same-origin/Bloom/range coalescing.
unit_out=$(psql_fresh -c "SELECT sift._test_scope_summary('stream_merge', 42)") || bail "stream_merge scenario failed"
diag "unit: $unit_out"
check "C unit scenario stream_merge passed with failures=0" grep -q '^failures=0$' <<<"$unit_out"

# 2. End-to-end staged CREATE INDEX + incremental refresh on 1x vs 4x skewed scope key with DUAL_EXCL excl_col.
run_skew_scale() {
	local tag=$1
	local nrows=$2
	psql_fresh <<-SQL
		SET TimeZone = 'UTC';
		SET jit = off;
		SET sift.test_create_format1 = off;
		SET sift.async_maintenance = off;
		SET max_parallel_maintenance_workers = 0;
		SET max_parallel_workers_per_gather = 0;
		SET maintenance_work_mem = '2MB';
		SET sift.test_limits = 'f2_granule_rows=256,scope_pool_inline=65536';

		CREATE TABLE entity_groups_${tag} (
			entity_id int NOT NULL,
			group_id int NOT NULL,
			PRIMARY KEY (entity_id, group_id)
		) WITH (autovacuum_enabled = false);
		-- Skewed key: group_id = 1 owns every entity 1..600; group_id 2..10 hold smaller slices.
		INSERT INTO entity_groups_${tag}
		SELECT e, 1 FROM generate_series(1, 600) e
		UNION ALL
		SELECT e, 2 + (e % 9) FROM generate_series(1, 600) e;

		CREATE TABLE facts_${tag} (
			id int PRIMARY KEY,
			entity_id int NOT NULL,
			event_date timestamptz NOT NULL,
			excl_col timestamptz,
			dim_code int2 NOT NULL,
			metric_val float8 NOT NULL
		) WITH (autovacuum_enabled = false);
		INSERT INTO facts_${tag}
		SELECT
			i,
			1 + ((i * 257) % 600),
			timestamptz '2024-01-01 00:00:00+00' + ((i % 360) * interval '1 day') + ((i % 86400) * interval '1 second'),
			CASE WHEN i % 17 = 0 THEN timestamptz '2025-12-31 00:00:00+00' ELSE NULL END,
			(i % 4)::int2,
			((i % 50) + 1) * 0.5
		FROM generate_series(1, ${nrows}) i;
		VACUUM (FREEZE, ANALYZE) entity_groups_${tag}, facts_${tag};

		SELECT count(*) FROM sift._test_mem_highwater(true);
		CREATE INDEX facts_${tag}_idx ON facts_${tag} USING sift_col (
			id, entity_id, event_date, excl_col, dim_code, metric_val
		) WITH (
			key_order = 'entity_id, event_date',
			scope = 'group_id: entity_id -> entity_groups_${tag}(entity_id, group_id)',
			track_changes = 'ctid'
		);
		SELECT 'INFO|' || sift._test_f2_scope_info('facts_${tag}_idx', 0);
		SELECT 'STATS|' || nkeys || '|' || l1_nodes || '|' || l0_slices FROM sift.scope_stats('facts_${tag}_idx');
		SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
		SELECT 'CHECK|' || count(*) FROM sift.check('facts_${tag}_idx', true);

		-- Apply pair edit + fact DML and run incremental refresh (exercises assemble.c streaming L1/L0).
		INSERT INTO entity_groups_${tag} VALUES (601, 1);
		INSERT INTO facts_${tag}
		SELECT ${nrows} + g, 601, timestamptz '2025-02-01 00:00:00+00' + g * interval '1 hour',
		       NULL, (g % 4)::int2, 3.5
		FROM generate_series(1, 32) g;
		DELETE FROM facts_${tag} WHERE entity_id = 1 AND id <= 500;
		SELECT 'REF|' || sift._test_f2_scope_refresh('facts_${tag}_idx');
		SELECT 'CHECK_REF|' || count(*) FROM sift.check('facts_${tag}_idx', true);
		SELECT 'TMPDIR_REF|' || count(*) FROM pg_ls_tmpdir();

		-- Exact 0-diff aggregate parity (live + unfiltered) vs PG SeqScan.
		CREATE TEMP TABLE _q_live AS
		SELECT g.group_id, f.dim_code, count(*) AS c, sum(f.metric_val) AS s
		FROM facts_${tag} f JOIN entity_groups_${tag} g ON g.entity_id = f.entity_id
		WHERE g.group_id = 1 AND f.excl_col IS NULL
		GROUP BY 1, 2 ORDER BY 1, 2;

		CREATE TEMP TABLE _q_all AS
		SELECT g.group_id, f.dim_code, count(*) AS c, sum(f.metric_val) AS s
		FROM facts_${tag} f JOIN entity_groups_${tag} g ON g.entity_id = f.entity_id
		WHERE g.group_id = 1
		GROUP BY 1, 2 ORDER BY 1, 2;

		SET sift.enable_agg = off;
		SET sift.enable_col_scan = off;
		SET enable_indexscan = off;
		SET enable_bitmapscan = off;
		SET enable_indexonlyscan = off;

		CREATE TEMP TABLE _b_live AS
		SELECT g.group_id, f.dim_code, count(*) AS c, sum(f.metric_val) AS s
		FROM facts_${tag} f JOIN entity_groups_${tag} g ON g.entity_id = f.entity_id
		WHERE g.group_id = 1 AND f.excl_col IS NULL
		GROUP BY 1, 2 ORDER BY 1, 2;

		CREATE TEMP TABLE _b_all AS
		SELECT g.group_id, f.dim_code, count(*) AS c, sum(f.metric_val) AS s
		FROM facts_${tag} f JOIN entity_groups_${tag} g ON g.entity_id = f.entity_id
		WHERE g.group_id = 1
		GROUP BY 1, 2 ORDER BY 1, 2;

		SELECT 'DIFF|' ||
			((SELECT count(*) FROM (SELECT * FROM _q_live EXCEPT ALL SELECT * FROM _b_live) x) +
			 (SELECT count(*) FROM (SELECT * FROM _b_live EXCEPT ALL SELECT * FROM _q_live) y) +
			 (SELECT count(*) FROM (SELECT * FROM _q_all EXCEPT ALL SELECT * FROM _b_all) z) +
			 (SELECT count(*) FROM (SELECT * FROM _b_all EXCEPT ALL SELECT * FROM _q_all) w));
	SQL
}

out_1x=$(run_skew_scale 1x 40000) || bail "1x scale run failed"
out_4x=$(run_skew_scale 4x 160000) || bail "4x scale run failed"

parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }
parse_kv() { sed -n "s/.*$1=\([0-9]*\).*/\1/p" <<<"$2" | tail -n 1; }

info_1x=$(parse_val INFO "$out_1x")
info_4x=$(parse_val INFO "$out_4x")
peak_1x=$(parse_kv merge_peak_bytes "$info_1x")
peak_4x=$(parse_kv merge_peak_bytes "$info_4x")
stats_1x=$(parse_val STATS "$out_1x")
stats_4x=$(parse_val STATS "$out_4x")
tmp_1x=$(parse_val TMPDIR "$out_1x")
tmp_4x=$(parse_val TMPDIR "$out_4x")
tmp_ref_1x=$(parse_val TMPDIR_REF "$out_1x")
tmp_ref_4x=$(parse_val TMPDIR_REF "$out_4x")
chk_1x=$(parse_val CHECK "$out_1x")
chk_4x=$(parse_val CHECK "$out_4x")
chk_ref_1x=$(parse_val CHECK_REF "$out_1x")
chk_ref_4x=$(parse_val CHECK_REF "$out_4x")
ref_1x=$(parse_val REF "$out_1x")
ref_4x=$(parse_val REF "$out_4x")
diff_1x=$(parse_val DIFF "$out_1x")
diff_4x=$(parse_val DIFF "$out_4x")

diag "1x: peak=${peak_1x}B stats=($stats_1x) ref=$ref_1x tmp=$tmp_1x/$tmp_ref_1x chk=$chk_1x/$chk_ref_1x diff=$diff_1x info=($info_1x)"
diag "4x: peak=${peak_4x}B stats=($stats_4x) ref=$ref_4x tmp=$tmp_4x/$tmp_ref_4x chk=$chk_4x/$chk_ref_4x diff=$diff_4x info=($info_4x)"

check "1x and 4x staged builds both recorded merge_peak_bytes (${peak_1x}B, ${peak_4x}B)" \
	test "${peak_1x:-0}" -gt 0 -a "${peak_4x:-0}" -gt 0
check "O(1) streaming merge peak across 4x skewed rows: peak_4x (${peak_4x}B) <= 1.5 * peak_1x (${peak_1x}B) + 1 MiB" \
	test $((peak_4x * 10)) -le $((peak_1x * 15 + 10485760))
check "incremental refresh succeeded on both 1x ($ref_1x) and 4x ($ref_4x)" \
	test "${ref_1x:-0}" -eq 1 -a "${ref_4x:-0}" -eq 1
check "pg_ls_tmpdir() = 0 after build & refresh (1x=$tmp_1x/$tmp_ref_1x 4x=$tmp_4x/$tmp_ref_4x)" \
	test "${tmp_1x:-9}" -eq 0 -a "${tmp_4x:-9}" -eq 0 -a "${tmp_ref_1x:-9}" -eq 0 -a "${tmp_ref_4x:-9}" -eq 0
check "sift.check(idx, true) = 0 after build (1x=$chk_1x 4x=$chk_4x)" \
	test "${chk_1x:-9}" -eq 0 -a "${chk_4x:-9}" -eq 0
check "sift.check(idx, true) = 0 after refresh (1x=$chk_ref_1x 4x=$chk_ref_4x)" \
	test "${chk_ref_1x:-9}" -eq 0 -a "${chk_ref_4x:-9}" -eq 0
check "0 EXCEPT ALL diff vs PG SeqScan on 1x ($diff_1x)" test "${diff_1x:-9}" -eq 0
check "0 EXCEPT ALL diff vs PG SeqScan on 4x ($diff_4x)" test "${diff_4x:-9}" -eq 0

sql smr "DROP TABLE facts_1x, facts_4x, entity_groups_1x, entity_groups_4x" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log smr) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0
check "total runtime under 15s budget (elapsed=$((SECONDS - t0))s)" test $((SECONDS - t0)) -lt 15

finish

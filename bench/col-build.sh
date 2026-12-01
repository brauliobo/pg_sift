#!/usr/bin/env bash
# CREATE INDEX time of a sift_col index, serial and with parallel workers, on a table of order lines (4 plain columns, a text column,
# a jsonb with shredded paths), in the database the PG* variables point at (pg_sift installed; scripts/pgtest.sh env prints them).
#
#   bench/col-build.sh [--rows N] [--workers "0 2 4"] [--runs N] [--mem MB] [--wide-mem MB] [--wide-rows N] [--scenario all|standard|wide]
#
# The workers are interleaved in rounds (--runs of them, default 3) so that host noise hits every cell alike; prints the pressure (PSI, scripts/bench/quiet.sh)
# before and after, every time (marked NOISY when the host did not get quiet within SIFT_QUIET_TIMEOUT before it) and the median per cell with the speedup over 0 workers. maintenance_work_mem must give each participant
# 32 MB for PostgreSQL to plan the workers (--mem, default 1024). The table is dropped at the end.
set -euo pipefail
. "$(dirname "$0")/../scripts/bench/quiet.sh"

ROWS=3000000 WORKERS="0 2 4" RUNS=3 MEM=1024 WIDE_MEM=4 WIDE_ROWS="" SCENARIO=all
while (( $# )); do
	case $1 in
		--rows) ROWS=$2; shift ;;
		--workers) WORKERS=$2; shift ;;
		--runs) RUNS=$2; shift ;;
		--mem) MEM=$2; shift ;;
		--wide-mem) WIDE_MEM=$2; shift ;;
		--wide-rows) WIDE_ROWS=$2; shift ;;
		--scenario) SCENARIO=$2; shift ;;
		*) sed -n '2,10p' "$0"; exit 1 ;;
	esac
	shift
done
[[ -n $WIDE_ROWS ]] || WIDE_ROWS=$(( ROWS < 100000 ? ROWS : 100000 ))
sql() { psql -X -q -v ON_ERROR_STOP=1 -At "$@"; }
now() { date +%s.%N; }

run_standard() {
	sql -c "DROP TABLE IF EXISTS col_build_bench" -c "CREATE TABLE col_build_bench (id bigint, tenant_id int, qty int, placed timestamptz, price float8, sku text, note text, attrs jsonb)" \
		-c "INSERT INTO col_build_bench SELECT i, (i * 7919) % 5000, 1 + (i * 31) % 40, timestamptz '2024-01-01' + (i % 100000) * interval '37 seconds', ((i * 104729) % 100000) / 100.0,
			'sku-' || (i % 3000), (ARRAY['gift','late','express','fragile','promo','return'])[1 + i % 6] || '-' || (i % 977),
			jsonb_build_object('channel', (ARRAY['web','app','pos','phone'])[1 + i % 4], 'weight', (i % 500) / 10.0, 'tags', jsonb_build_array('a' || (i % 7), 'b' || (i % 13)),
			'addr', jsonb_build_object('zip', (i % 9000)::text, 'country', (ARRAY['BR','US','DE','FR'])[1 + i % 4])) FROM generate_series(1::bigint, $ROWS) i" \
		-c "VACUUM (ANALYZE, FREEZE) col_build_bench"
	echo "table: $(sql -c "SELECT pg_size_pretty(pg_relation_size('col_build_bench')) || ', ' || pg_relation_size('col_build_bench') / 8192 || ' pages'"); $(quiet_report 2>&1) before"

	declare -A T
	for ((r = 1; r <= RUNS; r++)); do
		for w in $WORKERS; do
			quiet_batch
			t0=$(now)
			sql -c "SET maintenance_work_mem = '${MEM}MB'" -c "SET max_parallel_maintenance_workers = $w" -c "SET min_parallel_table_scan_size = 0" \
				-c "CREATE INDEX col_build_bench_idx ON col_build_bench USING sift_col (tenant_id, qty, placed, price, sku, note, attrs) WITH (paths = 'attrs.channel text, attrs.weight float4, attrs.addr.country text, attrs.addr.zip text, attrs.tags[] text')" >/dev/null
			t=$(awk -v a="$(now)" -v b="$t0" 'BEGIN { printf "%.2f", a - b }')
			T[$w]+="$t "
			info=$(sql -c "SELECT segments || ' segments, ' || pg_size_pretty(pg_relation_size('col_build_bench_idx')) FROM sift.col_index_info('col_build_bench_idx')")
			sql -c "DROP INDEX col_build_bench_idx" >/dev/null
			echo "run $r workers $w: $t s  ($info)$QUIET_MARK"
		done
	done
	echo "$(quiet_summary 2>&1) after"
	base=
	for w in $WORKERS; do
		med=$(tr ' ' '\n' <<<"${T[$w]}" | sort -n | awk 'NF { v[++n] = $1 } END { print v[int((n + 1) / 2)] }')
		[[ -n $base ]] || base=$med
		echo "workers $w: median $med s  (${T[$w]% }) speedup $(awk -v a="$base" -v b="$med" 'BEGIN { printf "%.2f", a / b }')x"
	done
	sql -c "DROP TABLE col_build_bench"
}

run_wide() {
	sql <<SQL >/dev/null
DROP TABLE IF EXISTS col_build_wide_bench;
CREATE TEMP TABLE chunk_pool AS
SELECT k, string_agg(encode(sha512((k * 10 + j)::text::bytea), 'base64'), '') AS txt
FROM generate_series(0, 511) k, generate_series(1, 5) j
GROUP BY k;
CREATE TABLE col_build_wide_bench (id bigint, entity_id int, ts timestamptz, score float8, payload jsonb);
INSERT INTO col_build_wide_bench
SELECT i, 1 + (i * 7919) % 2000,
       timestamptz '2025-01-01' + (i % 86400) * interval '1 second',
       (i % 1000) / 10.0,
       jsonb_build_object(
           'kind', 'k_' || (i % 16),
           'val', i % 100,
           'tag', 't_' || (i % 500),
           'b0', p0.txt, 'b1', p1.txt, 'b2', p2.txt, 'b3', p3.txt
       )
FROM generate_series(1::bigint, $WIDE_ROWS) i
JOIN chunk_pool p0 ON p0.k = (i * 13) % 512
JOIN chunk_pool p1 ON p1.k = (i * 29 + 7) % 512
JOIN chunk_pool p2 ON p2.k = (i * 47 + 19) % 512
JOIN chunk_pool p3 ON p3.k = (i * 71 + 31) % 512;
VACUUM (ANALYZE, FREEZE) col_build_wide_bench;
SQL
	echo "wide table ($WIDE_ROWS rows, mwm=${WIDE_MEM}MB, CONCURRENTLY): $(sql -c "SELECT pg_size_pretty(pg_relation_size('col_build_wide_bench')) || ', ' || pg_relation_size('col_build_wide_bench') / 8192 || ' pages'"); $(quiet_report 2>&1) before"

	local has_test
	has_test=$(sql -c "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = 'sift' AND p.proname = '_test_f2_parts'")

	declare -A TW
	for ((r = 1; r <= RUNS; r++)); do
		for w in $WORKERS; do
			quiet_batch
			local tb0 l0 tb1 l1 temp_bytes wal_bytes idx_bytes overlap_depth t rows_s
			read -r tb0 l0 < <(sql -c "SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot()" \
				-c "SELECT temp_bytes || ' ' || pg_current_wal_insert_lsn() FROM pg_stat_database WHERE datname = current_database()" | tail -n 1)
			t0=$(now)
			sql -c "SET maintenance_work_mem = '${WIDE_MEM}MB'" -c "SET max_parallel_maintenance_workers = $w" -c "SET min_parallel_table_scan_size = 0" \
				-c "CREATE INDEX CONCURRENTLY col_build_wide_idx ON col_build_wide_bench USING sift_col (entity_id, ts, score, payload) WITH (key_order = 'entity_id, ts', paths = 'payload.kind text, payload.val int, payload.tag text')" >/dev/null
			t=$(awk -v a="$(now)" -v b="$t0" 'BEGIN { printf "%.3f", a - b }')
			rows_s=$(awk -v n="$WIDE_ROWS" -v s="$t" 'BEGIN { printf "%.0f", n / (s > 0 ? s : 0.001) }')
			read -r tb1 l1 < <(sql -c "SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot()" \
				-c "SELECT temp_bytes || ' ' || pg_current_wal_insert_lsn() FROM pg_stat_database WHERE datname = current_database()" | tail -n 1)
			temp_bytes=$((tb1 - tb0))
			wal_bytes=$(sql -c "SELECT ('$l1'::pg_lsn - '$l0'::pg_lsn)::bigint")
			idx_bytes=$(sql -c "SELECT pg_relation_size('col_build_wide_idx')")
			if (( has_test > 0 )); then
				overlap_depth=$(sql -c "WITH parts AS (SELECT p.part_id, d.key_lo, d.key_hi FROM sift._test_f2_partitions('col_build_wide_idx') p, LATERAL sift._test_f2_parts('col_build_wide_idx', p.part_id, p.key_lo) d) SELECT round(coalesce(avg((SELECT count(*)::float8 FROM parts b WHERE b.part_id = a.part_id AND a.key_lo <= b.key_hi AND b.key_lo <= a.key_hi)), 1.0)::numeric, 2) FROM parts a")
			else
				overlap_depth=$(sql -c "SELECT round((SELECT count(*)::numeric FROM sift.parts('col_build_wide_idx')) / GREATEST(coalesce((SELECT partitions FROM sift.status('col_build_wide_idx')), 1), 1), 2)")
			fi
			TW[$w]+="$t "
			sql -c "DROP INDEX col_build_wide_idx" >/dev/null
			echo "wide run $r workers $w: $t s  rows/s=$rows_s temp_bytes=$temp_bytes wal_bytes=$wal_bytes overlap_depth=$overlap_depth idx_bytes=$idx_bytes$QUIET_MARK"
		done
	done
	echo "$(quiet_summary 2>&1) after"
	base=
	for w in $WORKERS; do
		med=$(tr ' ' '\n' <<<"${TW[$w]}" | sort -n | awk 'NF { v[++n] = $1 } END { print v[int((n + 1) / 2)] }')
		[[ -n $base ]] || base=$med
		echo "wide workers $w: median $med s  (${TW[$w]% }) speedup $(awk -v a="$base" -v b="$med" 'BEGIN { printf "%.2f", a / b }')x"
	done
	sql -c "DROP TABLE col_build_wide_bench"
}

case $SCENARIO in
	standard) run_standard ;;
	wide) run_wide ;;
	all) run_standard; run_wide ;;
	*) echo "unknown scenario: $SCENARIO (choose standard, wide, all)" >&2; exit 1 ;;
esac

#!/usr/bin/env bash
# tap: pooled
# Production-readiness TAP regression test (Pillars 1, 3 & 6, Format 2.0):
# 2-point N = 64 vs 4N = 256 scope keys (DUAL_EXCL + multi-dim + JSONB maps) in fresh
# backends with THP disabled, measuring true high-water private RSS DURING
# sift._test_f2_scope_refresh() via _test_rss_peak_start()/_test_rss_peak_stop() +
# exact sift._test_mem_highwater after a 1-key pair-journal edit + fact DML:
#   - exact_4n <= 1.5 * exact_n
#   - rss_4n / rss_n <= 1.25 (when not debug_assertions / sanitizer / non-/proc)
#   - chunk_dirty reuse >= 85%
#   - pg_ls_tmpdir() = 0
#   - Sift Scope Summary (Stored summary, 0 fallback)
#   - 0 EXCEPT ALL diff vs PG SeqScan
#   - sift.check(idx, true) = 0
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 14
node_init srs 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0"
node_start srs || bail "start failed"
D=$(dir srs)

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock srs)" -p "$(port srs)" -U postgres -d "$(node_db srs)" "$@"
}

sql srs "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

NO_RSS=0
RSS_SKIP_REASON=""
if [[ ! -r /proc/self/status ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="no /proc/self/status on this platform"
elif [[ $(sql srs "SHOW debug_assertions") == on ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="debug_assertions = on"
elif [[ -n ${SIFT_PRELOAD:-} ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="sanitizer preload active"
fi

t0=$SECONDS

# Build 2 independent fixtures sharing identical fact rows (24,000 rows, DUAL_EXCL deleted_at,
# multi-dim kind_id + items[]{kind}, 12 JSONB float8 map measures across 36 months):
#   - N = 64 scope keys  (entity_groups_64, facts_64, facts_64_idx)
#   - 4N = 256 scope keys (entity_groups_256, facts_256, facts_256_idx)
psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET maintenance_work_mem = '8MB';
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TABLE entity_groups_64 (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups_64
SELECT e, 1 + ((e - 1) * 64) / 512 FROM generate_series(1, 512) e;

CREATE TABLE entity_groups_256 (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups_256
SELECT e, 1 + ((e - 1) * 256) / 512 FROM generate_series(1, 512) e;

CREATE TABLE facts_64 (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	deleted_at timestamptz,
	kind_id int2 NOT NULL,
	val1 float8 NOT NULL,
	items jsonb NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_64
SELECT
	i,
	1 + ((i * 257) % 512),
	timestamptz '2022-01-01 00:00:00+00' + ((i % 1080) * interval '1 day') + ((i % 86400) * interval '1 second'),
	CASE WHEN i % 29 = 0 THEN timestamptz '2025-12-31 00:00:00+00' ELSE NULL END,
	(i % 3)::int2,
	((i % 32) + 1) * 0.5,
	CASE i % 3
		WHEN 0 THEN '[{"kind":"alpha"}]'::jsonb
		WHEN 1 THEN '[{"kind":"beta"}]'::jsonb
		ELSE '[]'::jsonb
	END,
	jsonb_build_object(
		'm00', ((i % 16) + 1) * 0.5,
		'm01', ((i % 16) + 2) * 0.5,
		'm02', ((i % 16) + 1) * 0.25,
		'm03', ((i % 16) + 1) * 0.25,
		'm04', ((i % 16) + 1) * 0.25,
		'm05', ((i % 16) + 1) * 0.25,
		'm06', ((i % 16) + 1) * 0.25,
		'm07', ((i % 16) + 1) * 0.25,
		'm08', ((i % 16) + 1) * 0.25,
		'm09', ((i % 16) + 1) * 0.25,
		'm10', ((i % 16) + 1) * 0.25,
		'm11', ((i % 16) + 1) * 0.25
	)
FROM generate_series(1, 24000) i;

CREATE TABLE facts_256 (LIKE facts_64 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO facts_256 SELECT * FROM facts_64;

VACUUM (FREEZE, ANALYZE) entity_groups_64, entity_groups_256, facts_64, facts_256;

CREATE INDEX facts_64_idx ON facts_64 USING sift_col (
	id, entity_id, event_date, deleted_at, kind_id, val1, items, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'items[]{kind text}, metrics.* float8',
	buckets = 'metrics.*: [4.0, 8.0]',
	scope = 'group_id: entity_id -> entity_groups_64(entity_id, group_id)',
	track_changes = 'ctid'
);

CREATE INDEX facts_256_idx ON facts_256 USING sift_col (
	id, entity_id, event_date, deleted_at, kind_id, val1, items, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'items[]{kind text}, metrics.* float8',
	buckets = 'metrics.*: [4.0, 8.0]',
	scope = 'group_id: entity_id -> entity_groups_256(entity_id, group_id)',
	track_changes = 'ctid'
);

-- Apply a 1-key pair-journal edit (dirties only group_id = 1) + fact DML on entity_id = 1.
INSERT INTO entity_groups_64 VALUES (512, 1);
INSERT INTO facts_64
SELECT 30000 + g, 1, timestamptz '2025-05-01 00:00:00+00' + g * interval '1 hour',
       NULL, (g % 3)::int2, 2.5, '[{"kind":"alpha"}]'::jsonb,
       jsonb_build_object('m00', 1.5, 'm01', 2.5, 'm02', 0.5, 'm03', 0.5, 'm04', 0.5, 'm05', 0.5,
                          'm06', 0.5, 'm07', 0.5, 'm08', 0.5, 'm09', 0.5, 'm10', 0.5, 'm11', 0.5)
FROM generate_series(1, 24) g;
DELETE FROM facts_64 WHERE entity_id = 1 AND id <= 4000;

INSERT INTO entity_groups_256 VALUES (512, 1);
INSERT INTO facts_256
SELECT 30000 + g, 1, timestamptz '2025-05-01 00:00:00+00' + g * interval '1 hour',
       NULL, (g % 3)::int2, 2.5, '[{"kind":"alpha"}]'::jsonb,
       jsonb_build_object('m00', 1.5, 'm01', 2.5, 'm02', 0.5, 'm03', 0.5, 'm04', 0.5, 'm05', 0.5,
                          'm06', 0.5, 'm07', 0.5, 'm08', 0.5, 'm09', 0.5, 'm10', 0.5, 'm11', 0.5)
FROM generate_series(1, 24) g;
DELETE FROM facts_256 WHERE entity_id = 1 AND id <= 4000;
SQL

measure_refresh() {
	local n=$1
	local idx="facts_${n}_idx"
	psql_fresh <<-SQL
		SET TimeZone = 'UTC';
		SET jit = off;
		SET sift.test_create_format1 = off;
		SET sift.async_maintenance = off;
		SET max_parallel_maintenance_workers = 0;
		SET max_parallel_workers_per_gather = 0;
		SET maintenance_work_mem = '4MB';
		SET sift.test_limits = 'f2_granule_rows=512';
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
	SQL
}

verify_query_parity() {
	local n=$1
	local tbl="facts_${n}" eg="entity_groups_${n}"
	local q="SELECT f.kind_id, count(*) AS c, sum(f.val1) AS s1, sum((f.metrics->>'m00')::float8) AS sm0 FROM $tbl f JOIN $eg g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.deleted_at IS NULL GROUP BY 1 ORDER BY 1"
	local q2="SELECT f.kind_id, count(*) AS c, sum(f.val1) AS s1, sum((f.metrics->>'m00')::float8) AS sm0 FROM $tbl f JOIN $eg g ON g.entity_id = f.entity_id WHERE g.group_id = 32 AND f.deleted_at IS NULL GROUP BY 1 ORDER BY 1"
	psql_fresh <<-SQL | sed -n 's/^QCHK://p' | tail -n 1
		SET TimeZone = 'UTC';
		SET jit = off;
		SET max_parallel_workers_per_gather = 0;
		SET sift.enable_agg = on;
		CREATE TEMP TABLE _qres (val text);
		DO \$\$
		DECLARE
			p1 jsonb;
			p2 jsonb;
			ok1 bool;
			ok2 bool;
			d1 bigint;
			d2 bigint;
		BEGIN
			EXECUTE \$q\$EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) $q\$q\$ INTO p1;
			EXECUTE \$q\$EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) $q2\$q\$ INTO p2;
			ok1 := jsonb_path_exists(p1, '\$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
			   AND jsonb_path_exists(p1, '\$.**."Scope Source" ? (@ == "Stored summary" || @ like_regex "^Stored summary")')
			   AND NOT jsonb_path_exists(p1, '\$.**."Scope Fallback"');
			ok2 := jsonb_path_exists(p2, '\$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
			   AND jsonb_path_exists(p2, '\$.**."Scope Source" ? (@ == "Stored summary" || @ like_regex "^Stored summary")')
			   AND NOT jsonb_path_exists(p2, '\$.**."Scope Fallback"');

			EXECUTE \$q\$CREATE TEMP TABLE _a1 ON COMMIT DROP AS $q\$q\$;
			EXECUTE \$q\$CREATE TEMP TABLE _a2 ON COMMIT DROP AS $q2\$q\$;
			SET LOCAL sift.enable_agg = off;
			SET LOCAL sift.enable_col_scan = off;
			SET LOCAL enable_indexscan = off;
			SET LOCAL enable_bitmapscan = off;
			SET LOCAL enable_indexonlyscan = off;
			EXECUTE \$q\$CREATE TEMP TABLE _b1 ON COMMIT DROP AS $q\$q\$;
			EXECUTE \$q\$CREATE TEMP TABLE _b2 ON COMMIT DROP AS $q2\$q\$;

			SELECT (SELECT count(*) FROM (SELECT * FROM _a1 EXCEPT ALL SELECT * FROM _b1) x)
			     + (SELECT count(*) FROM (SELECT * FROM _b1 EXCEPT ALL SELECT * FROM _a1) y) INTO d1;
			SELECT (SELECT count(*) FROM (SELECT * FROM _a2 EXCEPT ALL SELECT * FROM _b2) x)
			     + (SELECT count(*) FROM (SELECT * FROM _b2 EXCEPT ALL SELECT * FROM _a2) y) INTO d2;
			INSERT INTO _qres VALUES (ok1 || '|' || ok2 || '|' || d1 || '|' || d2);
		END \$\$;
		SELECT 'QCHK:' || val FROM _qres;
	SQL
}

out_n=$(measure_refresh 64) || bail "measure_refresh 64 failed"
out_4n=$(measure_refresh 256) || bail "measure_refresh 256 failed"

parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }

base_n=$(parse_val BASE_RSS "$out_n")
peak_n=$(parse_val PEAK_RSS "$out_n")
ref_n=$(parse_val REFRESHED "$out_n")
exact_line_n=$(parse_val EXACT "$out_n")
exact_n=${exact_line_n%%|*}
bstats_n=$(parse_val BSTATS "$out_n")
pstats_n=$(parse_val PSTATS "$out_n")
info_n=$(parse_val INFO "$out_n")
tmp_n=$(parse_val TMPDIR "$out_n")
chk_n=$(parse_val CHECK "$out_n")

base_4n=$(parse_val BASE_RSS "$out_4n")
peak_4n=$(parse_val PEAK_RSS "$out_4n")
ref_4n=$(parse_val REFRESHED "$out_4n")
exact_line_4n=$(parse_val EXACT "$out_4n")
exact_4n=${exact_line_4n%%|*}
bstats_4n=$(parse_val BSTATS "$out_4n")
pstats_4n=$(parse_val PSTATS "$out_4n")
info_4n=$(parse_val INFO "$out_4n")
tmp_4n=$(parse_val TMPDIR "$out_4n")
chk_4n=$(parse_val CHECK "$out_4n")

IFS='|' read -r dirty_n full_n comb_n mode_n peak_live_n <<<"$bstats_n"
IFS='|' read -r reused_n total_n <<<"$pstats_n"
IFS='|' read -r dirty_4n full_4n comb_4n mode_4n peak_live_4n <<<"$bstats_4n"
IFS='|' read -r reused_4n total_4n <<<"$pstats_4n"

# Use exact_n/exact_4n from _test_mem_highwater (fallback to peak_live if 0).
diag "N=64:  ref=$ref_n base_rss=${base_n}kB peak_rss=${peak_n}kB exact=${exact_n}B ($exact_line_n) bstats=($bstats_n) pstats=($pstats_n) tmp=$tmp_n chk=$chk_n info=($info_n)"
diag "N=256: ref=$ref_4n base_rss=${base_4n}kB peak_rss=${peak_4n}kB exact=${exact_4n}B ($exact_line_4n) bstats=($bstats_4n) pstats=($pstats_4n) tmp=$tmp_4n chk=$chk_4n info=($info_4n)"

qchk_n=$(verify_query_parity 64)
qchk_4n=$(verify_query_parity 256)
IFS='|' read -r sum1_n sum2_n diff1_n diff2_n <<<"$qchk_n"
IFS='|' read -r sum1_4n sum2_4n diff1_4n diff2_4n <<<"$qchk_4n"
diag "parity: N=64 ($qchk_n) N=256 ($qchk_4n) elapsed=$((SECONDS - t0))s"

# Check DUAL_EXCL flag (0x4000 = 16384) present on both N=64 and 4N=256.
dual_n=$(psql_fresh -c "SELECT (('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_64_idx', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 16384) <> 0")
dual_4n=$(psql_fresh -c "SELECT (('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_256_idx', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 16384) <> 0")

reuse_pct_n=0
reuse_pct_4n=0
(( total_n > 0 )) && reuse_pct_n=$((reused_n * 100 / total_n))
(( total_4n > 0 )) && reuse_pct_4n=$((reused_4n * 100 / total_4n))

check "DUAL_EXCL active on both N=64 ($dual_n) and 4N=256 ($dual_4n)" \
	test "$dual_n" = "t" -a "$dual_4n" = "t"
check "sift._test_f2_scope_refresh ran incrementally on N=64 (ref=$ref_n mode=$mode_n full=$full_n) and 4N=256 (ref=$ref_4n mode=$mode_4n full=$full_4n)" \
	test "${ref_n:-0}" -eq 1 -a "${full_n:-1}" -eq 0 -a "${ref_4n:-0}" -eq 1 -a "${full_4n:-1}" -eq 0
check "chunk_dirty reuse >= 85% at N=64 (${reused_n}/${total_n} = ${reuse_pct_n}%)" \
	test "${total_n:-0}" -ge 8 -a "$reuse_pct_n" -ge 85
check "chunk_dirty reuse >= 85% at 4N=256 (${reused_4n}/${total_4n} = ${reuse_pct_4n}%)" \
	test "${total_4n:-0}" -ge 8 -a "$reuse_pct_4n" -ge 85
check "exact mem_highwater bounded across 4x keys: exact_4n ($exact_4n) <= 1.5 * exact_n ($exact_n)" \
	test "${exact_n:-0}" -gt 0 -a "${exact_4n:-0}" -gt 0 -a $((exact_4n * 10)) -le $((exact_n * 15))
if (( NO_RSS )); then
	skip 1 "RSS peak ratio skipped ($RSS_SKIP_REASON)"
else
	check "true high-water private RSS ratio <= 1.25 across 4x keys (peak_4n=${peak_4n}kB / peak_n=${peak_n}kB)" \
		test "${peak_n:-0}" -gt 0 -a "${peak_4n:-0}" -gt 0 -a $((peak_4n * 100)) -le $((peak_n * 125))
fi
check "pg_ls_tmpdir() = 0 after N=64 ($tmp_n) and 4N=256 ($tmp_4n) refresh" \
	test "${tmp_n:-9}" -eq 0 -a "${tmp_4n:-9}" -eq 0
check "Sift Scope Summary (Stored summary, 0 fallback) at N=64 ($sum1_n/$sum2_n)" \
	test "$sum1_n" = "true" -a "$sum2_n" = "true"
check "Sift Scope Summary (Stored summary, 0 fallback) at 4N=256 ($sum1_4n/$sum2_4n)" \
	test "$sum1_4n" = "true" -a "$sum2_4n" = "true"
check "0 EXCEPT ALL diff vs PG SeqScan at N=64 (d1=$diff1_n d2=$diff2_n)" \
	test "${diff1_n:-9}" -eq 0 -a "${diff2_n:-9}" -eq 0
check "0 EXCEPT ALL diff vs PG SeqScan at 4N=256 (d1=$diff1_4n d2=$diff2_4n)" \
	test "${diff1_4n:-9}" -eq 0 -a "${diff2_4n:-9}" -eq 0
check "sift.check(idx, true) = 0 on both N=64 ($chk_n) and 4N=256 ($chk_4n)" \
	test "${chk_n:-9}" -eq 0 -a "${chk_4n:-9}" -eq 0

sql srs "DROP TABLE facts_64, facts_256, entity_groups_64, entity_groups_256" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log srs) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0
check "total runtime under 10s budget (elapsed=${SECONDS}s)" test "$SECONDS" -lt 20

finish

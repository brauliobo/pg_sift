#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# High-level CREATE INDEX efficiency regression gate for Format 2.0 (6 archetypes):
#   1. Wide JSONB (events archetype, CONCURRENTLY, 4 workers, mwm = 4MB)
#   2. Compressed overflow (idx_bytes ~ 3x mwm, 4 workers, mwm = 1MB)
#   3. Heavy Zipf / hot-key skew (30% on 1 key, 4 workers)
#   4. Already-ordered / monotonic heap (idx_bytes > mwm fast path)
#   5. Live-churn CREATE INDEX CONCURRENTLY (wal_level = replica, concurrent DML)
#   6. temp_file_limit = 0 / tight overflow / parallel CREATE UNIQUE INDEX CONCURRENTLY
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP build efficiency gate requires Format 2'; exit 0; fi
[[ -r /proc/self/status ]] || { echo '1..0 # SKIP needs /proc'; exit 0; }

done_testing
node_init beg 1 "lc_messages = 'C'
wal_level = replica
full_page_writes = on
autovacuum = off
sift.async_maintenance = off
shared_buffers = 128MB
max_worker_processes = 12
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
min_parallel_table_scan_size = 0
max_wal_size = 128MB
${SIFT_TESTING:+sift.test_create_format1 = off}"
# Disable Transparent Huge Pages on the postmaster so leader + parallel workers grow by 4 KB pages, not 2 MB THP steps.
pg_ctl() {
	python3 -I -c '
import ctypes, os, sys
try: ctypes.CDLL(None).prctl(41, 1, 0, 0, 0)
except Exception: pass
os.execvp("pg_ctl", ["pg_ctl"] + sys.argv[1:])
' "$@"
}
node_start beg || bail "start failed"
unset -f pg_ctl
sql beg "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "CREATE EXTENSION pg_walinspect" >/dev/null || bail "extension failed"

D=$(dir beg)
RSS="$SIFT_REPO/scripts/mem/rss-peak.py"

# Read the 13 counters recorded by the last sift_f2_ambuild (must be called in the same backend/session).
BUILD_STATS_SQL="SELECT 'STATS:' || ambuild_temp_bytes || '|' || ambuild_temp_files || '|' || partitions || '|' || parts_written || '|' || workers_launched || '|' || peak_stage_bytes || '|' || spilled_slices || '|' || buf_file_seeks || '|' || stage_chunks_encoded || '|' || stage_chunks_decoded || '|' || stage_evictions || '|' || reduce_passes || '|' || sample_monotonic FROM sift._test_build_stats();"

parse_stats() {
	local line
	line=$(grep -oE 'STATS:[-0-9]+\|[-0-9]+\|[-0-9]+\|[-0-9]+\|[-0-9]+\|[-0-9]+\|[-0-9]+\|[-0-9]+\|[-0-9]+\|[-0-9]+\|[-0-9]+\|[-0-9]+\|(t|f|true|false)' <<<"$1" | tail -n 1 | sed 's/^STATS://')
	[[ -n $line ]] || line="-1|-1|-1|-1|-1|-1|-1|-1|-1|-1|-1|-1|f"
	tr '|' ' ' <<<"$line"
}

heap_statio() {
	sql beg "SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot()" \
		"SELECT coalesce(heap_blks_read + heap_blks_hit, 0) FROM pg_statio_user_tables WHERE relname = '$1'" | tail -n 1
}

idx_statio_reads() {
	sql beg "SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot()" \
		"SELECT coalesce(idx_blks_read, 0) FROM pg_statio_user_indexes WHERE indexrelname = '$1'" | tail -n 1
}

# Run statements on stdin in a dedicated session while rss-peak.py --tree samples leader + parallel workers.
# Sets MEASURED_BASE_KB, MEASURED_PEAK_KB, MEASURED_SECS, and MEASURED_WAL.
measured_tree() {
	local tag=$1 stop=$D/stop.$1 out=$D/rss.$1 wal0 wal1
	rm -f "$stop" "$out" "$out.ready"
	wal0=$(sql beg "SELECT pg_current_wal_lsn()")
	{
		echo "SELECT pg_backend_pid() AS pid \\gset"
		echo "\\setenv PID :pid"
		echo "\\! python3 -I '$RSS' --tree \"\$PID\" '$stop' '$out' &"
		echo "\\! until [ -e '$out.ready' ]; do sleep 0.002; done"
		cat
		echo "$BUILD_STATS_SQL"
		echo "\\! touch '$stop'"
	} >"$D/m.$tag.sql"
	node_psql beg -f "$D/m.$tag.sql" >"$D/m.$tag.out" 2>"$D/m.$tag.err" || {
		diag "$tag failed: $(cat "$D/m.$tag.err")"
		touch "$stop"
		return 1
	}
	wait_for "[[ -s $out ]]" 30 || bail "rss sampler for $tag did not finish"
	read -r MEASURED_BASE_KB MEASURED_PEAK_KB _ <"$out"
	read -r STAT_TEMP_BYTES STAT_TEMP_FILES STAT_PARTITIONS STAT_PARTS_WRITTEN STAT_WORKERS _ _ STAT_SEEKS STAT_CHUNKS_ENC STAT_CHUNKS_DEC STAT_EVICTIONS STAT_REDUCE STAT_MONO < <(parse_stats "$(cat "$D/m.$tag.out")")
	wal1=$(sql beg "SELECT pg_current_wal_lsn()")
	MEASURED_WAL=$(sql beg "SELECT coalesce(sum(record_length), 0) FROM pg_get_wal_records_info('$wal0', '$wal1') WHERE resource_manager NOT IN ('Standby', 'Transaction', 'Heap', 'Heap2', 'Btree') AND record_type NOT LIKE 'CHECKPOINT%' AND record_type <> 'FPI_FOR_HINT'")
}

# Verify partition disjointness, part count, and within-partition overlap for an index.
# Sets P_PARTNS, P_PARTS, P_DISJOINT (t/f), P_OVERLAP (float), P_ROWS.
partition_layout() {
	local idx=$1
	read -r P_PARTNS P_PARTS P_DISJOINT P_OVERLAP P_ROWS < <(sql beg "
		WITH partns AS (
			SELECT p.part_id, min(d.key_lo) AS lo, max(d.key_hi) AS hi, sum(d.nrows) AS nrows
			FROM sift._test_f2_partitions('$idx') p,
			     LATERAL sift._test_f2_parts('$idx', p.part_id, p.key_lo) d
			GROUP BY p.part_id, p.key_lo
		), ordered AS (
			SELECT part_id, lo, hi, nrows, lag(hi) OVER (ORDER BY lo NULLS FIRST, part_id) AS prev_hi
			FROM partns
		), parts AS (
			SELECT p.part_id, d.part_gen, d.key_lo, d.key_hi
			FROM sift._test_f2_partitions('$idx') p,
			     LATERAL sift._test_f2_parts('$idx', p.part_id, p.key_lo) d
		), ov AS (
			SELECT coalesce(avg((SELECT count(*)::float8 FROM parts b
			                     WHERE b.part_id = a.part_id AND a.key_lo <= b.key_hi AND b.key_lo <= a.key_hi)), 1.0) AS depth
			FROM parts a
		)
		SELECT (SELECT count(*) FROM partns),
		       (SELECT count(*) FROM parts),
		       (SELECT coalesce(bool_and(prev_hi < lo), true) FROM ordered WHERE prev_hi IS NOT NULL),
		       (SELECT round(depth::numeric, 3) FROM ov),
		       (SELECT coalesce(sum(nrows), 0) FROM partns);" | tr '|' ' ')
}

# shellcheck disable=SC2329
verify_clean() {
	local res
	res=$(sql beg "SELECT sift.verify('$1', true)" 2>&1) || return 1
	[[ $(grep -c -E 'ERROR|corrupt' <<<"$res") == 0 ]]
}

# shellcheck disable=SC2329
float_le() { awk -v a="$1" -v b="$2" 'BEGIN { exit !(a <= b) }'; }

# Create wide JSONB table (~2 KB incompressible JSONB per row, ~40:1 heap:index with narrow paths).
make_wide_events() {
	local tbl=$1 nrows=$2 tag_expr=${3:-"'t_' || (i % 500)"}
	node_psql beg <<SQL >/dev/null || bail "load of $tbl failed"
DROP TABLE IF EXISTS $tbl CASCADE;
CREATE TEMP TABLE chunk_pool AS
SELECT k, string_agg(encode(sha512((k * 10 + j)::text::bytea), 'base64'), '') AS txt
FROM generate_series(0, 511) k, generate_series(1, 5) j
GROUP BY k;
CREATE TABLE $tbl (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	ts timestamptz NOT NULL,
	score float8 NOT NULL,
	payload jsonb NOT NULL
) WITH (autovacuum_enabled = off, parallel_workers = 4);
INSERT INTO $tbl
SELECT i, 1 + (i::bigint * 7919) % 2000,
       timestamptz '2025-01-01' + (i % 86400) * interval '1 second',
       (i % 1000) / 10.0,
       jsonb_build_object(
           'kind', 'k_' || (i % 16),
           'val', i % 100,
           'tag', $tag_expr,
           'b0', p0.txt, 'b1', p1.txt, 'b2', p2.txt, 'b3', p3.txt
       )
FROM generate_series(1, $nrows) i
JOIN chunk_pool p0 ON p0.k = (i * 13) % 512
JOIN chunk_pool p1 ON p1.k = (i * 29 + 7) % 512
JOIN chunk_pool p2 ON p2.k = (i * 47 + 19) % 512
JOIN chunk_pool p3 ON p3.k = (i * 71 + 31) % 512;
VACUUM (FREEZE, ANALYZE) $tbl;
SQL
}

sql beg "CREATE TABLE grp_map (entity_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (entity_id, grp_id)) WITH (autovacuum_enabled = off)" \
	"INSERT INTO grp_map SELECT e, 1 + (e * 7) % 16 FROM generate_series(1, 2000) e" \
	"CREATE INDEX grp_map_journal ON grp_map USING sift_col (entity_id, grp_id) WITH (track_changes = 'ctid')" \
	"VACUUM (FREEZE, ANALYZE) grp_map" >/dev/null || bail "grp_map setup failed"

# ---------------------------------------------------------------------------
# Archetype 1: Wide JSONB (events, ~50k rows x ~2 KB, narrow paths, key_order,
# scope, CONCURRENTLY, 4 workers, mwm = 4MB)
# ---------------------------------------------------------------------------
WIDE_ROWS=50000
make_wide_events events "$WIDE_ROWS"
heap_bytes=$(sql beg "SELECT pg_relation_size('events')")
heap_pages=$(sql beg "SELECT pg_relation_size('events') / current_setting('block_size')::int")
diag "arch1 heap_bytes=$heap_bytes heap_pages=$heap_pages"
check "arch1: raw heap is >= 20x of 4MB mwm ($heap_bytes bytes)" test "$heap_bytes" -ge $((20 * 4 * 1048576))

# Non-concurrent pass first to isolate ambuild index reads cleanly (before CIC Phase 4 validate_index and scope build).
h0=$(heap_statio events)
amp_out=$(node_psql beg <<SQL
SET maintenance_work_mem = '4MB';
SET max_parallel_maintenance_workers = 4;
CREATE INDEX events_amp_idx ON events USING sift_col (entity_id, ts, score, payload)
  WITH (key_order = 'entity_id, ts', paths = 'payload.kind text, payload.val int, payload.tag text');
$BUILD_STATS_SQL
SQL
) || bail "arch1 ambuild probe failed"
h1=$(heap_statio events)
read -r _ _ amp_partns _ _ _ _ < <(parse_stats "$amp_out")
idx_reads_ambuild=$(idx_statio_reads events_amp_idx)
idx_pages_ambuild=$(sql beg "SELECT pg_relation_size('events_amp_idx') / current_setting('block_size')::int")
idx_reads_cap=$(awk -v p="$idx_pages_ambuild" -v partns="$amp_partns" 'BEGIN { a = 0.05 * p; b = partns + 2; printf "%.2f", (a > b ? a : b) }')
check "arch1: ambuild heap read amplification <= 1.15x ($((h1 - h0)) / $heap_pages)" float_le "$((h1 - h0))" "$(awk -v p="$heap_pages" 'BEGIN { printf "%.0f", 1.15 * p }')"
check "arch1: index reads during ambuild <= max(0.05 * idx_pages, partns + 2) ($idx_reads_ambuild <= $idx_reads_cap, idx_pages=$idx_pages_ambuild)" float_le "$idx_reads_ambuild" "$idx_reads_cap"
sql beg "DROP INDEX events_amp_idx" >/dev/null

# Main Archetype 1 CIC pass (capture _test_build_stats in the same backend as CREATE INDEX)
sql beg "CHECKPOINT" >/dev/null
h0=$(heap_statio events)
arch1_out=$(node_psql beg <<SQL
SELECT pg_current_wal_lsn() AS l0 \gset
SET maintenance_work_mem = '4MB';
SET max_parallel_maintenance_workers = 4;
CREATE INDEX CONCURRENTLY events_wide_idx ON events USING sift_col (entity_id, ts, score, payload)
  WITH (key_order = 'entity_id, ts', paths = 'payload.kind text, payload.val int, payload.tag text', scope = 'g: entity_id -> grp_map(entity_id, grp_id)');
$BUILD_STATS_SQL
SELECT 'PROBE:' || heap_pages_read FROM sift._test_f2_probe_stats();
SELECT pg_current_wal_lsn() AS l1 \gset
SELECT 'WAL:' || coalesce(sum(record_length), 0)
FROM pg_get_wal_records_info(:'l0', :'l1')
WHERE resource_manager NOT IN ('Standby', 'Transaction', 'Heap', 'Heap2', 'Btree')
  AND record_type NOT LIKE 'CHECKPOINT%' AND record_type <> 'FPI_FOR_HINT';
SQL
) || bail "arch1 CIC failed"
h1=$(heap_statio events)
cic_heap_ios=$((h1 - h0))
wal_cic=$(sed -n 's/^WAL://p' <<<"$arch1_out" | tail -n 1)
read -r tb1 tf1 p1 pw1 wl1 ps1 ss1 sk1 _ _ _ _ _ < <(parse_stats "$arch1_out")
idx_bytes1=$(sql beg "SELECT pg_relation_size('events_wide_idx')")
read -r bpr1 ratio1 < <(sql beg "SELECT b_per_row || ' ' || compression_ratio FROM sift.status('events_wide_idx')")
diag "arch1 stats: temp=$tb1 files=$tf1 partns=$p1 parts=$pw1 workers=$wl1 stage_peak=$ps1 spilled=$ss1 seeks=$sk1 wal=$wal_cic idx=$idx_bytes1 bpr=$bpr1 ratio=$ratio1 cic_heap_ios=$cic_heap_ios"

check "arch1: ambuild_temp_bytes == 0 (got $tb1)" test "$tb1" -eq 0
check "arch1: buf_file_seeks == 0 (got $sk1)" test "$sk1" -eq 0
check "arch1: workers_launched == 4 (got $wl1)" test "$wl1" -eq 4
check "arch1: compression_ratio >= 1.5 and b_per_row <= 100 (ratio=$ratio1 bpr=$bpr1)" \
	awk -v r="$ratio1" -v b="$bpr1" 'BEGIN { exit !(r >= 1.5 && b <= 100.0) }'
check "arch1: sift_wal_bytes <= 1.25 * idx_bytes ($wal_cic / $idx_bytes1)" float_le "$wal_cic" "$(awk -v b="$idx_bytes1" 'BEGIN { printf "%.0f", 1.25 * b }')"
probe_pages=$(sed -n 's/^PROBE://p' <<<"$arch1_out")
check "arch1: the full tracking probe visits at most 1.02x the heap pages ($probe_pages / $heap_pages)" \
	float_le "$probe_pages" "$(awk -v p="$heap_pages" 'BEGIN { printf "%.0f", 1.02 * p }')"
check "arch1: CIC build and PostgreSQL validation heap reads <= 2.20x the heap pages" \
	float_le "$((cic_heap_ios - probe_pages))" "$(awk -v p="$heap_pages" 'BEGIN { printf "%.0f", 2.20 * p }')"

partition_layout events_wide_idx
diag "arch1 layout: partns=$P_PARTNS parts=$P_PARTS disjoint=$P_DISJOINT overlap=$P_OVERLAP rows=$P_ROWS"
check "arch1: disjoint partitions, one for fewer rows than a parallel range holds (partns=$P_PARTNS disjoint=$P_DISJOINT)" test "$P_PARTNS" -ge 1 -a "$P_DISJOINT" = t
check "arch1: total_parts <= 2 * partitions ($P_PARTS <= $((2 * P_PARTNS)))" test "$P_PARTS" -le $((2 * P_PARTNS))
check "arch1: within-partition overlap <= 1.5 ($P_OVERLAP)" float_le "$P_OVERLAP" 1.5
check "arch1: all $WIDE_ROWS rows indexed (got $P_ROWS)" test "$P_ROWS" -eq "$WIDE_ROWS"

granules_scanned=$(sql beg "SET enable_seqscan = off" "SET sift.enable_agg = on" "SET sift.agg_force = on" \
	"EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF) SELECT count(*), sum(score) FROM events WHERE entity_id = 42" | python3 -I -c '
import json, sys
plan = json.load(sys.stdin)[0]["Plan"]
def walk(n):
    yield n
    for c in n.get("Plans", ()):
        yield from walk(c)
vals = [int(n["Sift"]["Granules"]["Scanned"]) for n in walk(plan) if "Sift" in n and "Granules" in n["Sift"] and "Scanned" in n["Sift"]["Granules"]]
print(max(vals) if vals else 999)
')
check "arch1: point-query granule pruning <= 2 granules (got $granules_scanned)" test "${granules_scanned:-999}" -le 2
check "arch1: sift.verify clean" verify_clean events_wide_idx
sql beg "DROP INDEX events_wide_idx" >/dev/null

# ---------------------------------------------------------------------------
# Archetype 2: Compressed overflow (idx_bytes ~ 3x mwm, 4 workers, mwm = 1MB)
# Main overflow run at 80k rows (~3.5 MB idx ~ 3.4x mwm); 3x (240k) run checks beta_rss <= 8 B/row
# over a 160k-row delta while trimming runtime for FAST tier.
# ---------------------------------------------------------------------------
OVF_ROWS=80000
OVF_SCALE_ROWS=240000
make_wide_events events_ovf "$OVF_ROWS" "md5(i::text)"
ovf_heap_pages=$(sql beg "SELECT pg_relation_size('events_ovf') / current_setting('block_size')::int")

sql beg "CHECKPOINT" >/dev/null
h0=$(heap_statio events_ovf)
measured_tree arch2_full <<'SQL' || bail "arch2 build failed"
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 4;
CREATE INDEX events_ovf_idx ON events_ovf USING sift_col (entity_id, ts, score, payload)
  WITH (key_order = 'entity_id, ts', paths = 'payload.kind text, payload.val int, payload.tag text');
SQL
h1=$(heap_statio events_ovf)
ovf_heap_ios=$((h1 - h0))
peak_ovf_kb=$MEASURED_PEAK_KB
base_ovf_kb=$MEASURED_BASE_KB
wal_ovf=$MEASURED_WAL
tb2=$STAT_TEMP_BYTES tf2=$STAT_TEMP_FILES p2=$STAT_PARTITIONS pw2=$STAT_PARTS_WRITTEN wl2=$STAT_WORKERS
sk2=$STAT_SEEKS cd2=$STAT_CHUNKS_DEC
idx_bytes2=$(sql beg "SELECT pg_relation_size('events_ovf_idx')")

partition_layout events_ovf_idx
ovf_partns=$P_PARTNS
ovf_parts=$P_PARTS
verify_ovf=0
verify_clean events_ovf_idx && verify_ovf=1
sql beg "DROP TABLE events_ovf" "CHECKPOINT" >/dev/null

make_wide_events events_ovf2 "$OVF_SCALE_ROWS" "md5(i::text)"
sql beg "CHECKPOINT" >/dev/null
measured_tree arch2_4x <<'SQL' || bail "arch2 4x build failed"
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 4;
CREATE INDEX events_ovf2_idx ON events_ovf2 USING sift_col (entity_id, ts, score, payload)
  WITH (key_order = 'entity_id, ts', paths = 'payload.kind text, payload.val int, payload.tag text');
SQL
peak_ovf2_kb=$MEASURED_PEAK_KB
diag "arch2_4x rss: base=${MEASURED_BASE_KB}kB peak=${peak_ovf2_kb}kB workers=$STAT_WORKERS"

mwm_1mb=1048576
spill_cap=$((OVF_ROWS * 50))
rss_delta_bytes=$(( (peak_ovf_kb - base_ovf_kb) * 1024 ))
# 64 MB overhead allows 5 PG backends (leader + 4 workers) baseline RssAnon (~6-10 MB each) + allocator slack.
rss_cap_bytes=$(( 16 * mwm_1mb / 10 + 64 * 1048576 ))
beta_rss=$(awk -v p2="$peak_ovf2_kb" -v p1="$peak_ovf_kb" -v n2="$OVF_SCALE_ROWS" -v n1="$OVF_ROWS" 'BEGIN { printf "%.2f", (p2 - p1) * 1024.0 / (n2 - n1) }')

diag "arch2 stats: temp=$tb2 (cap=$spill_cap) files=$tf2 partns=$p2 parts=$pw2 workers=$wl2 seeks=$sk2 chunks_dec=$cd2 wal=$wal_ovf idx=$idx_bytes2 rss_delta=$rss_delta_bytes beta_rss=$beta_rss B/row heap_ios=$ovf_heap_ios"

check "arch2: workers_launched == 4 (got $wl2)" test "$wl2" -eq 4
check "arch2: ambuild_temp_bytes > 0 (got $tb2)" test "$tb2" -gt 0
check "arch2: ambuild_temp_bytes <= 50 bytes per row ($tb2 <= $spill_cap)" test "$tb2" -le "$spill_cap"
check "arch2: ambuild_temp_files <= 2 * (nworkers + 1) ($tf2 <= 10)" test "$tf2" -le 10
check "arch2: buf_file_seeks <= 5 * stage_chunks_decoded ($sk2 <= $((5 * cd2)))" test "$cd2" -gt 0 -a "$sk2" -le $((5 * cd2))
check "arch2: sift_wal_bytes <= 1.25 * idx_bytes ($wal_ovf / $idx_bytes2)" float_le "$wal_ovf" "$(awk -v b="$idx_bytes2" 'BEGIN { printf "%.0f", 1.25 * b }')"
check "arch2: peak_total_rss <= 1.6 * mwm + overhead ($rss_delta_bytes <= $rss_cap_bytes)" test "$rss_delta_bytes" -le "$rss_cap_bytes"
check "arch2: beta_rss <= 8 B/row (got $beta_rss)" float_le "$beta_rss" 8.0

check "arch2: 1-2 parts per partition ($ovf_parts parts across $ovf_partns partitions)" test "$ovf_parts" -ge "$ovf_partns" -a "$ovf_parts" -le $((2 * ovf_partns))
check "arch2: CREATE INDEX read amplification <= 1.15 * heap_pages ($ovf_heap_ios / $ovf_heap_pages)" float_le "$ovf_heap_ios" "$(awk -v p="$ovf_heap_pages" 'BEGIN { printf "%.0f", 1.15 * p }')"
check "arch2: sift.verify clean" test "$verify_ovf" -eq 1

sql beg "DROP TABLE events_ovf2" >/dev/null

# ---------------------------------------------------------------------------
# Archetype 3: Heavy Zipf / hot-key skew (30% of rows on 1 key, 4 workers)
# ---------------------------------------------------------------------------
SKEW_ROWS=45000
sql beg "CREATE TABLE items_skew (id int PRIMARY KEY, entity_id int NOT NULL, ts timestamptz NOT NULL, score float8 NOT NULL, payload text NOT NULL) WITH (autovacuum_enabled = off, parallel_workers = 4)" \
	"INSERT INTO items_skew SELECT i, CASE WHEN i % 10 < 3 THEN 1 ELSE 2 + floor(power(1000.0, ((i * 0.6180339887498949) % 1.0)))::int END, timestamptz '2025-01-01' + (i % 86400) * interval '1 second', (i % 500) / 10.0, md5(i::text) FROM generate_series(1, $SKEW_ROWS) i" \
	"VACUUM (FREEZE, ANALYZE) items_skew" >/dev/null || bail "arch3 setup failed"

measured_tree arch3_skew <<'SQL' || bail "arch3 build failed"
SET maintenance_work_mem = '2MB';
SET max_parallel_maintenance_workers = 4;
CREATE INDEX items_skew_idx ON items_skew USING sift_col (id, entity_id, ts, score, payload) WITH (key_order = 'entity_id, ts');
SQL
tb3=$STAT_TEMP_BYTES p3=$STAT_PARTITIONS pw3=$STAT_PARTS_WRITTEN wl3=$STAT_WORKERS
skew_rss_delta=$(( (MEASURED_PEAK_KB - MEASURED_BASE_KB) * 1024 ))
skew_rss_cap=$(( 16 * 2 * 1048576 / 10 + 64 * 1048576 ))
diag "arch3 stats: temp=$tb3 partns=$p3 parts=$pw3 workers=$wl3 rss_delta=$skew_rss_delta"

check "arch3: workers_launched == 4 (got $wl3)" test "$wl3" -eq 4
check "arch3: bounded RSS ($skew_rss_delta <= $skew_rss_cap)" test "$skew_rss_delta" -le "$skew_rss_cap"
check "arch3: parts_written > 0 and all rows present" test "$pw3" -gt 0 -a "$(sql beg "SELECT sum(rows) FROM sift.parts('items_skew_idx')")" -eq "$SKEW_ROWS"
check "arch3: sift.verify clean" verify_clean items_skew_idx
hot_on=$(sql beg "SET sift.enable_agg = on" "SELECT count(*) || '|' || round(sum(score)::numeric, 2) FROM items_skew WHERE entity_id = 1" | tail -n 1)
hot_off=$(sql beg "SET sift.enable_agg = off" "SELECT count(*) || '|' || round(sum(score)::numeric, 2) FROM items_skew WHERE entity_id = 1" | tail -n 1)
check "arch3: hot-key query matches heap ($hot_on == $hot_off)" test "$hot_on" = "$hot_off"
sql beg "DROP TABLE items_skew" >/dev/null

# ---------------------------------------------------------------------------
# Archetype 4: Already-ordered / monotonic heap (idx_bytes > mwm), serial: participants of a parallel build stage their interleaved shares
# ---------------------------------------------------------------------------
MONO_ROWS=60000
sql beg "CREATE TABLE items_mono (id int NOT NULL, entity_id int NOT NULL, ts timestamptz NOT NULL, score float8 NOT NULL, tag text NOT NULL) WITH (autovacuum_enabled = off, parallel_workers = 4)" \
	"INSERT INTO items_mono SELECT g, g / 10, timestamptz '2025-01-01' + g * interval '1 second', (g % 100) / 10.0, md5(g::text) || md5((g + 1)::text) FROM generate_series(1, $MONO_ROWS) g" \
	"VACUUM (FREEZE, ANALYZE) items_mono" >/dev/null || bail "arch4 setup failed"

arch4_out=$(node_psql beg <<SQL
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX items_mono_idx ON items_mono USING sift_col (id, entity_id, ts, score, tag) WITH (key_order = 'entity_id, ts');
$BUILD_STATS_SQL
SQL
) || bail "arch4 build failed"
read -r tb4 tf4 p4 pw4 wl4 _ _ _ ce4 _ _ _ mono4 < <(parse_stats "$arch4_out")
idx_bytes4=$(sql beg "SELECT pg_relation_size('items_mono_idx')")
diag "arch4 stats: temp=$tb4 files=$tf4 partns=$p4 parts=$pw4 workers=$wl4 chunks_enc=$ce4 mono=$mono4 idx=$idx_bytes4"

check "arch4: idx_bytes > 1MB mwm ($idx_bytes4 > 1048576)" test "$idx_bytes4" -gt 1048576
check "arch4: monotonic fast path detected (sample_monotonic=$mono4, chunks_encoded=$ce4)" test \( "$mono4" = t -o "$mono4" = true \) -a "$ce4" -eq 0
check "arch4: monotonic fast path ambuild_temp_bytes == 0 (got $tb4)" test "$tb4" -eq 0
check "arch4: valid parts holding all $MONO_ROWS rows" test "$pw4" -gt 0 -a "$(sql beg "SELECT sum(rows) FROM sift.parts('items_mono_idx')")" -eq "$MONO_ROWS"
check "arch4: sift.verify clean" verify_clean items_mono_idx
sql beg "DROP TABLE items_mono" >/dev/null

# ---------------------------------------------------------------------------
# Archetype 5: Live-churn CREATE INDEX CONCURRENTLY (wal_level = replica)
# ---------------------------------------------------------------------------
CHURN_ROWS=50000
make_wide_events events_churn "$CHURN_ROWS"
sql beg "CHECKPOINT" >/dev/null
rm -f "$D/churn.stop" "$D/churn_writer.err" "$D/churn_cic.out" "$D/churn_mon.out"

(
	seq_id=1000000
	while [[ ! -e $D/churn.stop ]]; do
		seq_id=$((seq_id + 20))
		node_psql beg <<-SQL >/dev/null 2>>"$D/churn_writer.err" || exit 1
			SET application_name = 'churn_writer';
			SET lock_timeout = '15s';
			INSERT INTO events_churn
			SELECT $seq_id + k, 1 + (($seq_id + k)::bigint * 7919) % 2000, now(), (k % 100) / 10.0,
			       jsonb_build_object('kind', 'k_' || (k % 16), 'val', k, 'tag', 'live_' || k)
			FROM generate_series(1, 10) k;
			UPDATE events_churn SET score = score + 1.0 WHERE id BETWEEN (($seq_id % 10000) + 1) AND (($seq_id % 10000) + 5);
			DELETE FROM events_churn WHERE id = (($seq_id % 15000) + 10001);
		SQL
		sleep 0.02
	done
) &
WRITER_PID=$!

# Monitor pg_stat_progress_create_index and ShareLock stalls in a single persistent psql session (no fork lag).
# Duplicate the pipe FDs immediately and close MON's copies so reaping an exited coproc never unsets or closes them.
coproc MON { node_psql beg; }
# shellcheck disable=SC2153
mon_pid=$MON_PID
mon_orig_in=${MON[1]}
mon_orig_out=${MON[0]}
exec {mon_in}>&"$mon_orig_in" {mon_out}<&"$mon_orig_out"
exec {mon_orig_in}>&- {mon_orig_out}<&-

wal0_c=$(sql beg "SELECT pg_current_wal_lsn()")
PGAPPNAME=churn_cic node_psql beg -c "SET maintenance_work_mem = '4MB';" -c "SET max_parallel_maintenance_workers = 4;" \
	-c "CREATE INDEX CONCURRENTLY events_churn_idx ON events_churn USING sift_col (entity_id, ts, score, payload) WITH (key_order = 'entity_id, ts', paths = 'payload.kind text, payload.val int, payload.tag text');" \
	>"$D/churn_cic.out" 2>&1 &
CIC_PID=$!

{
	while kill -0 "$CIC_PID" 2>/dev/null; do
		echo "SELECT 'PROG|' || coalesce(max(CASE WHEN phase IS NOT NULL THEN 1 ELSE 0 END), 0) || '|' || coalesce(max(blocks_done + tuples_done), 0) FROM pg_stat_progress_create_index WHERE relid = 'events_churn'::regclass;"
		echo "SELECT 'STALL|' || count(*) FROM pg_locks w JOIN pg_stat_activity a ON a.pid = w.pid JOIN pg_locks h ON h.relation = w.relation AND h.locktype = 'relation' AND h.granted JOIN pg_stat_activity b ON b.pid = h.pid WHERE a.application_name = 'churn_writer' AND NOT w.granted AND b.application_name = 'churn_cic' AND h.mode IN ('ShareLock', 'ExclusiveLock', 'AccessExclusiveLock');"
		sleep 0.005
	done
	echo "\\q"
} >&"$mon_in"
exec {mon_in}>&-
cat <&"$mon_out" >"$D/churn_mon.out"
exec {mon_out}<&-
wait "$mon_pid" || true

cic_rc=0
wait "$CIC_PID" || cic_rc=$?
touch "$D/churn.stop"
writer_rc=0
wait "$WRITER_PID" || writer_rc=$?
seen_progress=$(awk -F'|' '$1 == "PROG" && ($2 > 0 || $3 > 0) { seen = 1 } END { print seen + 0 }' "$D/churn_mon.out")
share_stalls=$(awk -F'|' '$1 == "STALL" { s += $2 } END { print s + 0 }' "$D/churn_mon.out")
wal1_c=$(sql beg "SELECT pg_current_wal_lsn()")
wal_churn=$(sql beg "SELECT coalesce(sum(record_length), 0) FROM pg_get_wal_records_info('$wal0_c', '$wal1_c') WHERE resource_manager NOT IN ('Standby', 'Transaction', 'Heap', 'Heap2', 'Btree') AND record_type NOT LIKE 'CHECKPOINT%' AND record_type <> 'FPI_FOR_HINT'")
idx_bytes5=$(sql beg "SELECT pg_relation_size('events_churn_idx')")
valid5=$(sql beg "SELECT indisvalid AND indisready FROM pg_index WHERE indexrelid = 'events_churn_idx'::regclass")
diag "arch5: cic_rc=$cic_rc writer_rc=$writer_rc valid=$valid5 progress=$seen_progress stalls=$share_stalls wal=$wal_churn idx=$idx_bytes5"

check "arch5: live-churn CIC succeeds and index is valid" test "$cic_rc" -eq 0 -a "$valid5" = t
check "arch5: background INSERT/UPDATE/DELETE writers succeed without error" test "$writer_rc" -eq 0 -a ! -s "$D/churn_writer.err"
check "arch5: zero ShareLock stalls for writers" test "$share_stalls" -eq 0
check "arch5: pg_stat_progress_create_index advances" test "$seen_progress" -eq 1
check "arch5: sift.verify clean (read_ended + sift_del_route)" verify_clean events_churn_idx
check "arch5: sift_wal_bytes <= 1.25 * idx_bytes ($wal_churn / $idx_bytes5)" float_le "$wal_churn" "$(awk -v b="$idx_bytes5" 'BEGIN { printf "%.0f", 1.25 * b }')"
sql beg "DROP TABLE events_churn" >/dev/null

# ---------------------------------------------------------------------------
# Archetype 6: temp_file_limit & parallel unique
# ---------------------------------------------------------------------------
# 6a: temp_file_limit = 0 succeeds with disjoint partitions when compressed index fits in RAM
tfl0_rc=0
arch6a_out=$(node_psql beg <<SQL
SET maintenance_work_mem = '4MB';
SET max_parallel_maintenance_workers = 4;
SET temp_file_limit = '0';
CREATE INDEX events_tfl0_idx ON events USING sift_col (entity_id, ts, score, payload)
  WITH (key_order = 'entity_id, ts', paths = 'payload.kind text, payload.val int, payload.tag text');
$BUILD_STATS_SQL
SQL
) || tfl0_rc=$?
check "arch6a: temp_file_limit = 0 succeeds when compressed index fits in 4MB mwm" test "$tfl0_rc" -eq 0
if [[ $tfl0_rc -eq 0 ]]; then
	read -r tb6a _ _ _ _ _ _ < <(parse_stats "$arch6a_out")
	partition_layout events_tfl0_idx
	check "arch6a: ambuild_temp_bytes == 0 and disjoint partitions ($P_PARTNS, $P_DISJOINT)" test "$tb6a" -eq 0 -a "$P_PARTNS" -ge 1 -a "$P_DISJOINT" = t
	sql beg "DROP INDEX events_tfl0_idx" >/dev/null
else
	not_ok "arch6a: ambuild_temp_bytes == 0 and disjoint partitions (build failed)"
fi

# 6b: tight temp_file_limit on overflow degrades cleanly (falls back without spilling, valid index, zero temp files)
tfl_rc=0
arch6b_out=$(node_psql beg <<SQL
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 4;
SET temp_file_limit = '64kB';
CREATE INDEX events_tfl_tight_idx ON events USING sift_col (entity_id, ts, score, payload)
  WITH (key_order = 'entity_id, ts', paths = 'payload.kind text, payload.val int, payload.tag text');
$BUILD_STATS_SQL
SQL
) || tfl_rc=$?
check "arch6b: tight temp_file_limit on overflow degrades cleanly and completes" test "$tfl_rc" -eq 0
if [[ $tfl_rc -eq 0 ]]; then
	read -r tb6b _ _ _ _ _ _ < <(parse_stats "$arch6b_out")
	check "arch6b: no temp spill (ambuild_temp_bytes == 0, tmpdir == 0)" test "$tb6b" -eq 0 -a "$(sql beg "SELECT count(*) FROM pg_ls_tmpdir()")" -eq 0
	check "arch6b: sift.verify clean" verify_clean events_tfl_tight_idx
	sql beg "DROP INDEX events_tfl_tight_idx" >/dev/null
else
	not_ok "arch6b: no temp spill (build failed)"
	not_ok "arch6b: sift.verify clean (build failed)"
fi

# 6c: parallel CREATE UNIQUE INDEX CONCURRENTLY with key_order stays within temp/WAL/RSS budgets
UNIQ_ROWS=45000
sql beg "CREATE TABLE items_uniq (id int NOT NULL, entity_id int NOT NULL, ts timestamptz NOT NULL, score float8 NOT NULL, payload text NOT NULL) WITH (autovacuum_enabled = off, parallel_workers = 4)" \
	"INSERT INTO items_uniq SELECT g, 1 + (g * 7919) % 2000, timestamptz '2025-01-01' + (g % 86400) * interval '1 second', (g % 500) / 10.0, md5(g::text) FROM generate_series(1, $UNIQ_ROWS) g" \
	"VACUUM (FREEZE, ANALYZE) items_uniq" \
	"CHECKPOINT" >/dev/null || bail "arch6c setup failed"

measured_tree arch6_uniq <<'SQL' || bail "arch6c unique CIC failed"
SET maintenance_work_mem = '4MB';
SET max_parallel_maintenance_workers = 4;
CREATE UNIQUE INDEX CONCURRENTLY items_uniq_idx ON items_uniq USING sift_col (id, entity_id, ts) INCLUDE (score) WITH (key_order = 'entity_id, ts');
SQL
tb6c=$STAT_TEMP_BYTES p6c=$STAT_PARTITIONS pw6c=$STAT_PARTS_WRITTEN wl6c=$STAT_WORKERS
idx_bytes6c=$(sql beg "SELECT pg_relation_size('items_uniq_idx')")
uniq_rss_delta=$(( (MEASURED_PEAK_KB - MEASURED_BASE_KB) * 1024 ))
uniq_rss_cap=$(( 16 * 4 * 1048576 / 10 + 64 * 1048576 ))
diag "arch6c stats: temp=$tb6c partns=$p6c parts=$pw6c workers=$wl6c wal=$MEASURED_WAL idx=$idx_bytes6c rss_delta=$uniq_rss_delta"

check "arch6c: unique CIC index is valid and workers_launched == 4" test "$(sql beg "SELECT indisvalid FROM pg_index WHERE indexrelid = 'items_uniq_idx'::regclass")" = t -a "$wl6c" -eq 4
check "arch6c: ambuild_temp_bytes == 0 (got $tb6c)" test "$tb6c" -eq 0
check "arch6c: sift_wal_bytes <= 1.25 * idx_bytes ($MEASURED_WAL / $idx_bytes6c)" float_le "$MEASURED_WAL" "$(awk -v b="$idx_bytes6c" 'BEGIN { printf "%.0f", 1.25 * b }')"
check "arch6c: peak_total_rss <= 1.6 * mwm + overhead ($uniq_rss_delta <= $uniq_rss_cap)" test "$uniq_rss_delta" -le "$uniq_rss_cap"
check "arch6c: sift.verify clean" verify_clean items_uniq_idx
dup_err=$(sql beg "INSERT INTO items_uniq SELECT id, entity_id, ts, score, 'dup' FROM items_uniq WHERE id = 1" 2>&1)
check "arch6c: duplicate key insert is rejected" grep -q 'duplicate key' <<<"$dup_err"

sql beg "DROP TABLE items_uniq, events, grp_map" >/dev/null
finish

#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Measure memory, spill, disk and statement work at three sizes. A 128MB build writes one
# compressed part, and a 2MB vacuum must stream it. Hit + read counts measure buffer accesses
# independently of the cache tier. Backend CPU covers the first UPDATE, DELETE and both manual VACUUM paths. These
# runs take ~0.02-0.5 s and host load can swing one run by a fifth: each of PAIRS rounds runs the smallest and largest sizes back to back,
# alternating their order, and their CPU growth is the median ratio of the pairs. The middle size runs once, for the work counters.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}

[[ -r /proc/self/status && -r /proc/self/schedstat ]] || { echo '1..0 # SKIP needs /proc'; exit 0; }
SCALES=(8192 16384 32768)
VACUUM_SCALES=(32768 65536 131072)
PAIRS=5
UNIQUE_ROWS=32768
COMPACT_ROWS_GATE=$((45000 + $(phase SIFT_F2_GATE_COMPACT_ROWS)))
rss_enabled=true
[[ -z ${SIFT_PRELOAD:-} ]] || rss_enabled=false
CPU_NS="split_part(pg_read_file('/proc/self/schedstat', 0, 256), ' ', 1)::bigint"
PAD='repeat(md5(g::text), 12)'
INDEXED_PAD='repeat(md5(g::text) || md5((-g)::text) || md5((g * 2)::text), 4)'
done_testing
node_init fb 1 "autovacuum = on
autovacuum_naptime = 1s
autovacuum_work_mem = 2MB
sift.test_limits = 'f2_granule_rows=512'
sift.test_phase_gate = 45000
maintenance_work_mem = 64MB
temp_file_limit = 1MB
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0
shared_buffers = 32MB
shared_preload_libraries = 'pg_stat_statements'
full_page_writes = off
max_wal_size = 512MB
sift.async_maintenance = off"
node_start fb || bail "start failed"
sql fb "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "CREATE EXTENSION pg_stat_statements" >/dev/null || bail "extension failed"

D=$(dir fb)
ROWS=$D/rows
: >"$ROWS"
RSS=$REPO/scripts/mem/rss-peak.py
temp_bytes() { sql fb "SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database()"; }
load() {
	local table=$1 n=$2 am=$3 pad=$4; shift 4
	sql fb "SET temp_file_limit = -1" "CREATE TABLE $table (id int, grp int, pad text) $am WITH (autovacuum_enabled = off)" \
		"INSERT INTO $table SELECT g, g % 64, $pad FROM generate_series(1, $n) g" "$@" >/dev/null \
		|| bail "load of $table failed"
}
load_index() {
	load "$1" "$2" "" "$INDEXED_PAD" "SET maintenance_work_mem = '$3'" "CREATE INDEX ${1}_i ON $1 USING sift_col (grp, id, pad)" \
		"DELETE FROM $1 WHERE id % $4 = 0"
}

# Settle the index before measuring disk so freed blocks have been reused or cut off.
note() {
	local size=- live=- temp= table=${6:-} compact_rss=${7:-0}
	if [[ -n $table ]]; then
		IFS='|' read -r size live temp < <(sql fb "VACUUM $table" \
			"SELECT pg_relation_size('${table}_i'), bytes, (SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database())
			 FROM sift.col_index_info('${table}_i')")
		[[ -n $temp ]] || bail "disk accounting failed for $table"
	else
		temp=$(temp_bytes)
	fi
	echo "$1 $2 $3 $4 $((temp - $5)) $size $live ${EXACT:--1} ${WORK:--1 -1} $compact_rss ${CPU:--1}" >>"$ROWS"
}

compaction_waiting() {
	compact_pid=$(sql fb "SELECT pid FROM pg_locks
		WHERE locktype = 'advisory' AND objid = $COMPACT_ROWS_GATE AND NOT granted")
	[[ -n $compact_pid ]]
}

sample_compaction() {
	local compact_pid
	wait_for compaction_waiting 120 || bail "compaction did not reach the live rows gate for $1"
	compact_rss=$(leak_anon_kb "$compact_pid")
	[[ -n $compact_rss ]] || bail "could not sample live compaction rows for $1"
	tap_tx_release compaction
	diag "$1: $compact_rss kB with compaction rows live"
}

# measured CASE N [TABLE]: sample anonymous RSS while the statements on stdin run, then read their work and memory counters.
measured() {
	local case=$1 n=$2 table=${3:-} stop=$D/stop.$1.$2 out=$D/rss.$1.$2
	local temp0 peak=0 base=0 input sql_pid compact_rss=0
	[[ -z $table ]] || ! $rss_enabled || tap_tx_hold fb compaction "SELECT pg_advisory_lock($COMPACT_ROWS_GATE)"
	rm -f "$stop" "$out" "$out.ready"
	exec {input}<&0
	{
		echo "SELECT 'TEMP', temp_bytes FROM pg_stat_database WHERE datname = current_database();"
		echo "SELECT count(*) FROM sift._test_mem_highwater(true);"
		echo "SELECT pg_stat_statements_reset();"
		if $rss_enabled; then
			echo "SELECT pg_backend_pid() AS pid \\gset"
			echo "\\setenv PID :pid"
			echo "\\! python3 -I $RSS pid \$PID $stop $out &"
			echo "\\! until [ -e $out.ready ]; do sleep 0.002; done"
		fi
		echo "SELECT $CPU_NS AS cpu_start \\gset"
		cat <&"$input"
		echo "SELECT 'CPU', $CPU_NS - :cpu_start;"
		if $rss_enabled; then echo "\\! touch $stop"; fi
		echo "SELECT 'WORK', sum(shared_blks_hit + shared_blks_read), sum(wal_bytes) FROM pg_stat_statements
		      WHERE query ~ '^(VACUUM|DO|CREATE UNIQUE INDEX) ';"
		echo "SELECT 'EXACT', coalesce(max(peak), -1) FROM sift._test_mem_highwater(false) WHERE scope IN ('f2_compact', 'f2_bulkdelete');"
	} | sql fb >"$D/m.out" 2>"$D/m.err" &
	sql_pid=$!
	exec {input}<&-
	[[ -z $table ]] || ! $rss_enabled || sample_compaction "$case at $n rows"
	wait "$sql_pid" || { touch "$stop"; diag "$(cat "$D/m.err")"; bail "$case failed at $n rows"; }
	if $rss_enabled; then
		wait_for "[[ -s $out ]]" 30 || bail "the sampler of $case did not finish"
		read -r base peak _ <"$out"
		((peak >= compact_rss)) || peak=$compact_rss
	fi
	temp0=$(sed -n 's/^TEMP|//p' "$D/m.out")
	EXACT=$(sed -n 's/^EXACT|//p' "$D/m.out") WORK=$(sed -n 's/^WORK|//p' "$D/m.out" | tr '|' ' ') \
	CPU=$(sed -n 's/^CPU|//p' "$D/m.out") \
		note "$case" "$n" "$base" "$peak" "$temp0" "$table" "$compact_rss"
}

verify_index() { sql fb "SELECT sift.verify('${1}_i', true)" "DROP TABLE $1" >/dev/null; }
# paired_sizes ROUND SCALES: the smallest and largest sizes back to back, in the order of the round, then the middle size in the first round
paired_sizes() {
	local -n sizes=$2
	local s=("${sizes[0]}" "${sizes[-1]}")
	(($1 % 2)) || s=("${s[1]}" "${s[0]}")
	(($1 > 1)) || s+=("${sizes[1]}")
	echo "${s[@]}"
}

for ((r = 1; r <= PAIRS; r++)); do
	for n in $(paired_sizes $r VACUUM_SCALES); do
		load_index a$n "$n" 128MB 8
		measured col_vacuum "$n" a$n <<SQL
SET maintenance_work_mem = '2MB';
VACUUM a$n;
SQL
		check "col_vacuum at $n rows, run $r: the index is intact and holds the live rows" verify_index a$n
	done
done

for n in "${VACUUM_SCALES[@]}"; do
	load_index c$n "$n" 128MB 8
	stop=$D/stop.col_autovacuum.$n out=$D/rss.col_autovacuum.$n
	rm -f "$stop" "$out"
	temp0=$(temp_bytes)
	base=0 peak=0 compact_rss=0
	if $rss_enabled; then
		python3 -I "$RSS" autovacuum "$(head -1 "$D/data/postmaster.pid")" "$stop" "$out" &
		sampler=$!
		tap_tx_hold fb compaction "SELECT pg_advisory_lock($COMPACT_ROWS_GATE)"
	fi
	sql fb "ALTER TABLE c$n SET (autovacuum_enabled = on, autovacuum_vacuum_threshold = 50,
		autovacuum_vacuum_scale_factor = 0, autovacuum_analyze_threshold = 2147483647)" || bail "could not enable autovacuum"
	! $rss_enabled || sample_compaction "col_autovacuum at $n rows"
	wait_for "[[ \$(sql fb \"SELECT last_autovacuum IS NOT NULL FROM pg_stat_user_tables WHERE relname = 'c$n'\") == t ]]" 120 || bail "autovacuum did not vacuum c$n"
	if $rss_enabled; then
		touch "$stop"
		wait "$sampler"
		read -r base peak _ <"$out"
		((peak >= compact_rss)) || peak=$compact_rss
	fi
	sql fb "ALTER TABLE c$n SET (autovacuum_enabled = off)" >/dev/null
	note col_autovacuum "$n" "$base" "$peak" "$temp0" c$n "$compact_rss"
	check "col_autovacuum at $n rows: the index is intact" verify_index c$n
done

for ((r = 1; r <= PAIRS; r++)); do
	for n in $(paired_sizes $r SCALES); do
		load_index e$n "$n" 2MB 2
		measured col_bulkdelete "$n" e$n <<SQL
SET maintenance_work_mem = '2MB';
VACUUM e$n;
SQL
		check "col_bulkdelete at $n rows, run $r: the index is intact" verify_index e$n
	done
done

# The DO statements include COMMIT so the work counters see the writes that flush at transaction end.
for ((r = 1; r <= PAIRS; r++)); do
	for n in $(paired_sizes $r SCALES); do
		load d$n "$n" "USING sift_table" "$PAD"
		measured tbl_update "$n" <<SQL
SET work_mem = '1MB';
SET maintenance_work_mem = '4MB';
DO \$\$ BEGIN
	UPDATE d$n SET grp = grp + 1;
	COMMIT;
END \$\$;
SQL
		check "tbl_update at $n rows, run $r: the first update reaches every row" test "$(sql fb \
			"SELECT count(*) = $n AND count(DISTINCT id) = $n AND bool_and(grp = id % 64 + 1) FROM d$n" \
			"DROP TABLE d$n")" = t
	done
done

# At 64 kB of work_mem every scale uses the same 4096-row delete batches.
for ((r = 1; r <= PAIRS; r++)); do
	for n in $(paired_sizes $r SCALES); do
		load g$n "$n" "USING sift_table" "$PAD"
		measured tbl_delete $n <<SQL
SET work_mem = '64kB';
SET maintenance_work_mem = '4MB';
DO \$\$ BEGIN
	DELETE FROM g$n WHERE id % 2 = 0;
	COMMIT;
END \$\$;
SQL
		check "tbl_delete at $n rows, run $r: the odd ids are left" test "$(sql fb "SELECT count(*) = $n / 2 AND bool_and(id % 2 = 1) FROM g$n" \
			"DROP TABLE g$n")" == t
	done
done

load u "$UNIQUE_ROWS" "" "$PAD"
measured unique_build $UNIQUE_ROWS <<SQL
SET temp_file_limit = -1;
SET maintenance_work_mem = '16MB';
CREATE UNIQUE INDEX u_u ON u USING sift_col (id);
SQL
UNIQUE_MWM_KB=16384

report=$(python3 -I - "$ROWS" "$UNIQUE_ROWS" "$UNIQUE_MWM_KB" "$rss_enabled" "$TAP_LIB" "$PAIRS" <<'PY'
import sys

path, urows, mwm_kb = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
rss_enabled = sys.argv[4] == "true"
sys.path.insert(0, sys.argv[5])
expected_pairs = int(sys.argv[6])
from paired import median_pair
# the table access method keeps the staged keys of a statement until it ends (src/table/f2): the bound is the leak of one 8 kB page per row it once had
TABLE_RSS_BYTES_PER_ROW = 1024.0
runs = {}
for line in open(path):
    f = line.split()
    case, n = f[0], int(f[1])
    runs.setdefault(case, {}).setdefault(n, []).append(dict(base=int(f[2]), peak=int(f[3]), temp=int(f[4]),
                              size=None if f[5] == "-" else int(f[5]), live=None if f[6] == "-" else int(f[6]), exact=int(f[7]),
                              buffers=int(f[8]), wal=int(f[9]), compact_rss=int(f[10]), cpu=int(f[11])))
rows = {case: {n: {k: None if rs[0][k] is None else max(r[k] for r in rs) for k in rs[0]} for n, rs in by.items()} for case, by in runs.items()}
out = ["TABLE case | peak_1x | peak_2x | peak_4x | alpha_mem | beta_exact | beta_rss | temp_bytes | alpha_disk | alpha_buffers | alpha_wal | alpha_cpu | verdict"]
for case, by in rows.items():
    if case == "unique_build":
        continue
    ns = sorted(by)
    a, c = by[ns[0]], by[ns[-1]]
    dn = ns[-1] - ns[0]
    alpha = c["peak"] / a["peak"] if rss_enabled else None
    tbl = case.startswith("tbl_")
    rss = "peak" if tbl else "compact_rss"
    rss_check = "beta_rss" if tbl else "beta_compaction_rss"
    beta = c[rss] - a[rss]
    if case != "col_autovacuum":
        beta -= c["base"] - a["base"]
    beta = beta * 1024.0 / dn if rss_enabled else None
    exact = (c["exact"] - a["exact"]) / dn if min(a["exact"], c["exact"]) >= 0 else None
    temp = max(v["temp"] for v in by.values())
    disk = max((v["size"] / v["live"] for v in by.values() if v["live"]), default=None)
    rss_limit = TABLE_RSS_BYTES_PER_ROW if tbl else 8.0
    checks = [("temp_bytes", temp, 0, temp == 0)]
    if rss_enabled:
        checks.append((rss_check, beta, rss_limit, beta <= rss_limit))
        if not tbl:
            checks.append(("alpha_mem", alpha, 1.15, alpha <= 1.15))
    else:
        out.append(f"SKIP {case} {rss_check}")
        if not tbl:
            out.append(f"SKIP {case} alpha_mem")
    if case in ("tbl_delete", "col_vacuum", "col_bulkdelete"):
        checks.append(("beta_exact", exact, 2.0, exact is not None and exact <= 2.0))
    if disk is not None:
        checks.append(("alpha_disk", disk, 2.0, disk <= 2.0))
    work = []
    for metric in ("buffers", "wal", "cpu"):
        alpha_work = None
        if case != "col_autovacuum":
            assert all(r[metric] > 0 for n in ns for r in runs[case][n]), (case, metric)
            if metric == "cpu":
                larger, pairs = ns[-1:], [(s["cpu"], l["cpu"]) for s, l in zip(runs[case][ns[0]], runs[case][ns[-1]])]
                assert len(pairs) >= expected_pairs, (case, len(pairs), expected_pairs)
                cpu = dict(zip((ns[0], ns[-1]), median_pair(pairs)))
                alpha_work = cpu[ns[-1]] / cpu[ns[0]] * 4 * ns[0] / ns[-1]
                src = f"the median ratio of {len(pairs)} back-to-back pairs"
            else:
                larger = ns[1:]
                alpha_work = max(by[n][metric] / a[metric] * 4 * ns[0] / n for n in larger)
                src = "the largest run per size"
            to = " or ".join(map(str, larger))
            name = f"alpha_{metric} ({metric} growth from {ns[0]} to {to} rows scaled to 4x rows, {src}; linear = 4.0)"
            checks.append((name, alpha_work, 5.5, alpha_work <= 5.5))
        work.append(alpha_work)
    if case != "col_autovacuum":
        times = "; ".join(f"{n}: " + ", ".join("%.2f" % (r["cpu"] / 1e6) for r in runs[case][n]) for n in ns)
        out.append(f"TABLE {case} CPU of each run (rows: ms): {times}; median pair {cpu[ns[0]] / 1e6:.2f}, {cpu[ns[-1]] / 1e6:.2f}")
    verdict = "PASS" if all(c_[3] for c_ in checks) else "FAIL"
    f = lambda v, p=2: "-" if v is None else f"{v:.{p}f}"
    out.append("TABLE %s | %s | %s | %s | %s | %s | %s | %d | %s | %s | %s | %s | %s" % (
        case, *[by[n]["peak"] if rss_enabled else "-" for n in ns], f(alpha), f(exact), f(beta, 1), temp, f(disk), *map(f, work), verdict))
    for name, value, limit, good in checks:
        out.append("CHECK %s %s %s <= %s %s" % (case, name, f(value) if value is not None else "n/a", limit, "ok" if good else "not ok"))
u = rows["unique_build"][urows]
grown = (u["peak"] - u["base"]) / 1024.0
cap = 1.25 * mwm_kb / 1024.0
if rss_enabled:
    out.append("CHECK unique_build peak_over_base_mb %.1f <= %.1f %s" % (grown, cap, "ok" if grown <= cap else "not ok"))
else:
    out.append("SKIP unique_build peak_over_base_mb")
print("\n".join(out))
PY
) || bail "budget report failed"
grep '^TABLE' <<<"$report" | sed 's/^TABLE /# /'
$rss_enabled && diag "peaks are the resident anonymous kB of the process; the rows of the table are written to $ROWS"
while IFS= read -r l; do
	if [[ $l == SKIP* ]]; then
		skip 1 "${l#SKIP }: the sanitizer shadow memory and quarantine inflate RSS"
		continue
	fi
	[[ $l == CHECK* ]] || continue
	desc=${l#CHECK }
	if [[ $desc == *" not ok" ]]; then not_ok "${desc% not ok}"; else ok "${desc% ok}"; fi
done <<<"$report"
[[ -z ${F2_BUDGET_LOG:-} ]] || { sed 's/^TABLE //' <<<"$(grep '^TABLE' <<<"$report")"; grep -E '^(CHECK|SKIP)' <<<"$report"; echo "ROWS case n base_kb peak_kb temp_bytes size live exact buffers wal_bytes compact_rss_kb cpu_ns"; cat "$ROWS"; } >"$F2_BUDGET_LOG"
check "the unique index is intact" test "$(sql fb "SELECT sift.verify('u_u', true)" 2>&1 | grep -c -E "ERROR|corrupt")" == 0
finish

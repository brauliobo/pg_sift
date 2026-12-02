#!/usr/bin/env bash
# tap: pooled
# Combined memory-slope regression gate (Pillars 1 + 3 + 4): 1x / 2x / 4x scale (48K / 96K / 192K rows)
# across 3 fresh-backend operations:
#   1. CREATE INDEX with overflow spill (mwm = 1MB)
#   2. CREATE INDEX CONCURRENTLY with scope + dirty VM probe
#   3. VACUUM + sift.maintain() after 25% churn + pair edits
# Asserts beta_exact <= 2.0 B/row, alpha_mem <= 1.15 & beta_rss <= 8.0 B/row (when not cassert/sanitizer),
# pg_ls_tmpdir() == 0, and sift.check(idx, true) == 0.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }
[[ -r /proc/self/status ]] || { echo '1..0 # SKIP needs /proc'; exit 0; }

done_testing
node_init fmg 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0"
node_start fmg || bail "start failed"

sql fmg "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "extension failed"

NO_RSS=0
if [[ $(sql fmg "SHOW debug_assertions") == on || -n ${SIFT_PRELOAD:-} ]]; then
	NO_RSS=1
	diag "assertions or sanitizer active: skipping RSS slope checks (still checking exact highwater, tmpdir, and sift.check)"
fi

D=$(dir fmg)
ROWS_FILE="$D/mem_rows.tsv"
: >"$ROWS_FILE"
SCALES=(49152 98304 196608)

psqlf() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock fmg)" -p "$(port fmg)" -U postgres -d "$(node_db fmg)" "$@"
}

# Run a single measured operation in a fresh backend with THP disabled.
# Captures rss_peak (bytes via _test_rss_peak_stop) and exact_peak (bytes via _test_mem_highwater).
run_measured() {
	local op=$1 n=$2 mwm=$3 scopes_sql=$4
	local out_f="$D/m.${op}.${n}.out" err_f="$D/m.${op}.${n}.err"
	{
		echo "SET sift.test_create_format1 = off;"
		echo "SET sift.async_maintenance = off;"
		echo "SET max_parallel_maintenance_workers = 0;"
		echo "SET max_parallel_workers_per_gather = 0;"
		echo "SET jit = off;"
		echo "SET sift.test_limits = 'f2_granule_rows=512,scope_build_mem_min=65536,scope_pool_inline=16384';"
		echo "SET maintenance_work_mem = '$mwm';"
		echo "SELECT sift._test_thp_disable();"
		echo "SELECT count(*) FROM sift._test_mem_highwater(true);"
		echo "SELECT 'BASE_RSS:' || sift._test_rss_peak_start();"
		cat
		echo "SELECT 'PEAK_RSS:' || sift._test_rss_peak_stop();"
		echo "SELECT 'EXACT:' || coalesce(max(peak), 0) FROM sift._test_mem_highwater(false) WHERE $scopes_sql;"
		echo "SELECT 'TMPDIR:' || count(*) FROM pg_ls_tmpdir();"
	} >"$D/m.${op}.${n}.sql"
	psqlf -f "$D/m.${op}.${n}.sql" >"$out_f" 2>"$err_f" || {
		diag "$op at $n failed: $(cat "$err_f")"
		not_ok "$op at $n rows runs cleanly"
		return 1
	}
	local base_rss peak_rss exact tmpdir
	base_rss=$(sed -n 's/^BASE_RSS://p' "$out_f" | tail -n 1)
	peak_rss=$(sed -n 's/^PEAK_RSS://p' "$out_f" | tail -n 1)
	exact=$(sed -n 's/^EXACT://p' "$out_f" | tail -n 1)
	tmpdir=$(sed -n 's/^TMPDIR://p' "$out_f" | tail -n 1)
	echo "$op $n ${base_rss:-0} ${peak_rss:-0} ${exact:-0} ${tmpdir:-99}" >>"$ROWS_FILE"
	check "$op at $n rows leaves 0 temp files (got ${tmpdir:-99})" test "${tmpdir:-99}" -eq 0
}

# Shared dimension map for scope builds.
sql fmg \
	"CREATE TABLE dim_a (entity_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (entity_id, grp_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO dim_a SELECT e, 1 + (e - 1) / 4 FROM generate_series(1, 200) e" \
	"CREATE INDEX dim_a_journal ON dim_a USING sift_col (entity_id, grp_id) WITH (track_changes = 'ctid')" \
	"VACUUM (FREEZE, ANALYZE) dim_a" >/dev/null || bail "dim_a setup failed"

for n in "${SCALES[@]}"; do
	sql fmg \
		"DROP TABLE IF EXISTS facts_$n CASCADE" \
		"CREATE TABLE facts_$n (id int NOT NULL, entity_id int NOT NULL, event_date date NOT NULL, value_num float8 NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false)" \
		"INSERT INTO facts_$n SELECT g, 1 + ((g - 1) * 773) % 200, date '2025-01-01' + (g % 180), (g % 500) / 10.0, repeat(md5(g::text), 12) FROM generate_series(1, $n) g" \
		"VACUUM (FREEZE, ANALYZE) facts_$n" >/dev/null || bail "load facts_$n failed"

	# Op 1: CREATE INDEX with overflow spill (mwm = 1MB)
	run_measured build_spill "$n" 1MB "scope LIKE 'f2%' OR scope LIKE 'col_%' OR scope = 'sift f2 stage'" <<SQL
CREATE INDEX facts_${n}_spill_idx ON facts_${n} USING sift_col (id, entity_id, event_date, value_num, label)
  WITH (key_order = 'entity_id, event_date');
SQL
	check "build_spill at $n rows: sift.check clean" \
		test "$(sql fmg "SELECT count(*) FROM sift.check('facts_${n}_spill_idx', true)")" = "0"
	sql fmg "DROP INDEX facts_${n}_spill_idx" >/dev/null

	# Op 2: CREATE INDEX CONCURRENTLY with scope + dirty VM probe (mwm = 1MB)
	sql fmg "DELETE FROM facts_$n WHERE id BETWEEN 1 AND 80" >/dev/null
	run_measured cic_scope "$n" 1MB "scope LIKE 'f2%' OR scope LIKE 'scope%' OR scope = 'f2_bulkdelete'" <<SQL
CREATE INDEX CONCURRENTLY facts_${n}_sc_idx ON facts_${n} USING sift_col (id, entity_id, event_date, value_num, label)
  WITH (key_order = 'entity_id, event_date', scope = 'g: entity_id -> dim_a(entity_id, grp_id)', track_changes = 'ctid');
SQL
	check "cic_scope at $n rows: valid and sift.check clean" \
		test "$(sql fmg "SELECT (SELECT indisvalid FROM pg_index WHERE indexrelid = 'facts_${n}_sc_idx'::regclass) AND (SELECT count(*) = 0 FROM sift.check('facts_${n}_sc_idx', true))")" = "t"

	# Op 3: VACUUM + sift.maintain() at tight 1MB budget after 25% churn + pair edits
	sql fmg \
		"DELETE FROM facts_$n WHERE id <= $((n / 4))" \
		"INSERT INTO dim_a VALUES (1, 100 + $n), (2, 100 + $n) ON CONFLICT DO NOTHING" >/dev/null
	run_measured vac_maint "$n" 1MB "scope IN ('f2_compact', 'f2_bulkdelete') OR scope LIKE 'scope%'" <<SQL
VACUUM facts_${n};
SELECT sift.maintain('facts_${n}_sc_idx');
SQL
	check "vac_maint at $n rows: sift.check clean" \
		test "$(sql fmg "SELECT count(*) FROM sift.check('facts_${n}_sc_idx', true)")" = "0"
	sql fmg "DELETE FROM dim_a WHERE grp_id = 100 + $n" "DROP TABLE facts_$n" >/dev/null
done

report=$(python3 -I - "$ROWS_FILE" "$NO_RSS" <<'PY'
import sys

path, no_rss = sys.argv[1], int(sys.argv[2])
rows = {}
for line in open(path):
    op, n, base_rss, peak_rss, exact, tmpdir = line.split()
    rows.setdefault(op, {})[int(n)] = dict(
        base=int(base_rss), peak=int(peak_rss), exact=int(exact), tmpdir=int(tmpdir)
    )

print("TABLE op | peak_1x_kb | peak_2x_kb | peak_4x_kb | alpha_mem | beta_exact | beta_rss | verdict")
for op, by in rows.items():
    ns = sorted(by)
    if len(ns) < 2:
        print(f"CHECK {op} incomplete not ok")
        continue
    a, c = by[ns[0]], by[ns[-1]]
    dn = ns[-1] - ns[0]
    peak_a = max(a["peak"], 1)
    alpha = c["peak"] / peak_a
    beta_rss = (c["peak"] - a["peak"]) * 1024.0 / float(dn)
    beta_exact = (c["exact"] - a["exact"]) / float(dn)
    exact_ok = beta_exact <= 2.0 and (op == "build_spill" or (a["exact"] > 0 and c["exact"] > 0))
    checks = [("beta_exact", beta_exact, 2.0, exact_ok)]
    if not no_rss:
        checks.append(("alpha_mem", alpha, 1.15, alpha <= 1.15))
        checks.append(("beta_rss", beta_rss, 8.0, beta_rss <= 8.0))
    verdict = "PASS" if all(x[3] for x in checks) else "FAIL"
    kb = [by[n]["peak"] for n in ns]
    while len(kb) < 3:
        kb.append(0)
    print(f"TABLE {op} | {kb[0]} | {kb[1]} | {kb[2]} | {alpha:.3f} | {beta_exact:.2f} | {beta_rss:.2f} | {verdict}")
    for name, val, lim, good in checks:
        print(f"CHECK {op} {name} {val:.2f} <= {lim:.2f} {'ok' if good else 'not ok'}")
PY
)

grep '^TABLE' <<<"$report" | sed 's/^TABLE /# /'
while IFS= read -r l; do
	[[ $l == CHECK* ]] || continue
	desc=${l#CHECK }
	if [[ $desc == *" not ok" ]]; then not_ok "${desc% not ok}"; else ok "${desc% ok}"; fi
done <<<"$report"

sql fmg "DROP TABLE dim_a" >/dev/null
finish

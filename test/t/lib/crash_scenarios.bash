# The scenarios of the crash and fault matrices (col_crash_matrix.sh, fault_matrix.sh) on the node "cm": the table docs and the operations that publish a directory of an index, the
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# verification of a healthy state (every sift index verifies against its heap and passes the store check, the answers through the indexes are the plain plan's).
PLAIN=("SET sift.enable_agg = off" "SET sift.enable_scan = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off")
IDX=("SET sift.enable_agg = on" "SET seq_page_cost = 10000" "SET enable_seqscan = off")
QA="SELECT g, count(*), sum(n), min(id), max(id) FROM docs GROUP BY g ORDER BY g"
QB="SELECT count(*), sum(id) FROM docs WHERE body @@> 'alpha3 beta4'"
QT="SELECT count(*), sum(id), sum(g * 3 + n), count(DISTINCT id), count(DISTINCT n), sift.approx_count_distinct(id) FROM"
QO="SELECT string_agg(id || ':' || g || ':' || n, ',' ORDER BY g DESC, n, id) FROM (SELECT id, g, n FROM docs ORDER BY g DESC, n, id LIMIT 200) x"
scenario_scale=${SCENARIO_SCALE:-1}
scenario_table_rows=$((9000 / scenario_scale))
BASE="CREATE TABLE docs (id int, g int, n int, body text) WITH (autovacuum_enabled = off);
	INSERT INTO docs SELECT i, i % 9, i % 100, 'alpha' || i % 5 || ' beta' || i % 11 FROM generate_series(1, $((6000 / scenario_scale))) i"
more() { echo "INSERT INTO docs SELECT i, i % 9, i % 100, 'alpha' || i % 3 || ' beta' || i % 7 FROM generate_series($1, $(($1 - 1 + ($2 - $1 + 1) / scenario_scale))) i"; }
BM25="CREATE INDEX docs_idx ON docs USING sift (body) WITH (write_buffer_limit = 4096)"
COL="CREATE INDEX docs_col ON docs USING sift_col (id, g, n) WITH (write_buffer_limit = 4096, cube_minmax = true, key_columns = 'g, n', hll_columns = 'id')"
# an index with a scope: the member g of docs has one to three keys t in the relation gp (with its journal index; the refill is of entries that an edit of the pairs made stale); scope_missing() counts the rows of the entity segments (id <= $1: those not in a write buffer) that lack an entry
GP="CREATE TABLE gp (g int, t int, PRIMARY KEY (g, t)); INSERT INTO gp SELECT g, 1 + (g * 5 + j * 7) % 6 FROM generate_series(0, 8) g, generate_series(0, g % 3) j; CREATE INDEX gp_journal ON gp USING sift_col (g, t) WITH (track_changes = 'ctid')"
SCOPEIX="CREATE INDEX docs_sc ON docs USING sift_col (id, g, n) WITH (write_buffer_limit = 4096, scope = 't: g -> gp(g, t)')"
SCOPE="$GP; $SCOPEIX"
scope_check() { # the highest id of a row that is in an entity segment
	echo "CREATE OR REPLACE FUNCTION scope_missing() RETURNS bigint LANGUAGE plpgsql AS \$f\$ BEGIN RETURN (SELECT count(*) FROM (SELECT d.ctid, p.t FROM docs d JOIN gp p USING (g) WHERE d.id <= $1 EXCEPT SELECT tid, key::int FROM sift._test_col_scope_entries('docs_sc')) m); END \$f\$"
}
# a key_cut index in partitions of 512 kB whose rolling rewrite then runs at 64 kB: each partition is a step that writes its window as several pieces in one switch of the directory (statements of a setup split at @@: a VACUUM
# cannot be in a transaction)
ROLL="INSERT INTO docs SELECT i, i % 9, i % 100, md5(i::text) FROM generate_series(6001, 100000) i@@CREATE INDEX docs_ck ON docs USING sift_col (id, g, n, body) WITH (key_cut = 'n', dead_rewrite_pct = 100)"
ROLL+="@@SET sift.test_col_net = off@@SET sift.async_maintenance = on@@SET sift.test_col_partition_kb = 512@@UPDATE docs SET g = g + 1 WHERE id % 7 = 0@@VACUUM docs@@SELECT sift.col_maintain('docs_ck')@@UPDATE docs SET g = g + 1 WHERE id % 5 = 0@@VACUUM docs"
TBL="CREATE TABLE tbl (id int, g int, n int) USING sift_table WITH (autovacuum_enabled = false); CREATE TABLE tbl_h (id int, g int, n int)"

# scenario ~ setup (after the base table and its rows) ~ the operation
SCENARIOS=(
	"bm25_build~~$BM25"
	"col_build~~$COL"
	"bm25_promote~$BM25; $(more 6001 8000)~SELECT sift.promote('docs_idx')"
	"col_promote~$COL; $(more 6001 8000)~SELECT sift.col_promote('docs_col')"
	"bm25_merge~$BM25; $(more 6001 7000); SELECT sift.promote('docs_idx'); $(more 7001 8000); SELECT sift.promote('docs_idx')~SELECT sift.merge('docs_idx', true)"
	"col_merge~$COL; $(more 6001 7000); SELECT sift.col_promote('docs_col'); $(more 7001 8000); SELECT sift.col_promote('docs_col')~SELECT sift.col_merge('docs_col', true)"
	"scope_build~$GP; $(scope_check 6000)~$SCOPEIX"
	"scope_promote~$SCOPE; $(scope_check 6000); $(more 6001 8000)~SELECT sift.col_promote('docs_sc')"
	"scope_merge~$SCOPE; $(scope_check 8000); $(more 6001 7000); SELECT sift.col_promote('docs_sc'); $(more 7001 8000); SELECT sift.col_promote('docs_sc')~SELECT sift.col_merge('docs_sc', true)"
	"scope_refill~$SCOPE; $(scope_check 8000); $(more 6001 8000); SELECT sift.col_promote('docs_sc')~UPDATE gp SET t = t; SELECT sift.col_maintain('docs_sc')"
	"vacuum~$BM25; $COL; DELETE FROM docs WHERE id % 3 = 0; UPDATE docs SET n = n + 1 WHERE id % 7 = 0~VACUUM docs"
	"col_net~$COL; DELETE FROM docs WHERE id % 3 = 0; UPDATE docs SET n = n + 1 WHERE id % 7 = 0~VACUUM docs"
	"col_roll~$ROLL~SET sift.test_col_net = off; SET sift.async_maintenance = on; SET sift.test_col_partition_kb = 64; SELECT sift.col_maintain('docs_ck')"
	"tbl_seal~$TBL; INSERT INTO tbl SELECT i, i % 9, i % 100 FROM generate_series(1, $scenario_table_rows) i; INSERT INTO tbl_h SELECT i, i % 9, i % 100 FROM generate_series(1, $scenario_table_rows) i; DELETE FROM tbl WHERE id % 5 = 0; DELETE FROM tbl_h WHERE id % 5 = 0~VACUUM tbl"
)

# healthy: every sift index verifies against its heap and passes the store check
VERIFY="DO \$\$ DECLARE r record; BEGIN
	FOR r IN SELECT c.oid::regclass AS ix, a.amname FROM pg_class c JOIN pg_am a ON a.oid = c.relam WHERE a.amname IN ('sift', 'sift_col') LOOP
		IF r.amname = 'sift' THEN PERFORM sift.verify(r.ix, true); ELSE PERFORM sift.col_verify(r.ix, true); END IF;
		PERFORM sift._test_check(r.ix);
	END LOOP;
	IF to_regclass('docs_sc') IS NOT NULL AND to_regprocedure('scope_missing()') IS NOT NULL THEN
		IF scope_missing() > 0 THEN RAISE EXCEPTION 'a row of an entity segment has no scope entry'; END IF;
	END IF;
END \$\$"
VERIFY_F2="DO \$\$ DECLARE r record; BEGIN
	FOR r IN SELECT c.oid::regclass AS ix, a.amname FROM pg_class c JOIN pg_am a ON a.oid = c.relam WHERE a.amname IN ('sift_col', 'sift_table') LOOP
		IF r.amname = 'sift_col' THEN PERFORM sift.col_verify(r.ix); END IF;
		IF EXISTS (SELECT 1 FROM sift.check(r.ix)) THEN RAISE EXCEPTION 'sift.check finds a problem in %', r.ix; END IF;
	END LOOP;
END \$\$"
# the answers of everything the scenario created, in a mode (TWINS: fresh made the sift_table tbl and its heap twin)
TWINS=f
answer_qs() { QS=("$QA" "$QB" "$QT docs" "$QO"); [[ $TWINS != t ]] || QS+=("$QT tbl" "$QT tbl_h"); }
answers() {
	local -n mode=$1
	answer_qs
	sql cm "${mode[@]}" "${QS[@]}" 2>&1
}
# answers_hold [PLAIN]: the plain answers (PLAIN, the ones fresh just took as REF, or taken now) are REF, the answers through the indexes are the plain ones, and the sift_table is its heap twin
answers_hold() {
	local plain=${1-} out
	answer_qs
	[[ -v 1 ]] || plain=$(answers PLAIN)
	[[ $plain == "$REF" ]] || { diag "the plain answers changed: $plain"; return 1; }
	out=$(sql cm "${IDX[@]}" "${QS[@]}" 2>&1)
	[[ $out == "$plain" ]] || { diag "the answers through the indexes differ from the plain plan"; return 1; }
	[[ $TWINS != t ]] || [[ $(sql cm "$QT tbl" "$QT tbl_h" | uniq | wc -l) -eq 1 ]] || { diag "the sift_table differs from its heap twin"; return 1; }
}
verify_sql() { [[ ${1:-} == f2_* ]] && echo "$VERIFY_F2" || echo "$VERIFY"; }
indexes_verify() { sql cm "$(verify_sql "${name:-}")" >&2; }
healthy() { indexes_verify && answers_hold; } # the indexes verify and the answers through them are the plain plan's and REF
healthy_fresh() { indexes_verify && answers_hold "$REF"; } # healthy, right after REF was taken (by fresh)
fresh() { # SETUP: statements split at @@ run in one session; a last one !crash stops the server immediately and starts it again
	local setup=$1 crash=
	[[ $setup != *'@@!crash' ]] || { setup=${setup%@@!crash}; crash=1; }
	sql cm "DROP TABLE IF EXISTS docs, tbl, tbl_h, gp CASCADE" "DROP FUNCTION IF EXISTS scope_missing()" "$BASE" >/dev/null || return 1
	TWINS=f
	[[ -z $setup ]] || { IFS=$'\x1f' read -ra stmts <<<"${setup//@@/$'\x1f'}"; TWINS=$(sql cm "${stmts[@]}" "SELECT to_regclass('tbl') IS NOT NULL" | tail -1); } || return 1
	[[ -z $crash ]] || { pg_ctl -D "$D/data" -m immediate -w stop >/dev/null 2>&1; node_start cm || return 1; }
	REF=$(answers PLAIN)
}
await_exit() { wait_for "! kill -0 $1 2>/dev/null" 60; } # PID

# the gates: GATE_SET (statements of the session that runs the operation), GATE_LOCK (what the holder session takes) and GATE_COND (the row of pg_locks of that advisory lock)
adv2() { GATE_LOCK="pg_advisory_lock(20983, $1)"; GATE_COND="classid = 20983 AND objid = $1 AND objsubid = 2"; }
adv1() { GATE_LOCK="pg_advisory_lock($1)"; GATE_COND="classid = 0 AND objid = $1 AND objsubid = 1"; }
# phase_gate NAME [STATEMENT...]: the gate of the phase NAME of src/core/span.h under sift.test_phase_gate = 7000, and the statements of the session
phase_gate() { adv1 $((7000 + $(phase "$1"))); GATE_SET=("SET sift.test_phase_gate = 7000" "${@:2}"); }
gate_spec() { # GATE: the gate of the phase "gate:GATE"
	GATE_SET=()
	case $1 in
		dir) adv2 13 ;;
		build) adv2 8; GATE_SET=("SET sift.test_build_gate = on") ;;
		drop) adv2 9; GATE_SET=("SET sift.test_drop_gate = on") ;;
		cleanup) adv2 2; GATE_SET=("SET sift.test_cleanup_gate = on") ;;
		rebuild) adv2 11; GATE_SET=("SET sift.test_rebuild_gate = on" "SET sift.agg_force = on" "SET max_parallel_workers_per_gather = 0") ;;
		intern) adv2 12; GATE_SET=("SET sift.test_intern_gate = on") ;;
		bulkdelete) adv1 100; GATE_SET=("SET sift.test_bulkdelete_gate = 100") ;;
		tail) phase_gate SIFT_TEST_PHASE_COL_TAIL ;;
		fill) phase_gate SIFT_TEST_PHASE_COL_FILL ;;
		journal) phase_gate SIFT_TEST_PHASE_COL_JOURNAL ;;
		load) phase_gate SIFT_TEST_PHASE_TBL_LOAD "SET max_parallel_maintenance_workers = 2" "SET maintenance_work_mem = '256MB'" "SET sift.test_load_unit_bytes = 128" ;;
		tombrewrite) phase_gate SIFT_TEST_PHASE_TOMB ;;
		tombwrite) phase_gate SIFT_TEST_PHASE_SRUN_WRITE "SET sift.backend_cache_kb = 16" ;;
		tombmerge) phase_gate SIFT_TEST_PHASE_SRUN_MERGE "SET sift.backend_cache_kb = 16" ;;
		f2manifest) phase_gate SIFT_F2_GATE_MANIFEST ;;
		f2compact) phase_gate SIFT_F2_GATE_COMPACT ;;
		f2tier) phase_gate SIFT_F2_GATE_TIER ;;
		f2scope) phase_gate SIFT_F2_GATE_SCOPE ;;
		f2coldelta) phase_gate SIFT_F2_GATE_COL_DELTA ;;
		alter) adv2 14; GATE_SET=("SET sift.test_alter_gate = on") ;;
		repair_before) adv2 15; GATE_SET=("SET sift.test_repair_gate = on") ;;
		repair_after) adv2 16; GATE_SET=("SET sift.test_repair_gate = on") ;;
	esac
}

holder_pid() { sql cm "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND $GATE_COND AND granted LIMIT 1"; }
held_pid() { sql cm "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND $GATE_COND AND NOT granted LIMIT 1"; }
release_gate() {
	sql cm "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND $GATE_COND AND granted" >/dev/null
	exec 9>&-
}
is_held() { [[ -n $(held_pid) ]]; }
# the holder takes the lock and then idles on a pipe: a query that waits holds a snapshot, which CREATE INDEX CONCURRENTLY waits for before the updates of its last phases
# and which makes a VACUUM leave its directory update for later
hold_gate() {
	rm -f "$D/gate.fifo"
	mkfifo "$D/gate.fifo"
	psql -X -At -q -v ON_ERROR_STOP=1 -h "$D/sock" -p "$(port cm)" -U postgres -d postgres <"$D/gate.fifo" >/dev/null 2>&1 &
	exec 9>"$D/gate.fifo"
	echo "SELECT $GATE_LOCK;" >&9
	wait_for "test -n \"\$(holder_pid)\"" 30
}

# the statements of an operation (split at @@) in OPS: statements that cannot share a transaction block (a VACUUM after a SET) are separate commands of one session
op_stmts() { IFS=$'\x1f' read -ra OPS <<<"${OP[$1]//@@/$'\x1f'}"; }

# the scenarios of the operations of the later rounds (they name "$D", the directory of the node)
CIC_OPTS="WITH (write_buffer_limit = 4096)"
SCENARIOS+=(
	"col_cic~~CREATE INDEX CONCURRENTLY docs_col ON docs USING sift_col (id, g, n) $CIC_OPTS"
	"track_cic~~CREATE INDEX CONCURRENTLY docs_tr ON docs USING sift_col (id, g, n) WITH (write_buffer_limit = 4096, track_changes = 'ctid')"
	"scope_cic~$GP~CREATE INDEX CONCURRENTLY docs_sc ON docs USING sift_col (id, g, n) WITH (write_buffer_limit = 4096, scope = 't: g -> gp(g, t)')"
	"scope_cic_nj~${GP%%; CREATE INDEX gp_journal*}~CREATE INDEX CONCURRENTLY docs_sc ON docs USING sift_col (id, g, n) WITH (write_buffer_limit = 4096, scope = 't: g -> gp(g, t)')"
	"reindex_col~$COL~REINDEX INDEX docs_col"
	"reindex_col_c~$COL~REINDEX INDEX CONCURRENTLY docs_col"
	"drop_track~CREATE INDEX docs_tr ON docs USING sift_col (id, g, n) WITH (write_buffer_limit = 4096, track_changes = 'ctid')~DROP INDEX IF EXISTS docs_tr"
	"tbl_tomb~$TBL@@INSERT INTO tbl SELECT i, i % 9, i % 100 FROM generate_series(1, $scenario_table_rows) i@@INSERT INTO tbl_h SELECT i, i % 9, i % 100 FROM generate_series(1, $scenario_table_rows) i~UPDATE tbl SET n = n + 1; UPDATE tbl_h SET n = n + 1"
	"reindex_scope_c~$SCOPE~REINDEX INDEX CONCURRENTLY docs_sc"
	"alter_refresh~$COL@@ALTER INDEX docs_col SET (cube_minmax = false)~SELECT * FROM sift.col_refresh('docs_col')"
	"alter_reloption~$COL~ALTER INDEX docs_col SET (write_buffer_limit = 8192)"
	"col_repair~CREATE INDEX docs_col ON docs USING sift_col (id, g, n)@@DELETE FROM docs WHERE id % 7 = 0@@VACUUM (INDEX_CLEANUP ON) docs@@SELECT sift._test_poke('docs_col', first_block, 32, 8, 1) FROM sift.col_extents('docs_col') WHERE what = 'liveness run'@@SELECT sift._test_poke('docs_col', first_block, 8178, 4, 2) FROM sift.col_extents('docs_col') WHERE what = 'liveness run'@@CHECKPOINT~SELECT count(*) FROM sift.col_repair('docs_col')"
	"tbl_copy~$TBL@@COPY (SELECT i, i % 9, i % 100 FROM generate_series(1, $scenario_table_rows) i) TO '$D/load.csv' CSV~COPY tbl FROM '$D/load.csv' CSV; COPY tbl_h FROM '$D/load.csv' CSV"
)
# Format 2 (the default of a release build; the testing build keeps format 1 unless asked): the manifest commits of a build, a rebuild, a VACUUM and the concurrent builds and rebuilds
F2="SET sift.test_create_format1 = off"
SCENARIOS+=(
	"f2_col_build~~$F2@@$COL"
	"f2_reindex~$F2@@$COL~$F2@@REINDEX INDEX docs_col"
	"f2_vacuum~$F2@@$COL@@DELETE FROM docs WHERE id % 3 = 0@@UPDATE docs SET n = n + 1 WHERE id % 7 = 0~$F2@@VACUUM docs"
	"f2_col_cic~~$F2@@CREATE INDEX CONCURRENTLY docs_col ON docs USING sift_col (id, g, n)"
	"f2_reindex_c~$F2@@$COL~$F2@@REINDEX INDEX CONCURRENTLY docs_col"
	"f2_scope_cic~$F2@@$GP~$F2@@CREATE INDEX CONCURRENTLY docs_sc ON docs USING sift_col (id, g, n) WITH (scope = 't: g -> gp(g, t)')"
)
# Format 2, the other durable steps (gates of core/f2/gate.h): the compaction of a VACUUM, the move of an old part to the object store, the summaries of a scope (build, refill) and the column deltas of a
# sift_table (a table of eight columns, of which an UPDATE changes one)
F2TIER="$F2@@ALTER TABLE docs ADD COLUMN ts timestamp, ADD COLUMN pad text@@UPDATE docs SET ts = timestamp '2020-01-01' + id * interval '1 hour', pad = md5(id::text)"
F2TIER+="@@COPY (SELECT 1) TO PROGRAM 'cat >/dev/null && rm -rf $D/tier && mkdir -p $D/tier'@@CREATE INDEX docs_col ON docs USING sift_col (id, g, n, ts, pad)"
F2TIER+="@@INSERT INTO docs SELECT i, i % 9, i % 100, 'alpha', localtimestamp - i * interval '1 minute', md5(i::text) FROM generate_series(6001, $((6000 + 2000 / scenario_scale))) i@@VACUUM docs"
F2TIER+="@@SELECT sift.set_tier_policy('docs_col', 'file://$D/tier', '30 days')"
TBL8="CREATE TABLE tbl (id int, g int, n int, a int, b int, c int, d int, e int) USING sift_table WITH (autovacuum_enabled = false); CREATE TABLE tbl_h (id int, g int, n int, a int, b int, c int, d int, e int)"
F2DELTA="$F2@@$TBL8@@INSERT INTO tbl SELECT i, i % 9, i % 100, i, i, i, i, i FROM generate_series(1, $scenario_table_rows) i@@INSERT INTO tbl_h SELECT * FROM tbl@@SELECT busy FROM sift.table_maintain('tbl')"
SCENARIOS+=(
	"f2_compact~$F2@@$COL@@DELETE FROM docs WHERE id % 3 = 0@@UPDATE docs SET n = n + 1 WHERE id % 7 = 0~$F2@@VACUUM docs"
	"f2_tier~$F2TIER~$F2@@VACUUM docs"
	"f2_scope_build~$F2@@$GP~$F2@@$SCOPEIX"
	# an overlay serves fewer than SIFT_SCOPE_DUE_PAIR_EDITS members, so the refill moves that many
	"f2_scope_refill~$F2@@$GP@@INSERT INTO gp SELECT 1000 + i, 1 FROM generate_series(0, 1023) i@@$SCOPEIX@@$(more 6001 8000)~$F2@@UPDATE gp SET t = t + 10 WHERE g >= 1000@@SELECT sift.col_maintain('docs_sc')"
	"f2_col_delta~$F2DELTA~$F2@@UPDATE tbl SET n = n + 1 WHERE id % 50 = 0; UPDATE tbl_h SET n = n + 1 WHERE id % 50 = 0"
)
# deletion records (core/f1/tomb/dv.h): a committed statement deletes a fifth of the rows of an index that tracks its changes, so that the log holds records; the VACUUM and the fold clear their rows and drop them, the merge carries them to marks
DVSET="ALTER TABLE docs ADD PRIMARY KEY (id); CREATE INDEX docs_col ON docs USING sift_col (id, g, n) WITH (write_buffer_limit = 4096, track_changes = 'id')"
SCENARIOS+=(
	"dv_vacuum~$DVSET; DELETE FROM docs WHERE id % 5 = 0~VACUUM docs"
	"dv_fold~$DVSET; DELETE FROM docs WHERE id % 5 = 0~SELECT sift._test_col_fold_marks('docs_col')"
	"dv_merge~$DVSET; $(more 6001 7000); SELECT sift.col_promote('docs_col'); $(more 7001 8000); SELECT sift.col_promote('docs_col'); DELETE FROM docs WHERE id % 5 = 0~SELECT sift.col_merge('docs_col', true)"
)
DATA_OPS=" tbl_tomb tbl_copy f2_col_delta "
DAMAGED=" col_repair "

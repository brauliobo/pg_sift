#!/usr/bin/env bash
# A parallel refresh of a two-hop list_lookup sift_preagg cut short in a participant, first by a terminated worker (the leader errors out)
# and then by a killed one (crash restart), leaves the index readable, sift.check-clean and answering like the plain aggregate, and the next
# refresh completes it.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 10
[[ -n ${SIFT_TESTING:-} ]] || { skip 10 "needs pg_sift_test"; finish; }
G=6300
NFACTS=$(knob NFACTS 60000 30000)

node_init lpa 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
restart_after_crash = on
max_worker_processes = 16
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
max_wal_size = '2GB'
maintenance_work_mem = '256MB'"
node_start lpa || bail "start failed"
D=$(dir lpa)
SIFT_TMP=$D leak_expect 1 'terminated by signal 9'

sql lpa "CREATE EXTENSION pg_sift_test CASCADE" "CREATE TABLE ent (id int PRIMARY KEY, grp text NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO ent SELECT i, 'g' || (i % 400) FROM generate_series(1, 4000) i" \
	"CREATE TABLE rul (id int PRIMARY KEY, grp text NOT NULL, tag text NOT NULL, code text NOT NULL, label text, band text)
		WITH (autovacuum_enabled = false)" \
	"INSERT INTO rul SELECT g * 1000 + t * 30 + c, 'g' || g, 't' || t, 'c' || c, 'la' || ((g + t) % 40), 'lb' || (c % 12)
		FROM generate_series(0, 399) g, generate_series(0, 15) t, generate_series(0, 23) c" \
	"CREATE INDEX rul_key ON rul (grp, tag, code)" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb NOT NULL)
		WITH (autovacuum_enabled = false, parallel_workers = 4)" \
	"INSERT INTO facts SELECT i, 1 + i % 4000, date '2020-01-01' + (i % 2000),
		jsonb_build_object('items', jsonb_build_array(
			jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 24), 'flag', 'x', 'val', i % 9),
			jsonb_build_object('tag', 't' || ((i + 3) % 16), 'code', 'c' || ((i + 7) % 24), 'flag', 'y', 'val', i % 5)))
		FROM generate_series(1, $NFACTS) i" \
	"VACUUM (FREEZE, ANALYZE) ent, rul, facts" \
	"CREATE INDEX ent_log ON ent USING sift_col (id) WITH (track_changes = 'id')" \
	"CREATE INDEX rul_log ON rul USING sift_col (id) WITH (track_changes = 'id')" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, doc)
		WITH (key_order = 'entity_id,event_date', time_slice = '3 months',
		      paths = 'doc.items[]{tag astext, code astext, flag astext, val float8}', preagg = 'off')" \
	"CREATE INDEX pa ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
		WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label, band', measures = 'avg(val), count(val), per_fact',
		      element_enum = flag, list_lookup = 'entity_id -> ent(id, grp) | rul(grp, tag=tag, code=code) -> (label, band) where band <> ''lb0''',
		      granularity = part, refresh = 'manual')" \
	"CREATE FUNCTION same() RETURNS boolean LANGUAGE plpgsql AS \$\$
	DECLARE a text; b text;
	BEGIN
		SET LOCAL max_parallel_workers_per_gather = 0;
		FOR i IN 0..1 LOOP
			PERFORM set_config('sift.enable_agg', CASE i WHEN 0 THEN 'on' ELSE 'off' END, true);
			SELECT md5(json_agg(t)::text) INTO b FROM (
				SELECT r.label, r.band, count(it.val) AS n, round(avg(it.val)::numeric, 6) AS avg_v
				FROM facts f JOIN ent e ON e.id = f.entity_id
				CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(tag text, code text, flag text, val float8)
				JOIN rul r ON r.grp = e.grp AND r.tag = it.tag AND r.code = it.code AND r.band <> 'lb0'
				GROUP BY r.label, r.band ORDER BY r.label, r.band) t;
			IF i = 0 THEN a := b; END IF;
		END LOOP;
		RETURN a IS NOT NULL AND a = b;
	END \$\$" >/dev/null || bail "setup failed"

dirty() {
	sql lpa "UPDATE rul SET label = 'e$1' WHERE id % 7 = $1" "UPDATE ent SET grp = 'g' || ((id + $1) % 400) WHERE id % 11 = $1" \
		"UPDATE facts SET doc = jsonb_set(doc, '{items,0,val}', '$1') WHERE id % 13 = $1" >/dev/null || bail "dirty $1 failed"
}

# cut_worker SIGNAL: run a parallel sift.maintain('pa'), hold its workers after a dirty range they built, and send SIGNAL to one (CUT: its pid)
cut_worker() {
	local lock=$((G + $(phase SIFT_TEST_PHASE_DERIVED_RANGE_DONE))) busy="application_name = 'lpa_m' AND backend_type = 'parallel worker' AND wait_event = 'advisory'"
	sess_open lpa gate
	sess_say gate "SELECT pg_advisory_lock($lock); \\echo @@held"
	wait_for "grep -q '@@held' '$D/gate.out'" 30 || bail "gate lock failed"
	sess_open lpa m
	sess_say m "SET application_name = 'lpa_m'; SET sift.test_phase_gate = $G;" "SELECT status FROM sift.maintain('pa');" "SELECT 'maintain_done';"
	wait_for "[[ \$(sql lpa \"SELECT count(*) FROM pg_stat_activity WHERE $busy\") -ge 1 ]]" 60 || bail "no worker of the refresh built a range"
	CUT=$(sql lpa "SELECT pid FROM pg_stat_activity WHERE $busy LIMIT 1")
	kill "-$1" "$CUT"
	wait_for "grep -qE 'maintain_done|connection' '$D/m.out'" 60 || bail "the refresh did not stop"
	sess_close m
	sess_close gate
	wait_for "sql lpa 'SELECT 1' >/dev/null 2>&1" 60 || bail "the server did not come back"
}

# settle: sift.maintain('pa') until a step reports done
settle() { local i; for i in $(seq 20); do [[ $(sql lpa "SELECT status FROM sift.maintain('pa')") == done ]] && return; done; return 1; }

healthy() {
	out=$(sql lpa "SET client_min_messages = warning" "SELECT coalesce(string_agg(problem || ': ' || detail, '; '), 'clean') FROM sift.check('pa')" "SELECT same()" 2>&1)
	[[ $out == $'clean\nt' ]]
}

settle || bail "first refresh failed"
check "the built index answers like the plain aggregate and is sift.check-clean" healthy

dirty 1
cut_worker TERM
msg=$(grep -m1 'ERROR' "$D/m.out" || true)
check "the refresh stopped on its terminated worker $CUT ($msg)" test -n "$msg"
check "after the stopped refresh the index answers like the plain aggregate and is sift.check-clean" healthy
check "the next refresh completes" settle
check "after it the index answers like the plain aggregate and is sift.check-clean" healthy

dirty 2
cut_worker KILL
check "the server restarted after the killed worker $CUT" grep -q 'terminated by signal 9' <(node_log lpa)
check "after crash recovery the index answers like the plain aggregate and is sift.check-clean" healthy
check "the next refresh completes" settle
check "after it the index answers like the plain aggregate and is sift.check-clean" healthy
quar=$(grep -cE 'quarantin|TRAP:|PANIC:' <(node_log lpa) || true)
check "server log has no quarantine or assertion ($quar)" test "$quar" -eq 0

finish

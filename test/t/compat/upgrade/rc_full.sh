#!/usr/bin/env bash
# The full road from the release candidate of 6.0 to 6.0 on one cluster. The SQL of 6.0rc is the install script of 6.0 with the shapes the candidate shipped (sift_internal.maint_queue
# and sift.activity without last_skip and last_sqlstate, sift.index_size_breakdown(regclass) without exact), installed over this tree's library from a directory of the test
# (extension_control_path); the update script from 6.0rc is the update script of 6.0 (every part of sql/6.0, which must hold over a catalog that has them already).
#   rolling binary: every function of sift and sift_internal that takes no argument or a relation is called over the 6.0rc SQL (some run, none fails but on a relation of a kind
#                   it does not describe, no crash), a queued job is
#                   read through the 11 columns of the candidate's maint_queue and sift.activity, and the indexes answer as the heap;
#   preflight:      a view of a user on sift.activity() and on sift.index_size_breakdown(regclass) is a blocker of sift.upgrade_check() and of pg_sift_upgrade_check.sql, and the update
#                   stops on it with nothing changed; with the views gone it runs;
#   after:          the members of the extension and the overloads of sift and sift_internal are those of a fresh 6.0 install (no duplicate pg_proc), every function is called again,
#                   the queued job is read through the fresh install's columns, the answers are the same; pg_dump, pg_restore into a new database, the same answers, DROP EXTENSION leaves nothing.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
((PG_MAJOR >= 18)) || { echo "1..0 # SKIP PostgreSQL $PG_MAJOR has no extension_control_path: the 6.0rc scripts cannot sit beside the install of the tree"; exit 0; }
ROWS=$(knob SIFT_RC_ROWS 6000 2000)

plan 29
node_init rc 43 "autovacuum = off
sift.async_maintenance = on
sift.test_create_format1 = off"
EXT=$(dir rc)/ext$(pg_config --sharedir)
mkdir -p "$EXT/extension"
cp "$SHAREDIR"/extension/pg_sift* "$EXT/extension/"
node_conf rc "extension_control_path = '$EXT:\$system'"
node_start rc || bail "start failed"

INSTALL=$EXT/extension/pg_sift--6.0.sql
RC_WORKER_CHECK=$(cat <<'SQL'
		   format('sift.async_maintenance is on but no maintenance worker can start (sift.max_maint_workers = %s, max_worker_processes = %s)',
				  current_setting('sift.max_maint_workers'), current_setting('max_worker_processes')),
		   'ALTER SYSTEM SET sift.max_maint_workers = 2; SELECT pg_reload_conf();'
		FROM sift_internal.maint_pacer() p CROSS JOIN cfg c
		WHERE rel IS NULL AND NOT c.async_off AND p.workers_max = 0
SQL
)
{
	awk -v check="$RC_WORKER_CHECK" '
		/^CREATE OR REPLACE FUNCTION sift_internal[.]maint_worker_blocker[(][)]/ { getline; next }
		/sift_internal[.]maint_blocker[(][)] AS maint_blocker,/ { next }
		/SELECT s[.]relation, .warn., .derived_building_starved.,/, /UNION ALL/ { next }
		/SELECT NULL::regclass, .warn., .maint_workers_starved.,/ { print; print check; skip = 1; next }
		/UNION ALL/ { skip = 0 }
		!skip
	' "$INSTALL"
	echo 'DROP FUNCTION sift.activity();'
	echo 'DROP FUNCTION sift.activity(boolean);'
	echo 'DROP FUNCTION sift_internal.maint_queue_progress();'
	echo 'DROP FUNCTION sift_internal.maint_blocker();'
	echo 'DROP FUNCTION sift_internal.maint_queue();'
	echo "CREATE FUNCTION sift_internal.maint_queue() RETURNS TABLE (pid int4, relation oid, part_id int8, job text, phase text, priority int4, done int8, total int8,
	bytes_written int8, started_at timestamptz, queued bool) AS 'MODULE_PATHNAME', 'sift_maint_queue' LANGUAGE C STABLE;"
	cat <<'SQL'
CREATE OR REPLACE FUNCTION sift.activity()
RETURNS TABLE (kind text, pid int4, relation regclass, part_id int8, job text, phase text, priority int4, done int8, total int8, progress_pct numeric(5,2),
			   bytes_written int8, elapsed_ms int8, throughput_mb_s numeric(8,2), eta_s numeric(10,1), started_at timestamptz, wait_event text,
			   workers_active int4, workers_max int4, pacer_mode text, pacer_delay_ms int4, oltp_active_backends int4,
			   shm_used_bytes int8, shm_limit_bytes int8, shm_util_pct numeric(5,2), shm_refusals int8)
	LANGUAGE sql STABLE SECURITY INVOKER SET search_path = pg_catalog, sift, pg_temp AS $fn$
	WITH pc AS (
		SELECT * FROM sift_internal.maint_pacer()
	), shm AS (
		SELECT coalesce(sum(p.used_bytes), 0)::int8 AS used, coalesce((SELECT setting::int8 * 1024 FROM pg_settings WHERE name = 'sift.shared_cache_kb'), 0)::int8 AS lim,
			   coalesce(sum(p.refusals), 0)::int8 AS refusals
		FROM sift.shared_memory_pools() p
	), q AS (
		SELECT j.*, extract(epoch FROM now() - j.started_at) AS elapsed_s, a.wait_event
		FROM sift_internal.maint_queue() j
		LEFT JOIN pg_index i ON i.indexrelid = j.relation
		LEFT JOIN pg_stat_activity a ON a.pid = j.pid
		WHERE sift._may_inspect(coalesce(i.indrelid, j.relation)::regclass)
	)
	SELECT CASE WHEN q.queued THEN 'queued' ELSE 'worker' END, q.pid, q.relation::regclass, q.part_id, q.job, q.phase, q.priority, q.done, q.total,
		   round(100.0 * q.done / NULLIF(q.total, 0), 2),
		   q.bytes_written, CASE WHEN NOT q.queued THEN (q.elapsed_s * 1000)::int8 END,
		   CASE WHEN NOT q.queued THEN round(q.bytes_written / 1048576.0 / NULLIF(q.elapsed_s, 0), 2) END,
		   CASE WHEN NOT q.queued AND q.done > 0 THEN round((q.elapsed_s * (q.total - q.done) / q.done)::numeric, 1) END,
		   q.started_at, q.wait_event,
		   pc.workers_active, pc.workers_max, pc.pacer_mode, pc.pacer_delay_ms, pc.oltp_active_backends,
		   shm.used, shm.lim, round(100.0 * shm.used / NULLIF(shm.lim, 0), 2), shm.refusals
	FROM q CROSS JOIN pc CROSS JOIN shm
	UNION ALL
	SELECT 'summary', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
		   pc.workers_active, pc.workers_max, pc.pacer_mode, pc.pacer_delay_ms, pc.oltp_active_backends,
		   shm.used, shm.lim, round(100.0 * shm.used / NULLIF(shm.lim, 0), 2), shm.refusals
	FROM pc CROSS JOIN shm
$fn$;
SQL
	echo 'DROP FUNCTION sift.index_size_breakdown(regclass, bool);'
	echo "CREATE FUNCTION sift.index_size_breakdown(idx regclass) RETURNS TABLE (category text, bytes bigint, pct_of_total numeric, bytes_per_row numeric)
	AS 'MODULE_PATHNAME', 'sift_index_size_breakdown' LANGUAGE C STRICT STABLE;"
} >"$EXT/extension/pg_sift--6.0rc.sql"
cp "$EXT/extension/pg_sift--5.1--6.0.sql" "$EXT/extension/pg_sift--6.0rc--6.0.sql" || bail "no update script to 6.0"

q() { local d=$1; shift; PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(dir rc)/sock" -p "$(port rc)" -U postgres -d "$d" "${@/#/--command=}"; }
VER="SELECT extversion FROM pg_extension WHERE extname = 'pg_sift'"
COLS="SELECT cardinality(proallargtypes) FROM pg_proc WHERE oid = to_regprocedure('sift_internal.maint_queue()')"
HELPER="SELECT to_regprocedure('sift_internal.maint_worker_blocker()') IS NOT NULL"
BLOCKER="SELECT sift_internal.maint_worker_blocker() = 'sift.async_maintenance is off'"
blocked() { q "$1" "SET sift.async_maintenance = off" "$BLOCKER"; }
MEMBERS="SELECT pg_describe_object(classid, objid, objsubid) || ' ' || coalesce((SELECT pg_get_functiondef(p.oid) FROM pg_proc p WHERE p.oid = objid AND classid = 'pg_proc'::regclass AND p.prokind <> 'a'), '')
	FROM pg_depend WHERE refclassid = 'pg_extension'::regclass AND deptype = 'e' AND refobjid = (SELECT oid FROM pg_extension WHERE extname = 'pg_sift') ORDER BY 1"
OVERLOADS="SELECT sig FROM (
	SELECT oid::regprocedure::text sig, count(*) OVER (PARTITION BY pronamespace, proname) n
	FROM pg_proc WHERE pronamespace IN ('sift'::regnamespace, 'sift_internal'::regnamespace)
	) p WHERE n > 1 ORDER BY sig"
ANSWERS="SELECT md5(string_agg(x, '|' ORDER BY x)) FROM (
	SELECT 'ev ' || grp || ':' || count(*) || ':' || sum(v) x FROM ev GROUP BY grp
	UNION ALL SELECT 'evw ' || count(*) || ':' || sum(v) FROM ev WHERE id BETWEEN 100 AND 900
	UNION ALL SELECT 'st ' || g || ':' || count(*) || ':' || sum(v) FROM st GROUP BY g
	UNION ALL SELECT 'stk ' || string_agg(k::text, ',' ORDER BY k, id) FROM (SELECT k, id FROM st ORDER BY k, id LIMIT 20) t
	UNION ALL SELECT 'doc ' || string_agg(id::text, ',' ORDER BY id) FROM docs WHERE body @@> 'fox') t"
# call_all: every function of sift and sift_internal that takes no argument or a relation, over each relation of the fixture; a failure is its SQLSTATE
CALL_ALL="CREATE FUNCTION pg_temp.call_all(rels regclass[]) RETURNS TABLE (fn text, arg text, outcome text) LANGUAGE plpgsql AS \$\$
DECLARE p record; a text;
BEGIN
	FOR p IN SELECT pp.oid::regprocedure::text AS sig, n.nspname, pp.proname, pp.pronargs - pp.pronargdefaults AS req FROM pg_proc pp JOIN pg_namespace n ON n.oid = pp.pronamespace
			 JOIN pg_depend d ON d.classid = 'pg_proc'::regclass AND d.objid = pp.oid AND d.deptype = 'e' AND d.refclassid = 'pg_extension'::regclass
			 JOIN pg_extension e ON e.oid = d.refobjid AND e.extname = 'pg_sift'
			 WHERE n.nspname IN ('sift', 'sift_internal') AND pp.prokind = 'f' AND pp.prorettype NOT IN ('trigger'::regtype, 'event_trigger'::regtype, 'internal'::regtype)
			   AND (pp.pronargs = pp.pronargdefaults OR (pp.pronargs - pp.pronargdefaults = 1 AND pp.proargtypes[0] = 'regclass'::regtype))
			   AND pp.proname !~ '(drop|reset|cleanup|clear|unfollow|expire|upgrade_table|repair)' ORDER BY 1
	LOOP
		FOREACH a IN ARRAY CASE WHEN p.req = 0 THEN ARRAY[''] ELSE (SELECT array_agg(quote_literal(r::text) || '::regclass') FROM unnest(rels) r) END LOOP
			fn := p.sig; arg := a;
			BEGIN
				EXECUTE format('SELECT count(*) FROM %I.%I(%s) x', p.nspname, p.proname, a);
				outcome := 'ok';
			EXCEPTION WHEN OTHERS THEN outcome := SQLSTATE;
			END;
			RETURN NEXT;
		END LOOP;
	END LOOP;
END \$\$"
# the refusals of a relation a function does not describe: of another kind (42809), an index without a scope (55000), a table without a primary key (42704), a function of
# Format 1 on the Format 2.0 fixture (0A000, 55000); any other failure is a fault
REFUSALS="('sift.col_scope_verify', '55000'), ('sift.table_find_stale_versions', '42704'), ('sift.table_layouts', '0A000'),
	('sift_internal.f1_table_segments', '0A000'), ('sift_internal.f1_col_stamps', '55000')"
SWEEP="SELECT count(*) FILTER (WHERE outcome = 'ok') || ' ok, unexpected: ' || coalesce(string_agg(fn || '(' || arg || ') ' || outcome, '; ')
	FILTER (WHERE outcome NOT IN ('ok', '42809') AND (split_part(fn, '(', 1), outcome) NOT IN (VALUES $REFUSALS)), 'none') FROM pg_temp.call_all('{ev,ev_col,st,docs_idx}')"
sweep() { q "$1" "$CALL_ALL" "$SWEEP" 2>&1; }
swept() { [[ $1 =~ ^[1-9][0-9]*\ ok,\ unexpected:\ none$ ]]; }
# answers DB SET...: the digest of ANSWERS under the settings, nothing when the query fails or answers no rows
answers() { local a; a=$(q "$@" "$ANSWERS") && [[ $a =~ ^[0-9a-f]{32}$ ]] && echo "$a"; }
# queued SELECT...: the reads, in one session that holds every maintenance worker slot while a compaction of ev_col is queued, so the job stays in the queue; a worker woken
# earlier (the sweep writes to st, whose sift_proj index is asked for a refresh) would claim it, so the reads wait until it retired
no_worker() { [[ $(q rc "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'sift maintenance'") == 0 ]]; }
queued() {
	q rc "BEGIN" "CREATE EXTENSION pg_sift_test" "DO \$\$
		DECLARE slots int := (SELECT workers_max FROM sift_internal.maint_pacer());
		BEGIN
			IF slots = 0 OR sift._test_maint_workers_hold(256) <> slots THEN
				RAISE EXCEPTION 'could not hold every maintenance worker slot';
			END IF;
		END \$\$" "SELECT sift._test_maint_enqueue('ev_col', 3)" "$@" "SELECT sift._test_maint_workers_hold(0)" "ROLLBACK" |
		sed -n "1,$(($# + 1))p" | paste -sd'|' -
}

q postgres "CREATE DATABASE rc" "CREATE DATABASE fresh" "CREATE DATABASE prior" >/dev/null || bail "databases failed"
q fresh "CREATE EXTENSION pg_sift" >/dev/null || bail "fresh install failed"
q prior "CREATE EXTENSION pg_sift VERSION '5.1'" >/dev/null || bail "5.1 install failed"
check "5.1 has no maintenance worker blocker helper" test "$(q prior "$HELPER")" == f
q prior "CREATE TABLE docs (body text)" "INSERT INTO docs VALUES ('quick brown fox')" \
	"CREATE INDEX docs_idx ON docs USING sift (body)" \
	"CREATE VIEW user_check AS SELECT * FROM sift.check('docs_idx')" \
	"CREATE VIEW user_verify AS SELECT 1 AS ok FROM sift.verify('docs_idx')" || bail "5.1 views failed"
out=$(q prior "ALTER EXTENSION pg_sift UPDATE TO '6.0'" 2>&1)
check "the installed update script upgrades 5.1 to 6.0" test "$out|$(q prior "$VER")" == "|6.0"
check "views calling the original check and verify signatures still run" test \
	"$(q prior "SELECT count(*) FROM user_check" "SELECT ok FROM user_verify")" == $'0\n1'
check "the helper reports disabled maintenance after the 5.1 upgrade" test "$(blocked prior)" == t
out=$(q rc "CREATE EXTENSION pg_sift VERSION '6.0rc'" 2>&1)
check "6.0rc installs over this tree's library" test "$out|$(q rc "$VER")" == "|6.0rc"
check "6.0rc has no maintenance worker blocker helper" test "$(q rc "$HELPER")" == f
check "... with the 11 columns of its maint_queue, the 25 of sift.activity and the one argument of index_size_breakdown" \
	test "$(q rc "$COLS" "SELECT cardinality(proallargtypes) FROM pg_proc WHERE oid = 'sift.activity()'::regprocedure" \
		"SELECT string_agg(oid::regprocedure::text, ',') FROM pg_proc WHERE proname = 'index_size_breakdown'" | tr '\n' ' ')" == "11 25 sift.index_size_breakdown(regclass) "

q rc "CREATE TABLE ev (id int, grp int, v int) WITH (autovacuum_enabled = false)" "INSERT INTO ev SELECT i, i % 7, i % 100 FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX ev_col ON ev USING sift_col (id, grp, v)" \
	"CREATE TABLE st (id int, g int, k int, v int) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO st SELECT i, i % 13, (i * 7919) % 1009, i % 50 FROM generate_series(1, $ROWS) i" "VACUUM st" \
	"CREATE INDEX st_by_k ON st USING sift_proj (k, id) INCLUDE (v)" \
	"CREATE TABLE docs (id int PRIMARY KEY, body text)" \
	"INSERT INTO docs SELECT i, (ARRAY['quick brown fox', 'lazy dog', 'fox and dog', 'brown cow'])[1 + i % 4] FROM generate_series(1, 400) i" \
	"CREATE INDEX docs_idx ON docs USING sift (body)" "VACUUM ANALYZE ev, docs" >/dev/null || bail "fixtures failed"
HEAP_READ=("SET sift.enable_agg = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off")
heap=$(answers rc "${HEAP_READ[@]}") || bail "the heap answers failed"
check "rolling binary: the indexes answer over the 6.0rc SQL as the heap" test "$(answers rc "SET sift.agg_force = on")" == "$heap"

out=$(sweep rc)
check "rolling binary: every function of the 6.0rc SQL that takes no argument or a relation runs, none with an unexpected error ($out)" swept "$out"

wait_for no_worker 30 || bail "a maintenance worker stayed running"
out=$(queued "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'ev_col'::regclass AND queued" \
	"SELECT count(*) FROM sift.activity() WHERE kind = 'queued' AND relation = 'ev_col'::regclass") || bail "queued reads failed over 6.0rc"
check "a queued job is read through the 11 columns of the candidate's maint_queue and its sift.activity" test "$out" == "queued|1|1"
check "the one-argument index_size_breakdown of the candidate answers on this library" test "$(q rc "SELECT sum(bytes) = pg_relation_size('ev_col') FROM sift.index_size_breakdown('ev_col')")" == t

q rc "CREATE VIEW user_activity AS SELECT kind, relation FROM sift.activity()" "CREATE VIEW user_breakdown AS SELECT category, bytes FROM sift.index_size_breakdown('ev_col')" >/dev/null || bail "views failed"
out=$(q rc "SELECT object || ' ' || status FROM sift.upgrade_check() WHERE kind = 'dependency' ORDER BY 1")
check "sift.upgrade_check() names both views of the user as blockers" test "$out" == $'public.user_activity blocker\npublic.user_breakdown blocker'
out=$(PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(dir rc)/sock" -p "$(port rc)" -U postgres -d rc -f "$EXT/extension/pg_sift_upgrade_check.sql" 2>&1); rc=$?
check "pg_sift_upgrade_check.sql runs over 6.0rc and names them" test "$rc|$(grep -c '^blocker|public[.]user_\(activity\|breakdown\)|dependency|' <<<"$out")" == "0|2"
out=$(q rc "ALTER EXTENSION pg_sift UPDATE TO '6.0'" 2>&1)
check "the update stops on the views of the user and leaves 6.0rc" test "$(grep -c 'other objects depend on it' <<<"$out")|$(q rc "$VER")|$(q rc "$COLS")" == "1|6.0rc|11"
q rc "DROP VIEW user_activity, user_breakdown" >/dev/null || bail "drop views failed"
check "sift.upgrade_check() has no blocker left" test "$(q rc "SELECT count(*) FROM sift.upgrade_check() WHERE status = 'blocker' AND kind = 'dependency'")" == 0

out=$(q rc "ALTER EXTENSION pg_sift UPDATE TO '6.0'" 2>&1)
check "ALTER EXTENSION pg_sift UPDATE TO '6.0' runs over 6.0rc" test "$out|$(q rc "$VER")" == "|6.0"
check "the update installs the maintenance worker blocker helper" test "$(q rc "$HELPER")" == t
check "the helper reports disabled maintenance after the 6.0rc upgrade" test "$(blocked rc)" == t
D=$(dir rc)
fresh=$(q fresh "$OVERLOADS") || bail "the overloads of the fresh install failed"
check "the overload signatures are exactly those of a fresh install" test "$(q rc "$OVERLOADS")" == "$fresh"
q fresh "$MEMBERS" >"$D/members.fresh" && q rc "$MEMBERS" >"$D/members.rc" || bail "the members failed"
out=$(diff "$D/members.fresh" "$D/members.rc" | head -n 40)
check "the members of the extension and their definitions are those of a fresh 6.0 install" test -s "$D/members.fresh" -a -z "$out"
wait_for no_worker 30 || bail "a maintenance worker stayed running"
out="$(q rc "$COLS")|$(queued "SELECT count(*) FROM sift_internal.maint_queue() WHERE relation = 'ev_col'::regclass AND queued AND last_sqlstate IS NULL" \
	"SELECT count(*) FROM sift.activity() WHERE kind = 'queued' AND relation = 'ev_col'::regclass" \
	"SELECT count(*) FROM sift.activity(true) WHERE kind = 'queued' AND relation = 'ev_col'::regclass AND last_sqlstate IS NULL")" || bail "queued reads failed over 6.0"
check "maint_queue matches a fresh install's columns and reads the job queued over 6.0rc, as sift.activity does" test "$out" == "$(q fresh "$COLS")|coalesced|1|1|1"
check "index_size_breakdown has its one overload, with exact" \
	test "$(q rc "SELECT string_agg(oid::regprocedure::text, ',') FROM pg_proc WHERE proname = 'index_size_breakdown'")" == "sift.index_size_breakdown(regclass,boolean)"
out=$(sweep rc)
check "every function runs after the update, none with an unexpected error ($out)" swept "$out"
check "the answers after the update are those of the heap" test "$(answers rc "SET sift.agg_force = on")" == "$heap"
q rc "INSERT INTO ev SELECT i, i % 7, i % 100 FROM generate_series($ROWS + 1, $ROWS + 500) i" "DELETE FROM st WHERE id % 9 = 0" "VACUUM ev, st" >/dev/null || bail "writes failed"
heap=$(answers rc "${HEAP_READ[@]}") || bail "the heap answers after the writes failed"
check "writes and VACUUM after the update: the answers are those of the heap" test "$(answers rc "SET sift.agg_force = on")" == "$heap"

pg_dump -h "$D/sock" -p "$(port rc)" -U postgres -Fc -f "$D/rc.dump" rc 2>"$D/dump.log"; rc=$?
check "pg_dump of the updated database" test "$rc" == 0 -a -s "$D/rc.dump" -a ! -s "$D/dump.log"
q postgres "CREATE DATABASE restored" >/dev/null || bail "CREATE DATABASE restored failed"
out=$(pg_restore -h "$D/sock" -p "$(port rc)" -U postgres -d restored --exit-on-error "$D/rc.dump" 2>&1); rc=$?
check "pg_restore into a new database" test "$rc|$out" == "0|"
check "the restored database is at 6.0 and answers as the heap" test "$(q restored "$VER")|$(answers restored "SET sift.agg_force = on")" == "6.0|$heap"
out="$(q restored "DROP TABLE ev, st, docs" "DROP EXTENSION pg_sift" 2>&1)|$(q restored "SELECT count(*) FROM pg_namespace WHERE nspname = 'sift_internal'" \
	"SELECT (SELECT count(*) FROM pg_proc WHERE pronamespace = 'sift'::regnamespace OR prosrc LIKE 'sift%') + (SELECT count(*) FROM pg_class WHERE relnamespace = 'sift'::regnamespace)
		+ (SELECT count(*) FROM pg_type WHERE typnamespace = 'sift'::regnamespace)" | tr '\n' ' ')"
check "DROP EXTENSION pg_sift leaves no sift_internal and nothing in the schema sift (CREATE EXTENSION made it for the control file: no member)" test "$out" == "|0 0 "
finish

#!/usr/bin/env bash
# pg_upgrade of a cluster with sift, sift_col and sift_table objects, some of them in a tablespace: pg_upgrade --check, the upgrade, the answers,
# sift.verify, sift.col_verify, the preflight of scripts/compat/upgrade.sh, and writes, VACUUM and merges afterwards. From the previous major to this
# one when its binaries are installed (SIFT_PG_OLD_BIN, or the PGDG directory of the major before this one: PostgreSQL 17 to 18), with pg_sift built
# for that major from a copy of this tree; otherwise to the same major in another data directory.
#
# pg_upgrade loads '$libdir/pg_sift' in both clusters, which the staged install (scripts/pgtest.sh) is not in: each side runs from a copy of its
# binaries at the same absolute path under the test directory (a server finds its library and share directories relative to its binaries), with the
# files of the system linked in and pg_sift of the staged install, or of the build for the other major, next to them. The clusters have data
# checksums, which PostgreSQL 18 enables by default and pg_upgrade needs on both sides.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

REPO=${SIFT_REPO:?}
. "${SIFT_REPO:?}/test/t/lib/upgrade.bash"
. "${SIFT_REPO:?}/test/t/lib/twohop.bash"
. "${SIFT_REPO:?}/test/t/lib/names.bash"

NEWCFG=$(command -v pg_config)
OLDBIN=${SIFT_PG_OLD_BIN:-}
if [[ -z $OLDBIN ]]; then
	for c in "/usr/lib/postgresql/$((PG_MAJOR - 1))/bin" "/usr/pgsql-$((PG_MAJOR - 1))/bin"; do
		[[ -x $c/pg_config ]] && { OLDBIN=$c; break; }
	done
fi
# SIFT_PG_OLD_REF: the old cluster runs a released library (a tag or a release branch, built for the old major from its archive) and the objects it wrote with
# the options it has; after pg_upgrade the extension is updated to this tree's version as a user does. Unset: this tree on both sides.
OLD_REF=${SIFT_PG_OLD_REF:-}
if [[ -n $OLD_REF ]]; then
	git -C "$REPO" rev-parse --verify -q "$OLD_REF^{commit}" >/dev/null || { echo "1..0 # SKIP $OLD_REF is not in this repository"; exit 0; }
	[[ $(uname -m) == x86_64 || $(printf '%s\n' "${OLD_REF#v}" 3.2.0 | sort -V | head -1) == 3.2.0 ]] || { echo "1..0 # SKIP $OLD_REF builds on x86-64 only"; exit 0; }
fi
OLDCFG=${OLDBIN:+$OLDBIN/pg_config}
OLDCFG=${OLDCFG:-$NEWCFG}
OLD_MAJOR=$("$OLDCFG" --version | sed -n 's/^PostgreSQL \([0-9][0-9]*\).*/\1/p')
# a server image can carry a major pg_sift does not support (the Makefile's PG_MIN_MAJOR): the upgrade then runs within the major
if ((OLD_MAJOR < $(sed -n 's/^PG_MIN_MAJOR *= *\([0-9]*\).*/\1/p' "$REPO/Makefile" | head -n 1))); then OLDCFG=$NEWCFG; OLD_MAJOR=$PG_MAJOR; fi

rows=$(knob SIFT_PG_UPGRADE_ROWS 5000 2000)
docs_rows=$((rows * 4 / 5))
track_rows=$((rows * 3 / 5))
granule_rows=$(knob SIFT_PG_UPGRADE_GRANULE_ROWS 0 512)
fixture_limits=
if [[ -z $OLD_REF && -n ${SIFT_TESTING:-} ]] && ((granule_rows)); then
	fixture_limits="SET sift.test_limits = 'f2_granule_rows=$granule_rows';"
fi
TS=$TAPDIR/tablespace
OV=$TAPDIR/overlay
trap 'pg_ctl -D "$(dir old)/data" -m immediate stop >/dev/null 2>&1; cleanup; ((NFAIL)) || rm -rf "$(dir old)" "$OV" "$TS" "$TAPDIR/old-src"' EXIT
rm -rf "$TS" "$OV"
mkdir -p "$TS" "$OV"
diag "pg_upgrade from PostgreSQL $OLD_MAJOR to $PG_MAJOR"

# the servers: this major from the staged install, the old one from the same or a build of this tree for its major
overlay "$NEWCFG" "$OV/new" "$ROOT"
if ((OLD_MAJOR == PG_MAJOR)) && [[ -z $OLD_REF ]]; then
	overlay "$OLDCFG" "$OV/old" "$ROOT"
else
	build_old "$OLDCFG" "$OV/oldroot" || { (($? == 77)) && exit 0; tail -n 20 "$TAPDIR/old-build.log"; bail "pg_sift does not build for PostgreSQL $OLD_MAJOR"; }
	overlay "$OLDCFG" "$OV/old" "$OV/oldroot"
fi
plan $((40 + (${#OLD_REF} ? 3 : 0)))
OLDB=$OV/old$("$OLDCFG" --bindir)
NEWB=$OV/new$("$NEWCFG" --bindir)
PATH=$NEWB:$PATH

initdb_node old 30 "$OLDB"
initdb_node new 31 "$NEWB"
NODES+=(new)
node_conf new "$("$REPO/scripts/pgtest.sh" conf)"
[[ -n $OLD_REF ]] || node_conf old "$("$REPO/scripts/pgtest.sh" conf | grep -E '^(pg_)?sift\.')"   # the settings of the test build only: the old major has not every setting of this one (extension_control_path)
LD_PRELOAD=${SIFT_PRELOAD:-} "$OLDB/pg_ctl" -D "$(dir old)/data" -l "$(dir old)/postgres.log" -w -t 120 start >/dev/null 2>&1 || { start_failed old; bail "the old cluster does not start"; }

# a tablespace needs two catalog versions (pg_upgrade refuses the same one)
TSDDL=; TSC=
if ((OLD_MAJOR != PG_MAJOR)); then TSDDL="CREATE TABLESPACE ts1 LOCATION '$TS';"; TSC="TABLESPACE ts1"; fi

# the options of this tree's column index; a released library has none of them (cube_minmax and key_columns are 3.3's, hll_columns 3.4's)
FACTS_OPTS="WITH (cube_minmax = true, key_columns = 'g', hll_columns = 'id')"
[[ -z $OLD_REF ]] || FACTS_OPTS=
# 4.3 still honors the three options that 5.0 removed and keeps accepting: an index that holds them must come through pg_upgrade
[[ ! ${OLD_REF#v} =~ ^4\.3\. ]] || FACTS_OPTS="WITH (key_cut_rows = 500, point_columns = 'id', order_columns = 'ts')"
# the wide leaves (an enum, an interval, a uuid) are 3.2's: the index of the older releases covers the numbers
FACTS_COLS='id, g, n, t, w, u, ts'
[[ ! ${OLD_REF#v} =~ ^3\.[01]\. ]] || FACTS_COLS='id, g, n'
# an index of a release before 4.0 has no track_changes option and no triggers; this tree's builds the default (a primary key, the triggers of its format)
TRKOPT=
# a connected pair of column indexes (the option connect is 4.3's): the child index depends on the parent index, which keeps a journal of the keys that changed
CONNSQL=
[[ -n $OLD_REF ]] || CONNSQL="CREATE TABLE cdim (id int PRIMARY KEY, cat int NOT NULL, label text) WITH (autovacuum_enabled = false);
INSERT INTO cdim SELECT g, g % 10, 'l' || g FROM generate_series(1, 500) g;
CREATE TABLE cdim2 (id int PRIMARY KEY, zone text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO cdim2 SELECT g, 'r' || g % 5 FROM generate_series(1, 50) g;
CREATE TABLE cfact (id int PRIMARY KEY, dim_id int NOT NULL, dim2_id int NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO cfact SELECT g, 1 + g % 500, 1 + g % 50, g FROM generate_series(1, 2000) g;
CREATE INDEX cdim_c ON cdim USING sift_col (id, cat, label);
CREATE INDEX cdim2_c ON cdim2 USING sift_col (id, zone);
CREATE INDEX cfact_c ON cfact USING sift_col (id, dim_id, dim2_id, v)
  WITH (connect = 'dim_id -> cdim(id); dim2_id -> cdim2(id)');
UPDATE cdim SET cat = cat + 1 WHERE id % 50 = 0;"
# named projections (5.0's): two definitions, one index that serves both; the indexes are created by pg_upgrade before the data of sift.projections is there
PROJSQL=
[[ -n $OLD_REF ]] || PROJSQL="CREATE TABLE pev (id int PRIMARY KEY, a int, k int, q int, s text) WITH (autovacuum_enabled = false);
INSERT INTO pev SELECT g, g % 40, g % 5, g % 97, (ARRAY['new', 'open', 'held'])[1 + g % 3] FROM generate_series(1, 3000) g;
SELECT sift.projection_create('pwide', 'pev', ARRAY['a', 'k', '(q / 10)', 's'], rollups => 'a, k');
SELECT sift.projection_create('pnarrow', 'pev', ARRAY['a', 'k']);
SELECT sift.projection_index('pev_wide', ARRAY['pwide'], '{\"track_changes\": \"off\"}');
SELECT sift.projection_index('pev_again', ARRAY['pnarrow'], '{\"track_changes\": \"off\"}');"
# tables and columns renamed after the indexes were built (lib/names.bash; 5.0's): their files come through pg_upgrade with the leaves named as they were written
NAMESSQL=
[[ -n $OLD_REF ]] || NAMESSQL=$NAMES_SETUP
# a scope with a text key (5.0's): the relation that holds the codes of its keys, with its own access method, and the index that depends on it
VSSQL=
[[ -n $OLD_REF ]] || VSSQL="CREATE TABLE vs_pairs (dim int NOT NULL, tenant text NOT NULL, PRIMARY KEY (dim, tenant)) WITH (autovacuum_enabled = false);
INSERT INTO vs_pairs SELECT g, 'tenant-' || (g % 9) FROM generate_series(1, 300) g;
CREATE INDEX vs_pairs_j ON vs_pairs USING sift_col (dim, tenant) WITH (track_changes = 'ctid');
CREATE TABLE vs (id int PRIMARY KEY, dim int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO vs SELECT g, 1 + g % 320, g % 100 FROM generate_series(1, 6000) g;
ANALYZE vs;
CREATE INDEX vs_a ON vs USING sift_col (id, dim, amount) WITH (scope = 'tenant: dim -> vs_pairs(dim, tenant)');
CREATE FUNCTION vsq() RETURNS text LANGUAGE sql RETURN (SELECT count(*) || ':' || sum(amount) FROM vs WHERE dim IN (SELECT dim FROM vs_pairs WHERE tenant = 'tenant-3'));
CREATE FUNCTION vsq_on() RETURNS text LANGUAGE sql SET sift.enable_agg = on SET cpu_tuple_cost = 0.5 RETURN vsq();
CREATE FUNCTION vsq_off() RETURNS text LANGUAGE sql SET sift.enable_agg = off RETURN vsq();"
# the objects: the three access methods, the types of the wide leaves and JSON paths, open write buffers and promoted segments, a tablespace
SETUP=$(cat <<SQL
CREATE EXTENSION pg_sift;
$fixture_limits
CREATE TYPE tone AS ENUM ('lo', 'mid', 'hi');
$TSDDL
CREATE TABLE docs (id int PRIMARY KEY, body text);
INSERT INTO docs SELECT g, concat_ws(' ', 'alpha' || g % 7, 'beta' || g % 13, CASE WHEN g % 3 = 0 THEN 'gamma' END) FROM generate_series(1, $docs_rows) g;
CREATE INDEX docs_idx ON docs USING sift (body) WITH (write_buffer_limit = 64);
CREATE INDEX docs_ts_idx ON docs USING sift (body) $TSC;
INSERT INTO docs SELECT g, concat_ws(' ', 'alpha' || g % 7, 'late') FROM generate_series($((docs_rows + 1)), $((docs_rows + 600))) g;
UPDATE docs SET body = 'beta5 moved gamma' WHERE id % 97 = 0;
DELETE FROM docs WHERE id % 89 = 0;
CREATE TABLE facts (id int, g int, n numeric(12,2), t tone, w interval, u uuid, ts timestamptz, doc jsonb);
INSERT INTO facts SELECT g, g % 9, g % 1000 / 8.0, (ARRAY['lo', 'mid', 'hi'])[g % 3 + 1]::tone, make_interval(secs => g), md5(g::text)::uuid,
	timestamptz '2026-01-01' + g * interval '1 minute',
	jsonb_build_object('items', jsonb_build_array(jsonb_build_object('category', 'c' || g % 4, 'qty', g % 5))) FROM generate_series(1, $rows) g;
CREATE INDEX facts_col ON facts USING sift_col ($FACTS_COLS) $FACTS_OPTS;
CREATE INDEX facts_json ON facts USING sift_col (id, doc) WITH (paths = 'doc.items[]{category text, qty int4}') $TSC;
CREATE TABLE tbl (id int, g int, n numeric(12,2), t tone) USING sift_table;
INSERT INTO tbl SELECT g, g % 9, g % 1000 / 8.0, (ARRAY['lo', 'mid', 'hi'])[g % 3 + 1]::tone FROM generate_series(1, $rows) g;
UPDATE tbl SET n = n + 1 WHERE id % 20 = 0;
DELETE FROM tbl WHERE id % 25 = 0;
CREATE TABLE tbl_ts (id int, g int, n int) USING sift_table $TSC;
INSERT INTO tbl_ts SELECT g, g % 9, g % 100 FROM generate_series(1, $rows) g;
VACUUM tbl_ts;
CREATE TABLE trk (id int PRIMARY KEY, g int NOT NULL, v int) WITH (autovacuum_enabled = false);
INSERT INTO trk SELECT g, g % 7, g FROM generate_series(1, $track_rows) g;
CREATE INDEX trk_c ON trk USING sift_col (id, g, v) $TRKOPT;
UPDATE trk SET id = id + 10000 WHERE id % 10 = 0;
DELETE FROM trk WHERE id % 13 = 0;
-- pg_dump restores an index after its table's key when its name sorts after the key's (before it on PostgreSQL 18, which sorts the statistics in: the other order): the build then
-- meets a key while the extension is still at the old version
CREATE TABLE trk_late (id int PRIMARY KEY, g int NOT NULL);
INSERT INTO trk_late SELECT g, g % 3 FROM generate_series(1, 300) g;
CREATE INDEX trk_late_z ON trk_late USING sift_col (id, g);
$CONNSQL
$PROJSQL
$NAMESSQL
$VSSQL
CREATE FUNCTION trkq() RETURNS text LANGUAGE sql RETURN (SELECT string_agg(g || ':' || c || ':' || s, ',' ORDER BY g) FROM (SELECT g, count(*) c, sum(v) s FROM trk GROUP BY g) x);
CREATE FUNCTION trkq_on() RETURNS text LANGUAGE sql SET sift.enable_agg = on SET cpu_tuple_cost = 0.5 RETURN trkq();
CREATE FUNCTION trkq_off() RETURNS text LANGUAGE sql SET sift.enable_agg = off RETURN trkq();
CREATE FUNCTION bm25q() RETURNS text LANGUAGE plpgsql SET enable_seqscan = off AS \$\$
DECLARE q text; r text; o text := ''; s record;
BEGIN
	FOREACH q IN ARRAY ARRAY['alpha3', 'beta5 gamma', 'alpha3 NOT beta5', 'w1*', 'gamma OR late', 'moved'] LOOP
		EXECUTE 'SELECT count(*) || '':'' || coalesce(sum(id), 0) FROM docs WHERE body @@> \$1' INTO r USING q;
		o := o || q || '=' || r || ';';
	END LOOP;
	FOR s IN SELECT id, round(sift.score(ctid)::numeric, 4) sc FROM docs WHERE body @@> 'alpha3 OR gamma' ORDER BY sift.score(ctid) DESC, id LIMIT 20 LOOP
		o := o || s.id || '@' || s.sc || ',';
	END LOOP;
	RETURN o;
END \$\$;
CREATE FUNCTION colq() RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE o text; r text; q text;
BEGIN
	o := '';
	FOREACH q IN ARRAY ARRAY[
		'SELECT string_agg(g || '':'' || c || '':'' || s || '':'' || mn || '':'' || mx, '','' ORDER BY g) FROM (SELECT g, count(*) c, sum(n) s, min(id) mn, max(id) mx FROM facts GROUP BY g) x',
		'SELECT string_agg(t || '':'' || c || '':'' || mx, '','' ORDER BY t) FROM (SELECT t, count(*) c, max(w) mx FROM facts GROUP BY t) y',
		'SELECT string_agg(k || '':'' || c, '','' ORDER BY k) FROM (SELECT e.category k, count(*) c FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->''items'') e(category text, qty int) GROUP BY 1) z'] LOOP
		EXECUTE q INTO r;
		o := o || r || '/';
	END LOOP;
	RETURN o;
END \$\$;
CREATE FUNCTION colq_on() RETURNS text LANGUAGE sql SET sift.enable_agg = on SET cpu_tuple_cost = 0.5 RETURN colq();
CREATE FUNCTION colq_off() RETURNS text LANGUAGE sql SET sift.enable_agg = off RETURN colq();
CREATE FUNCTION tblq(t regclass) RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE o text;
BEGIN
	EXECUTE format('SELECT count(*) || '':'' || coalesce(sum(n), 0) || '':'' || max(id) || '':'' || count(DISTINCT g) FROM %s', t) INTO o;
	RETURN o;
END \$\$;
CREATE FUNCTION tblq_on(t regclass) RETURNS text LANGUAGE sql SET sift.enable_agg = on SET cpu_tuple_cost = 0.5 RETURN tblq(t);
CREATE FUNCTION tblq_off(t regclass) RETURNS text LANGUAGE sql SET sift.enable_agg = off RETURN tblq(t);
SQL
)
qs old postgres <<<"$SETUP" >/dev/null || bail "the old cluster cannot be set up"
# a scope of two paths (5.0's, column format 49; lib/twohop.bash): the grants of a member and of a group and the memberships, three recorded btrees and three journals under one scope index
HOPQ() { q "$1" postgres "${@:2}"; }
TWOHOP_SQL=HOPQ
HOPSTATE="SELECT string_agg(o, ' ') FROM pg_class c, unnest(c.reloptions) o WHERE c.relname = 'hop_col' AND o LIKE 'scope=%'
	UNION ALL SELECT string_agg(refobjid::regclass::text, ' ' ORDER BY refobjid::regclass::text) FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = 'hop_col'::regclass
	AND refclassid = 'pg_class'::regclass AND deptype = 'n' AND (SELECT relkind FROM pg_class WHERE oid = refobjid) = 'i'"
if [[ -z $OLD_REF ]]; then
	printf '%s;\n' "${TWOHOP_BASE[@]}" "${TWOHOP_INDEX[@]//max_multiplicity\(64\)/max_multiplicity(8)}" | qs old postgres >/dev/null || bail "the scope of two paths cannot be set up"
	HOP_BEFORE=$(HOPQ old "$HOPSTATE")
fi
# stored settings of the database and of a role in it (settings both releases have): pg_upgrade carries them in the globals
q old postgres "ALTER DATABASE postgres SET sift.simd = 'scalar'" "ALTER ROLE postgres IN DATABASE postgres SET sift.enable_agg = on" >/dev/null || bail "stored settings"
VERIFY_SQL="SELECT sift.verify('docs_idx', true), sift.verify('docs_ts_idx', true), sift.col_verify('facts_col', true), sift.col_verify('facts_json', true), sift.col_verify('trk_c', true), sift.col_verify('trk_late_z', true)"
fingerprint() { q "$1" postgres "SELECT bm25q()" "SELECT colq_on() = colq_off()" "SELECT colq_off()" "SELECT tblq_off('tbl')" "SELECT tblq_on('tbl') = tblq_off('tbl')" \
	"SELECT tblq_off('tbl_ts')" "SELECT tblq_on('tbl_ts') = tblq_off('tbl_ts')"; }
[[ -n $OLD_REF ]] || { NAMES_BEFORE=$(q old postgres "$NAMES_STATE"); NAMES_ANSWERS_BEFORE=$(q old postgres "$NAMES_ANSWERS"); }
OLD_FORMAT1=$(q old postgres "SELECT coalesce(current_setting('sift.test_create_format1', true), 'off')")   # the format the old cluster wrote: the settings of the test build are gone from the new one
VERSIONS=$(q old postgres "SELECT extversion || ' ' || sift.version() FROM pg_extension WHERE extname = 'pg_sift'")
BEFORE=$(fingerprint old)
TRK_BEFORE=$(q old postgres "SELECT trkq_off()")
TRK_TRIGGERS="SELECT count(*) FROM pg_trigger WHERE tgrelid = 'trk'::regclass AND tgname LIKE 'sift_track_%' AND tgisinternal"
TRK_TRIGGERS_BEFORE=$(q old postgres "$TRK_TRIGGERS")
check "the old cluster agrees with itself: the scans equal the normal plans" test "$(grep -c '^t$' <<<"$BEFORE")" == 3
CONNECTION="SELECT child || ' ' || parent || ' ' || declaration || ' ' || (lineage IS NOT NULL) || ' ' || records || ' ' || stamp FROM sift.col_connections WHERE child::text = 'cfact_c' ORDER BY ordinal"
[[ -n $OLD_REF ]] || { CONN_BEFORE=$(q old postgres "$CONNECTION"); RECS_BEFORE=$(q old postgres "SELECT sum(records) FROM sift.col_connections WHERE child::text = 'cfact_c'"); }
FILES_BEFORE=$(q old postgres "SELECT string_agg(relname || '=' || pg_relation_filepath(oid), ',' ORDER BY relname) FROM pg_class WHERE relname IN ('docs_ts_idx', 'facts_json', 'tbl_ts')")
if [[ -n $TSC ]]; then
	check "the tablespace holds an index of each access method and a table" test "$(grep -o 'pg_tblspc' <<<"$FILES_BEFORE" | wc -l | tr -d ' ')" == 3
else skip 1 "pg_upgrade to the same major cannot carry a tablespace"; fi
"$OLDB/pg_ctl" -D "$(dir old)/data" -m fast -w stop >/dev/null 2>&1 || bail "the old cluster does not stop"

# pg_upgrade --check changes nothing, the upgrade follows
UPG=("$NEWB/pg_upgrade" -b "$OLDB" -B "$NEWB" -d "$(dir old)/data" -D "$(dir new)/data" -U postgres -p "$(port old)" -P "$(port new)" -s "$(dir new)/sock")
(cd "$(dir new)" && LD_PRELOAD=${SIFT_PRELOAD:-} "${UPG[@]}" --check >"$(dir new)/pg_upgrade_check.log" 2>&1)
checked=$?
check "pg_upgrade --check passes" test $checked -eq 0
[[ $checked -eq 0 ]] || diag "$(tail -n 20 "$(dir new)/pg_upgrade_check.log"; cat "$(dir new)"/data/pg_upgrade_output.d/*/loadable_libraries.txt 2>/dev/null)"
(cd "$(dir new)" && LD_PRELOAD=${SIFT_PRELOAD:-} "${UPG[@]}" --no-sync >"$(dir new)/pg_upgrade.log" 2>&1)
upgraded=$?
check "pg_upgrade succeeds" test $upgraded -eq 0
if [[ $upgraded -ne 0 ]]; then
	upgrade_failed new
	bail "pg_upgrade failed"
fi
sed_i "/^sift\\.test_/d;/^sift\\.col_build_source/d" "$(dir new)/data/postgresql.conf"   # settings of the test build the preflight below would report
node_start new || bail "the upgraded cluster does not start"

if [[ -z $OLD_REF ]]; then
	check "the extension and the library are the ones of before" test "$(q new postgres "SELECT extversion || ' ' || sift.version() FROM pg_extension WHERE extname = 'pg_sift'")" == "$VERSIONS"
else
	# the catalog still says the release (pg_upgrade's: the update is the user's next step
	check "the extension is the release's" test "$(q new postgres "SELECT extversion FROM pg_extension WHERE extname = 'pg_sift'")" == "$(cut -d' ' -f1 <<<"$VERSIONS")"
	check "the library is this tree's" test "$(q new postgres "SELECT sift.version()")" != "$(cut -d' ' -f2 <<<"$VERSIONS")"
	check "the answers are the same before the extension is updated" test "$(fingerprint new)" == "$BEFORE"
	check "ALTER EXTENSION UPDATE brings the extension to the version of this tree" test "$(q new postgres "ALTER EXTENSION pg_sift UPDATE" "SELECT extversion = default_version FROM pg_extension e, pg_available_extensions a WHERE e.extname = 'pg_sift' AND a.name = 'pg_sift'" | tail -n 1)" == t
fi
if [[ -n $TSC ]]; then
	check "the relations of the tablespace are under it, with the same file names" test "$(q new postgres "SELECT string_agg(relname || '=' || pg_relation_filepath(oid), ',' ORDER BY relname) FROM pg_class WHERE relname IN ('docs_ts_idx', 'facts_json', 'tbl_ts')" |
	sed 's#PG_[0-9]*_[0-9]*#V#g')" == "$(sed 's#PG_[0-9]*_[0-9]*#V#g' <<<"$FILES_BEFORE")"
else skip 1 "no tablespace"; fi
check "the stored settings of the database and of the role in it survived pg_upgrade" test "$(q new postgres "LOAD 'pg_sift'" "SHOW sift.simd" "SHOW sift.enable_agg" | tr '\n' ' ')" == "scalar on "
check "sift.verify and sift.col_verify pass on every index" quiet q new postgres "$VERIFY_SQL"
AFTER=$(fingerprint new)
check "BM25 answers and metrics_a are identical" test "$(head -n 1 <<<"$AFTER")" == "$(head -n 1 <<<"$BEFORE")"
# the units of an index written by a release have no sketch and are read by their rows; those of this tree's have it: the same number as the normal plan either way
check "sift.approx_count_distinct on the column index is what the normal plan gives" test "$(q new postgres "SET sift.agg_force = on" "SELECT sift.approx_count_distinct(id) || ':' || sift.approx_count_distinct(g) FROM facts")" == \
	"$(q new postgres "SET sift.enable_agg = off" "SELECT sift.approx_count_distinct(id) || ':' || sift.approx_count_distinct(g) FROM facts")"
check "column aggregates are identical and equal the normal plan" test "$(sed -n 2,3p <<<"$AFTER")" == "$(sed -n 2,3p <<<"$BEFORE")"
check "the tables answer as before, by the scan and the normal plan" test "$(sed -n 4,7p <<<"$AFTER")" == "$(sed -n 4,7p <<<"$BEFORE")"
preflight() { out=$(PGHOST="$(dir new)/sock" PGPORT="$(port new)" PGUSER=postgres "$REPO/scripts/compat/upgrade.sh" "$@" postgres 2>&1); }
if [[ -z $OLD_REF ]]; then
	check "the preflight finds nothing to fix" preflight --strict
else
	# the objects of a release name what the update leaves to REINDEX or VACUUM FULL (warnings), and nothing blocks
	check "the preflight lists nothing that blocks" preflight
fi

# an index that tracks its changes: pg_upgrade restores the table before its indexes, so the triggers are made again, and they must hear what the upgraded cluster writes
if [[ -z $OLD_REF ]]; then
	check "the tracked index keeps its internal triggers, those its format makes" test "$(q new postgres "$TRK_TRIGGERS")" == "$TRK_TRIGGERS_BEFORE" -a "$TRK_TRIGGERS_BEFORE" -gt 0
else skip 1 "an index of a release has no triggers"; fi
check "the tracked index answers as before and as the normal plan" test "$(q new postgres "SELECT trkq_off()")|$(q new postgres "SELECT trkq_on() = trkq_off()")" == "$TRK_BEFORE|t"
q new postgres "UPDATE trk SET id = id + 20000 WHERE id % 7 = 3" "DELETE FROM trk WHERE id % 11 = 0" "INSERT INTO trk SELECT g, g % 7, g FROM generate_series(5001, 5200) g" >/dev/null
check "the tracked index agrees with the normal plan after UPDATE, DELETE and INSERT" test "$(q new postgres "SELECT trkq_on() = trkq_off()")" == t
q new postgres "REINDEX INDEX trk_c" >/dev/null
check "REINDEX keeps the tracked index tracking, the answer unchanged" test "$(q new postgres "SELECT trkq_on() = trkq_off()" "SELECT track_changes FROM sift.col_tracking('trk_c')" | tr '\n' ' ')" == "t t "

# the connection: the option, the dependency and the journal (its lineage and records came with the files); the triggers of the tracked parent index are made again, so its log is
# not complete and nothing is vouched until the index is rebuilt
if [[ -z $OLD_REF ]]; then
	check "the connected pair is as before and nothing is vouched while the log is not complete" test "$(q new postgres "$CONNECTION")" == "$(sed 's/ ok$/ log not complete/' <<<"$CONN_BEFORE")"
	q new postgres "UPDATE cdim SET cat = cat + 1 WHERE id = 7" >/dev/null
	check "the journal of the parent index hears the upgraded cluster and the parent index stays under the child" test "$(q new postgres "SELECT sum(records) > $RECS_BEFORE FROM sift.col_connections WHERE child::text = 'cfact_c'" 2>&1 | head -n 1)" == t \
		-a "$(q new postgres "DROP INDEX cdim_c" 2>&1 | grep -c 'cannot drop index')$(q new postgres "DROP INDEX cdim2_c" 2>&1 | grep -c 'cannot drop index')" == 11
	q new postgres "REINDEX INDEX cdim_c" "REINDEX INDEX cdim2_c" >/dev/null
	check "REINDEX of the parent indexes makes their journals again: both stamps vouch and the indexes verify" test "$(q new postgres "SELECT string_agg(stamp, ',' ORDER BY ordinal) FROM sift.col_connections WHERE child::text = 'cfact_c'")" == ok,ok \
		-a "$(q new postgres "SELECT count(*) FROM (SELECT sift.col_verify('cdim_c', true), sift.col_verify('cdim2_c', true), sift.col_verify('cfact_c', true)) v")" == 1
else skip 3 "an index of a release has no connection"; fi

# the projections: the definitions came with the files, the indexes with the option that names them
if [[ -z $OLD_REF ]]; then
	check "the projections are as before: both listed by the one index, every status ok" test "$(q new postgres "SELECT string_agg(projection || ':' || index || ':' || state, ',' ORDER BY projection) FROM sift.projection_status WHERE index = 'pev_wide'")" == "pnarrow:pev_wide:ok,pwide:pev_wide:ok"
	check "the guard and the one call work after pg_upgrade" test "$(q new postgres "DELETE FROM sift.projections WHERE name = 'pwide'" 2>&1 | grep -c 'is held by public.pev_wide')$(q new postgres "SELECT sift.projection_index('pev_other', ARRAY['pnarrow'], '{\"track_changes\": \"off\"}')")" == 1public.pev_wide
else skip 2 "a release has no projections"; fi

# the renamed tables and columns: the options name what the tables are called, the files of the indexes keep the leaves they were written with, and the first writes and merges need no REINDEX
if [[ -z $OLD_REF ]]; then
	check "the renamed workload is as before: the options, the projection, the follow, and answers that equal the normal plans" test "$(q new postgres "$NAMES_STATE")" == "$NAMES_BEFORE" \
		-a "$(q new postgres "$NAMES_ANSWERS")" == "$NAMES_ANSWERS_BEFORE" -a "$(q new postgres "$NAMES_ANSWERS" | cut -d'|' -f1)" == t
	check "its indexes verify" quiet q new postgres "$NAMES_VERIFY"
	q new postgres "$NAMES_WRITES" "SELECT sift.col_promote('nm_fact_c')" >/dev/null && q new postgres "SELECT sift.col_merge('nm_fact_c', true)" "SELECT sift.col_merge('nm_ev_c', true)" >/dev/null
	check "writes, a promotion and merges follow with no REINDEX: the indexes verify and the answers equal the normal plans" test "$(q new postgres "$NAMES_VERIFY" >/dev/null 2>&1 && echo ok)" == ok \
		-a "$(q new postgres "$NAMES_ANSWERS" | cut -d'|' -f1)" == t
else skip 3 "an index of a release has no renamed workload"; fi

# the scope key store: a relation with its own access method, restored by pg_upgrade with its files, and the dependency of the index on it
stores() { echo "SELECT count(*) FROM pg_class c JOIN pg_am a ON a.oid = c.relam WHERE a.amname = 'sift_values'"; }
if [[ -z $OLD_REF ]]; then
	check "the scope key store came through pg_upgrade" test "$(q new postgres "$(stores)")" == 1
	check "its index answers as the normal plan and verifies" test "$(q new postgres "SELECT vsq_on() = vsq_off()")" == t -a "$(q new postgres "SELECT count(*) FROM (SELECT sift.col_verify('vs_a', true)) v")" == 1
	check "the last index that uses the store takes it along" test "$(q new postgres "DROP INDEX vs_a" "$(stores)" | tail -n 1)" == 0
else skip 3 "a release has no scope key store"; fi
# a scope index of the upgraded cluster makes its store
q new postgres "CREATE TABLE vs2_pairs (dim int NOT NULL, tenant text NOT NULL, PRIMARY KEY (dim, tenant))" "INSERT INTO vs2_pairs SELECT g, 'tenant-' || (g % 7) FROM generate_series(1, 200) g" \
	"CREATE INDEX vs2_pairs_j ON vs2_pairs USING sift_col (dim, tenant) WITH (track_changes = 'ctid')" "CREATE TABLE vs2 (id int PRIMARY KEY, dim int, amount int)" "INSERT INTO vs2 SELECT g, 1 + g % 210, g % 100 FROM generate_series(1, 3000) g" \
	"ANALYZE vs2" "CREATE INDEX vs2_a ON vs2 USING sift_col (id, dim, amount) WITH (scope = 'tenant: dim -> vs2_pairs(dim, tenant)')" >/dev/null
check "a scope index built after the upgrade makes its store and answers as the normal plan" test "$(q new postgres "$(stores)")" == 1 \
	-a "$(q new postgres "SELECT count(*) || ':' || sum(amount) FROM vs2 WHERE dim IN (SELECT dim FROM vs2_pairs WHERE tenant = 'tenant-3')")" == "$(q new postgres "SET sift.enable_agg = off" "SELECT count(*) || ':' || sum(amount) FROM vs2 WHERE dim IN (SELECT dim FROM vs2_pairs WHERE tenant = 'tenant-3')")"
# the scope of two paths: the option and the edges to the three btrees and the three journals came with the dump, the reads are the join, the logs of the journals are not complete (their triggers are made
# again, as for the connected pair) so nothing is vouched until the journals and then the scope index are rebuilt, and after that the units are read again
if [[ -z $OLD_REF ]]; then
	HOPQ new "CREATE EXTENSION pg_sift_test" >/dev/null   # the marker sift.in_scope; made here, so that the preflight above had no test object to list
	check "the scope of two paths is as before: its option, and its edges to the three btrees and the three journals (a btree cannot be dropped)" test "$(HOPQ new "$HOPSTATE")" == "$HOP_BEFORE" \
		-a "$(HOPQ new "DROP INDEX grants_direct" 2>&1 | grep -c 'cannot drop index')" == 1
	check "its reads are the join, whatever the verdict (the read says $(twohop_why new))" test "$(twohop_reads new)" == same
	HOPQ new "UPDATE grants SET deleted_at = now() WHERE group_id = 3 AND deleted_at IS NULL" "INSERT INTO memberships (group_id, dim_a_id) VALUES (3, 150) ON CONFLICT DO NOTHING" \
		"UPDATE grants SET deleted_at = now() WHERE dim_a_id % 17 = 0" >/dev/null
	HOPQ new "SET sift.test_create_format1 = $OLD_FORMAT1" "REINDEX INDEX grants_by_member" "REINDEX INDEX grants_by_group" "REINDEX INDEX memberships_by_member" "REINDEX INDEX hop_col" >/dev/null
	check "after writes to the three tables and a REINDEX of the three journals and of the scope index the reads are the join and the indexes verify" test "$(twohop_reads new)" == same \
		-a -z "$(HOPQ new "SELECT sift.col_verify('hop_col', true)" "SELECT sift.col_verify('grants_by_member', true)" "SELECT sift.col_verify('grants_by_group', true)" "SELECT sift.col_verify('memberships_by_member', true)" 2>&1)"
else skip 3 "an index of a release has no scope of two paths"; fi

# writes, VACUUM, promotion and merges on what the old cluster wrote
q new postgres "INSERT INTO docs SELECT g, 'alpha3 postupgrade ' || g FROM generate_series(7001, 7300) g" "UPDATE docs SET body = 'beta5 again' WHERE id % 101 = 0" \
	"DELETE FROM docs WHERE id % 83 = 0" "INSERT INTO facts SELECT g, g % 9, g % 1000 / 8.0, 'hi', make_interval(secs => g), md5(g::text)::uuid, now(), '{\"items\": []}' FROM generate_series($((rows + 1)), $((rows + 1000))) g" \
	"UPDATE facts SET n = n + 1 WHERE id % 50 = 0" "DELETE FROM facts WHERE id % 61 = 0" \
	"INSERT INTO tbl SELECT g, g % 9, 1, 'lo' FROM generate_series($((rows + 1)), $((rows + 1000))) g" "UPDATE tbl SET n = n + 2 WHERE id % 30 = 0" "DELETE FROM tbl WHERE id % 31 = 0" \
	"INSERT INTO tbl_ts SELECT g, g % 9, 1 FROM generate_series($((rows + 1)), $((rows + 1000))) g" "DELETE FROM tbl_ts WHERE id % 31 = 0" >/dev/null
check "the upgraded cluster takes writes of the three kinds" test $? -eq 0
q new postgres "VACUUM docs" "VACUUM facts" "VACUUM tbl" "VACUUM tbl_ts" "ANALYZE" >/dev/null
check "VACUUM and ANALYZE pass" test $? -eq 0
q new postgres "SELECT sift.promote('docs_idx') >= 0, sift.merge('docs_idx', true) >= 0, sift.merge('docs_ts_idx', true) >= 0, sift.col_promote('facts_col') >= 0, sift.col_merge('facts_col', true) >= 0, sift.col_merge('facts_json', true) >= 0" \
	"SELECT sift.table_maintain('tbl') IS NOT NULL, sift.table_maintain('tbl_ts') IS NOT NULL" >/dev/null
check "promotion, merges and sift.table_maintain pass" test $? -eq 0
check "sift.verify and sift.col_verify pass after the writes and merges" quiet q new postgres "$VERIFY_SQL"
check "the BM25 index agrees with a sequential scan" test "$(q new postgres "SET sift.enable_scan = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off" \
	"SELECT count(*) || ':' || sum(id) FROM docs WHERE body @@> 'alpha3'")" == "$(q new postgres "SELECT count(*) || ':' || sum(id) FROM docs WHERE body @@> 'alpha3'")"
check "the column indexes agree with the normal plan after the writes" test "$(q new postgres "SELECT colq_on() = colq_off()")" == t
check "the tables agree with the normal plan after the writes" test "$(q new postgres "SELECT tblq_on('tbl') = tblq_off('tbl') AND tblq_on('tbl_ts') = tblq_off('tbl_ts')")" == t
check "the heap twin of the table counts what the table counts" test "$(q new postgres "CREATE TEMP TABLE twin AS SELECT * FROM tbl" "SELECT tblq_off('tbl') = tblq_off('pg_temp.twin')" | tail -n 1)" == t
finish

#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
((PG_MAJOR >= 18)) || { echo "1..0 # SKIP PostgreSQL $PG_MAJOR has no extension_control_path"; exit 0; }

plan 9
node_init rc 43 "autovacuum = off"
EXT=$(dir rc)/ext$(pg_config --sharedir)
mkdir -p "$EXT/extension"
cp "$SHAREDIR"/extension/pg_sift* "$EXT/extension/"
node_conf rc "extension_control_path = '$EXT:\$system'"

cat "$EXT/extension/pg_sift--6.0.sql" - >"$EXT/extension/pg_sift--6.0rc.sql" <<'SQL'
CREATE TABLE sift.projection_defs (rel sift.tblref NOT NULL, name text NOT NULL, spec text NOT NULL, rel_name text NOT NULL DEFAULT '');
CREATE UNIQUE INDEX projection_defs_key ON sift.projection_defs (rel oid_ops, rel_name, name);
ALTER TABLE sift.projection_defs REPLICA IDENTITY USING INDEX projection_defs_key;
SELECT pg_catalog.pg_extension_config_dump('sift.projection_defs', 'WHERE rel::pg_catalog.oid IN (SELECT oid FROM pg_catalog.pg_class)');

CREATE FUNCTION sift_internal.projection_defs_skip() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
	IF NEW.rel::oid = 0 AND NEW.rel_name = '' THEN RETURN NULL; END IF;
	RETURN NEW;
END $$;
CREATE TRIGGER projection_defs_skip BEFORE INSERT OR UPDATE ON sift.projection_defs
	FOR EACH ROW EXECUTE FUNCTION sift_internal.projection_defs_skip();

CREATE FUNCTION sift_internal.projection_defs_bind() RETURNS event_trigger LANGUAGE plpgsql AS $$
BEGIN
	UPDATE sift.projection_defs v SET rel_name = v.rel::oid::regclass::text WHERE v.rel::oid <> 0;
END $$;
CREATE EVENT TRIGGER sift_projection_defs_bind ON ddl_command_end WHEN TAG IN ('CREATE INDEX', 'ALTER INDEX', 'ALTER TABLE', 'ALTER SCHEMA')
	EXECUTE FUNCTION sift_internal.projection_defs_bind();

CREATE FUNCTION sift_internal.projection_defs_drop() RETURNS event_trigger LANGUAGE plpgsql AS $$
BEGIN
	DELETE FROM sift.projection_defs v USING pg_event_trigger_dropped_objects() d
	WHERE d.classid = 'pg_class'::regclass AND d.objsubid = 0 AND v.rel::oid = d.objid;
END $$;
CREATE EVENT TRIGGER sift_projection_defs_drop ON sql_drop EXECUTE FUNCTION sift_internal.projection_defs_drop();

CREATE FUNCTION sift.create_projection(regclass, text, text) RETURNS bool
	AS 'MODULE_PATHNAME', 'sift_create_projection' LANGUAGE C VOLATILE STRICT;
CREATE FUNCTION sift.drop_projection(regclass, text) RETURNS bool
	AS 'MODULE_PATHNAME', 'sift_drop_projection' LANGUAGE C VOLATILE STRICT;
CREATE FUNCTION sift.projection_list()
RETURNS TABLE (relation regclass, name text, kind text, state text, spec text, rows bigint, bytes bigint, synced_version bigint)
	AS 'MODULE_PATHNAME', 'sift_projection_list' LANGUAGE C STABLE;
CREATE VIEW sift.secondary_projections WITH (security_invoker = true) AS SELECT * FROM sift.projection_list();
GRANT SELECT ON sift.secondary_projections TO PUBLIC;
SQL
cp "$EXT/extension/pg_sift--5.1--6.0.sql" "$EXT/extension/pg_sift--6.0rc--6.0.sql"
node_start rc || bail "start failed"

q() { PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(dir rc)/sock" -p "$(port rc)" -U postgres -d postgres "${@/#/--command=}"; }
version="SELECT extversion FROM pg_extension WHERE extname = 'pg_sift'"
upgrade="ALTER EXTENSION pg_sift UPDATE TO '6.0'"
q "CREATE EXTENSION pg_sift VERSION '6.0rc'" || bail "candidate installation failed"
check "candidate installs all historical projection objects" test "$(q "$version" "SELECT count(*) FROM sift.projection_defs" \
	"SELECT count(*) FROM pg_event_trigger WHERE evtname IN ('sift_projection_defs_bind', 'sift_projection_defs_drop')")" == $'6.0rc\n0\n2'

q "CREATE TABLE orders (id int, vendor int, amount int)" "INSERT INTO orders SELECT i, i % 5, i % 29 FROM generate_series(1, 6000) i" \
	"CREATE INDEX orders_base ON orders USING sift_col (id, vendor, amount) WITH (preagg = 'off')" \
	"INSERT INTO sift.projection_defs (rel, name, spec) VALUES ('orders_base', 'orders_sorted', 'ORDER BY amount DESC')" \
	"CREATE INDEX orders_sorted ON orders USING sift_proj (amount DESC, id) WITH (base = 'orders_base')" \
	"CREATE TABLE events (id int, vendor int, amount int) USING sift_table" "INSERT INTO events SELECT * FROM orders" \
	"VACUUM (FREEZE, ANALYZE) events" "VACUUM (FREEZE, ANALYZE) orders" \
	"CREATE INDEX events_summary ON events USING sift_preagg (vendor) INCLUDE (amount)" \
	"CREATE VIEW orders_projections AS SELECT name FROM sift.secondary_projections" \
	"CREATE VIEW events_projections AS SELECT name FROM sift.projection_list()" \
	"CREATE VIEW items_projections AS SELECT name FROM sift.projection_defs" \
	"CREATE VIEW members_projections AS SELECT sift.create_projection('orders', 'orders_sorted', 'ORDER BY amount')" \
	"CREATE VIEW vendors_projections AS SELECT sift.drop_projection('orders', 'orders_sorted')" \
	"CREATE TABLE tenants (LIKE sift.projection_defs)" \
	"CREATE TRIGGER tenants_projections BEFORE INSERT ON tenants FOR EACH ROW EXECUTE FUNCTION sift_internal.projection_defs_skip()" || bail "fixtures failed"

findings="SELECT object || '|' || status FROM sift.upgrade_check() WHERE kind = 'dependency' ORDER BY object"
want=$'public.events_projections|blocker\npublic.items_projections|blocker\npublic.members_projections|blocker\npublic.orders_projections|blocker\npublic.vendors_projections|blocker\ntrigger tenants_projections on table public.tenants|blocker'
out=$(q "$findings")
check "upgrade check reports all six dependent objects" test "$out" == "$want"
out=$(PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(dir rc)/sock" -p "$(port rc)" -U postgres \
	-d postgres -f "$EXT/extension/pg_sift_upgrade_check.sql" 2>&1)
check "standalone preflight reports all six dependent objects" test "$(grep -c '^blocker|.*_projections.*|dependency|' <<<"$out")" == 6
out=$(q "$upgrade" 2>&1)
check "dependent objects stop the update and leave the old definition" test \
	"$(grep -c 'other objects depend on it' <<<"$out")|$(q "$version")|$(q "SELECT count(*) FROM sift.projection_defs")" == "1|6.0rc|1"

q "DROP VIEW orders_projections, events_projections, items_projections, members_projections, vendors_projections" "DROP TABLE tenants" || bail "dependency removal failed"
check "the extension's own dependencies do not block the update" test -z "$(q "$findings")"
out=$(q "$upgrade" 2>&1)
check "candidate upgrades to 6.0" test "$out|$(q "$version")" == "|6.0"
obsolete=$(q "
	SELECT to_regclass('sift.projection_defs') IS NULL AND to_regclass('sift.secondary_projections') IS NULL
		AND to_regclass('sift.projection_defs_key') IS NULL
		AND NOT EXISTS (SELECT FROM pg_event_trigger WHERE evtname IN ('sift_projection_defs_bind', 'sift_projection_defs_drop'))
		AND NOT EXISTS (SELECT FROM pg_proc WHERE (pronamespace = 'sift'::regnamespace
			AND proname IN ('create_projection', 'drop_projection', 'projection_list'))
			OR (pronamespace = 'sift_internal'::regnamespace AND proname LIKE 'projection_defs%'))
		AND NOT EXISTS (SELECT FROM pg_extension e, unnest(e.extconfig) c(oid)
			WHERE e.extname = 'pg_sift' AND NOT EXISTS (SELECT FROM pg_class WHERE oid = c.oid))")
check "obsolete catalog objects and dump registration are removed ($obsolete)" test "$obsolete" == t

answers="SELECT ARRAY(SELECT id FROM orders ORDER BY amount DESC, id LIMIT 23),
	ARRAY(SELECT (vendor, count(*), sum(amount))::text FROM events GROUP BY vendor ORDER BY vendor)"
native=$(q "SET sift.enable_agg = off" "SET sift.enable_scan = off" "$answers") || bail "native answers failed"
check "derived projection and aggregate match the native answers" test -n "$native" -a \
	"$(q "SET sift.agg_force = on" "SET enable_sort = off" "$answers")" == "$native"
check "derived indexes and tables pass sift.check after upgrade" test "$(q "SELECT count(*) FROM sift.check()")" == 0

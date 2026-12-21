/*
 * col/names.c - what is kept under the name of a table, of an index or of a column follows the name when it changes (the event trigger sift.col_names_follow, after ALTER TABLE and ALTER INDEX)
 *
 * A column that is renamed:
 *   - the index attribute of a sift_col index that holds it takes the name, as one made now would have it (PostgreSQL leaves it as it was, and pg_dump writes the name the table has now, so
 *     the index of a restore has it: the options of the index name its columns, and must name the same in both);
 *   - the options of the indexes that name it as text are written again with the new name (col/names_text.c): the column lists of the index of the table (key_cut, key_columns, paths,
 *     track_changes, ..) and the connect and scope options of any index that names the column, its own or the key of the parent table or a column of the pairs;
 *   - a column whose leaves are kept under its name in the segments (the lengths of an array, the paths of a jsonb column, the flag of a connection) keeps them: the metapage takes the hash
 *     of the leaves with the new name and the segments go on with the names they were written with (sift_cschema_same_leaves);
 *   - the names in sift.scope_follows (the source column, the columns of the pairs), in sift.projections (the columns, the filter and the rollups of a definition) and in the options of a
 *     sift_table (sift.table_paths, sift.table_option_values) follow.
 * A table that is renamed or moved to another schema, and an index that is renamed: the options connect and scope of every sift_col index that name it follow, the definitions of
 * sift.projections, and the scope key stores of the table (col/keystore/rel.c), as the relations a restore adopts are found by the name the table gives them. A schema that is renamed:
 * the names of connect and scope it qualifies, and the definitions of sift.projections of its tables.
 */
#include "postgres.h"

#include <ctype.h>

#include "access/htup_details.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/pg_am.h"
#include "catalog/pg_attribute.h"
#include "catalog/pg_class.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_type.h"
#include "commands/event_trigger.h"
#include "commands/tablecmds.h"
#include "executor/spi.h"
#include "fmgr.h"
#include "nodes/nodeFuncs.h"
#include "nodes/parsenodes.h"
#include "parser/parser.h"
#include "utils/builtins.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "col/am.h"
#include "col/names.h"
#include "col/pg.h"
#include "col/keystore/keystore.h"
#include "core/restrict.h"
#include "core/derived.h"
#include "core/f1/store/store.h"
#include "core/catname.h"

/* The table that ALTER TABLE .. SET SCHEMA is about to move, with the schema and the name it has until then: the event after the command does not tell */
static struct
{
	Oid			relid;
	char	   *schema;
	char	   *name;
}			before;

static bool following;

static void
before_clear(void)
{
	if (before.schema != NULL)
		pfree(before.schema);
	if (before.name != NULL)
		pfree(before.name);
	before.schema = before.name = NULL;
	before.relid = InvalidOid;
}

PG_FUNCTION_INFO_V1(sift_col_names_before);

/* The event trigger before ALTER TABLE: notes the schema and the name of the table that a RENAME or a SET SCHEMA is about to change */
Datum
sift_col_names_before(PG_FUNCTION_ARGS)
{
	Node	   *stmt;
	RangeVar   *rv = NULL;

	if (!CALLED_AS_EVENT_TRIGGER(fcinfo))
		ereport(ERROR, (errcode(ERRCODE_E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED), errmsg("not fired by the event trigger manager")));
	stmt = ((EventTriggerData *) fcinfo->context)->parsetree;
	if (IsA(stmt, AlterTableStmt) && castNode(AlterTableStmt, stmt)->objtype == OBJECT_TABLE)
	{
		AlterTableStmt *at = castNode(AlterTableStmt, stmt);

		sift_check_alter_table_deps(stmt, RangeVarGetRelid(at->relation, NoLock, true), AlterTableGetLockLevel(at->cmds));
	}
	if (IsA(stmt, AlterObjectSchemaStmt) && (((AlterObjectSchemaStmt *) stmt)->objectType == OBJECT_TABLE || ((AlterObjectSchemaStmt *) stmt)->objectType == OBJECT_MATVIEW))
		rv = ((AlterObjectSchemaStmt *) stmt)->relation;
	before_clear();
	before.relid = rv != NULL ? RangeVarGetRelid(rv, NoLock, true) : InvalidOid;
	if (OidIsValid(before.relid))
	{
		MemoryContext old = MemoryContextSwitchTo(TopMemoryContext);

		before.schema = sift_namespace_name(get_rel_namespace(before.relid));
		before.name = sift_rel_name(before.relid);
		MemoryContextSwitchTo(old);
	}
	PG_RETURN_NULL();
}

PG_FUNCTION_INFO_V1(sift_names_following);

/* Is the event trigger that follows a name at work: the guards of the catalog tables it keeps let its changes through */
Datum
sift_names_following(PG_FUNCTION_ARGS)
{
	PG_RETURN_BOOL(following);
}

static void
rename_attribute(Oid indexoid, int pos, const char *to)
{
	Relation	attrel = table_open(AttributeRelationId, RowExclusiveLock);
	HeapTuple	tp = SearchSysCacheCopy2(ATTNUM, ObjectIdGetDatum(indexoid), Int16GetDatum(pos + 1));

	if (!HeapTupleIsValid(tp))
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("column %d of relation with OID %u does not exist", pos + 1, indexoid)));
	namestrcpy(&((Form_pg_attribute) GETSTRUCT(tp))->attname, to);
	sift_cat_update(attrel, tp);
	heap_freetuple(tp);
	table_close(attrel, RowExclusiveLock);
	CommandCounterIncrement();
}

/*
 * The column at key position pos of the index is now called c->to in its table. The relcache entry of an index that is open keeps its attributes when the catalog changes (an index does
 * not change them), so the attribute is renamed with the index closed, which drops the entry, and the options are written to the index opened again. The leaves the segments keep under
 * the name of the column stay the leaves of the index: its metapage is written for the new names.
 */
static void
follow_attribute(Oid indexoid, int pos, const SiftNameChange *c)
{
	Relation	index = index_open(indexoid, AccessExclusiveLock);
	bool		built = index->rd_rel->relkind == RELKIND_INDEX;
	List	   *renamed = sift_names_renamed_options(index, c);

	index_close(index, NoLock);
	rename_attribute(indexoid, pos, c->to);
	index = index_open(indexoid, AccessShareLock);
	sift_col_set_options(index, renamed);
	if (built && !sift_col_rekey(index, pos + 1, c->from, c->to))
		ereport(NOTICE,
				(errmsg("sift_col index \"%s\": its segments cannot follow the rename of column \"%s\" to \"%s\"", sift_col_final_name(index), c->from, c->to),
				 errdetail("They do not hold the leaves the index names now, so it stays stale: reads refuse it until it is built again."),
				 errhint("CREATE INDEX CONCURRENTLY a new index like this one, then DROP INDEX %s: no scan is lost.",
						 quote_qualified_identifier(get_namespace_name(RelationGetNamespace(index)), RelationGetRelationName(index)))));
	CommandCounterIncrement();
	index_close(index, NoLock);
}

typedef struct DerivedBefore
{
	Oid			oid;
	uint32		base_schema_hash;
	uint32		spec_hash;
} DerivedBefore;

/* The table's DDL lock protects its index list and column mappings. Only an index attribute that changes needs an exclusive index lock. */
static void
follow_column(Oid heapoid, AttrNumber attno, const SiftNameChange *c)
{
	Relation	heap = table_open(heapoid, NoLock);
	Oid			colam = sift_col_am_oid();
	List	   *indexes = RelationGetIndexList(heap);
	List	   *derived = NIL;

	foreach_oid(indexoid, indexes)
	{
		if (!sift_am_oid_is_derived(get_rel_relam(indexoid)))
			continue;
		Relation	index = index_open(indexoid, ShareUpdateExclusiveLock);
		uint32		bhash = 0,
					shash = 0;
		List	   *renamed;

		if (sift_derived_capture_identity(heap, index, &bhash, &shash))
		{
			DerivedBefore *d = palloc(sizeof(*d));

			*d = (DerivedBefore) {.oid = indexoid,.base_schema_hash = bhash,.spec_hash = shash};
			derived = lappend(derived, d);
		}
		renamed = sift_names_renamed_options(index, c);
		if (renamed != NIL)
			sift_col_set_options(index, renamed);
		index_close(index, NoLock);
	}
	foreach_oid(indexoid, indexes)
	{
		HeapTuple	tp;
		Form_pg_index ix;
		List	   *positions = NIL;

		if (get_rel_relam(indexoid) != colam)
			continue;
		tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(indexoid));
		SIFT_INVARIANT(HeapTupleIsValid(tp), "sift: cache lookup failed for index %u", indexoid);
		ix = (Form_pg_index) GETSTRUCT(tp);
		for (int pos = 0; pos < ix->indnatts; pos++)
			if (ix->indkey.values[pos] == attno && strcmp(get_attname(indexoid, pos + 1, false), c->to) != 0)
				positions = lappend_int(positions, pos);
		ReleaseSysCache(tp);
		foreach_int(pos, positions)
			follow_attribute(indexoid, pos, c);
	}
	if (derived != NIL)
	{
		CommandCounterIncrement();
		foreach_ptr(DerivedBefore, d, derived)
		{
			Relation	index = index_open(d->oid, NoLock);

			sift_derived_rekey(heap, index, d->base_schema_hash, d->spec_hash);
			index_close(index, NoLock);
		}
	}
	table_close(heap, NoLock);
}

/* The sift indexes with an option that names other tables and their columns as text */
static List *
referring_indexes(void)
{
	List	   *out = NIL;

	SIFT_INVARIANT(SPI_execute("SELECT c.oid FROM pg_catalog.pg_class c JOIN pg_catalog.pg_am a ON a.oid = c.relam "
							   "AND a.amname IN ('sift_col', 'sift_scope', 'sift_preagg', 'sift_proj') "
							   "WHERE c.relkind IN ('i', 'I') AND "
							   "EXISTS (SELECT 1 FROM unnest(c.reloptions) o WHERE o ~ '^(connect|scope|pairs|list_lookup)=') ORDER BY c.oid", true, 0) == SPI_OK_SELECT,
				   "sift: referring indexes failed");
	for (uint64 i = 0; i < SPI_processed; i++)
	{
		bool		isnull;

		out = lappend_oid(out, DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &isnull)));
	}
	return out;
}

/* Whether an option of the index names what changed: read under a lock that is let go at once, so that the rename of a table of a role holds no index of another */
static bool
names_change(Oid indexoid, const SiftNameChange *c)
{
	Relation	index = index_open(indexoid, AccessShareLock);
	bool		named = sift_names_renamed_options(index, c) != NIL;

	index_close(index, AccessShareLock);
	return named;
}

/* The connect and scope options of every index, which name the table, its columns or its indexes as text: only an index that names what changed is locked to be written */
static void
follow_references(const SiftNameChange *c)
{
	foreach_oid(indexoid, referring_indexes())
	{
		Relation	index;
		List	   *renamed;

		if (!names_change(indexoid, c))
			continue;
		index = index_open(indexoid, ShareUpdateExclusiveLock);
		renamed = sift_names_renamed_options(index, c);
		if (renamed != NIL)
		{
			Relation	heap = NULL;
			uint32		bhash = 0,
						shash = 0;
			bool		rekey = false;

			if (sift_am_oid_is_derived(index->rd_rel->relam))
			{
				heap = table_open(index->rd_index->indrelid, AccessShareLock);
				rekey = sift_derived_capture_identity(heap, index, &bhash, &shash);
			}
			sift_col_set_options(index, renamed);
			if (rekey)
			{
				CommandCounterIncrement();
				index_close(index, NoLock);
				index = index_open(indexoid, NoLock);
				sift_derived_rekey(heap, index, bhash, shash);
			}
			if (heap != NULL)
				table_close(heap, AccessShareLock);
		}
		index_close(index, NoLock);
	}
}

/* Is the catalog table of the extension there (the library may be newer than the SQL of the database: before ALTER EXTENSION UPDATE) */
static bool
catalog_exists(const char *name)
{
	Oid			schema = get_namespace_oid("sift", true);

	return OidIsValid(schema) && OidIsValid(get_relname_relid(name, schema));
}

static void
update_with(const char *sql, int nargs, Oid *argtypes, Datum *values)
{
	SIFT_INVARIANT(SPI_execute_with_args(sql, nargs, argtypes, values, NULL, false, 0) >= 0, "sift: the update of a name failed");
}

typedef struct TableOption
{
	Oid			rel;
	char	   *name;
	char	   *value;
} TableOption;

/* The connect and scope options of the sift_tables name other tables and their columns as text, as those of an index do */
static void
follow_table_options(const SiftNameChange *c)
{
	List	   *options = NIL;
	Oid			argtypes[3] = {TEXTOID, OIDOID, TEXTOID};

	if (!catalog_exists("table_option_values"))
		return;
	SIFT_INVARIANT(SPI_execute("SELECT rel::pg_catalog.oid, name, value FROM sift.table_option_values WHERE name IN ('connect', 'scope') ORDER BY 1, 2", true, 0) == SPI_OK_SELECT,
				   "sift: table options failed");
	for (uint64 i = 0; i < SPI_processed; i++)
	{
		HeapTuple	row = SPI_tuptable->vals[i];
		TableOption *o = palloc(sizeof(TableOption));

		o->rel = DatumGetObjectId(SPI_getbinval(row, SPI_tuptable->tupdesc, 1, &(bool) {false}));
		o->name = SPI_getvalue(row, SPI_tuptable->tupdesc, 2);
		o->value = SPI_getvalue(row, SPI_tuptable->tupdesc, 3);
		options = lappend(options, o);
	}
	foreach_ptr(TableOption, o, options)
	{
		char	   *text = sift_names_renamed_option(o->name, o->value, o->rel, c);
		Datum		args[3] = {text == NULL ? 0 : CStringGetTextDatum(text), ObjectIdGetDatum(o->rel), CStringGetTextDatum(o->name)};

		if (text != NULL)
			update_with("UPDATE sift.table_option_values SET value = $1 WHERE rel::pg_catalog.oid = $2 AND name = $3", 3, argtypes, args);
	}
}

/*
 * The names a column renamed has in the catalog tables of the extension: sift.scope_follows (the column of the source that names the members or the keys, the column that expires pairs,
 * the columns of the pairs), the definitions of sift.projections (the columns, the filter and the rollups, written with the new name by the functions below) and the options of a
 * sift_table (the paths declared for a jsonb column, the order of its keys and the compression of a column).
 */
static void
follow_catalogs_column(Oid heapoid, const SiftNameChange *c)
{
	Oid			argtypes[3] = {OIDOID, TEXTOID, TEXTOID};
	Datum		values[3] = {ObjectIdGetDatum(heapoid), CStringGetTextDatum(c->from), CStringGetTextDatum(c->to)};

	if (catalog_exists("scope_follows"))
		update_with("UPDATE sift.scope_follows SET "
					"source_column = CASE WHEN source::oid = $1 AND source_column = $2 THEN $3 ELSE source_column END, "
					"source_member = CASE WHEN source::oid = $1 AND source_member = $2 THEN $3 ELSE source_member END, "
					"expires = CASE WHEN source::oid = $1 AND expires = $2 THEN $3 ELSE expires END, "
					"member_column = CASE WHEN pairs::oid = $1 AND member_column = $2 THEN $3 ELSE member_column END, "
					"key_column = CASE WHEN pairs::oid = $1 AND key_column = $2 THEN $3 ELSE key_column END "
					"WHERE (source::oid = $1 AND $2 IN (source_column, source_member, expires)) "
					"OR (pairs::oid = $1 AND $2 IN (member_column, key_column))", 3, argtypes, values);
	if (catalog_exists("projections"))
		update_with("UPDATE sift.projections p SET leaves = sift._names_exprs(p.leaves, $2, $3), canonical = sift._names_exprs(p.canonical, $2, $3), "
					"rollups = sift._names_option('rollup_columns', p.rollups, $2, $3), filter = sift._names_expr(p.filter, $2, $3), "
					"canonical_filter = sift._names_expr(p.canonical_filter, $2, $3), "
					"options = COALESCE((SELECT jsonb_object_agg(o.key, sift._names_option(o.key, o.value, $2, $3)) FROM jsonb_each_text(p.options) o), p.options) "
					"WHERE p.source = sift.scope_qualified($1::pg_catalog.regclass)", 3, argtypes, values);
	if (catalog_exists("table_paths"))
		update_with("UPDATE sift.table_paths SET spec = sift._names_option('paths', spec, $2, $3), attname = $3 WHERE relid::pg_catalog.oid = $1 AND attname = $2", 3, argtypes, values);
	if (catalog_exists("table_option_values"))
		update_with("UPDATE sift.table_option_values SET value = sift._names_option(name, value, $2, $3) "
					"WHERE rel::pg_catalog.oid = $1 AND sift._names_option(name, value, $2, $3) IS DISTINCT FROM value", 3, argtypes, values);
	if (catalog_exists("ttl_policies"))
		update_with("UPDATE sift.ttl_policies SET col = $3 WHERE relid::pg_catalog.oid = $1 AND col = $2", 3, argtypes, values);
}

/* The definitions of sift.projections of a table that was renamed or moved name it as schema.name */
static void
follow_catalogs_table(Oid heapoid, const SiftNameChange *c)
{
	Oid			argtypes[3] = {OIDOID, TEXTOID, TEXTOID};
	Datum		values[3] = {ObjectIdGetDatum(heapoid), CStringGetTextDatum(quote_qualified_identifier(c->from_schema, c->from)), 0};

	values[2] = CStringGetTextDatum(quote_qualified_identifier(c->to_schema, c->to));
	if (catalog_exists("projections"))
		update_with("UPDATE sift.projections SET source = $3 WHERE source = $2", 3, argtypes, values);
}

/* The definitions of sift.projections name their table as schema.name: a schema renamed is the schema of each of them */
static void
follow_catalogs_schema(const SiftNameChange *c)
{
	Oid			argtypes[2] = {TEXTOID, TEXTOID};
	Datum		values[2] = {CStringGetTextDatum(c->from_schema), CStringGetTextDatum(c->to_schema)};

	if (catalog_exists("projections"))
		update_with("UPDATE sift.projections SET source = pg_catalog.quote_ident($2) || '.' || pg_catalog.quote_ident((pg_catalog.parse_ident(source))[2]) "
					"WHERE pg_catalog.cardinality(pg_catalog.parse_ident(source)) = 2 AND (pg_catalog.parse_ident(source))[1] = $1", 2, argtypes, values);
}

/* ALTER SCHEMA .. RENAME TO: the names of the options and of the definitions that it qualifies */
static void
follow_schema(const RenameStmt *rs)
{
	SiftNameChange c = {.kind = SIFT_NAME_SCHEMA,.from_schema = rs->subname,.to_schema = rs->newname};

	follow_references(&c);
	follow_table_options(&c);
	follow_catalogs_schema(&c);
}

/* The statement of the event, as a change of a name; false when it changes none */
static bool
change_of(Node *stmt, Oid relid, SiftNameChange *c)
{
	RenameStmt *rs = IsA(stmt, RenameStmt) ? (RenameStmt *) stmt : NULL;
	AlterObjectSchemaStmt *as = IsA(stmt, AlterObjectSchemaStmt) ? (AlterObjectSchemaStmt *) stmt : NULL;
	char	   *schema = sift_namespace_name(get_rel_namespace(relid));

	*c = (SiftNameChange) {.relid = relid,.from_schema = schema,.to_schema = schema};
	if (rs != NULL && rs->renameType == OBJECT_COLUMN)
		c->kind = SIFT_NAME_COLUMN, c->from = rs->subname, c->to = rs->newname;
	else if (rs != NULL && (rs->renameType == OBJECT_TABLE || rs->renameType == OBJECT_MATVIEW))
		c->kind = SIFT_NAME_TABLE, c->from = rs->relation->relname, c->to = rs->newname;
	else if (rs != NULL && rs->renameType == OBJECT_INDEX)
		c->kind = SIFT_NAME_INDEX, c->relid = IndexGetRelation(relid, false), c->from = rs->relation->relname, c->to = rs->newname;
	else if (as != NULL && (as->objectType == OBJECT_TABLE || as->objectType == OBJECT_MATVIEW))
	{
		SIFT_INVARIANT(before.relid == relid, "sift: the schema of table %u before SET SCHEMA is not known", relid);
		c->kind = SIFT_NAME_TABLE, c->from_schema = before.schema, c->from = c->to = before.name, c->to_schema = as->newschema;
	}
	else
		return false;
	return true;
}

/* The objects of the commands the event is about */
static List *
command_objects(void)
{
	List	   *relids = NIL;

	SIFT_INVARIANT(SPI_execute("SELECT objid FROM pg_catalog.pg_event_trigger_ddl_commands() WHERE classid = 'pg_catalog.pg_class'::pg_catalog.regclass", true, 0) == SPI_OK_SELECT,
				   "sift: pg_event_trigger_ddl_commands failed");
	for (uint64 i = 0; i < SPI_processed; i++)
	{
		bool		isnull;

		relids = lappend_oid(relids, DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &isnull)));
	}
	return relids;
}

static void
follow(Node *stmt)
{
	if (IsA(stmt, RenameStmt) && castNode(RenameStmt, stmt)->renameType == OBJECT_SCHEMA)
	{
		follow_schema(castNode(RenameStmt, stmt));
		return;
	}
	foreach_oid(relid, command_objects())
	{
		SiftNameChange c;

		if (!change_of(stmt, relid, &c))
			return;
		if (c.kind == SIFT_NAME_COLUMN)
			foreach_oid(child, find_all_inheritors(relid, NoLock, NULL))
			{
				SiftNameChange cc = c;

				cc.relid = child;
				follow_column(child, get_attnum(child, c.to), &cc);
				follow_table_options(&cc);
				follow_catalogs_column(child, &cc);
				follow_references(&cc);
			}
		else
		{
			if (c.kind == SIFT_NAME_TABLE)
			{
				sift_keystore_follow_names(c.relid);
				follow_catalogs_table(c.relid, &c);
			}
			follow_references(&c);
			follow_table_options(&c);
		}
	}
}

PG_FUNCTION_INFO_V1(sift_col_names_follow);

/* The event trigger after ALTER TABLE, ALTER MATERIALIZED VIEW and ALTER INDEX (sift.col_names_follow) */
Datum
sift_col_names_follow(PG_FUNCTION_ARGS)
{
	Node	   *stmt;

	if (!CALLED_AS_EVENT_TRIGGER(fcinfo))
		ereport(ERROR, (errcode(ERRCODE_E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED), errmsg("not fired by the event trigger manager")));
	stmt = ((EventTriggerData *) fcinfo->context)->parsetree;
	if (!IsA(stmt, RenameStmt) && !IsA(stmt, AlterObjectSchemaStmt))
		PG_RETURN_NULL();
	SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "sift: SPI_connect failed");
	following = true;
	PG_TRY();
	{
		follow(stmt);
	}
	PG_FINALLY();
	{
		following = false;
		before_clear();
	}
	PG_END_TRY();
	SPI_finish();
	PG_RETURN_NULL();
}

typedef struct ExprRefs
{
	const char *from;
	List	   *locations;
} ExprRefs;

static bool
collect_refs(Node *node, void *context)
{
	ExprRefs   *refs = context;

	if (node == NULL)
		return false;
	if (IsA(node, ColumnRef))
	{
		Node	   *last = llast(((ColumnRef *) node)->fields);

		if (IsA(last, String) && strcmp(strVal(last), refs->from) == 0)
			refs->locations = lappend_int(refs->locations, ((ColumnRef *) node)->location);
		return false;
	}
	return raw_expression_tree_walker(node, collect_refs, refs);
}

static int
cmp_int(const ListCell *a, const ListCell *b)
{
	return (lfirst_int(a) > lfirst_int(b)) - (lfirst_int(a) < lfirst_int(b));
}

/* The end of the identifier at p (a quoted one or a run of the characters of a name) */
static const char *
ident_end(const char *p)
{
	if (*p == '"')
	{
		for (p++; *p != '\0'; p++)
			if (*p == '"' && p[1] != '"')
				return p + 1;
			else if (*p == '"')
				p++;
		return p;
	}
	while (isalnum((unsigned char) *p) || *p == '_' || *p == '$' || IS_HIGHBIT_SET(*p))
		p++;
	return p;
}

/*
 * The expression (an index column, a filter) with the column from written as to: the references to the column that the parser finds, not the words of the text (a string, a function or a
 * type of the same name stays). A reference may be qualified: the last name of it is the column.
 */
static char *
rewrite_expr(const char *text, const char *from, const char *to)
{
	static const char prefix[] = "SELECT ";
	ExprRefs	refs = {.from = from};
	StringInfoData out;
	char	   *sql = psprintf("%s%s", prefix, text);
	int			at = 0;
	List	   *stmts = raw_parser(sql, RAW_PARSE_DEFAULT);

	if (list_length(stmts) != 1 || !IsA(linitial_node(RawStmt, stmts)->stmt, SelectStmt))
		ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("sift._names_expr: the argument is not one expression")));
	(void) raw_expression_tree_walker(linitial_node(RawStmt, stmts)->stmt, collect_refs, &refs);
	list_sort(refs.locations, cmp_int);
	initStringInfo(&out);
	foreach_int(loc, refs.locations)
	{
		const char *p = sql + loc,
				   *end = ident_end(p),
				   *last = p;

		for (; *end == '.'; end = ident_end(last))
			last = end + 1;
		appendBinaryStringInfo(&out, sql + at, last - sql - at);
		appendStringInfoString(&out, quote_identifier(to));
		at = end - sql;
	}
	appendStringInfoString(&out, sql + at);
	return out.data + sizeof(prefix) - 1;
}

char *
sift_names_rewrite_expr(const char *text, const char *from, const char *to)
{
	return rewrite_expr(text, from, to);
}

PG_FUNCTION_INFO_V1(sift_names_expr);

/* sift._names_expr(expression text, from name, to name): the expression with the column from named to; NULL for a NULL expression */
Datum
sift_names_expr(PG_FUNCTION_ARGS)
{
	if (PG_ARGISNULL(0))
		PG_RETURN_NULL();
	SIFT_ARG_REQUIRED(1, "sift._names_expr", "from_name");
	SIFT_ARG_REQUIRED(2, "sift._names_expr", "to_name");
	PG_RETURN_TEXT_P(cstring_to_text(rewrite_expr(text_to_cstring(PG_GETARG_TEXT_PP(0)), text_to_cstring(PG_GETARG_TEXT_PP(1)), text_to_cstring(PG_GETARG_TEXT_PP(2)))));
}

PG_FUNCTION_INFO_V1(sift_names_exprs);

/* ... of each element of an array of expressions */
Datum
sift_names_exprs(PG_FUNCTION_ARGS)
{
	ArrayType  *a;
	Datum	   *elems;
	bool	   *nulls;
	int			n;
	char	   *from,
			   *to;

	if (PG_ARGISNULL(0))
		PG_RETURN_NULL();
	SIFT_ARG_REQUIRED(1, "sift._names_exprs", "from_name");
	SIFT_ARG_REQUIRED(2, "sift._names_exprs", "to_name");
	a = PG_GETARG_ARRAYTYPE_P(0);
	from = text_to_cstring(PG_GETARG_TEXT_PP(1));
	to = text_to_cstring(PG_GETARG_TEXT_PP(2));
	deconstruct_array_builtin(a, TEXTOID, &elems, &nulls, &n);
	for (int i = 0; i < n; i++)
		if (!nulls[i])
			elems[i] = CStringGetTextDatum(rewrite_expr(TextDatumGetCString(elems[i]), from, to));
	PG_RETURN_ARRAYTYPE_P(construct_md_array(elems, nulls, ARR_NDIM(a), ARR_DIMS(a), ARR_LBOUND(a), TEXTOID, -1, false, TYPALIGN_INT));
}

PG_FUNCTION_INFO_V1(sift_names_option);

/* sift._names_option(option text, value text, from name, to name): the value of the sift_col option with the column from named to; NULL for a NULL value */
Datum
sift_names_option(PG_FUNCTION_ARGS)
{
	char	   *value,
			   *written;

	if (PG_ARGISNULL(1))
		PG_RETURN_NULL();
	SIFT_ARG_REQUIRED(0, "sift._names_option", "option");
	SIFT_ARG_REQUIRED(2, "sift._names_option", "from_name");
	SIFT_ARG_REQUIRED(3, "sift._names_option", "to_name");
	value = text_to_cstring(PG_GETARG_TEXT_PP(1));
	written = sift_names_list_option(text_to_cstring(PG_GETARG_TEXT_PP(0)), value, text_to_cstring(PG_GETARG_TEXT_PP(2)), text_to_cstring(PG_GETARG_TEXT_PP(3)));
	PG_RETURN_TEXT_P(cstring_to_text(written != NULL ? written : value));
}

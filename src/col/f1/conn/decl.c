/*
 * col/f1/conn/decl.c - the option connect of a child sift_col index (col/f1/conn/conn.h, docs/COL-CONNECT.md):
 *
 *     connect = 'fk -> [schema.]parent(key)'
 *
 * The text is the record of the connection: it is in pg_class.reloptions, so pg_dump writes it and a restore or REINDEX resolves it again. Resolving finds the sift_col index of
 * the parent table that tracks the key, makes the child index depend on it and the parent index keep its key journal.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/skey.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/dependency.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/partition.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_type_d.h"
#include "nodes/bitmapset.h"
#include "nodes/makefuncs.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "col/am/conn_route.h"
#include "col/f1/am.h"
#include "col/f1/conn/conn.h"
#include "col/pg.h"
#include "col/scope/scope.h"
#include "core/meta_peek.h"
#include "core/depend.h"
#include "core/restrict.h"
#include "core/sql/sql.h"

const char *
sift_conn_skip_ws(const char *p)
{
	while (*p == ' ' || *p == '\t' || *p == '\n')
		p++;
	return p;
}

/* A plain name (folded to lower case) or a double-quoted one; NULL with *err set when there is none here */
const char *
sift_conn_read_name(const char *p, char **out, const char **err)
{
	StringInfoData s;

	initStringInfo(&s);
	if (*p == '"')
	{
		for (p++; *p != '\0'; p++)
		{
			if (*p == '"' && p[1] == '"')
				p++;
			else if (*p == '"')
				break;
			appendStringInfoChar(&s, *p);
		}
		if (*p != '"' || s.len == 0)
		{
			*err = "a quoted name is not closed or is empty";
			return NULL;
		}
		p++;
	}
	else
	{
		if (!(isalpha((unsigned char) *p) || *p == '_' || IS_HIGHBIT_SET(*p)))
		{
			*err = "a name is expected here";
			return NULL;
		}
		for (; isalnum((unsigned char) *p) || *p == '_' || *p == '$' || IS_HIGHBIT_SET(*p); p++)
			appendStringInfoChar(&s, IS_HIGHBIT_SET(*p) ? *p : pg_tolower((unsigned char) *p));
	}
	*out = s.data;
	return p;
}

/* [schema.]name: *schema is left as it is when the name has none */
const char *
sift_conn_read_qualified(const char *p, char **schema, char **name, const char **err)
{
	char	   *first;

	if ((p = sift_conn_read_name(p, &first, err)) == NULL)
		return NULL;
	if (*p != '.')
	{
		*name = first;
		return p;
	}
	*schema = first;
	return sift_conn_read_name(p + 1, name, err);
}

/* One connection, from *pp to its end (a ';' or the end of the text); NULL with *err set when it does not parse */
static SiftConnSpec *
parse_one(const char **pp, const char **err)
{
	SiftConnSpec *s = palloc0(sizeof(SiftConnSpec));
	const char *p = sift_conn_skip_ws(*pp);

	if ((p = sift_conn_read_name(p, &s->fk, err)) == NULL)
		return NULL;
	p = sift_conn_skip_ws(p);
	if (strncmp(p, "->", 2) != 0)
	{
		*err = "expected '->' after the column of this index that holds the parent key";
		return NULL;
	}
	p = sift_conn_skip_ws(p + 2);
	if ((p = sift_conn_read_qualified(p, &s->parent_schema, &s->parent_table, err)) == NULL)
		return NULL;
	p = sift_conn_skip_ws(p);
	if (*p != '(')
	{
		*err = "expected '(' and the key column of the parent table after its name";
		return NULL;
	}
	if ((p = sift_conn_read_name(sift_conn_skip_ws(p + 1), &s->parent_key, err)) == NULL)
		return NULL;
	p = sift_conn_skip_ws(p);
	if (*p != ')')
	{
		*err = "expected ')' after the key column: the key is one column";
		return NULL;
	}
	*pp = sift_conn_skip_ws(p + 1);
	return s;
}

SiftConnSpecs *
sift_conn_parse(const char *text, const char **err)
{
	SiftConnSpecs *all = palloc0(sizeof(SiftConnSpecs));
	const char *p = text;

	if (strncmp(p, "auto:", 5) == 0)
	{
		all->automatic = true;
		p += 5;
	}
	for (;;)
	{
		SiftConnSpec *s;

		if (all->n == SIFT_CONN_MAX_CONNECTIONS)
		{
			*err = psprintf("too many connections (%d at most in an index)", SIFT_CONN_MAX_CONNECTIONS);
			return NULL;
		}
		if ((s = parse_one(&p, err)) == NULL)
			return NULL;
		for (int i = 0; i < all->n; i++)
			if (strcmp(all->c[i]->fk, s->fk) == 0)
			{
				*err = psprintf("column \"%s\" is connected twice: one connection for each column that holds a parent key", s->fk);
				return NULL;
			}
		all->c[all->n++] = s;
		p = sift_conn_skip_ws(p);
		if (*p == ';')
		{
			p++;
			continue;
		}
		if (*p != '\0')
		{
			*err = "unexpected text after the connection";
			return NULL;
		}
		break;
	}
	return all;
}

void
sift_conn_specs_free(SiftConnSpecs *all)
{
	for (int i = 0; i < all->n; i++)
	{
		SiftConnSpec *s = all->c[i];

		pfree(s->fk);
		if (s->parent_schema)
			pfree(s->parent_schema);
		pfree(s->parent_table);
		pfree(s->parent_key);
		pfree(s);
	}
	pfree(all);
}

/* The connections of the index, or NULL: the option is not set, or 'off' */
SiftConnSpecs *
sift_conn_specs(Relation child_index)
{
	const char *text = sift_col_options_connect(child_index);
	const char *err = NULL;
	SiftConnSpecs *s;

	if (text[0] == '\0' || strcmp(text, "off") == 0 || strcmp(text, "auto") == 0 || strcmp(text, "auto:") == 0)
		return NULL;
	s = sift_conn_parse(text, &err);
	if (s == NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid connect option \"%s\": %s", text, err)));
	return s;
}

/* The key column of the parent table that a connection of the child index names: InvalidAttrNumber when none names that table */
AttrNumber
sift_conn_parent_key(Relation child_index, Oid parent)
{
	SiftConnSpecs *specs = sift_conn_specs(child_index);
	AttrNumber	key = InvalidAttrNumber;

	for (int i = 0; specs != NULL && i < specs->n && key == InvalidAttrNumber; i++)
		if (sift_conn_relation_oid(child_index->rd_index->indrelid, specs->c[i]->parent_schema, specs->c[i]->parent_table, NoLock, true) == parent)
			key = get_attnum(parent, specs->c[i]->parent_key);
	if (specs != NULL)
		sift_conn_specs_free(specs);
	return key;
}

AttrNumber
sift_conn_index_column(Relation index, AttrNumber heap_att)
{
	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
		if (index->rd_index->indkey.values[i] == heap_att)
			return i + 1;
	return InvalidAttrNumber;
}

bool
sift_conn_integer_type(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID;
}

/* The dependencies of the child index on sift_col indexes that are not in keep: a connection that was changed or removed (the journal indexes of its scopes are kept by its scopes) */
static void
drop_stale_edges(Oid child, List *keep)
{
	SiftDependScan scan;
	SiftDependEdge e;
	List	   *stale = NIL;

	sift_depend_scan_begin(&scan, RelationRelationId, child, false);
	while (sift_depend_scan_next(&scan, &e))
		if (e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && !list_member_oid(keep, e.rel) && sift_col_is_index_oid(e.rel) && !sift_scope_is_journal(e.rel))
			stale = lappend_oid(stale, e.rel);
	sift_depend_scan_end(&scan);
	foreach_oid(old, stale)
		sift_undepend(RelationRelationId, child, DEPENDENCY_NORMAL, RelationRelationId, old);
	list_free(stale);
}

/* The oid of the table a declaration names: an unqualified name is in the schema of the table of the index, or of an ancestor partition (CREATE INDEX builds with a restricted search_path and a dump restores with an empty one) */
Oid
sift_conn_relation_oid(Oid index_table, const char *schema, const char *name, LOCKMODE lock, bool missing_ok)
{
	char	   *home = schema ? NULL : get_namespace_name(get_rel_namespace(index_table));
	RangeVar   *rv = makeRangeVar(schema ? (char *) schema : home, (char *) name, -1);
	bool		try_ancestors = schema == NULL && OidIsValid(index_table) && get_rel_relispartition(index_table);
	Oid			relid = RangeVarGetRelid(rv, lock, missing_ok || try_ancestors);

	pfree(rv);
	if (!OidIsValid(relid) && try_ancestors)
	{
		List	   *ancestors = get_partition_ancestors(index_table);

		foreach_oid(anc, ancestors)
		{
			char	   *ns = get_namespace_name(get_rel_namespace(anc));

			rv = makeRangeVar(ns, (char *) name, -1);
			relid = RangeVarGetRelid(rv, lock, true);
			pfree(rv);
			if (ns != NULL)
				pfree(ns);
			if (OidIsValid(relid))
				break;
		}
		list_free(ancestors);
		if (!OidIsValid(relid) && !missing_ok)
		{
			rv = makeRangeVar(home, (char *) name, -1);
			relid = RangeVarGetRelid(rv, lock, false);
			pfree(rv);
		}
	}
	if (home != NULL)
		pfree(home);
	return relid;
}

/* The parent index of each connection the option names, once for a parent two connections share: the dependency of the child on it (AccessShareLock keeps it from being dropped, and
 * holds out no ALTER or VACUUM of it while the child builds), or its journal when start */
static void
connect_each(Relation heap, Relation index, SiftConnSpecs *specs, bool start)
{
	List	   *seen = NIL;

	if (!sift_col_is_index(index) || heap->rd_rel->relam != HEAP_TABLE_AM_OID)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("connect: the index must be a sift_col index on a heap table"),
						errhint("Connect a sift_col index of a heap table to a sift_col index of another heap table.")));
	SiftConnParent refs[SIFT_CONN_MAX_CONNECTIONS];
	int			n = sift_conn_parents(heap, index, specs, refs);

	for (int i = 0; i < n; i++)
	{
		Relation	pindex = index_open(refs[i].index, start ? ShareUpdateExclusiveLock : AccessShareLock);

		if (start)
		{
			Relation	parent = table_open(refs[i].table, NoLock);

			(void) sift_conn_enable(parent, pindex, false, InvalidAttrNumber);
			table_close(parent, NoLock);
		}
		else
		{
			sift_conn_depend(index, pindex);
			seen = lappend_oid(seen, refs[i].index);
		}
		index_close(pindex, NoLock);
	}
	sift_conn_specs_free(specs);
	if (!start)
		drop_stale_edges(RelationGetRelid(index), seen);
	list_free(seen);
}

/*
 * CREATE INDEX, REINDEX and ALTER INDEX of a child index: finds the parent index of each connection the option names (the one that tracks the key) and makes the dependency of the
 * child on it, or removes the connections when the option is off or not set.
 */
void
sift_conn_resolve(Relation heap, Relation index)
{
	SiftConnSpecs *specs = sift_conn_specs(index);

	if (specs == NULL)
		drop_stale_edges(RelationGetRelid(index), NIL);
	else
		connect_each(heap, index, specs, false);
}

void
sift_conn_start(Relation heap, Relation index)
{
	SiftConnSpecs *specs = sift_conn_specs(index);

	if (specs != NULL)
		connect_each(heap, index, specs, true);
}

/* After ALTER INDEX of any option of a sift_col index: the connections follow the option */
void
sift_conn_alter(Relation index)
{
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);

	sift_conn_resolve(heap, index);
	sift_conn_start(heap, index);
	table_close(heap, NoLock);
}

int
sift_conn_leaves(Relation index, SiftColDef *defs, int n, int max, int *found, int *nconn)
{
	SiftConnSpecs *specs = sift_conn_specs(index);

	*nconn = 0;
	if (specs == NULL)
		return n;
	if (n + specs->n > Min(max, SIFT_COL_MAX_COLS))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("an index with connections holds at most %d columns", Min(max, SIFT_COL_MAX_COLS)),
						errhint("Leave out the columns the queries do not read, or create several indexes.")));
	for (int c = 0; c < specs->n; c++)
	{
		const SiftConnSpec *s = specs->c[c];
		AttrNumber	fk = sift_conn_index_column(index, get_attnum(index->rd_index->indrelid, s->fk));

		if (fk == InvalidAttrNumber)
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("connect: \"%s\" is not a column of this index", s->fk),
							errhint("Name the column of the index that holds the key of the parent table.")));
		found[c] = n;
		defs[n] = (SiftColDef) {.id = n,.parent = -1,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.flags = SIFT_COLD_FOUND,.attno = fk,
			.type = SIFT_COLT_BOOL,.path = psprintf("%s#found", s->fk)};
		n++;
		(*nconn)++;
	}
	sift_conn_specs_free(specs);
	return n;
}

int
sift_conn_find(Relation heap, Relation index, AttrNumber fk, Oid parent_relid, AttrNumber parent_key, int *found, Oid *parent_index)
{
	SiftConnSpecs *specs = sift_conn_specs(index);
	const SiftColIndexMeta *meta = sift_col_index_defs(index);

	for (int c = 0; specs != NULL && c < specs->n; c++)
	{
		const SiftConnSpec *s = specs->c[c];
		Relation	parent;
		char	   *flag = psprintf("%s#found", s->fk);

		if (sift_conn_index_column(index, get_attnum(RelationGetRelid(heap), s->fk)) != fk ||
			sift_conn_relation_oid(RelationGetRelid(heap), s->parent_schema, s->parent_table, NoLock, false) != parent_relid || get_attnum(parent_relid, s->parent_key) != parent_key)
			continue;
		for (int i = 0; i < meta->ncols; i++)
			if ((meta->cols[i].flags & SIFT_COLD_FOUND) && strcmp(meta->cols[i].path, flag) == 0)
				*found = i;
		*parent_index = sift_conn_route_serving(heap, index, s, &parent);
		table_close(parent, NoLock);
		return OidIsValid(*parent_index) ? c : -1;
	}
	return -1;
}

char *
sift_conn_text(const SiftConnSpec *s)
{
	StringInfoData t;

	initStringInfo(&t);
	appendStringInfo(&t, "%s -> ", quote_identifier(s->fk));
	if (s->parent_schema)
		appendStringInfo(&t, "%s.", quote_identifier(s->parent_schema));
	appendStringInfo(&t, "%s(%s)", quote_identifier(s->parent_table), quote_identifier(s->parent_key));
	return t.data;
}

/* ---- automatic connections: the validated foreign keys of the table (docs/COL-CONNECT.md) ---- */

bool		sift_col_auto_connect = true;

/* Whether the table has a sift_col index at all: a foreign key that does not connect to one is worth a word only then */
static bool
has_sift_index(Relation table)
{
	bool		found = false;

	foreach_oid(ioid, RelationGetIndexList(table))
	{
		Relation	idx = index_open(ioid, AccessShareLock);

		found |= sift_col_is_index(idx);
		index_close(idx, AccessShareLock);
	}
	return found;
}

/*
 * The connection a foreign key gives, or NULL with *why set to the reason there is none, and *say when the reason is one a user would expect to be told (the parent has a sift_col
 * index, and the foreign key is for this index): one validated column of this index that holds an integer, the key of a heap table that has a sift_col index tracking it. The
 * columns of the parent are read from its own index by the join.
 */
static SiftConnSpec *
auto_one(Relation heap, Relation index, const ForeignKeyCacheInfo *fk, char **conname, const char **why, bool *say)
{
	HeapTuple	tup = SearchSysCache1(CONSTROID, ObjectIdGetDatum(fk->conoid));
	Form_pg_constraint con;
	Relation	parent;
	SiftConnSpec *s;
	AttrNumber	fkatt = fk->conkey[0],
				key = fk->confkey[0];
	bool		valid;

	SIFT_INVARIANT(HeapTupleIsValid(tup), "sift_col: no pg_constraint row for %u", fk->conoid);
	con = (Form_pg_constraint) GETSTRUCT(tup);
	*conname = pstrdup(NameStr(con->conname));
	valid = con->convalidated;
	ReleaseSysCache(tup);
	*say = false;
	if (fk->confrelid == RelationGetRelid(heap))
		*why = "it references its own table";
	else
	{
		bool		inside = false;

		for (int i = 0; i < fk->nkeys; i++)
			inside |= sift_conn_index_column(index, fk->conkey[i]) != InvalidAttrNumber;
		if (!inside)
			*why = "its columns are not in the index";
	}
	if (*why)
		return NULL;
	parent = table_open(fk->confrelid, AccessShareLock);
	if (parent->rd_rel->relkind != RELKIND_RELATION || parent->rd_rel->relam != HEAP_TABLE_AM_OID)
		*why = "the referenced table is not a plain heap table";
	else if (!has_sift_index(parent))
		*why = "the referenced table has no sift_col index";
	if (*why)
	{
		table_close(parent, NoLock);
		return NULL;
	}
	*say = true;
	if (fk->nkeys != 1)
		*why = "it has more than one column";
	else if (sift_conn_index_column(index, fkatt) == InvalidAttrNumber)
		*why = "its column is not in the index";
	else if (!valid)
		*why = "it is not validated";
	else if (!sift_conn_integer_type(TupleDescAttr(RelationGetDescr(heap), fkatt - 1)->atttypid))
		*why = "its column is not an int2, int4 or int8";
	else if (!sift_conn_integer_type(TupleDescAttr(RelationGetDescr(parent), key - 1)->atttypid))
		*why = "the referenced column is not an int2, int4 or int8";
	else if (!OidIsValid(sift_conn_serving_index(parent, key, sift_col_format_major(index))))
		*why = "no sift_col index of the referenced table in the format of this index is ready and tracks the referenced column";
	if (*why)
	{
		table_close(parent, NoLock);
		return NULL;
	}
	s = palloc0(sizeof(SiftConnSpec));
	s->fk = get_attname(RelationGetRelid(heap), fkatt, false);
	s->parent_schema = parent->rd_rel->relnamespace == heap->rd_rel->relnamespace ? NULL : get_namespace_name(parent->rd_rel->relnamespace);
	s->parent_table = pstrdup(RelationGetRelationName(parent));
	s->parent_key = get_attname(RelationGetRelid(parent), key, false);
	table_close(parent, NoLock);
	return s;
}

void
sift_conn_auto(Relation heap, Relation index)
{
	const char *opt = sift_col_options_connect(index);
	StringInfoData text;
	Bitmapset  *used = NULL;
	int			n = 0;

	if (!sift_col_is_index(index) || heap->rd_rel->relam != HEAP_TABLE_AM_OID || (opt[0] == '\0' ? !sift_col_auto_connect : strcmp(opt, "auto") != 0))
		return;
	initStringInfo(&text);
	foreach_ptr(ForeignKeyCacheInfo, fk, RelationGetFKeyList(heap))
	{
		const char *why = NULL;
		char	   *conname;
		SiftConnSpec *s;
		bool		say;

		if (n == SIFT_CONN_MAX_CONNECTIONS || bms_is_member(fk->conkey[0], used))
			continue;
		s = auto_one(heap, index, fk, &conname, &why, &say);
		if (s == NULL)
		{
			if (say)
				ereport(NOTICE, (errmsg("sift_col index \"%s\": foreign key \"%s\" is not connected: %s", sift_col_final_name(index), conname, why)));
			else
				ereport(DEBUG1, (errmsg("sift_col index \"%s\": foreign key \"%s\" is not connected: %s", sift_col_final_name(index), conname, why)));
			continue;
		}
		used = bms_add_member(used, fk->conkey[0]);
		appendStringInfo(&text, "%s%s", n++ ? "; " : "", sift_conn_text(s));
		ereport(NOTICE, (errmsg("sift_col index \"%s\" connected to %s(%s) through foreign key \"%s\"", sift_col_final_name(index),
								quote_identifier(s->parent_table), quote_identifier(s->parent_key), conname),
						 errhint("connect = 'off' on the index turns it off.")));
	}
	if (n > 0)
		sift_col_set_option(index, "connect", psprintf("auto: %s", text.data));
}

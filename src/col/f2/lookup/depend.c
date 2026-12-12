#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/reloptions.h"
#include "access/table.h"
#include "catalog/dependency.h"
#include "catalog/index.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "storage/lmgr.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "col/am/int.h"
#include "col/api/journal.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/decl.h"
#include "core/catalog.h"
#include "core/depend.h"
#include "core/restrict.h"

static bool
native_table_ref(Node *node, void *context)
{
	if (node == NULL)
		return false;
	if (IsA(node, Const))
	{
		Const	   *c = castNode(Const, node);

		return c->consttype == REGCLASSOID && !c->constisnull && DatumGetObjectId(c->constvalue) == *(Oid *) context;
	}
	return expression_tree_walker(node, native_table_ref, context);
}

typedef struct OldLookupDeps
{
	Oid         table[2];
	Oid         fact;
	Node       *predicate;
	Node       *expressions;
	bool        standalone;
} OldLookupDeps;

static bool
old_lookup_dependency(Oid relid, const OldLookupDeps *old)
{
	sift_phase_visit(sift_resource_id(col_lookup_alter, old_lookup_dependency_visits, count));
	Oid         table = old->standalone ? IndexGetRelation(relid, true) : InvalidOid;
	bool        matches = false;

	for (int i = 0; i < lengthof(old->table); i++)
		matches |= OidIsValid(old->table[i]) && (relid == old->table[i] || (table != old->fact && table == old->table[i]));
	return matches && !native_table_ref(old->predicate, &relid) && !native_table_ref(old->expressions, &relid);
}

static void
clear_lookup_columns(Relation index, const OldLookupDeps *old)
{
	sift_phase_visit(sift_resource_id(col_lookup_alter, clear_lookup_columns_visits, count));
	Relation	catalog = table_open(DependRelationId, RowExclusiveLock);
	ScanKeyData keys[2];
	SysScanDesc scan;
	HeapTuple	tuple;

	ScanKeyInit(&keys[0], Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
	ScanKeyInit(&keys[1], Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid(index)));
	scan = systable_beginscan(catalog, DependDependerIndexId, true, NULL, lengthof(keys), keys);
	while (HeapTupleIsValid(tuple = systable_getnext(scan)))
	{
		Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tuple);

		if (d->refclassid == RelationRelationId && d->deptype == DEPENDENCY_NORMAL && d->objsubid == 0 &&
			d->refobjid != index->rd_index->indrelid &&
			(d->refobjsubid > 0 || (old != NULL && old_lookup_dependency(d->refobjid, old))))
			sift_cat_delete(catalog, &tuple->t_self);
	}
	systable_endscan(scan);
	table_close(catalog, RowExclusiveLock);
}

static void
depend_on_lookup(Relation index, const SiftListLookupResolved *r)
{
	sift_phase_visit(sift_resource_id(col_lookup_alter, depend_on_lookup_visits, count));
	ObjectAddress from;
	ObjectAddress to;
	AttrNumber	entity[] = {r->entity_pk, r->entity_attr};
	AttrNumber	lookup[] = {r->lk_attr, r->key[0], r->key[1], r->out[0], r->out[1]};
	List	   *columns = r->where_columns;
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	List	   *unique = list_make1_oid(r->unique);
	Oid			journal_keys[lengthof(r->journal)];
	AttrNumber	key;

	for (int i = 0; i < lengthof(r->journal); i++)
	{
		journal_keys[i] = sift_f2_journal_key(r->heap[i], r->journal[i], &key);
		unique = list_append_unique_oid(unique, journal_keys[i]);
	}
	foreach_oid(oid, unique)
		LockRelationOid(oid, AccessShareLock);
	if (sift_col_row_key_unique(r->heap[0], r->entity_pk) != r->unique)
		ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("list_lookup entity key must be unique")));
	for (int i = 0; i < lengthof(r->journal); i++)
		if (sift_f2_journal_key(r->heap[i], r->journal[i], &key) != journal_keys[i])
			ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("list_lookup journal key changed during binding")));

	ObjectAddressSet(from, RelationRelationId, RelationGetRelid(index));
	foreach_oid(oid, unique)
	{
		ObjectAddressSet(to, RelationRelationId, oid);
		sift_depend(&from, &to, DEPENDENCY_NORMAL);
	}
	list_free(unique);
	for (int i = 0; i < lengthof(entity); i++)
	{
		ObjectAddressSubSet(to, RelationRelationId, RelationGetRelid(r->heap[0]), entity[i]);
		sift_depend(&from, &to, DEPENDENCY_NORMAL);
	}
	for (int i = 0; i < lengthof(lookup); i++)
		if (lookup[i])
		{
			Form_pg_attribute a = TupleDescAttr(RelationGetDescr(r->heap[1]), lookup[i] - 1);

			columns = lappend(columns, makeVar(1, lookup[i], a->atttypid, a->atttypmod, a->attcollation, 0));
		}
	rte->rtekind = RTE_RELATION;
	rte->relid = RelationGetRelid(r->heap[1]);
	sift_depend_expr(&from, (Node *) columns, list_make1(rte), DEPENDENCY_NORMAL);
	for (int i = 0; i < lengthof(r->journal); i++)
		sift_conn_depend(index, r->journal[i]);
}

void
sift_list_lookup_ddl(const SiftListLookupSource *source)
{
	SiftListLookupResolved r = {0};

	if (source->decl != NULL && sift_list_lookup_resolve(source, &r, true, NULL) == SIFT_LOOKUP_OK)
	{
		clear_lookup_columns(source->index, NULL);
		depend_on_lookup(source->index, &r);
	}
	sift_list_lookup_resolved_close(&r, NoLock);
}

void
sift_list_lookup_reset(Relation index, Datum before)
{
	sift_phase_visit(sift_resource_id(col_lookup_alter, list_lookup_reset_visits, count));
	const char *lookup = NULL;
	const char *unnest = NULL;
	const char *current;
	SiftListLookupDecl *d;
	OldLookupDeps deps;

	foreach_ptr(DefElem, option, untransformRelOptions(before))
	{
		if (strcmp(option->defname, "list_lookup") == 0)
			lookup = defGetString(option);
		else if (strcmp(option->defname, "unnest") == 0)
			unnest = defGetString(option);
	}
	if (lookup == NULL)
		return;
	current = sift_list_lookup_option(index);
	if (current != NULL && strcmp(lookup, current) == 0)
		return;
	d = sift_list_lookup_parse(lookup, unnest);
	deps = (OldLookupDeps) {.predicate = sift_list_lookup_raw_index_expr(index, Anum_pg_index_indpred),
		.expressions = sift_list_lookup_raw_index_expr(index, Anum_pg_index_indexprs),.fact = index->rd_index->indrelid,
		.standalone = index->rd_rel->relam == sift_catalog()->preagg_am};
	for (int i = 0; i < lengthof(deps.table); i++)
		deps.table[i] = sift_conn_relation_oid(deps.fact, d->schema[i], d->relation[i], NoLock, true);
	clear_lookup_columns(index, &deps);
}

void
sift_list_lookup_journal_alter(Relation index, Datum before)
{
	sift_phase_visit(sift_resource_id(col_lookup_alter, list_lookup_journal_alter_visits, count));
	const SiftColOptions *old = (const SiftColOptions *) am_col_amoptions(before, false);
	const char *key = old && old->track_changes ? GET_STRING_RELOPTION(old, track_changes) : "auto";
	SiftDependScan scan;
	SiftDependEdge e;

	if (strcmp(key, sift_col_options_row_key(index)) == 0)
		return;
	sift_depend_scan_begin(&scan, RelationRelationId, RelationGetRelid(index), true);
	while (sift_depend_scan_next(&scan, &e))
	{
		Relation	user;

		if (e.deptype != DEPENDENCY_NORMAL || e.subid || e.rel_subid ||
			(!sift_col_is_index_oid(e.rel) && sift_relid_relam(e.rel) != sift_catalog()->preagg_am) ||
			IndexGetRelation(e.rel, true) == index->rd_index->indrelid)
			continue;
		if (!sift_list_lookup_open_index(e.rel, false, &user))
			ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE),
							errmsg("could not lock dependent index \"%s\"", get_rel_name(e.rel))));
		if (!user)
			continue;
		if (sift_list_lookup_option(user))
			ereport(ERROR, (errcode(ERRCODE_DEPENDENT_OBJECTS_STILL_EXIST),
							errmsg("cannot change track_changes on list_lookup journal \"%s\"", RelationGetRelationName(index)),
							errdetail("Index \"%s\" depends on this journal.", RelationGetRelationName(user))));
		index_close(user, AccessShareLock);
	}
	sift_depend_scan_end(&scan);
}

void
sift_list_lookup_check_type(Oid heap, const char *col)
{
	sift_phase_visit(sift_resource_id(col_lookup_alter, list_lookup_check_type_visits, count));
	AttrNumber	att = get_attnum(heap, col);
	SiftDependScan scan;
	SiftDependEdge e;

	if (!AttributeNumberIsValid(att))
		return;
	sift_depend_scan_begin(&scan, RelationRelationId, heap, true);
	while (sift_depend_scan_next(&scan, &e))
		if (e.subid == att && e.deptype == DEPENDENCY_NORMAL && e.rel_subid == 0 &&
			(sift_col_is_index_oid(e.rel) || sift_relid_relam(e.rel) == sift_catalog()->preagg_am) &&
			IndexGetRelation(e.rel, true) != heap)
			ereport(ERROR, (errcode(ERRCODE_DEPENDENT_OBJECTS_STILL_EXIST),
							errmsg("cannot alter type of a column used by list_lookup"),
							errdetail("Index %s depends on column \"%s\".", get_rel_name(e.rel), col)));
	sift_depend_scan_end(&scan);
}

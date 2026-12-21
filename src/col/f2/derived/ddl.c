#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/objectaccess.h"
#include "catalog/partition.h"
#include "catalog/pg_inherits.h"
#include "commands/defrem.h"
#include "executor/spi.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "col/f2/derived/derived.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/restrict.h"

void
sift_derived_set_options(Relation index, const List *cmds)
{
	Oid         oid = RelationGetRelid(index);
	Relation    catalog = table_open(RelationRelationId, RowExclusiveLock);
	HeapTuple   old = SearchSysCacheLocked1(RELOID, ObjectIdGetDatum(oid));
	bool        isnull;
	Datum       options;
	HeapTuple   tuple;
	Datum       values[Natts_pg_class] = {0};
	bool        nulls[Natts_pg_class] = {false};
	bool        replace[Natts_pg_class] = {false};

	if (!HeapTupleIsValid(old))
		sift_rel_missing(oid);
	options = SysCacheGetAttr(RELOID, old, Anum_pg_class_reloptions, &isnull);

	if (isnull)
		options = (Datum) 0;
	foreach_node(AlterTableCmd, cmd, cmds)
		options = transformRelOptions(options, (List *) cmd->def, NULL, NULL, false, cmd->subtype == AT_ResetRelOptions);
	(void) index_reloptions(index->rd_indam->amoptions, options, true);
	values[Anum_pg_class_reloptions - 1] = options;
	nulls[Anum_pg_class_reloptions - 1] = options == (Datum) 0;
	replace[Anum_pg_class_reloptions - 1] = true;
	tuple = heap_modify_tuple(old, RelationGetDescr(catalog), values, nulls, replace);
	sift_cat_update(catalog, tuple);
	UnlockTuple(catalog, &old->t_self, InplaceUpdateTupleLock);
	InvokeObjectPostAlterHook(RelationRelationId, oid, 0);
	heap_freetuple(tuple);
	ReleaseSysCache(old);
	table_close(catalog, RowExclusiveLock);
	CommandCounterIncrement();
}

static List *
set_option(List *options, const char *name, const char *value)
{
	AlterTableCmd *cmd = makeNode(AlterTableCmd);

	cmd->subtype = AT_SetRelOptions;
	cmd->def = (Node *) list_make1(makeDefElem(pstrdup(name), (Node *) makeString(pstrdup(value)), -1));
	return lappend(options, cmd);
}

static Oid
pinned_base(Relation heap, Relation index)
{
	const char *name = sift_derived_base_name(index);

	return name != NULL ? sift_derived_named_base(heap, name) : InvalidOid;
}

void
sift_derived_localize_base(Relation index)
{
	const char *name = sift_derived_base_name(index);
	Relation    heap;
	Oid         base;
	char       *local;

	if (name == NULL)
		return;
	heap = table_open(sift_rel_must_exist(index->rd_index->indrelid), NoLock);
	base = index->rd_rel->relkind == RELKIND_PARTITIONED_INDEX
		? sift_derived_partition_base(pinned_base(heap, index), heap)
		: sift_derived_base_oid(heap, RelationGetRelid(index));
	local = OidIsValid(base) ? sift_rel_name(base) : NULL;
	if (local != NULL && strcmp(name, local) != 0)
		sift_derived_set_options(index, set_option(NIL, "base", local));
	table_close(heap, NoLock);
}

static char *
qualified_index(Oid oid)
{
	return quote_qualified_identifier(sift_namespace_name(get_rel_namespace(oid)), sift_rel_name(oid));
}

static void
attach_base(Oid parent, Oid child)
{
	char       *sql = psprintf("ALTER INDEX %s ATTACH PARTITION %s", qualified_index(parent), qualified_index(child));

	SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "connect for base index attachment");
	SIFT_INVARIANT(SPI_execute(sql, false, 0) == SPI_OK_UTILITY, "attach the partition of the base index");
	SIFT_INVARIANT(SPI_finish() == SPI_OK_FINISH, "finish base index attachment");
}

static void
check_same_options(Relation parent, Relation child)
{
	StringInfoData pspec;
	StringInfoData cspec;

	initStringInfo(&pspec);
	initStringInfo(&cspec);
	sift_derived_ops(parent)->hash_options(parent, &pspec);
	sift_derived_ops(child)->hash_options(child, &cspec);
	if (pspec.len != cspec.len || memcmp(pspec.data, cspec.data, pspec.len) != 0)
		ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION),
						errmsg("derived index \"%s\" definition does not match parent index \"%s\"",
							   RelationGetRelationName(child), RelationGetRelationName(parent))));
	pfree(pspec.data);
	pfree(cspec.data);
}

void
sift_derived_sync_parent_depend(Relation index)
{
	Relation    heap = table_open(sift_rel_must_exist(index->rd_index->indrelid), NoLock);
	Oid         old = sift_derived_base_oid(heap, RelationGetRelid(index));
	Oid         baseoid = pinned_base(heap, index);

	if (OidIsValid(baseoid))
	{
		Relation    base = index_open(baseoid, AccessShareLock);

		sift_derived_depend(index, old, base);
		index_close(base, AccessShareLock);
	}
	table_close(heap, NoLock);
}

static void
sync_partition(Relation parent, Oid oid, Oid parent_base, SiftDerivedRefresh refresh, bool attach)
{
	static const char *const policies[] = {
		[SIFT_DERIVED_ASYNC] = "async", [SIFT_DERIVED_VACUUM] = "vacuum", [SIFT_DERIVED_MANUAL] = "manual"
	};
	Oid         heapoid = IndexGetRelation(oid, false);
	Relation    heap = table_open(sift_rel_must_exist(heapoid), AccessShareLock);
	Relation    index = index_open(sift_rel_must_exist(oid), ShareUpdateExclusiveLock);
	bool        partitioned = index->rd_rel->relkind == RELKIND_PARTITIONED_INDEX;
	Oid         base = InvalidOid;
	List       *options = NIL;

	check_stack_depth();
	check_same_options(parent, index);
	if (OidIsValid(parent_base))
	{
		const char *name = sift_derived_base_name(index);
		const char *local;

		Oid         bound = partitioned ? sift_derived_partition_base(pinned_base(heap, index), heap) : sift_derived_base_oid(heap, oid);

		base = sift_derived_partition_base(parent_base, heap);
		if (!OidIsValid(base) && attach && OidIsValid(bound))
		{
			attach_base(parent_base, bound);
			base = bound;
		}
		if (!OidIsValid(base) || (!partitioned && bound != base))
			ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION),
							errmsg("derived index \"%s\" must bind to a partition of base index \"%s\"",
								   RelationGetRelationName(index), sift_rel_name(parent_base))));
		local = sift_rel_name(base);
		if (name == NULL || strcmp(name, local) != 0)
			options = set_option(options, "base", local);
	}
	else if (partitioned)
		base = pinned_base(heap, index);
	if (sift_derived_refresh_mode(index) != refresh)
		options = set_option(options, "refresh", policies[refresh]);
	if (options != NIL)
	{
		sift_derived_set_options(index, options);
		if (!partitioned && sift_derived_needs_refresh(heap, index))
			sift_derived_request(index);
	}
	if (partitioned)
	{
		List       *children = find_inheritance_children(oid, NoLock);

		foreach_oid(child, children)
			sync_partition(index, child, base, refresh, attach);
		list_free(children);
	}
	index_close(index, NoLock);
	table_close(heap, AccessShareLock);
}

static void
sync_attached(Relation parent, Oid child, bool attach)
{
	Relation    heap = table_open(sift_rel_must_exist(parent->rd_index->indrelid), NoLock);
	Oid         named = pinned_base(heap, parent);
	Oid         base = sift_derived_partition_base(named, heap);
	SiftDerivedRefresh refresh = sift_derived_refresh_mode(parent);

	if (sift_derived_base_name(parent) != NULL && !OidIsValid(base))
		ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION),
						errmsg("derived index \"%s\" must bind to a local base index \"%s\"",
							   RelationGetRelationName(parent), sift_derived_base_name(parent))));
	sync_partition(parent, child, base, refresh, attach);
	table_close(heap, NoLock);
}

static void
sync_table_partition(RangeVar *name, bool attaching)
{
	Oid         oid = RangeVarGetRelid(name, NoLock, false);
	Relation    heap = table_open(sift_rel_must_exist(oid), NoLock);

	foreach_oid(indexoid, RelationGetIndexList(heap))
		if (sift_am_oid_is_derived(sift_relid_relam(indexoid)))
		{
			Relation    index = index_open(indexoid, AccessShareLock);

			if (attaching && index->rd_rel->relispartition)
			{
				Relation    parent = index_open(get_partition_parent(indexoid, false), NoLock);

				sync_attached(parent, indexoid, false);
				index_close(parent, NoLock);
			}
			else if (!attaching)
				sift_derived_localize_base(index);
			index_close(index, NoLock);
		}
	table_close(heap, NoLock);
}

void
sift_derived_sync_index_partitions(Oid oid)
{
	Relation    parent = index_open(oid, NoLock);
	List       *children = find_inheritance_children(oid, NoLock);

	sift_derived_sync_parent_depend(parent);
	foreach_oid(child, children)
		sync_attached(parent, child, false);
	list_free(children);
	index_close(parent, NoLock);
}

void
sift_derived_partition_ddl(Node *stmt)
{
	if (IsA(stmt, CreateStmt) && castNode(CreateStmt, stmt)->partbound != NULL)
		sync_table_partition(castNode(CreateStmt, stmt)->relation, true);
	else if (IsA(stmt, AlterTableStmt))
	{
		AlterTableStmt *alter = castNode(AlterTableStmt, stmt);

		foreach_node(AlterTableCmd, cmd, alter->cmds)
			if (cmd->subtype == AT_AttachPartition)
			{
				RangeVar   *name = castNode(PartitionCmd, cmd->def)->name;

				if (alter->objtype == OBJECT_INDEX)
				{
					Oid         parent = RangeVarGetRelid(alter->relation, NoLock, false);

					if (sift_am_oid_is_derived(sift_relid_relam(parent)))
					{
						Relation    index = index_open(sift_rel_must_exist(parent), NoLock);

						sync_attached(index, RangeVarGetRelid(name, NoLock, false), true);
						index_close(index, NoLock);
					}
				}
				else
					sync_table_partition(name, true);
			}
			else if (cmd->subtype == AT_DetachPartition || cmd->subtype == AT_DetachPartitionFinalize)
				sync_table_partition(castNode(PartitionCmd, cmd->def)->name, false);
	}
}

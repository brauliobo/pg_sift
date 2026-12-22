#include "postgres.h"

#include "access/attmap.h"
#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/sysattr.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/partition.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "common/hashfn.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/lmgr.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/varlena.h"
#include "utils/lsyscache.h"

#include "col/api/rel.h"
#include "core/derived.h"
#include "col/f2/derived/derived.h"
#include "col/f2/preagg/am.h"
#include "col/scope/scope.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/inspect.h"
#include "core/meta_peek.h"
#include "core/page_io.h"
#include "core/quarantine/quarantine.h"
#include "core/restrict.h"

SiftAmKind
sift_derived_kind(Oid am)
{
	const SiftCatalog *catalog;

	if (!OidIsValid(am))
		return 0;
	catalog = sift_catalog();
	if (am == catalog->proj_am)
		return SIFT_AM_PROJ;
	if (am == catalog->preagg_am)
		return SIFT_AM_PREAGG;
	if (am == catalog->scope_am)
		return SIFT_AM_SCOPE;
	return 0;
}

bool
sift_am_oid_is_derived(Oid am)
{
	return sift_am_is_derived(sift_derived_kind(am));
}

static bool
map_leaves(Relation heap, SiftDerivedBase *base)
{
	int         natts = RelationGetDescr(heap)->natts;
	int         bit = -1;

	memset(base->leaf, -1, (natts + 1) * sizeof(*base->leaf));
	for (int a = 1; a <= base->store->natts; a++)
	{
		AttrNumber  att = base->rel == heap ? a : base->rel->rd_index->indkey.values[a - 1];

		if (att > 0)
			base->leaf[att] = base->store->att_first[a];
	}
	while ((bit = bms_next_member(base->required, bit)) >= 0)
	{
		int         att = bit + FirstLowInvalidHeapAttributeNumber;

		if (att <= 0 || base->leaf[att] < 0)
			return false;
	}
	return true;
}

typedef struct BaseReject
{
	int			code;
	char	   *msg;
	char	   *detail;
	char	   *hint;
} BaseReject;

#define REJECT_BASE(reject, c, m, d, h) do { \
	if ((reject) != NULL) { \
		(reject)->code = (c); \
		(reject)->msg = (m); \
		(reject)->detail = (d); \
		(reject)->hint = (h); \
	} \
	return false; \
} while (0)

static char *required_columns(Relation heap, const Bitmapset *required, const int16 *leaf);

static bool
covering(Relation heap, Relation index, SiftDerivedBase *base, List *predicate, BaseReject *reject)
{
	SiftMetaPeek peek;
	const SiftDerivedOps *ops = sift_derived_ops(index);

	if (base->rel != heap && (!base->rel->rd_index->indisvalid || !base->rel->rd_index->indisready))
		REJECT_BASE(reject, ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
					psprintf("base index \"%s\" is not valid", RelationGetRelationName(base->rel)),
					NULL,
					psprintf("REINDEX INDEX %s rebuilds it before binding a derived index.", sift_index_ident(base->rel)));
	peek = sift_meta_peek_format(base->rel);
	if ((peek.flags & SIFT_META_QUARANTINED) != 0 || (base->rel != heap && sift_index_out(base->rel, peek.flags)))
	{
		if (reject != NULL)
		{
			char	   *reason = base->rel != heap ? sift_quarantine_reason(base->rel) : NULL;

			reject->code = ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE;
			reject->msg = psprintf("base index \"%s\" is quarantined", RelationGetRelationName(base->rel));
			reject->detail = reason != NULL ? psprintf("Quarantine reason: %s", reason) : NULL;
			reject->hint = psprintf("REINDEX INDEX %s puts it back in service.", sift_index_ident(base->rel));
		}
		return false;
	}
	if (peek.status == SIFT_FMT_KNOWN && peek.major != SIFT_FORMAT2_MAJOR)
		REJECT_BASE(reject, ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
					psprintf("base index \"%s\" is Format %u.%u, not Format 2", RelationGetRelationName(base->rel), peek.major, peek.minor),
					NULL,
					psprintf("REINDEX INDEX CONCURRENTLY %s upgrades it to Format 2.", sift_index_ident(base->rel)));
	if (peek.status != SIFT_FMT_KNOWN)
		REJECT_BASE(reject, ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
					psprintf("base index \"%s\" is not a readable Format 2 index", RelationGetRelationName(base->rel)),
					NULL,
					psprintf("REINDEX INDEX %s rebuilds it in Format 2.", sift_index_ident(base->rel)));
	if (base->rel != heap)
	{
		List       *where = RelationGetIndexPredicate(base->rel);

		if (sift_col_rel(base->rel)->stale)
			REJECT_BASE(reject, ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
						psprintf("base index \"%s\" is stale", RelationGetRelationName(base->rel)),
						NULL,
						psprintf("REINDEX INDEX %s rebuilds it for the current table schema.", sift_index_ident(base->rel)));
		if (where != NIL && !predicate_implied_by(where, predicate, false))
			REJECT_BASE(reject, ERRCODE_INVALID_OBJECT_DEFINITION,
						psprintf("base index \"%s\" does not cover the derived index predicate", RelationGetRelationName(base->rel)),
						pstrdup("The base index predicate must imply every row that satisfies the derived index predicate."),
						NULL);
	}
	base->store = sift_f2_store_open(base->rel);
	if (!map_leaves(heap, base))
		REJECT_BASE(reject, ERRCODE_INVALID_OBJECT_DEFINITION,
					psprintf("base index \"%s\" does not store column %s", RelationGetRelationName(base->rel), required_columns(heap, base->required, base->leaf)),
					psprintf("The derived index requires %s.", required_columns(heap, base->required, NULL)),
					NULL);
	if (ops->covers != NULL && !ops->covers(index, base))
		REJECT_BASE(reject, ERRCODE_INVALID_OBJECT_DEFINITION,
					psprintf("base index \"%s\" does not cover derived index \"%s\"", RelationGetRelationName(base->rel), RelationGetRelationName(index)),
					psprintf("The base must store %s and cover every row that satisfies the derived index predicate.", required_columns(heap, base->required, NULL)),
					NULL);
	return true;
}

static int
order_prefix(Relation index, const SiftDerivedBase *base)
{
	int         n = 0;

	for (; n < Min(base->store->nkey, IndexRelationGetNumberOfKeyAttributes(index)); n++)
	{
		AttrNumber  att = index->rd_index->indkey.values[n];
		uint8       flags = base->store->spec.sort_flags[n];
		int16       opts = index->rd_indoption[n];

		if (att <= 0 || base->leaf[att] != base->store->key_cols[n] ||
			((flags & SIFT_KEY_DESC) != 0) != ((opts & INDOPTION_DESC) != 0) ||
			((flags & SIFT_KEY_NULLS_FIRST) != 0) != ((opts & INDOPTION_NULLS_FIRST) != 0))
			break;
	}
	return n;
}

static char *
required_columns(Relation heap, const Bitmapset *required, const int16 *leaf)
{
	StringInfoData list;
	int         bit = -1;

	initStringInfo(&list);
	while ((bit = bms_next_member(required, bit)) >= 0)
	{
		int         att = bit + FirstLowInvalidHeapAttributeNumber;

		if (leaf != NULL && att > 0 && leaf[att] >= 0)
			continue;
		appendStringInfo(&list, "%s%s", list.len == 0 ? "" : ", ",
						 att > 0 ? quote_identifier(NameStr(TupleDescAttr(RelationGetDescr(heap), att - 1)->attname)) : "whole row or system column");
	}
	return list.data;
}

Oid
sift_derived_base_oid(Relation heap, Oid indexoid)
{
	Relation    deps;
	ScanKeyData key[2];
	SysScanDesc scan;
	HeapTuple   tup;
	List       *heap_indexes;
	Oid         base = InvalidOid;

	if (heap->rd_rel->relam == sift_catalog()->tbl_am)
		return RelationGetRelid(heap);
	heap_indexes = RelationGetIndexList(heap);
	deps = table_open(DependRelationId, AccessShareLock);
	ScanKeyInit(&key[0], Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
	ScanKeyInit(&key[1], Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(indexoid));
	scan = systable_beginscan(deps, DependDependerIndexId, true, NULL, lengthof(key), key);
	while (HeapTupleIsValid(tup = systable_getnext(scan)))
	{
		const Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);

		if (d->deptype == DEPENDENCY_NORMAL && d->objsubid == 0 && d->refclassid == RelationRelationId &&
			d->refobjsubid == 0 && d->refobjid != indexoid &&
			list_member_oid(heap_indexes, d->refobjid) &&
			sift_relid_relam(d->refobjid) == sift_catalog()->col_am)
		{
			base = d->refobjid;
			break;
		}
	}
	systable_endscan(scan);
	table_close(deps, AccessShareLock);
	list_free(heap_indexes);
	return base;
}

bool
sift_derived_has_preagg(Relation base)
{
	const Oid	am = sift_catalog()->preagg_am;
	const Oid	baseoid = RelationGetRelid(base);
	Relation	heap = table_open(sift_rel_must_exist(base->rd_index->indrelid), AccessShareLock);
	bool		found = false;

	foreach_oid(oid, RelationGetIndexList(heap))
		if (sift_relid_relam(oid) == am && sift_derived_base_oid(heap, oid) == baseoid)
		{
			found = true;
			break;
		}
	table_close(heap, AccessShareLock);
	return found;
}

#define DERIVED_BASE_CACHE_SIZE 64

typedef struct DerivedPlanBase
{
	Oid			index;
	Oid			heap;
	Oid			base;
	uint64		inval;
	CommandId	cid;
	bool		valid;
} DerivedPlanBase;

Oid
sift_derived_plan_base_oid(Relation heap, Oid indexoid)
{
	static DerivedPlanBase ring[DERIVED_BASE_CACHE_SIZE];
	static int	next_slot;
	const Oid	heapoid = RelationGetRelid(heap);
	const uint64 inval = SharedInvalidMessageCounter;
	const CommandId cid = GetCurrentCommandId(false);
	Oid			base;

	for (int i = 0; i < DERIVED_BASE_CACHE_SIZE; i++)
		if (ring[i].valid && ring[i].index == indexoid && ring[i].heap == heapoid &&
			ring[i].inval == inval && ring[i].cid == cid)
			return ring[i].base;
	base = sift_derived_base_oid(heap, indexoid);
	for (int i = 0; i < DERIVED_BASE_CACHE_SIZE; i++)
		if (ring[i].valid && ring[i].index == indexoid && ring[i].heap == heapoid)
		{
			ring[i].base = base;
			ring[i].inval = inval;
			ring[i].cid = cid;
			return base;
		}
	ring[next_slot] = (DerivedPlanBase) {
		.index = indexoid,
		.heap = heapoid,
		.base = base,
		.inval = inval,
		.cid = cid,
		.valid = true
	};
	next_slot = (next_slot + 1) % DERIVED_BASE_CACHE_SIZE;
	return base;
}

static Bitmapset *
required_attrs(Relation index)
{
	Bitmapset  *required = NULL;

	pull_varattnos((Node *) RelationGetIndexPredicate(index), 1, &required);
	pull_varattnos((Node *) RelationGetIndexExpressions(index), 1, &required);
	for (int i = 0; i < IndexRelationGetNumberOfAttributes(index); i++)
		if (index->rd_index->indkey.values[i] != 0)
			required = bms_add_member(required, index->rd_index->indkey.values[i] - FirstLowInvalidHeapAttributeNumber);
	return required;
}

SiftDerivedBase
sift_derived_base_of(Relation heap, Relation index, Relation rel, SiftF2Store *store)
{
	SiftDerivedBase base = {.rel = rel,.store = store,.required = required_attrs(index),
		.leaf = palloc_array(int16, RelationGetDescr(heap)->natts + 1)};

	(void) map_leaves(heap, &base);
	return base;
}

SiftDerivedBase
sift_derived_bound(Relation heap, Relation index, Relation rel)
{
	SiftDerivedBase base = {.rel = rel};

	if (rel != NULL)
	{
		base.required = required_attrs(index);
		base.leaf = palloc_array(int16, RelationGetDescr(heap)->natts + 1);
		if (!covering(heap, index, &base, RelationGetIndexPredicate(index), NULL))
			base.rel = NULL;
	}
	return base;
}

SiftDerivedBase
sift_derived_bind(Relation heap, Relation index)
{
	Oid         oid = sift_derived_base_oid(heap, RelationGetRelid(index));
	Relation    rel = oid == RelationGetRelid(heap) ? heap : OidIsValid(oid) ? try_relation_open(oid, AccessShareLock) : NULL;
	SiftDerivedBase base = sift_derived_bound(heap, index, rel);

	if (base.rel == NULL && rel != NULL && rel != heap)
		relation_close(rel, AccessShareLock);
	return base;
}

bool
sift_derived_base_quarantined(Relation heap, Relation index)
{
	Oid			oid = sift_derived_base_oid(heap, RelationGetRelid(index));
	Relation	rel;
	bool		quar;

	if (!OidIsValid(oid) || oid == RelationGetRelid(heap))
		return false;
	rel = sift_try_index_open_nowait(oid, AccessShareLock, NULL);
	if (rel == NULL)
		return false;
	quar = (sift_meta_peek_format(rel).flags & SIFT_META_QUARANTINED) != 0 || sift_index_quarantined(rel);
	index_close(rel, AccessShareLock);
	return quar;
}

void
sift_derived_depend(Relation index, Oid old, Relation base)
{
	Oid         target = RelationGetRelid(base);
	ObjectAddress from;
	ObjectAddress to;

	if (old == target ||
		(base->rd_rel->relkind != RELKIND_INDEX && base->rd_rel->relkind != RELKIND_PARTITIONED_INDEX))
		return;
	LockRelation(base, AccessShareLock);
	if (OidIsValid(old))
		sift_undepend(RelationRelationId, RelationGetRelid(index), DEPENDENCY_NORMAL, RelationRelationId, old);
	ObjectAddressSet(from, RelationRelationId, RelationGetRelid(index));
	ObjectAddressSet(to, RelationRelationId, target);
	sift_depend(&from, &to, DEPENDENCY_NORMAL);
}

List *
sift_derived_base_names(const char *name)
{
	List *names = NIL;

	if (name == NULL)
		return NIL;
	if (!SplitIdentifierString(pstrdup(name), '.', &names) || names == NIL || list_length(names) > 2)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid base index name: \"%s\"", name)));
	return names;
}

Oid
sift_derived_named_base(Relation heap, const char *name)
{
	List       *names = sift_derived_base_names(name);
	List       *heaps = list_make1_oid(RelationGetRelid(heap));
	Oid         base = InvalidOid;
	Oid         schema = list_length(names) == 2 ? get_namespace_oid(linitial(names), true) : InvalidOid;

	if (list_length(names) == 2 && !OidIsValid(schema))
		return InvalidOid;

	if (heap->rd_rel->relispartition)
		heaps = list_concat(heaps, get_partition_ancestors(RelationGetRelid(heap)));
	foreach_oid(oid, heaps)
	{
		Oid         index = get_relname_relid(llast(names), OidIsValid(schema) ? schema : get_rel_namespace(oid));

		if (OidIsValid(index) && sift_relid_relam(index) == sift_catalog()->col_am && IndexGetRelation(index, true) == oid)
		{
			base = index;
			break;
		}
	}
	list_free(heaps);
	return base;
}

Oid
sift_derived_partition_base(Oid base, Relation heap)
{
	Oid         result = InvalidOid;
	List       *indexes;

	if (!OidIsValid(base) || IndexGetRelation(base, false) == RelationGetRelid(heap))
		return base;
	indexes = RelationGetIndexList(heap);
	foreach_oid(index, indexes)
		if (get_rel_relispartition(index) && sift_relid_relam(index) == sift_catalog()->col_am)
		{
			List       *parents = get_partition_ancestors(index);

			if (list_member_oid(parents, base))
				result = index;
			list_free(parents);
			if (OidIsValid(result))
				break;
		}
	list_free(indexes);
	return result;
}

/* pg_dump creates both indexes on the leaf before attaching either. Use the same definition match as ATTACH. */
static bool
unattached_base(Relation leaf, Relation parent, const IndexInfo *info, const AttrMap *map)
{
	return !leaf->rd_rel->relispartition &&
		CompareIndexInfo(BuildIndexInfo(leaf), info, leaf->rd_indcollation, parent->rd_indcollation,
						 leaf->rd_opfamily, parent->rd_opfamily, map);
}

SiftDerivedBase
sift_derived_choose_base(Relation heap, Relation index, List *exclude, bool required, bool building)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);
	const char *base_error = NULL;
	BaseReject	reject = {0};
	List       *predicate = RelationGetIndexPredicate(index);
	const char *name = sift_derived_base_name(index);
	List       *indexes = heap->rd_rel->relam != sift_catalog()->tbl_am ? RelationGetIndexList(heap) : NIL;
	Oid         named = name != NULL ? sift_derived_named_base(heap, name) : InvalidOid;
	Oid         pinned = sift_derived_partition_base(named, heap);
	Relation    ancestor = NULL;
	IndexInfo  *ancestor_info = NULL;
	AttrMap    *map = NULL;
	int         natts = RelationGetDescr(heap)->natts;
	SiftDerivedBase candidate = {.leaf = palloc_array(int16, natts + 1)};
	SiftDerivedBase best = {.leaf = palloc_array(int16, natts + 1)};
	int         matches = 0;
	int         prefix = -1;
	Oid         col_am = sift_catalog()->col_am;

	candidate.required = best.required = required_attrs(index);
	if (building && OidIsValid(named) && !OidIsValid(pinned))
	{
		Relation    parent = table_open(sift_rel_must_exist(IndexGetRelation(named, false)), AccessShareLock);

		ancestor = index_open(named, AccessShareLock);
		ancestor_info = BuildIndexInfo(ancestor);
		map = build_attrmap_by_name(RelationGetDescr(heap), RelationGetDescr(parent), false);
		table_close(parent, AccessShareLock);
	}

	if (heap->rd_rel->relam == sift_catalog()->tbl_am)
	{
		candidate.rel = heap;
		if (name == NULL && covering(heap, index, &candidate, predicate, NULL))
		{
			base_error = ops->base_error != NULL ? ops->base_error(heap, index, &candidate) : NULL;
			if (base_error == NULL)
				return candidate;
		}
	}
	else
		foreach_oid(oid, indexes)
		{
			int         n;
			const char *why;

			if ((name != NULL && oid != pinned && ancestor == NULL) || list_member_oid(exclude, oid) || sift_relid_relam(oid) != col_am || sift_scope_journal_managed(oid))
				continue;
			candidate.rel = try_relation_open(oid, AccessShareLock);
			if (candidate.rel == NULL)
				continue;
			if ((ancestor == NULL || unattached_base(candidate.rel, ancestor, ancestor_info, map)) &&
				covering(heap, index, &candidate, predicate, (required && name != NULL && oid == pinned) ? &reject : NULL))
			{
				why = ops->base_error != NULL ? ops->base_error(heap, index, &candidate) : NULL;
				if (why != NULL)
				{
					if (base_error == NULL)
						base_error = why;
					sift_derived_base_close(&candidate, heap);
					continue;
				}
				n = order_prefix(index, &candidate);
				matches++;
				if (best.rel == NULL || n > prefix || (n == prefix &&
					(candidate.store->ncols < best.store->ncols || (candidate.store->ncols == best.store->ncols && oid < RelationGetRelid(best.rel)))))
				{
					SiftDerivedBase prev = best;

					best = candidate;
					candidate = prev;
					prefix = n;
				}
			}
			sift_derived_base_close(&candidate, heap);
		}

	if (ancestor != NULL)
	{
		free_attrmap(map);
		index_close(ancestor, AccessShareLock);
	}
	if (required && best.rel == NULL)
	{
		if (base_error != NULL)
		{
			const char *am = ops->kind == SIFT_AM_PROJ ? "sift_proj" : ops->kind == SIFT_AM_PREAGG ? "sift_preagg" : "sift_scope";

			ereport(ERROR,
					(errcode(ERRCODE_INVALID_OBJECT_DEFINITION),
					 errmsg("unsupported %s index definition", am),
					 errdetail("%s", base_error)));
		}
		if (reject.msg != NULL)
			ereport(ERROR,
					(errcode(reject.code),
					 errmsg("%s", reject.msg),
					 reject.detail != NULL ? errdetail("%s", reject.detail) : 0,
					 reject.hint != NULL ? errhint("%s", reject.hint) : 0));
		ereport(ERROR,
				(errcode(ERRCODE_INVALID_OBJECT_DEFINITION),
				 errmsg("no covering Format 2 base for derived index \"%s\"", RelationGetRelationName(index)),
				 errdetail("The base must store %s and cover every row that satisfies the derived index predicate.",
						   required_columns(heap, best.required, NULL)),
				 errhint("Create a covering sift_col index or choose one with WITH (base = 'index_name').")));
	}
	if (building && name == NULL && matches != 0)
	{
		if (matches == 1)
			ereport(NOTICE, (errmsg("bound to base index \"%s\"", RelationGetRelationName(best.rel))));
		else
			ereport(NOTICE, (errmsg("bound to base index \"%s\" among %d covering indexes", RelationGetRelationName(best.rel), matches),
							errhint("Pin a base explicitly with WITH (base = 'index_name').")));
	}
	return best;
}

void
sift_derived_base_close(SiftDerivedBase *base, Relation heap)
{
	if (base->rel != NULL && base->rel != heap)
		relation_close(base->rel, AccessShareLock);
	base->rel = NULL;
}

static uint32
sift_derived_spec_hash(Relation index)
{
	StringInfoData spec;

	initStringInfo(&spec);
	appendStringInfoString(&spec, nodeToString(RelationGetIndexPredicate(index)));
	appendStringInfoString(&spec, nodeToString(RelationGetIndexExpressions(index)));
	sift_derived_ops(index)->hash_options(index, &spec);
	for (int i = 0; i < IndexRelationGetNumberOfAttributes(index); i++)
		appendStringInfo(&spec, " %d", index->rd_index->indkey.values[i]);
	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
		appendStringInfo(&spec, " %d %u", index->rd_indoption[i], index->rd_indcollation[i]);
	return DatumGetUInt32(hash_any((const unsigned char *) spec.data, spec.len));
}

SiftDerivedLinkHeader
sift_derived_identity(const SiftDerivedBase *base, Relation index)
{
	SiftDerivedLinkHeader h = {.spec_hash = sift_derived_spec_hash(index),.link_mode = SIFT_DERIVED_PART_1TO1};

	if (sift_derived_kind(index->rd_rel->relam) == SIFT_AM_PREAGG &&
		(sift_preagg_index_granularity(index) == SIFT_PREAGG_GRANULE ||
		 sift_list_lookup_option(index) != NULL ||
		 sift_preagg_index_uses_part_partials(base, index)))
		h.link_mode = SIFT_DERIVED_GRANULE_LINKS;
	if (base->rel != NULL)
	{
		h.base_relnumber = base->rel->rd_locator.relNumber;
		h.base_spc_oid = base->rel->rd_locator.spcOid;
		h.base_schema_hash = base->store->schema_hash;
	}
	return h;
}

bool
sift_derived_same_base(const SiftDerivedLinkHeader *a, const SiftDerivedLinkHeader *b)
{
	return a->base_relnumber == b->base_relnumber && a->base_spc_oid == b->base_spc_oid &&
		a->base_schema_hash == b->base_schema_hash && a->spec_hash == b->spec_hash;
}

bool
sift_derived_capture_identity(Relation heap, Relation index, uint32 *base_schema_hash, uint32 *spec_hash)
{
	SiftDerivedBase base;
	SiftDerivedLinkHeader id;

	if (index->rd_rel->relkind != RELKIND_INDEX)
		return false;
	base = sift_derived_bind(heap, index);
	if (base.rel == NULL)
		return false;
	id = sift_derived_identity(&base, index);
	sift_derived_base_close(&base, heap);
	*base_schema_hash = id.base_schema_hash;
	*spec_hash = id.spec_hash;
	return true;
}

/*
 * After a table/schema/column rename or schema move rewrites derived index options or rekeys the base sift_col index,
 * advance the ledger header's base_schema_hash/spec_hash when it matched the pre-rename identity so the derived index
 * stays ready without a full rebuild. Already-stale, detached or unbuilt indexes are left untouched.
 */
void
sift_derived_rekey(Relation heap, Relation index, uint32 old_base_schema_hash, uint32 old_spec_hash)
{
	SiftDerivedBase base;
	SiftDerivedLinkHeader new_id,
				old_id;
	SiftColMetaPageData meta;
	SiftDerivedLedger prev = {0};

	if (index->rd_rel->relkind != RELKIND_INDEX)
		return;
	base = sift_derived_bind(heap, index);
	if (base.rel == NULL)
		return;
	new_id = sift_derived_identity(&base, index);
	sift_derived_base_close(&base, heap);
	if (new_id.base_schema_hash == old_base_schema_hash && new_id.spec_hash == old_spec_hash)
		return;
	old_id = new_id;
	old_id.base_schema_hash = old_base_schema_hash;
	old_id.spec_hash = old_spec_hash;
	meta = sift_col_meta_read(index);
	if (meta.derived_link_blk == InvalidBlockNumber)
		return;
	sift_derived_ledger_read(index, &meta, &prev, false);
	if (prev.header.derived_state == SIFT_DERIVED_READY && sift_derived_same_base(&prev.header, &old_id))
	{
		SiftDerivedLedger next = prev;
		SiftUncommittedGuard guard;

		next.header.base_schema_hash = new_id.base_schema_hash;
		next.header.spec_hash = new_id.spec_hash;
		sift_uncommitted_guard_init(&guard, index);
		sift_derived_ledger_write(index, &next, &prev, &guard);
		sift_uncommitted_guard_finish(&guard, false);
	}
	if (prev.records != NULL)
	{
		pfree(prev.records);
		pfree(prev.blocks);
	}
	if (prev.epochs != NULL)
		pfree(prev.epochs);
}

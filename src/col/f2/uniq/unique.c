/*
 * col/f2/uniq/unique.c - UNIQUE indexes of format major 2.
 *
 * A row is looked up by its key the way PostgreSQL looks one up for an exclusion constraint: the rows of other transactions count before they commit (an aborted one's do not), every row found
 * judged by the heap tuple it names under a dirty snapshot. The rows a transaction has not flushed are in its stage, which no other backend reads: their keys are in the registry in shared memory
 * (f2_uniq_shm.h), and the rows that were flushed are in the partitions, which a scan with a pinned manifest reads without flushing the stage of the writer. The registry is read first and the
 * partitions second, and the stage is flushed (the manifest published) before its entries are let go, so a key is never in neither. The rows of an aborted (sub)transaction are dead to every snapshot
 * by their transaction, with nothing to undo.
 *
 * The lookup and the write of a row are one step for the rows of one key: the page lock SIFT_UNIQUE_LOCK_BASE + (hash of the key) % SIFT_UNIQUE_LOCK_SLOTS of the index is held from the lookup to the write,
 * so of two writers of one key the second finds the first. It is never held while waiting for a transaction: the second writer lets go, waits for the one it found (XactLockTableWait, or
 * SpeculativeInsertionWait for an INSERT ... ON CONFLICT), and looks again.
 *
 * A build compares adjacent live keys in its staged merge order or in a sort over the unique key.
 */
#include "postgres.h"
#include "core/retry.h"

#include "access/genam.h"
#include "access/relscan.h"
#include "access/skey.h"
#include "access/stratnum.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/rls.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"

#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/f2/build/stage_int.h"
#include "col/f2/sink/sink.h"
#include "col/f2/uniq/parts.h"
#include "col/f2/uniq/shm.h"
#include "col/f2/uniq/slab.h"
#include "col/f2/uniq/unique.h"
#include "col/f2/l0/stage.h"
#include "core/cachebudget.h"
#include "core/part_lock.h"

typedef struct UniqueKey
{
	int			n;
	bool		nulls_not_distinct;
	Oid			subtype[INDEX_MAX_KEYS];	/* the type of the constant of the scan key (a varchar is looked up as the text it is stored as) */
	Oid			collation[INDEX_MAX_KEYS];
	Oid			lt[INDEX_MAX_KEYS];
	int16		typlen[INDEX_MAX_KEYS];		/* what sift_uniq_key_add takes: 0 for a numeric, which is never kept by its bytes */
	bool		typbyval[INDEX_MAX_KEYS];
	FmgrInfo	eq[INDEX_MAX_KEYS];
	FmgrInfo	hash[INDEX_MAX_KEYS];
	FmgrInfo	hash64[INDEX_MAX_KEYS];
} UniqueKey;

/* The types whose leaf is looked up by =, and whose = is that of their bytes (a text of a nondeterministic collation is not) */
bool
sift_f2_unique_key_exact(Oid typid, Oid collation)
{
	switch (getBaseType(typid))
	{
		case BOOLOID:
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
		case UUIDOID:
		case NUMERICOID:
			return true;
		case TEXTOID:
		case VARCHAROID:
			return get_collation_isdeterministic(collation);
		default:
			return false;
	}
}

static void
sift_f2_unique_check_keys(Relation index)
{
	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
	{
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(index), i);

		if (!sift_f2_unique_key_exact(att->atttypid, index->rd_indcollation[i]))
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
							errmsg("a UNIQUE sift_col index cannot have the key column \"%s\" of type %s", NameStr(att->attname), format_type_be(att->atttypid)),
							errhint("The key of a unique index is made of smallint, integer, bigint, boolean, date, timestamp, timestamptz, numeric, uuid, text and varchar (deterministic collation) columns; "
									"put other columns in INCLUDE.")));
	}
}

static void
key_init(UniqueKey *k, Relation index)
{
	TupleDesc	desc = RelationGetDescr(index);

	k->n = IndexRelationGetNumberOfKeyAttributes(index);
	k->nulls_not_distinct = index->rd_index->indnullsnotdistinct;
	for (int i = 0; i < k->n; i++)
	{
		Form_pg_attribute att = TupleDescAttr(desc, i);
		Oid			base = getBaseType(att->atttypid);
		TypeCacheEntry *tc = lookup_type_cache(base, TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO | TYPECACHE_HASH_EXTENDED_PROC_FINFO | TYPECACHE_LT_OPR);

		k->subtype[i] = base == VARCHAROID ? TEXTOID : base;
		k->collation[i] = index->rd_indcollation[i];
		k->lt[i] = tc->lt_opr;
		k->typlen[i] = base == NUMERICOID ? 0 : att->attlen;
		k->typbyval[i] = att->attbyval;
		fmgr_info_copy(&k->eq[i], &tc->eq_opr_finfo, CurrentMemoryContext);
		fmgr_info_copy(&k->hash[i], &tc->hash_proc_finfo, CurrentMemoryContext);
		fmgr_info_copy(&k->hash64[i], &tc->hash_extended_proc_finfo, CurrentMemoryContext);
	}
}

static bool
key_equal(UniqueKey *k, const Datum *a, const bool *a_null, const Datum *b, const bool *b_null)
{
	for (int i = 0; i < k->n; i++)
	{
		if (a_null[i] || b_null[i])
		{
			if (a_null[i] != b_null[i])
				return false;
			continue;
		}
		if (!DatumGetBool(FunctionCall2Coll(&k->eq[i], k->collation[i], a[i], b[i])))
			return false;
	}
	return true;
}

static bool
key_has_null(const UniqueKey *k, const bool *isnull)
{
	for (int i = 0; i < k->n; i++)
		if (isnull[i])
			return true;
	return false;
}

/* The hash of a key: equal keys hash alike (numeric 1.0 and 1.00, a text by its collation's hash). It picks the lock of the rows of the key and their place in the registry */
static uint32
key_hash(UniqueKey *k, const Datum *values, const bool *isnull)
{
	uint32		h = 0;

	for (int i = 0; i < k->n; i++)
		if (!isnull[i])
			h = hash_combine(h, DatumGetUInt32(FunctionCall1Coll(&k->hash[i], k->collation[i], values[i])));
	return h;
}

static void
registry_key(UniqueKey *k, Relation index, uint32 hash, const Datum *values, const bool *isnull, SiftUniqKey *rk)
{
	sift_uniq_key_begin(rk, &index->rd_locator, hash, k->n);
	for (int i = 0; i < k->n; i++)
		sift_uniq_key_add(rk, values[i], isnull[i], k->typlen[i], k->typbyval[i],
						  isnull[i] ? 0 : DatumGetUInt64(FunctionCall2Coll(&k->hash64[i], k->collation[i], values[i], Int64GetDatum(0))));
}

/* "(col, ...)=(value, ...)" of the key, what BuildIndexValueDescription says of a key whose operator class is not polymorphic (it prints by the type of the class: anyelement here); NULL for a caller who may not read the table */
static char *
key_description(Relation index, Relation heap, const Datum *values, const bool *isnull)
{
	TupleDesc	desc = RelationGetDescr(index);
	StringInfoData names,
				vals;

	if (pg_class_aclcheck(RelationGetRelid(heap), GetUserId(), ACL_SELECT) != ACLCHECK_OK || check_enable_rls(RelationGetRelid(heap), InvalidOid, true) == RLS_ENABLED)
		return NULL;
	initStringInfo(&names);
	initStringInfo(&vals);
	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
	{
		Form_pg_attribute att = TupleDescAttr(desc, i);
		Oid			out;
		bool		varlena;

		getTypeOutputInfo(att->atttypid, &out, &varlena);
		appendStringInfo(&names, "%s%s", i > 0 ? ", " : "", NameStr(att->attname));
		appendStringInfo(&vals, "%s%s", i > 0 ? ", " : "", isnull[i] ? "null" : OidOutputFunctionCall(out, values[i]));
	}
	return psprintf("(%s)=(%s)", names.data, vals.data);
}

static void
key_violation(Relation index, Relation heap, Datum *values, bool *isnull, bool building)
{
	char	   *key = key_description(index, heap, values, isnull);

	ereport(ERROR, (errcode(ERRCODE_UNIQUE_VIOLATION),
					building ? errmsg("could not create unique index \"%s\"", RelationGetRelationName(index)) :
					errmsg("duplicate key value violates unique constraint \"%s\"", RelationGetRelationName(index)),
					key ? errdetail(building ? "Key %s is duplicated." : "Key %s already exists.", key) : 0,
					errtableconstraint(heap, RelationGetRelationName(index))));
}

typedef enum Found
{
	FOUND_NONE,
	FOUND_LIVE,
	FOUND_RUNNING
} Found;

/* The row of the same key as the new one, if there is one: live, or written (or deleted) by a running transaction, which the dirty snapshot names, and the speculative insertion it is in */
typedef struct Conflict
{
	Found		found;
	bool		in_stage;		/* the row is one a running transaction holds in its stage */
	TransactionId xwait;
	uint32		token;
	ItemPointerData at;
} Conflict;

typedef struct Row
{
	Relation	index;
	IndexInfo  *info;
	EState	   *estate;
} Row;

/* The key of the row a slot holds */
static void
row_key(const Row *row, TupleTableSlot *slot, Datum *values, bool *isnull)
{
	if (row->info->ii_Expressions == NIL)
		for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(row->index); i++)
			values[i] = slot_getattr(slot, row->index->rd_index->indkey.values[i], &isnull[i]);
	else
	{
		GetPerTupleExprContext(row->estate)->ecxt_scantuple = slot;
		FormIndexDatum(row->info, slot, row->estate, values, isnull);
	}
}

/* Whether the row of the slot has the key */
static bool
row_has_key(UniqueKey *k, const Row *row, TupleTableSlot *slot, const Datum *values, const bool *isnull)
{
	Datum		have[INDEX_MAX_KEYS];
	bool		have_null[INDEX_MAX_KEYS];
	bool		equal;

	row_key(row, slot, have, have_null);
	equal = key_equal(k, have, have_null, values, isnull);
	if (row->estate != NULL)
		ResetExprContext(GetPerTupleExprContext(row->estate));
	return equal;
}

/* What the dirty snapshot saw of the heap tuple at `at` says whether the row is live or a transaction is still to decide it, and whom to wait for */
static void
judge(Conflict *c, const SnapshotData *dirty, const ItemPointerData *at, bool in_stage)
{
	c->xwait = TransactionIdIsValid(dirty->xmin) ? dirty->xmin : dirty->xmax;
	c->token = dirty->speculativeToken;
	c->at = *at;
	c->in_stage = in_stage;
	c->found = TransactionIdIsValid(c->xwait) ? FOUND_RUNNING : FOUND_LIVE;
}

/* The rows of the key that transactions hold in their stages: the chains of the heap tuples of the entries of the registry (an entry names the root of a HOT chain, and the row of the key is its visible member) */
static void
find_staged(UniqueKey *k, const Row *row, Relation heap, const SiftUniqHits *hits, const Datum *values, const bool *isnull, ItemPointer self, Conflict *c)
{
	SnapshotData dirty;
	TupleTableSlot *slot = table_slot_create(heap, NULL);
	IndexFetchTableData *fetch = sift_table_index_fetch_begin(heap);

	InitDirtySnapshot(dirty);
	for (int i = 0; i < hits->n && c->found == FOUND_NONE; i++)
	{
		ItemPointerData at = hits->hit[i].tid;
		bool		again = false,
					all_dead;

		while (c->found == FOUND_NONE && table_index_fetch_tuple(fetch, &at, &dirty, slot, &again, &all_dead))
		{
			if (!ItemPointerEquals(self, &at) && (!hits->hit[i].external || row_has_key(k, row, slot, values, isnull)))
				judge(c, &dirty, &at, true);
			if (!again)
				break;
		}
	}
	table_index_fetch_end(fetch);
	ExecDropSingleTupleTableSlot(slot);
}

typedef struct SlabKey
{
	UniqueKey  *k;
	const Row  *row;
} SlabKey;

/* The 64-bit hash of the key of a row of a slab, as the registry makes it */
static uint64
slab_key_fp(void *arg, TupleTableSlot *slot)
{
	const SlabKey *s = arg;
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];
	SiftUniqKey rk;

	row_key(s->row, slot, values, isnull);
	registry_key(s->k, s->row->index, 0, values, isnull, &rk);
	if (s->row->estate != NULL)
		ResetExprContext(GetPerTupleExprContext(s->row->estate));
	return key_has_null(s->k, isnull) && !s->k->nulls_not_distinct ? 0 : rk.fp64;
}

static bool
plan_reads_nothing(const SiftPlanSnapshot *plan)
{
	for (int i = 0; i < plan->npartitions; i++)
	{
		BlockNumber l0 = plan->tails != NULL ? plan->tails[i].l0_head : plan->partitions[i].l0_slab_blk;

		if (l0 != InvalidBlockNumber || plan->partlists[i].nparts > 0)
			return false;
	}
	return true;
}

static void
equality_keys(const UniqueKey *k, const Datum *values, const bool *isnull, ScanKey keys)
{
	for (int i = 0; i < k->n; i++)
		ScanKeyEntryInitialize(&keys[i], isnull[i] ? SK_ISNULL | SK_SEARCHNULL : 0, i + 1, BTEqualStrategyNumber, k->subtype[i], k->collation[i], isnull[i] ? InvalidOid : k->eq[i].fn_oid,
							   isnull[i] ? (Datum) 0 : values[i]);
}

typedef struct PublishedProbe
{
	const SiftPlanSnapshot *parts;
	SiftF2KeyRange range;
	uint64		version;
	uint64		scope_gen;
} PublishedProbe;

static bool
partition_matches(const SiftPartitionEntry *entry, void *arg)
{
	const SiftF2KeyRange *range = arg;

	return sift_manifest_overlaps(entry->key_lo, entry->key_hi, range->has_lo ? range->lo : NULL, range->has_hi ? range->hi : NULL);
}

static PublishedProbe
warm_published_plan(UniqueKey *k, const Row *row, Relation heap, const SiftUniqKey *rk, const Datum *values, const bool *isnull, bool allow_cover, MemoryContext cx)
{
	SlabKey		sk = {.k = k,.row = row};
	ScanKeyData keys[INDEX_MAX_KEYS];
	MemoryContext old = MemoryContextSwitchTo(cx);
	PublishedProbe probe;
	const SiftPlanSnapshot *plan;

	equality_keys(k, values, isnull, keys);
	probe.range = sift_f2_scan_lead_range(row->index, keys, k->n);
	MemoryContextSwitchTo(old);
	plan = sift_plan_hydrated_get_matching(row->index, cx, partition_matches, &probe.range, false);
	probe.version = plan->manifest_version;
	probe.scope_gen = plan->scope_dir_gen;
	probe.parts = sift_uniq_parts_prune(row->index, heap, plan, &probe.range, rk->fp64, slab_key_fp, &sk, allow_cover, cx);
	return probe;
}

static const SiftPlanSnapshot *
published_plan(UniqueKey *k, const Row *row, Relation heap, const SiftUniqKey *rk, const PublishedProbe *probe, MemoryContext cx)
{
	SlabKey		sk = {.k = k,.row = row};
	const SiftF2KeyRange *range = &probe->range;

	return sift_uniq_slab_prune(row->index, heap, probe->parts, range->has_lo ? range->lo : NULL, range->has_hi ? range->hi : NULL, rk->fp64, slab_key_fp, &sk, cx);
}

/* The rows in the partitions of plan: a scan of the manifest as it is, which does not flush the stage of this transaction (its rows are in the registry) */
static void
scan_published(UniqueKey *k, const Row *row, Relation heap, const SiftPlanSnapshot *plan, const Datum *values, const bool *isnull, ItemPointer self, Conflict *c)
{
	SnapshotData dirty;
	ScanKeyData keys[INDEX_MAX_KEYS];
	TupleTableSlot *slot = table_slot_create(heap, NULL);
	IndexScanDesc scan;

	InitDirtySnapshot(dirty);
	equality_keys(k, values, isnull, keys);
	scan = sift_index_beginscan(heap, row->index, &dirty, k->n);
	index_rescan(scan, keys, k->n, NULL, 0);
	sift_f2_scan_set_plan(scan, plan);
	while (c->found == FOUND_NONE && index_getnext_slot(scan, ForwardScanDirection, slot))
		if (!ItemPointerEquals(self, &slot->tts_tid) && row_has_key(k, row, slot, values, isnull))
			judge(c, &dirty, &slot->tts_tid, false);
	index_endscan(scan);
	ExecDropSingleTupleTableSlot(slot);
}

/* The rows of this transaction's stage go to the partition, and then its entries of the index leave the registry */
static void
spill(Relation index)
{
	sift_stage_flush(index);
	sift_uniq_shm_release(&index->rd_locator);
}

/* The entries of the registry of the key; when more than SIFT_UNIQ_HITS of them are rows this transaction rewrote, they go to the partition first */
static void
probe_staged(Relation index, const SiftUniqKey *rk, SiftUniqHits *hits)
{
	int			own = 0;

	sift_uniq_shm_probe(rk, hits);
	for (int i = 0; i < hits->n; i++)
		own += TransactionIdIsCurrentTransactionId(hits->hit[i].xid);
	if (own > SIFT_UNIQ_HITS)
	{
		pfree(hits->hit);
		spill(index);
		sift_uniq_shm_probe(rk, hits);
	}
}

/* A row of the same key as the new one, if there is one: in the registry first, in the partitions after */
static void
find_conflict(UniqueKey *k, const Row *row, Relation heap, const SiftUniqKey *rk, const Datum *values, const bool *isnull, ItemPointer self, Conflict *c, PublishedProbe *warm, MemoryContext cx)
{
	SiftUniqHits hits;

	*c = (Conflict) {.found = FOUND_NONE};
	probe_staged(row->index, rk, &hits);
	find_staged(k, row, heap, &hits, values, isnull, self, c);
	pfree(hits.hit);
	if (c->found == FOUND_NONE)
	{
		SiftShmIndexMeta meta = sift_f2_manifest_meta(row->index);
		const SiftPlanSnapshot *plan;

		if (meta.manifest_version != warm->version || meta.scope_dir_gen != warm->scope_gen)
			*warm = warm_published_plan(k, row, heap, rk, values, isnull, false, cx);
		plan = published_plan(k, row, heap, rk, warm, cx);
		if (!plan_reads_nothing(plan))
			scan_published(k, row, heap, plan, values, isnull, self, c);
	}
}

bool
sift_f2_unique_lookup(IndexScanDesc scan, MemoryContext cx, SiftUniqLookup *out)
{
	Relation	index = scan->indexRelation;
	UniqueKey	k;
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];
	SiftUniqKey rk;
	Row			row;

	if (scan->xs_snapshot == NULL || scan->xs_snapshot->snapshot_type != SNAPSHOT_DIRTY || scan->heapRelation == NULL || scan->xs_want_itup || !index->rd_index->indisunique ||
		scan->numberOfKeys != IndexRelationGetNumberOfKeyAttributes(index))
		return false;
	for (int i = 0; i < scan->numberOfKeys; i++)
	{
		const ScanKeyData *sk = &scan->keyData[i];

		if (sk->sk_attno != i + 1 || sk->sk_strategy != BTEqualStrategyNumber)
			return false;
		isnull[i] = (sk->sk_flags & SK_ISNULL) != 0;
		values[i] = isnull[i] ? (Datum) 0 : sk->sk_argument;
	}
	key_init(&k, index);
	if (key_has_null(&k, isnull) && !k.nulls_not_distinct)
		return false;
	registry_key(&k, index, key_hash(&k, values, isnull), values, isnull, &rk);
	probe_staged(index, &rk, &out->hits);
	row = (Row) {.index = index,.info = BuildIndexInfo(index)};
	row.estate = row.info->ii_Expressions != NIL ? CreateExecutorState() : NULL;
	PublishedProbe warm = warm_published_plan(&k, &row, scan->heapRelation, &rk, values, isnull, true, cx);

	out->plan = published_plan(&k, &row, scan->heapRelation, &rk, &warm, cx);
	if (row.estate != NULL)
		FreeExecutorState(row.estate);
	return true;
}

/* What every insert of the statement into the index uses: kept in the IndexInfo, for the life of the statement */
typedef struct UniqueInsert
{
	UniqueKey	k;
	Row			row;
	MemoryContext probe_cx;
} UniqueInsert;

static UniqueInsert *
unique_insert_state(Relation index, IndexInfo *info)
{
	MemoryContext old;
	UniqueInsert *u = info->ii_AmCache;

	if (u != NULL)
		return u;
	old = MemoryContextSwitchTo(info->ii_Context);
	u = palloc(sizeof(UniqueInsert));
	u->probe_cx = AllocSetContextCreate(info->ii_Context, "sift unique probe", ALLOCSET_SMALL_SIZES);
	key_init(&u->k, index);
	u->row = (Row) {.index = index,.info = info,.estate = info->ii_Expressions != NIL ? CreateExecutorState() : NULL};
	MemoryContextSwitchTo(old);
	return info->ii_AmCache = u;
}

bool
sift_f2_unique_insert(Relation index, Relation heap, Datum *values, bool *isnull, ItemPointer heap_tid, IndexUniqueCheck check, IndexInfo *info)
{
	UniqueInsert *u = unique_insert_state(index, info);
	UniqueKey  *k = &u->k;
	SiftUniqKey rk;
	uint32		hash;
	BlockNumber lock;
	MemoryContext cx = u->probe_cx;
	bool		write = check != UNIQUE_CHECK_EXISTING,
				spilled = false,
				published = false;

	if (key_has_null(k, isnull) && !k->nulls_not_distinct)
	{
		if (write)
			sift_f2_stage_row(index, values, isnull, heap_tid, sift_stage_by(GetCurrentTransactionId(), GetCurrentCommandId(true)));
		return true;
	}
	hash = key_hash(k, values, isnull);
	registry_key(k, index, hash, values, isnull, &rk);
	lock = SIFT_UNIQUE_LOCK_BASE + hash % SIFT_UNIQUE_LOCK_SLOTS;
	SIFT_RETRY_LOOP(attempt, SIFT_RETRY_TRIES)
	{
		Conflict	c;
		bool		deferred;
		PublishedProbe warm = warm_published_plan(k, &u->row, heap, &rk, values, isnull, true, cx);

		LockPage(index, lock, ExclusiveLock);
		find_conflict(k, &u->row, heap, &rk, values, isnull, heap_tid, &c, &warm, cx);
		MemoryContextReset(cx);
		deferred = c.found != FOUND_NONE && check == UNIQUE_CHECK_PARTIAL && !(c.found == FOUND_RUNNING && c.in_stage);
		if (write && !published && (c.found == FOUND_NONE || deferred))
		{
			bool		reserved = sift_uniq_shm_reserve(&rk, GetCurrentTransactionId(), heap_tid);

			if (!reserved && !spilled && sift_stage_has_pending(index))
			{
				UnlockPage(index, lock, ExclusiveLock);
				spill(index);
				spilled = true;
				continue;
			}
			sift_f2_stage_row(index, values, isnull, heap_tid, sift_stage_by(GetCurrentTransactionId(), GetCurrentCommandId(true)));
			if (!reserved)
			{
				/* no entry holds the key: the row is published by a flush, with no lock, and the key is looked for again past it, so that a writer that took it meanwhile is found */
				UnlockPage(index, lock, ExclusiveLock);
				sift_stage_flush(index);
				published = true;
				continue;
			}
		}
		UnlockPage(index, lock, ExclusiveLock);
		if (c.found == FOUND_NONE || deferred)
			return c.found == FOUND_NONE;
		if (c.found == FOUND_LIVE)
		{
			ItemPointerData candidate = *heap_tid;

			if (info->ii_Concurrent && !table_index_fetch_tuple_check(heap, &candidate, SnapshotSelf, NULL))
				return true;
			key_violation(index, heap, values, isnull, false);
		}
		if (c.token != 0)
			SpeculativeInsertionWait(c.xwait, c.token);
		else
			XactLockTableWait(c.xwait, heap, &c.at, XLTW_InsertIndex);
		spilled = false;
	}
}

/* ---- the check of a build ---- */

bool
sift_f2_unique_order_matches(Relation index, const SiftF2Rel *f)
{
	int			n = IndexRelationGetNumberOfKeyAttributes(index);
	const SiftColSchema *schema;

	if (!index->rd_index->indisunique || f->nkey < n)
		return false;
	schema = sift_col_rel(index)->schema;
	for (int k = 0; k < n; k++)
	{
		const SiftColDef *d = &schema->cols[f->key_cols[k]];
		Oid			type = TupleDescAttr(RelationGetDescr(index), k)->atttypid;

		/* A numeric exception shares the order position of a NULL. */
		if (d->attno != k + 1 || d->path[0] != '\0' || d->lane != 0 || d->kind != SIFT_COLK_SCALAR ||
			(d->flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) != 0 ||
			getBaseType(type) == NUMERICOID || !sift_f2_unique_key_exact(type, index->rd_indcollation[k]))
			return false;
	}
	return true;
}

struct SiftF2UniqueOrdered
{
	Relation heap;
	Relation index;
	const SiftF2Rel *f;
	int n;
	StringInfoData previous;
	StringInfoData current;
};

SiftF2UniqueOrdered *
sift_f2_unique_order_begin(Relation heap, Relation index, const SiftF2Rel *f)
{
	SiftF2UniqueOrdered *u = palloc0(sizeof(*u));

	u->heap = heap;
	u->index = index;
	u->f = f;
	u->n = IndexRelationGetNumberOfKeyAttributes(index);
	initStringInfo(&u->previous);
	initStringInfo(&u->current);
	return u;
}

static void
ordered_key_violation(Relation heap, Relation index, const SiftF2Rel *f, const char *key)
{
	const SiftColSchema *schema = sift_col_rel(index)->schema;
	Datum values[INDEX_MAX_KEYS] = {0};
	bool isnull[INDEX_MAX_KEYS];

	for (int k = 0; k < IndexRelationGetNumberOfKeyAttributes(index); k++)
	{
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(index), k);
		int col = f->key_cols[k];
		uint32 len;
		SiftColValue cell = {0};

		memcpy(&len, key, sizeof(len));
		key += sizeof(len);
		isnull[k] = len == PG_UINT32_MAX;
		if (isnull[k])
			continue;
		if (f->kinds[col] == SIFT_CELL_INT)
			memcpy(&cell.v.i, key, sizeof(cell.v.i));
		else
		{
			cell.v.s = key;
			cell.len = len;
		}
		values[k] = sift_col_values_datum(&schema->cols[col], att->atttypid, att->attlen, att->attbyval, &cell, CurrentMemoryContext);
		key += len;
	}
	key_violation(index, heap, values, isnull, true);
}

void
sift_f2_unique_order_visit(SiftF2UniqueOrdered *u, StageSliceCursor *cur)
{
	uint32 row = cur->row;
	StringInfoData previous = u->previous;

	if (cur->del_at < cur->ndels && cur->dels[cur->del_at].row_idx == row)
	{
		cur->del_at++;
		return;
	}
	resetStringInfo(&u->current);
	for (int k = 0; k < u->n; k++)
	{
		const StageColView *v = &cur->cols[k];
		bool isnull = v->all_null || (v->isnull != NULL && v->isnull[row]);
		bool integer = cur->spec->kinds[k] == SIFT_CELL_INT;
		uint32 len = isnull ? PG_UINT32_MAX : (integer ? sizeof(int64) : v->slen[row]);

		if (isnull && !u->index->rd_index->indnullsnotdistinct)
			return;
		appendBinaryStringInfo(&u->current, (const char *) &len, sizeof(len));
		if (!isnull && len > 0)
			appendBinaryStringInfo(&u->current, integer ? (const char *) &v->i[row] : v->s[row], len);
	}
	if (u->current.len == previous.len && memcmp(u->current.data, previous.data, previous.len) == 0)
		ordered_key_violation(u->heap, u->index, u->f, u->current.data);
	u->previous = u->current;
	u->current = previous;
}

struct SiftF2UniqueBuild
{
	Relation	heap;
	Relation	index;
	UniqueKey	key;
	TupleDesc	desc;
	Tuplesortstate *sort;
	TupleTableSlot *put;
};

SiftF2UniqueBuild *
sift_f2_unique_build_begin(Relation heap, Relation index, int nparticipants, SortCoordinate sort)
{
	SiftF2UniqueBuild *u;
	AttrNumber	cols[INDEX_MAX_KEYS];
	bool		nulls_first[INDEX_MAX_KEYS] = {false};

	if (!index->rd_index->indisunique)
		return NULL;
	sift_f2_unique_check_keys(index);
	u = palloc0(sizeof(SiftF2UniqueBuild));
	u->heap = heap;
	u->index = index;
	key_init(&u->key, index);
	u->desc = CreateTemplateTupleDesc(u->key.n);
	for (int i = 0; i < u->key.n; i++)
	{
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(index), i);

		cols[i] = i + 1;
		TupleDescInitEntry(u->desc, i + 1, "k", att->atttypid, att->atttypmod, 0);
		TupleDescInitEntryCollation(u->desc, i + 1, u->key.collation[i]);
	}
	sift_tupdesc_finalize(u->desc);
	u->sort = tuplesort_begin_heap(u->desc, u->key.n, cols, u->key.lt, u->key.collation, nulls_first,
								 (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, nparticipants, 2) / 1024), sort, TUPLESORT_NONE);
	u->put = MakeSingleTupleTableSlot(u->desc, &TTSOpsVirtual);
	return u;
}

void
sift_f2_unique_build_add(SiftF2UniqueBuild *u, const Datum *values, const bool *isnull)
{
	if (key_has_null(&u->key, isnull) && !u->key.nulls_not_distinct)
		return;
	ExecClearTuple(u->put);
	memcpy(u->put->tts_values, values, u->key.n * sizeof(Datum));
	memcpy(u->put->tts_isnull, isnull, u->key.n * sizeof(bool));
	ExecStoreVirtualTuple(u->put);
	tuplesort_puttupleslot(u->sort, u->put);
}

static void
check_sorted_keys(SiftF2UniqueBuild *u)
{
	TupleTableSlot *prev = MakeSingleTupleTableSlot(u->desc, &TTSOpsMinimalTuple),
			   *cur = MakeSingleTupleTableSlot(u->desc, &TTSOpsMinimalTuple);

	while (tuplesort_gettupleslot(u->sort, true, true, cur, NULL))
	{
		TupleTableSlot *t = prev;

		slot_getallattrs(cur);
		if (!TupIsNull(prev) && key_equal(&u->key, prev->tts_values, prev->tts_isnull, cur->tts_values, cur->tts_isnull))
			key_violation(u->index, u->heap, cur->tts_values, cur->tts_isnull, true);
		prev = cur;
		cur = t;
	}
	ExecDropSingleTupleTableSlot(prev);
	ExecDropSingleTupleTableSlot(cur);
}

void
sift_f2_unique_build_end(SiftF2UniqueBuild *u, bool partial)
{
	tuplesort_performsort(u->sort);
	if (!partial)
		check_sorted_keys(u);
	ExecDropSingleTupleTableSlot(u->put);
	tuplesort_end(u->sort);
}

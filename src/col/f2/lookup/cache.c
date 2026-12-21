#include "postgres.h"
#include "core/retry.h"
#include "core/steps.h"

#include "access/detoast.h"
#include "access/nbtree.h"
#include "access/parallel.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "miscadmin.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"

#include "agg/safety.h"
#include "col/am/conn_route.h"
#include "col/api/rel.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/cache.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/simd_kern.h"

#define ENTITY_CACHE_INIT 256
#define ENTITY_CACHE_MAX 262144
#define ENTITY_BATCH_MAX 512
#define STR_POOL_BYTES (UINT64CONST(16) << 20)
#define ENTITY_ATTR_NULL ((const SiftDerivedStr *) (uintptr_t) 1)

typedef struct StrPoolKey
{
	const char *p;
	uint32		len;
	uint32		hash;
} StrPoolKey;

typedef struct StrPoolEntry
{
	StrPoolKey	key;
	SiftDerivedStr *atom;
	uint8		status;
} StrPoolEntry;

uint32
sift_derived_str_hash(const char *p, uint32 len)
{
	return hash_bytes((const unsigned char *) p, (int) len);
}

static bool
str_pool_equal(StrPoolKey a, StrPoolKey b)
{
	return a.hash == b.hash && a.len == b.len && memcmp(a.p, b.p, a.len) == 0;
}

#define SH_PREFIX str_pool
#define SH_ELEMENT_TYPE StrPoolEntry
#define SH_KEY_TYPE StrPoolKey
#define SH_KEY key
#define SH_HASH_KEY(tb, value) ((value).hash)
#define SH_EQUAL(tb, a, b) str_pool_equal(a, b)
#define SH_FILLFACTOR 0.75
#define SH_GROW_MIN_FILLFACTOR SH_FILLFACTOR
#define SH_SCOPE static inline
#define SH_DECLARE
#define SH_DEFINE
#include "lib/simplehash.h"

static SiftDerivedStr *
str_make(MemoryContext cx, const char *p, uint32 len, uint32 hash)
{
	SiftDerivedStr *s = MemoryContextAlloc(cx, sift_derived_str_size(len));

	s->len = len;
	s->hash = hash;
	if (len > 0)
		memcpy(s->data, p, len);
	s->data[len] = '\0';
	return s;
}

/* Intern string into bounded pool; returns NULL if pool is full and fallback_cx is NULL. */
static const SiftDerivedStr *
str_intern(SiftDerivedListCache *c, const char *p, uint32 len, MemoryContext fallback_cx, Size budget)
{
	StrPoolKey	k = {.p = p,.len = len,.hash = sift_derived_str_hash(p, len)};
	str_pool_hash *pool = c->str_pool;
	StrPoolEntry *e = str_pool_lookup(pool, k);
	Size		need = sift_derived_str_size(len);
	uint64		newsize;
	Size		reserve;

	if (e)
		return e->atom;
	newsize = pool->members >= pool->grow_threshold ? pool->size * 2 : 0;
	reserve = sift_derived_cache_charge(need);
	if (newsize)
		reserve += sift_derived_cache_charge(newsize * sizeof(StrPoolEntry));
	if (MemoryContextMemAllocated(c->str_cx, true) + reserve <= STR_POOL_BYTES && sift_validation_room(c, reserve))
	{
		SiftDerivedStr *atom = str_make(c->str_cx, p, len, k.hash);
		bool		found;

		if (newsize)
			str_pool_grow(pool, newsize);
		k.p = atom->data;
		e = str_pool_insert(pool, k, &found);
		e->atom = atom;
		Assert(!found);
		Assert(MemoryContextMemAllocated(c->str_cx, true) <= STR_POOL_BYTES);
		return atom;
	}
	if (!fallback_cx || !sift_validation_room(c, sift_derived_cache_charge(need)) || (budget && !sift_derived_cache_room(fallback_cx, need, budget)))
		return NULL;
	return str_make(fallback_cx, p, len, k.hash);
}

const SiftDerivedStr *
sift_derived_str_intern_datum(SiftDerivedListCache *c, Datum value, MemoryContext fallback_cx, Size budget)
{
	uint32		len = toast_raw_datum_size(value) - VARHDRSZ;
	text	   *t;
	const SiftDerivedStr *s;

	if ((Size) len + sizeof(uint32) > DERIVED_DICT_BYTES ||
		(!fallback_cx && sift_derived_str_size(len) > STR_POOL_BYTES))
		return NULL;
	t = DatumGetTextPP(value);
	s = str_intern(c, VARDATA_ANY(t), len, fallback_cx, budget);
	if ((Pointer) t != DatumGetPointer(value))
		pfree(t);
	return s;
}

typedef struct EntityFullEntry
{
	int64		key;
	const SiftDerivedStr *attr;
} EntityFullEntry;

/* 4-way set-associative entity cache (4 x 16B = 64B cache line per bucket). */
static const SiftDerivedStr *
entity_cache_find(const SiftDerivedListCache *c, int64 key)
{
	uint32		base;

	if (c->entity_full)
	{
		const EntityFullEntry *e = hash_search(c->entity_full, &key, HASH_FIND, NULL);

		return e ? e->attr : ENTITY_ATTR_NULL;
	}
	if (c->entity_cap == 0)
		return NULL;
	base = ((uint32) sift_fmix64((uint64) key) & (c->entity_cap - 1)) & ~3U;
	for (uint32 i = 0; i < 4; i++)
		if (c->entity_slots[base + i].attr != NULL && c->entity_slots[base + i].key == key)
			return c->entity_slots[base + i].attr;
	return NULL;
}

static void
entity_cache_grow(SiftDerivedListCache *c)
{
	uint32		old_cap = c->entity_cap;
	uint32		new_cap = old_cap ? old_cap * 2 : ENTITY_CACHE_INIT;
	SiftDerivedEntitySlot *old_slots = c->entity_slots;
	/* check-memory: allow bounded by ENTITY_CACHE_MAX (262144 slots = 4 MiB) */
	SiftDerivedEntitySlot *slots = MemoryContextAllocZero(c->cx, (Size) new_cap * sizeof(*slots));

	for (uint32 i = 0; i < old_cap; i++)
	{
		uint32		base;
		uint32		placed = 4;

		if (old_slots[i].attr == NULL)
			continue;
		base = ((uint32) sift_fmix64((uint64) old_slots[i].key) & (new_cap - 1)) & ~3U;
		for (uint32 j = 0; j < 4; j++)
			if (slots[base + j].attr == NULL)
			{
				placed = j;
				break;
			}
		slots[base + (placed < 4 ? placed : (c->entity_clock++ & 3U))] = old_slots[i];
	}
	if (old_slots)
		pfree(old_slots);
	c->entity_slots = slots;
	c->entity_cap = new_cap;
}

static void
entity_cache_put(SiftDerivedListCache *c, int64 key, const SiftDerivedStr *attr)
{
	uint32		base;

	if (c->entity_cap == 0)
	{
		if (!sift_validation_room(c, sift_derived_cache_charge(ENTITY_CACHE_INIT * sizeof(*c->entity_slots))))
			return;
		entity_cache_grow(c);
	}
	SIFT_RETRY_LOOP(attempt, SIFT_RETRY_TRIES)
	{
		SiftDerivedEntitySlot *first_empty = NULL;
		SIFT_FIXED_WALK(ways, 4);

		base = ((uint32) sift_fmix64((uint64) key) & (c->entity_cap - 1)) & ~3U;
		for (uint32 i = 0; i < 4; i++)
		{
			SiftDerivedEntitySlot *s = &c->entity_slots[base + i];

			SIFT_WALK_STEP(ways);
			if (s->attr == NULL)
			{
				if (first_empty == NULL)
					first_empty = s;
			}
			else if (s->key == key)
			{
				s->attr = attr;
				return;
			}
		}
		if (first_empty)
		{
			*first_empty = (SiftDerivedEntitySlot) {.key = key,.attr = attr};
			return;
		}
		if (c->entity_cap < ENTITY_CACHE_MAX && sift_validation_room(c, sift_derived_cache_charge(2 * c->entity_cap * sizeof(*c->entity_slots))))
		{
			entity_cache_grow(c);
			continue;
		}
		c->entity_slots[base + (c->entity_clock++ & 3U)] = (SiftDerivedEntitySlot) {.key = key,.attr = attr};
		return;
	}
}

static void
entity_cache_erase(SiftDerivedListCache *c, int64 key)
{
	uint32		base;

	if (c->entity_cap == 0)
		return;
	base = ((uint32) sift_fmix64((uint64) key) & (c->entity_cap - 1)) & ~3U;
	for (uint32 i = 0; i < 4; i++)
		if (c->entity_slots[base + i].attr != NULL && c->entity_slots[base + i].key == key)
		{
			c->entity_slots[base + i].attr = NULL;
			return;
		}
}

static bool
entity_key_datum(const SiftDerivedListCache *c, int64 key, Datum *d)
{
	switch (c->entity_pk_type)
	{
		case INT2OID:
			if (key < PG_INT16_MIN || key > PG_INT16_MAX)
				return false;
			*d = Int16GetDatum((int16) key);
			return true;
		case INT4OID:
			if (key < PG_INT32_MIN || key > PG_INT32_MAX)
				return false;
			*d = Int32GetDatum((int32) key);
			return true;
		default:
			*d = Int64GetDatum(key);
			return true;
	}
}

static int64
entity_pk_i64(Oid type, Datum value)
{
	return type == INT8OID ? DatumGetInt64(value) : type == INT4OID ? DatumGetInt32(value) : DatumGetInt16(value);
}

static RegProcedure
entity_eq(Oid type)
{
	return type == INT8OID ? F_INT8EQ : type == INT4OID ? F_INT4EQ : F_INT2EQ;
}

static bool
entity_btree_matches(const SiftListLookupResolved *r, Relation idx, Oid type)
{
	Oid			op;
	RegProcedure eq = entity_eq(type);

	if (idx->rd_index->indkey.values[0] != r->entity_pk || sift_derived_has_index_predicate(idx))
		return false;
	op = get_opfamily_member(idx->rd_opfamily[0], type, type, BTEqualStrategyNumber);
	return OidIsValid(op) && get_opcode(op) == eq;
}

static bool
entity_btree_ok(const SiftListLookupResolved *r, Snapshot snap, Relation idx, Oid type)
{
	return sift_derived_btree_usable(idx, snap) && entity_btree_matches(r, idx, type);
}

static bool
entity_open_index(const SiftListLookupResolved *r, Snapshot snap, Relation *result)
{
	Relation	idx;
	List	   *oids;
	bool		blocked = false;

	Oid type = getBaseType(get_atttype(RelationGetRelid(r->heap[0]), r->entity_pk));
	if (!sift_list_lookup_open_index(r->unique, false, &idx))
		return false;
	if (entity_btree_ok(r, snap, idx, type))
	{
		*result = idx;
		return true;
	}
	if (idx)
	{
		if (sift_derived_btree_xmin_pending(idx, snap) && entity_btree_matches(r, idx, type))
			blocked = true;
		index_close(idx, AccessShareLock);
	}
	oids = RelationGetIndexList(r->heap[0]);
	foreach_oid(oid, oids)
	{
		if (oid == r->unique)
			continue;
		if (!sift_list_lookup_open_index(oid, false, &idx))
		{
			blocked = true;
			continue;
		}
		if (entity_btree_ok(r, snap, idx, type))
		{
			*result = idx;
			break;
		}
		if (idx)
		{
			if (sift_derived_btree_xmin_pending(idx, snap) && entity_btree_matches(r, idx, type))
				blocked = true;
			index_close(idx, AccessShareLock);
		}
	}
	list_free(oids);
	return *result || !blocked;
}

static bool
scan_entity_fallback(SiftDerivedListCache *c)
{
	Relation	heap = c->r.heap[0];
	HASHCTL		ctl = {.keysize = sizeof(int64),.entrysize = sizeof(EntityFullEntry),.hcxt = c->cx};
	TableScanDesc scan;
	TupleTableSlot *slot;
	bool		ok = true;

	if (RelationGetNumberOfBlocks(heap) > DERIVED_LOOKUP_HEAP_PAGES)
		return false;
	c->entity_full = hash_create("sift derived entity fallback", 256, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	scan = sift_table_beginscan(heap, c->snap, 0, NULL);
	slot = table_slot_create(heap, NULL);
	while (table_scan_getnextslot(scan, ForwardScanDirection, slot))
	{
		bool		pk_null,
					attr_null,
					found;
		Datum		pk_val = slot_getattr(slot, c->r.entity_pk, &pk_null);
		Datum		attr_val;
		int64		key;
		const SiftDerivedStr *attr;
		EntityFullEntry *e;

		if (pk_null)
			continue;
		if (hash_get_num_entries(c->entity_full) >= ENTITY_CACHE_MAX || !sift_validation_room(c, SIFT_MEM_MAX_BLOCK))
		{
			ok = false;
			break;
		}
		key = entity_pk_i64(c->entity_pk_type, pk_val);
		e = hash_search(c->entity_full, &key, HASH_ENTER, &found);
		if (found)
		{
			ok = false;
			break;
		}
		attr_val = slot_getattr(slot, c->r.entity_attr, &attr_null);
		attr = attr_null ? ENTITY_ATTR_NULL : sift_derived_str_intern_datum(c, attr_val, c->entity_wide_cx, DERIVED_DICT_BYTES);
		if (attr == NULL)
		{
			ok = false;
			break;
		}
		e->attr = attr;
	}
	ExecDropSingleTupleTableSlot(slot);
	table_endscan(scan);
	return ok;
}

static void
entity_ensure_scan(SiftDerivedListCache *c, ScanKey sk)
{
	if (!c->entity_scan_init)
	{
		sift_ixscan_init2(&c->entity_scan, c->r.heap[0], c->entity_idx, c->snap, 1, c->r.entity_pk, c->r.entity_attr);
		c->entity_scan_init = true;
	}
	sift_ixscan_rescan(&c->entity_scan, sk);
}

static const SiftDerivedStr *
entity_probe_one(SiftDerivedListCache *c, int64 key)
{
	Datum		d;
	ScanKeyData sk;
	Datum		pk_val,
				attr_val;
	bool		pk_null,
				attr_null;
	const SiftDerivedStr *attr = ENTITY_ATTR_NULL;
	MemoryContext old;

	if (!c->entity_idx)
		return ENTITY_ATTR_NULL;
	if (!entity_key_datum(c, key, &d))
	{
		entity_cache_put(c, key, ENTITY_ATTR_NULL);
		return ENTITY_ATTR_NULL;
	}
	/* Run index scan in scan_cx so nbtree allocations (e.g. killedItems) outlive granule_cx. */
	old = MemoryContextSwitchTo(c->scan_cx);
	ScanKeyEntryInitialize(&sk, 0, 1, BTEqualStrategyNumber, c->entity_pk_type,
						   c->entity_idx->rd_indcollation[0], c->entity_pk_eq, d);
	entity_ensure_scan(c, &sk);
	/* Drain the unique probe to NULL so nbtree releases its leaf buffer pin immediately. */
	while (sift_ixscan_next(&c->entity_scan, &pk_val, &pk_null, &attr_val, &attr_null))
	{
		if (attr == ENTITY_ATTR_NULL && !pk_null && entity_pk_i64(c->entity_pk_type, pk_val) == key && !attr_null)
			attr = sift_derived_str_intern_datum(c, attr_val, c->entity_wide_cx, 0);
	}
	MemoryContextSwitchTo(old);
	if (attr && (attr == ENTITY_ATTR_NULL || GetMemoryChunkContext((void *) attr) != c->entity_wide_cx))
		entity_cache_put(c, key, attr);
	return attr;
}

static int
i64_cmp(const void *a, const void *b)
{
	int64		x = *(const int64 *) a,
				y = *(const int64 *) b;

	return (x > y) - (x < y);
}

void
sift_derived_cache_prefetch_fks(SiftDerivedListCache *c, int64 *fks, int nfks, MemoryContext scratch_cx)
{
	int			nmiss = 0;
	int			m = 0;
	MemoryContext old;
#ifdef SIFT_TESTING
	int			batches = 0;
#endif

	if (!c->entity_idx || nfks <= 0)
		return;
	for (int i = 0; i < nfks; i++)
	{
		int64		key = fks[i];

		if (c->last_fk_valid && c->last_fk == key)
			continue;
		if (entity_cache_find(c, key) != NULL)
			continue;
		fks[nmiss++] = key;
	}
	if (nmiss < 2)
		return;
	qsort(fks, nmiss, sizeof(int64), i64_cmp);
	for (int i = 0; i < nmiss; i++)
		if (m == 0 || fks[i] != fks[m - 1])
			fks[m++] = fks[i];
	if (m < 2)
		return;
	old = MemoryContextSwitchTo(scratch_cx);
	for (int off = 0; off < m; off += ENTITY_BATCH_MAX)
	{
		Datum		vals[ENTITY_BATCH_MAX];
		int			nv = 0;
		int			end = Min(m, off + ENTITY_BATCH_MAX);
		ScanKeyData sk;
		ArrayType  *arr;
		Datum		pk_val,
					attr_val;
		bool		pk_null,
					attr_null;

		for (int i = off; i < end; i++)
		{
			entity_cache_put(c, fks[i], ENTITY_ATTR_NULL);
			if (entity_key_datum(c, fks[i], &vals[nv]))
				nv++;
		}
		if (nv == 0)
			continue;
		arr = construct_array(vals, nv, c->entity_pk_type, c->entity_pk_typlen, c->entity_pk_byval, c->entity_pk_align);
		ScanKeyEntryInitialize(&sk, SK_SEARCHARRAY, 1, BTEqualStrategyNumber, c->entity_pk_type,
							   c->entity_idx->rd_indcollation[0], c->entity_pk_eq, PointerGetDatum(arr));
		MemoryContextSwitchTo(c->scan_cx);
		entity_ensure_scan(c, &sk);
		while (sift_ixscan_next(&c->entity_scan, &pk_val, &pk_null, &attr_val, &attr_null))
		{
			if (!pk_null && !attr_null)
			{
				int64		k = entity_pk_i64(c->entity_pk_type, pk_val);
				const SiftDerivedStr *attr = sift_derived_str_intern_datum(c, attr_val, NULL, 0);

				if (attr != NULL)
					entity_cache_put(c, k, attr);
				else
					entity_cache_erase(c, k);
			}
		}
#ifdef SIFT_TESTING
		batches++;
#endif
		MemoryContextSwitchTo(scratch_cx);
		pfree(arr);
		CHECK_FOR_INTERRUPTS();
	}
#ifdef SIFT_TESTING
	sift_test_derived_entity_batches = Max(sift_test_derived_entity_batches, batches);
#endif
	MemoryContextSwitchTo(old);
}

void
sift_derived_cache_prefetch_entities(SiftDerivedListCache *c, const SiftColIn *fk, const SiftColIn *flag, int nrows, const bool *selected, MemoryContext granule_cx)
{
	int64	   *miss;
	int			nmiss = 0;
	int64		prev = 0;
	bool		have_prev = false;
	MemoryContext old;

	if (!c->entity_idx || nrows <= 0)
		return;
	old = MemoryContextSwitchTo(granule_cx);
	/* check-memory: allow bounded to one granule (<= 8192 rows) */
	miss = palloc_array(int64, nrows);
	for (int row = 0; row < nrows; row++)
	{
		uint8		tag = flag && flag->tag ? flag->tag[row] : 0;
		bool		bypass = flag && sift_key_row_present(flag->isnull && flag->isnull[row], tag);
		int64		key;

		if ((selected != NULL && !selected[row]) || bypass || (fk->isnull && fk->isnull[row]))
			continue;
		key = fk->i[row];
		if (have_prev && key == prev)
			continue;
		prev = key;
		have_prev = true;
		miss[nmiss++] = key;
	}
	sift_derived_cache_prefetch_fks(c, miss, nmiss, granule_cx);
	MemoryContextSwitchTo(old);
}

bool
sift_derived_cache_entity(SiftDerivedListCache *c, int64 fk, const SiftDerivedStr **out)
{
	const SiftDerivedStr *attr;

	if (c->last_fk_valid && c->last_fk == fk)
		attr = c->last_attr;
	else
	{
		if (c->entity_idx)
			MemoryContextReset(c->entity_wide_cx);
		attr = entity_cache_find(c, fk);
		if (attr == NULL)
			attr = entity_probe_one(c, fk);
		c->last_fk = fk;
		c->last_attr = attr;
		c->last_fk_valid = true;
	}
	*out = attr == ENTITY_ATTR_NULL ? NULL : attr;
	return attr != NULL;
}

static SiftConnWhy
take_stamps(const SiftListLookupResolved *r, Snapshot snap, bool latest, SiftConnStamp *stamps)
{
	for (int i = 0; i < 2; i++)
	{
		SiftConnWhy why = sift_f2_journal_take(r->heap[i], r->journal[i], snap, latest, &stamps[i]);

		if (why != SIFT_CONN_OK)
			return why;
	}
	return SIFT_CONN_OK;
}

static SiftDerivedListHdr
derived_header(const SiftListLookupResolved *r, const SiftDerivedListBuildView *view)
{
	return (SiftDerivedListHdr) {
		.magic = SIFT_DERIVED_MAGIC,.version = SIFT_DERIVED_VERSION,
		.entity_relid = RelationGetRelid(r->heap[0]),.entity_jrnl_oid = RelationGetRelid(r->journal[0]),
		.entity_rel_loc = r->heap[0]->rd_locator,.entity_jrnl_loc = r->journal[0]->rd_locator,.entity_stamp = view->stamps.stamp[0],
		.lookup_relid = RelationGetRelid(r->heap[1]),.lookup_jrnl_oid = RelationGetRelid(r->journal[1]),
		.lookup_rel_loc = r->heap[1]->rd_locator,.lookup_jrnl_loc = r->journal[1]->rd_locator,.lookup_stamp = view->stamps.stamp[1],
		.fk_leaf = r->fk,.list_group1 = r->group + 1,.bypass_leaf = r->bypass,.n_out = r->out[1] ? 2 : 1,
		.raw_key_leaf = {r->raw[0], r->raw[1]},.out_attnum = {r->out[0], r->out[1]},
		.entity_pk_attnum = r->entity_pk,.entity_attr_attnum = r->entity_attr,.lk_attr_attnum = r->lk_attr,
		.lk_key_attnum = {r->key[0], r->key[1]},
	};
}

SiftDerivedListBuildView
sift_derived_cache_prepare_view(const SiftListLookupResolved *r, MemoryContext cx)
{
	SiftDerivedListBuildView view = {.status = SIFT_LOOKUP_SNAPSHOT};
	Snapshot	snap;
	SiftConnWhy why;

	if (agg_relid_has_rls(RelationGetRelid(r->heap[0])) || agg_relid_has_rls(RelationGetRelid(r->heap[1])))
		return view;
	snap = sift_vacuum_maint_snap(false);
	if (snap == NULL)
		return view;
	if (!IsParallelWorker())
		sift_f2_journal_flush();
	view.status = SIFT_LOOKUP_JOURNAL;
	why = take_stamps(r, snap, false, view.stamps.stamp);
	if (why == SIFT_CONN_TRIMMED)
	{
		if (IsInParallelMode())
		{
			view.status = SIFT_LOOKUP_BUSY;
			return view;
		}
		snap = GetLatestSnapshot();
		why = take_stamps(r, snap, true, view.stamps.stamp);
	}
	if (why == SIFT_CONN_TRIMMED)
	{
		view.status = SIFT_LOOKUP_BUSY;
		return view;
	}
	if (why == SIFT_CONN_OK)
	{
		Relation	entity = NULL;

		if (!entity_open_index(r, snap, &entity))
		{
			view.status = SIFT_LOOKUP_BUSY;
			return view;
		}
		view.status = SIFT_LOOKUP_OK;
		view.snapshot = RegisterSnapshot(snap);
		view.owns_snapshot = true;
		view.header = derived_header(r, &view);
		/* Predicate normalization needs a subtransaction, which workers cannot start. */
		view.probe = sift_derived_lookup_plan(r, snap, cx, &view.probe_bytes, &view.status);
		if (entity)
		{
			view.stamps.entity = RelationGetRelid(entity);
			index_close(entity, view.probe ? NoLock : AccessShareLock);
		}
		for (int i = 0; i < 2; i++)
			view.stamps.journal[i] = RelationGetRelid(r->journal[i]);
	}
	return view;
}

void
sift_derived_cache_end_scans(SiftDerivedListCache *c)
{
	if (!c)
		return;
	if (c->entity_scan_init)
	{
		sift_ixscan_end(&c->entity_scan);
		c->entity_scan_init = false;
	}
	if (c->lookup_scan)
	{
		index_endscan(c->lookup_scan);
		c->lookup_scan = NULL;
	}
	if (c->scan_cx)
		MemoryContextReset(c->scan_cx);
}

void
sift_derived_cache_close(SiftDerivedListCache *c, LOCKMODE lock)
{
	if (!c)
		return;
	sift_derived_cache_end_scans(c);
	if (c->estate)
	{
		ExecResetTupleTable(c->estate->es_tupleTable, false);
		FreeExecutorState(c->estate);
	}
	if (c->btree)
		index_close(c->btree, lock);
	if (c->entity_idx)
		index_close(c->entity_idx, lock);
	sift_list_lookup_resolved_close(&c->r, lock);
	if (c->snap)
		UnregisterSnapshot(c->snap);
	MemoryContextDelete(c->cx);
}

SiftDerivedListCache *
sift_derived_cache_open(const SiftListLookupSource *source, int ncols, const SiftDerivedListBuildView *view, Snapshot snap, MemoryContext parent_cx, SiftMemTracker *validation)
{
	SiftDerivedListBuildView local = {0};
	MemoryContext cx,
				old;
	SiftDerivedListCache *c;
	SiftListLookupResolved *r;
	SiftColSchema stored = *source->schema;
	SiftListLookupSource binding = *source;
	Relation	index = source->index;
	Relation	fact_heap;

	cx = sift_mem_allocset_create(parent_cx, "sift derived list cache");
	old = MemoryContextSwitchTo(cx);
	c = palloc0(sizeof(*c));
	c->cx = cx;
	c->validation = validation;
	c->str_cx = sift_mem_allocset_create(cx, "sift derived list strings");
	c->lookup_cx = sift_mem_generation_create(cx, "sift derived list lookup");
	c->scan_cx = sift_mem_allocset_create(cx, "sift derived list scan");
	c->scratch_cx = sift_mem_allocset_create(cx, "sift derived list scratch");
	c->entity_wide_cx = sift_mem_allocset_create(cx, "sift derived list wide entity");
	c->ncols = ncols;
	c->owner = index->rd_rel->relowner;
	r = &c->r;
	stored.ncols = ncols;
	binding.schema = &stored;
	if (sift_list_lookup_resolve(&binding, r, false, view ? view->stamps.journal : NULL) != SIFT_LOOKUP_OK)
		goto fail;
	if (snap)
	{
		if (snap->snapshot_type != SNAPSHOT_MVCC || IsolationIsSerializable() || !sift_derived_qual_direct(r->qual))
			goto fail;
		local.snapshot = c->snap = RegisterSnapshot(snap);
		local.probe = sift_derived_lookup_plan(r, snap, cx, &local.probe_bytes, &local.status);
		view = &local;
	}
	else if (view)
		c->snap = RegisterSnapshot(view->snapshot);
	else
	{
		local = sift_derived_cache_prepare_view(r, cx);
		view = &local;
		c->snap = local.snapshot;
		if (!c->snap)
			goto fail;
	}
	c->h = derived_header(r, view);
	c->entity_pk_type = getBaseType(get_atttype(RelationGetRelid(r->heap[0]), r->entity_pk));
	get_typlenbyvalalign(c->entity_pk_type, &c->entity_pk_typlen, &c->entity_pk_byval, &c->entity_pk_align);
	c->entity_pk_eq = entity_eq(c->entity_pk_type);
	if (snap)
	{
		if (!entity_open_index(r, snap, &c->entity_idx))
			goto fail;
	}
	else if (OidIsValid(view->stamps.entity))
		c->entity_idx = index_open(sift_rel_must_exist(view->stamps.entity), AccessShareLock);
	if (view->probe == NULL)
		goto fail;
	sift_derived_lookup_open_probe(c, view->probe);
	if (!c->btree && RelationGetNumberOfBlocks(r->heap[1]) > DERIVED_LOOKUP_HEAP_PAGES)
		goto fail;
	c->str_pool = str_pool_create(c->str_cx, 64, NULL);
	if (!c->entity_idx && !scan_entity_fallback(c))
		goto fail;
	fact_heap = table_open(sift_rel_must_exist(index->rd_index->indrelid), AccessShareLock);
	c->fact_pk = RelationGetIndexAttrBitmap(fact_heap, INDEX_ATTR_BITMAP_PRIMARY_KEY);
	table_close(fact_heap, AccessShareLock);
	sift_derived_lookup_cache_init(c);
	c->estate = CreateExecutorState();
	c->slot = table_slot_create(r->heap[1], &c->estate->es_tupleTable);
	c->qual = ExecInitQual(r->qual, NULL);
	c->qual_direct = sift_derived_qual_direct(r->qual);
	if (!c->btree && !sift_derived_scan_lookup(c))
		goto fail;
	MemoryContextSwitchTo(old);
	return c;

fail:
	MemoryContextSwitchTo(old);
	sift_derived_cache_close(c, AccessShareLock);
	return NULL;
}

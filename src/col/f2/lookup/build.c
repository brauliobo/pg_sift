#include "postgres.h"

#include "access/detoast.h"
#include "access/nbtree.h"
#include "access/sysattr.h"
#include "access/table.h"
#include "access/parallel.h"
#include "access/tableam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"

#include "agg/safety.h"
#include "col/am/conn_route.h"
#include "col/api/rel.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/build.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/preagg/elem.h"
#include "core/catname.h"
#include "core/memtrack.h"
#include "core/compat.h"

#define LOOKUP_HEAP_PAGES 128
#define DERIVED_DICT_MAX 65536
#define DERIVED_DICT_BYTES (UINT64CONST(32) << 20)
#define DERIVED_ELEMENT_BYTES 128
#define DERIVED_ROW_SLACK (UINT64CONST(2) << 20)

typedef struct LookupKey
{
	const char *v[3];
} LookupKey;

typedef struct LookupEntry
{
	LookupKey	key;
	char	   *out[2];
	bool		found;
	bool		duplicate;
} LookupEntry;

typedef struct EntityEntry
{
	int64		key;
	char	   *attr;
} EntityEntry;

typedef struct DictEntry
{
	LookupKey	key;
	uint32		code;
} DictEntry;

struct SiftDerivedListBuild
{
	MemoryContext cx;
	MemoryContext granule;
	SiftListLookupResolved r;
	SiftDerivedListHdr h;
	const SiftColSchema *schema;
	uint8	   *row_card;
	const SiftPreaggDecl *decl;
	int			ncols;
	HTAB	   *entity;
	HTAB	   *lookup;
	HTAB	   *dict[2];
	uint64		entity_bytes;
	uint64		lookup_bytes;
	SiftPartBuf dict_entries[2];
	uint64		dict_bytes[2];
	Relation	btree;
	AttrNumber	probe_att[3];
	EState	   *estate;
	ExprState  *qual;
	TupleTableSlot *slot;
	Snapshot	snap;
	Oid			owner;
	SiftPreaggBuild *pa;
	SiftPreaggBudget budget;
	bool		skip;
};

static uint32
lookup_hash(const void *key, Size size)
{
	const LookupKey *k = key;
	uint32		h = 0;

	for (int i = 0; i < 3 && k->v[i]; i++)
		h = hash_combine(h, hash_bytes((const unsigned char *) k->v[i], strlen(k->v[i])));
	return h;
}

static int
lookup_cmp(const void *left, const void *right, Size size)
{
	const LookupKey *a = left,
			   *b = right;

	for (int i = 0; i < 3; i++)
	{
		int			cmp = a->v[i] && b->v[i] ? strcmp(a->v[i], b->v[i]) : (a->v[i] != NULL) - (b->v[i] != NULL);

		if (cmp != 0)
			return cmp;
	}
	return 0;
}

static HTAB *
lookup_hash_create(MemoryContext cx, const char *name, Size entrysize)
{
	HASHCTL		ctl = {.keysize = sizeof(LookupKey),.entrysize = entrysize,.hcxt = cx,.hash = lookup_hash,.match = lookup_cmp};

	return hash_create(name, 128, &ctl, HASH_ELEM | HASH_CONTEXT | HASH_FUNCTION | HASH_COMPARE);
}

static bool
cache_take(SiftDerivedListBuild *b, uint64 *bytes, Size len)
{
	if (len > DERIVED_DICT_BYTES - (bytes ? *bytes : 0))
	{
		b->skip = true;
		return false;
	}
	if (bytes)
		*bytes += len;
	return true;
}

static char *
slot_text(SiftDerivedListBuild *b, TupleTableSlot *slot, AttrNumber a, uint64 *bytes)
{
	bool		null;
	Datum		value = slot_getattr(slot, a, &null);
	MemoryContext old;
	char	   *str;

	if (null || b->skip || !cache_take(b, bytes, toast_raw_datum_size(value) - VARHDRSZ + 1))
		return NULL;
	old = MemoryContextSwitchTo(bytes ? b->cx : CurrentMemoryContext);
	str = TextDatumGetCString(value);
	MemoryContextSwitchTo(old);
	return str;
}

static void
scan_entity(SiftDerivedListBuild *b)
{
	Relation	heap = b->r.heap[0];
	AttrNumber	a = b->r.entity_pk;
	Oid			type = getBaseType(get_atttype(RelationGetRelid(heap), a));
	TableScanDesc scan = sift_table_beginscan(heap, b->snap, 0, NULL);
	TupleTableSlot *slot = table_slot_create(heap, NULL);

	while (!b->skip && table_scan_getnextslot(scan, ForwardScanDirection, slot))
	{
		bool		null,
					found;
		Datum		value = slot_getattr(slot, a, &null);
		int64		key;
		EntityEntry *e;

		if (null)
			continue;
		key = type == INT8OID ? DatumGetInt64(value) : type == INT4OID ? DatumGetInt32(value) : DatumGetInt16(value);
		if (hash_get_num_entries(b->entity) == DERIVED_DICT_MAX)
		{
			b->skip = true;
			break;
		}
		e = hash_search(b->entity, &key, HASH_ENTER, &found);
		if (found)
		{
			b->skip = true;
			break;
		}
		e->attr = slot_text(b, slot, b->r.entity_attr, &b->entity_bytes);
	}
	ExecDropSingleTupleTableSlot(slot);
	table_endscan(scan);
}

static bool
lookup_qual(SiftDerivedListBuild *b)
{
	ExprContext *ec;
	Oid			uid;
	int			sec,
				nest;
	bool		pass = false;
	bool		pushed;

	if (!b->qual)
		return true;
	ec = GetPerTupleExprContext(b->estate);
	ResetExprContext(ec);
	ec->ecxt_scantuple = b->slot;
	pushed = !ActiveSnapshotSet();
	GetUserIdAndSecContext(&uid, &sec);
	SetUserIdAndSecContext(b->owner, sec | SECURITY_LOCAL_USERID_CHANGE | SECURITY_RESTRICTED_OPERATION);
	nest = NewGUCNestLevel();
	RestrictSearchPath();
	if (pushed)
		PushActiveSnapshot(b->snap);
	PG_TRY();
	{
		pass = ExecQual(b->qual, ec);
	}
	PG_FINALLY();
	{
		if (pushed)
			PopActiveSnapshot();
		AtEOXact_GUC(false, nest);
		SetUserIdAndSecContext(uid, sec);
	}
	PG_END_TRY();
	return pass;
}

static void
lookup_add(SiftDerivedListBuild *b, LookupEntry *e)
{
	if (e->found)
	{
		e->duplicate = true;
		return;
	}
	e->found = true;
	for (int i = 0; i < b->h.n_out && !b->skip; i++)
		e->out[i] = slot_text(b, b->slot, b->r.out[i], &b->lookup_bytes);
}

static LookupEntry *
cache_key(SiftDerivedListBuild *b, const LookupKey *key, bool *found)
{
	bool		full = hash_get_num_entries(b->lookup) == DERIVED_DICT_MAX;
	LookupEntry *e = hash_search(b->lookup, key, full ? HASH_FIND : HASH_ENTER, found);

	if (e == NULL)
	{
		b->skip = true;
		return NULL;
	}
	if (*found)
		return e;
	*e = (LookupEntry) {0};
	for (int i = 0; i < lengthof(key->v) && key->v[i]; i++)
	{
		if (!cache_take(b, &b->lookup_bytes, strlen(key->v[i]) + 1))
			return NULL;
		e->key.v[i] = MemoryContextStrdup(b->cx, key->v[i]);
	}
	return e;
}

static void
scan_lookup(SiftDerivedListBuild *b)
{
	TableScanDesc scan = sift_table_beginscan(b->r.heap[1], b->snap, 0, NULL);
	MemoryContext old = MemoryContextSwitchTo(b->granule);

	while (!b->skip && table_scan_getnextslot(scan, ForwardScanDirection, b->slot))
	{
		LookupKey	key = {0};
		bool		found;
		LookupEntry *e;

		MemoryContextReset(b->granule);
		if (!lookup_qual(b))
			continue;
		key.v[0] = slot_text(b, b->slot, b->r.lk_attr, NULL);
		key.v[1] = slot_text(b, b->slot, b->r.key[0], NULL);
		if (b->r.key[1])
			key.v[2] = slot_text(b, b->slot, b->r.key[1], NULL);
		if (!key.v[0] || !key.v[1] || (b->r.key[1] && !key.v[2]))
			continue;
		e = cache_key(b, &key, &found);
		if (e)
			lookup_add(b, e);
	}
	ExecClearTuple(b->slot);
	table_endscan(scan);
	MemoryContextSwitchTo(old);
	MemoryContextReset(b->granule);
}

static bool
lookup_btree(SiftDerivedListBuild *b)
{
	List	   *oids = RelationGetIndexList(b->r.heap[1]);
	int			n = b->r.key[1] ? 3 : 2;

	foreach_oid(oid, oids)
	{
		Relation	idx;
		bool		ok;
		unsigned	mask = 0;

		if (!sift_list_lookup_open_index(oid, false, &idx))
		{
			list_free(oids);
			return false;
		}
		ok = idx && idx->rd_rel->relam == BTREE_AM_OID && idx->rd_index->indisvalid &&
			RelationGetIndexPredicate(idx) == NIL && IndexRelationGetNumberOfKeyAttributes(idx) >= n;

		for (int i = 0; ok && i < n; i++)
		{
			AttrNumber	a = idx->rd_index->indkey.values[i];
			int			k = a == b->r.lk_attr ? 0 : a == b->r.key[0] ? 1 : a == b->r.key[1] ? 2 : -1;
			Oid			op = get_opfamily_member(idx->rd_opfamily[i], TEXTOID, TEXTOID, BTEqualStrategyNumber);

			ok = k >= 0 && !(mask & (1U << k)) && OidIsValid(op) && get_opcode(op) == F_TEXTEQ &&
				get_collation_isdeterministic(idx->rd_indcollation[i]);
			if (ok)
			{
				mask |= 1U << k;
				b->probe_att[i] = k;
			}
		}
		if (ok)
		{
			b->btree = idx;
			break;
		}
		if (idx)
			index_close(idx, AccessShareLock);
	}
	list_free(oids);
	return true;
}

static LookupEntry *
probe(SiftDerivedListBuild *b, const LookupKey *key)
{
	LookupEntry *e;
	bool		found;
	ScanKeyData sk[3];
	IndexScanDesc scan;
	int			n = b->r.key[1] ? 3 : 2;

	if (!b->btree)
		return hash_search(b->lookup, key, HASH_FIND, NULL);
	e = cache_key(b, key, &found);
	if (e == NULL || found)
		return e;
	for (int i = 0; i < n; i++)
		ScanKeyEntryInitialize(&sk[i], 0, i + 1, BTEqualStrategyNumber, TEXTOID, b->btree->rd_indcollation[i],
							   F_TEXTEQ, CStringGetTextDatum(key->v[b->probe_att[i]]));
	scan = sift_index_beginscan(b->r.heap[1], b->btree, b->snap, n);
	index_rescan(scan, sk, n, NULL, 0);
	while (index_getnext_slot(scan, ForwardScanDirection, b->slot))
		if (lookup_qual(b))
		{
			lookup_add(b, e);
			if (e->duplicate || b->skip)
				break;
		}
	ExecClearTuple(b->slot);
	index_endscan(scan);
	return e;
}

static SiftConnWhy
stamp(const SiftListLookupResolved *r, Snapshot snap, bool latest, SiftConnStamp *stamps)
{
	for (int i = 0; i < 2; i++)
	{
		SiftConnWhy why = sift_f2_journal_take(r->heap[i], r->journal[i], snap, latest, &stamps[i]);

		if (why != SIFT_CONN_OK)
			return why;
	}
	return SIFT_CONN_OK;
}

static SiftDerivedListBuildView
prepare_view(const SiftListLookupResolved *r)
{
	SiftDerivedListBuildView view = {0};
	Snapshot	snap;
	SiftConnWhy why;

	if (agg_relid_has_rls(RelationGetRelid(r->heap[0])) || agg_relid_has_rls(RelationGetRelid(r->heap[1])))
		return view;
	snap = ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot();
	sift_f2_journal_flush();
	why = stamp(r, snap, false, view.stamps.stamp);
	if (why == SIFT_CONN_TRIMMED)
	{
		snap = GetLatestSnapshot();
		why = stamp(r, snap, true, view.stamps.stamp);
	}
	if (why == SIFT_CONN_OK)
	{
		view.snapshot = RegisterSnapshot(snap);
		for (int i = 0; i < 2; i++)
			view.stamps.journal[i] = RelationGetRelid(r->journal[i]);
	}
	return view;
}

SiftDerivedListBuildView
sift_derived_list_prepare(Relation index)
{
	SiftDerivedListBuildView view = {0};
	SiftListLookupResolved r = {0};
	MemoryContext cx, old;

	if (IsParallelWorker() || !sift_list_lookup_option(index))
		return view;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived list snapshot");
	old = MemoryContextSwitchTo(cx);
	if (sift_list_lookup_resolve(index, sift_col_rel(index)->schema, &r, false, NULL))
		view = prepare_view(&r);
	sift_list_lookup_resolved_close(&r, view.snapshot ? NoLock : AccessShareLock);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return view;
}

static uint8 *
derived_row_card(Relation index, const SiftColSchema *schema, int ncols, const uint8 *int_card, const SiftRows *rows)
{
	Relation	heap = table_open(sift_rel_must_exist(index->rd_index->indrelid), AccessShareLock);
	Bitmapset  *pk = RelationGetIndexAttrBitmap(heap, INDEX_ATTR_BITMAP_PRIMARY_KEY);
	uint8	   *card = palloc0_array(uint8, ncols);

	for (int c = 0; c < ncols; c++)
	{
		const SiftColDef *d = &schema->cols[c];
		const int	att = index->rd_index->indkey.values[d->attno - 1];

		if (d->parent >= 0 || d->kind != SIFT_COLK_SCALAR || sift_col_def_is_wide(d) ||
			(d->flags & SIFT_COLD_DERIVED) || bms_is_member(att - FirstLowInvalidHeapAttributeNumber, pk))
			continue;
		if (d->type == SIFT_COLT_TEXT)
			card[c] = 1;			/* use the part dictionary cardinality */
		else if (d->type == SIFT_COLT_INT2 || d->type == SIFT_COLT_INT4 || d->type == SIFT_COLT_INT8 || d->type == SIFT_COLT_BOOL)
		{
			if (int_card != NULL)
				card[c] = int_card[c];
			else if (rows != NULL)
				card[c] = sift_pag_sample_distinct(&rows->cols[c], rows->nrows, SIFT_PAG_DERIVED_CARD);
		}
	}
	bms_free(pk);
	table_close(heap, AccessShareLock);
	return card;
}

SiftDerivedListBuild *
sift_derived_list_begin(Relation index, int ncols, const SiftPreaggDecl *decl, const SiftDerivedListBuildView *view, const uint8 *int_card, const SiftRows *rows)
{
	SiftDerivedListBuildView local;
	MemoryContext cx,
				old;
	SiftDerivedListBuild *b;
	SiftListLookupResolved *r;
	SiftColSchema stored;
	HASHCTL		ctl;

	if (view ? !view->snapshot : IsParallelWorker() || !sift_list_lookup_option(index))
		return NULL;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived list build");
	old = MemoryContextSwitchTo(cx);
	b = palloc0(sizeof(*b));
	b->cx = cx;
	b->granule = sift_mem_allocset_create(cx, "sift derived list granule");
	b->schema = sift_col_rel(index)->schema;
	b->decl = decl;
	b->ncols = ncols;
	b->owner = index->rd_rel->relowner;
	r = &b->r;
	stored = *b->schema;
	stored.ncols = ncols;
	if (!sift_list_lookup_resolve(index, &stored, r, false, view ? view->stamps.journal : NULL))
		goto skip;
	if (view)
		b->snap = RegisterSnapshot(view->snapshot);
	else
	{
		local = prepare_view(r);
		view = &local;
		b->snap = local.snapshot;
		if (!b->snap)
			goto skip;
	}
	b->h = (SiftDerivedListHdr) {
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
	if (!lookup_btree(b) || (!b->btree && RelationGetNumberOfBlocks(r->heap[1]) > LOOKUP_HEAP_PAGES))
		goto skip;
	ctl = (HASHCTL) {.keysize = sizeof(int64),.entrysize = sizeof(EntityEntry),.hcxt = cx};
	b->entity = hash_create("sift list entities", 128, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	scan_entity(b);
	if (b->skip)
		goto skip;
	b->row_card = derived_row_card(index, b->schema, ncols, int_card, rows);
	b->lookup = lookup_hash_create(cx, "sift list lookup keys", sizeof(LookupEntry));
	for (int i = 0; i < b->h.n_out; i++)
		b->dict[i] = lookup_hash_create(cx, "sift derived dictionary", sizeof(DictEntry));
	b->estate = CreateExecutorState();
	b->slot = table_slot_create(r->heap[1], &b->estate->es_tupleTable);
	b->qual = ExecInitQual(r->qual, NULL);
	if (!b->btree)
		scan_lookup(b);
	MemoryContextSwitchTo(old);
	return b;

skip:
	if (b->snap)
		UnregisterSnapshot(b->snap);
	if (b->btree)
		index_close(b->btree, AccessShareLock);
	sift_list_lookup_resolved_close(r, AccessShareLock);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return NULL;
}

static char *
element_text(const SiftColIn *c, const SiftDictEnc *dict, int e)
{
	if ((c->isnull && c->isnull[e]) || (c->tag && c->tag[e] == SIFT_COLTAG_JNULL))
		return NULL;
	if (c->dcode)
	{
		uint32		code = c->dcode[e];

		return pnstrdup(dict->p[code], dict->len[code]);
	}
	return pnstrdup(c->s[e], c->slen[e]);
}

static bool
derive(SiftDerivedListBuild *b, const SiftColIn *cols, const SiftDictEnc *const *dicts, int nrows, SiftColIn *out)
{
	const SiftColIn *fk = &cols[b->r.fk];
	const SiftColIn *list = &cols[b->r.group];
	const SiftColIn *flag = b->r.bypass >= 0 ? &cols[b->r.bypass] : NULL;
	uint32		base = list->eoff[0];
	uint32		n = list->eoff[nrows] - base;
	uint32	   *code[2];
	bool	   *null[2];

	for (int i = 0; i < b->h.n_out; i++)
	{
		code[i] = palloc0_array(uint32, Max(n, 1));
		null[i] = palloc_array(bool, Max(n, 1));
		out[i] = (SiftColIn) {.kind = SIFT_CELL_STR,.group1 = b->h.list_group1,.dcode = code[i],.isnull = null[i]};
	}
	for (int row = 0; row < nrows; row++)
	{
		uint8		tag = flag && flag->tag ? flag->tag[row] : 0;
		bool		bypass = flag && sift_key_row_present(flag->isnull && flag->isnull[row], tag);
		EntityEntry *entity = bypass || (fk->isnull && fk->isnull[row]) ? NULL : hash_search(b->entity, &fk->i[row], HASH_FIND, NULL);

		for (uint32 e = list->eoff[row] - base; e < list->eoff[row + 1] - base; e++)
		{
			LookupKey	key = {.v = {entity ? entity->attr : NULL}};
			LookupEntry *entry = NULL;

			for (int i = 0; i < 2 && b->r.raw[i] >= 0; i++)
				key.v[i + 1] = element_text(&cols[b->r.raw[i]], dicts[b->r.raw[i]], e);
			if (key.v[0] && key.v[1] && (!b->r.key[1] || key.v[2]))
				entry = probe(b, &key);
			if (b->skip || (entry && entry->duplicate))
				return false;
			for (int i = 0; i < b->h.n_out; i++)
			{
				const char *str = bypass ? key.v[i + 1] : entry ? entry->out[i] : NULL;
				LookupKey	dkey = {.v = {str}};
				bool		found;
				DictEntry  *d;

				null[i][e] = str == NULL;
				if (!str)
					continue;
				d = hash_search(b->dict[i], &dkey, HASH_ENTER, &found);
				if (!found)
				{
					d->code = hash_get_num_entries(b->dict[i]) - 1;
					b->dict_bytes[i] += strlen(str);
					if (d->code >= DERIVED_DICT_MAX || b->dict_bytes[i] > DERIVED_DICT_BYTES)
						return false;
					MemoryContext old = MemoryContextSwitchTo(b->cx);

					d->key.v[0] = pstrdup(str);
					sift_part_buf_append(&b->dict_entries[i], &d, sizeof(d));
					MemoryContextSwitchTo(old);
				}
				code[i][e] = d->code;
			}
		}
	}
	return true;
}

static bool
derive_granule_ok(const SiftDerivedListBuild *b, const SiftColIn *cols, int nrows)
{
	const SiftColIn *list = &cols[b->r.group];
	const int	leaves[] = {b->r.fk, b->r.group, b->r.bypass, b->r.raw[0], b->r.raw[1]};

	for (int i = 0; i < lengthof(leaves); i++)
	{
		const int	leaf = leaves[i];
		const uint8 *tags = leaf >= 0 ? cols[leaf].tag : NULL;
		const int	n = i < 3 ? nrows : list->eoff[nrows] - list->eoff[0];

		for (int j = 0; tags && j < n; j++)
			if (i == 2 ? tags[j] == SIFT_COLTAG_UNSURE : tags[j] != 0 && tags[j] != SIFT_COLTAG_JNULL)
				return false;
	}
	return true;
}

void
sift_derived_list_add(SiftDerivedListBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 bytes)
{
	MemoryContext old;
	SiftColIn  *all;
	const SiftDictEnc **adict;
	int			n;

	if (!b || b->skip)
		return;
	if (!derive_granule_ok(b, cols, nrows))
	{
		if (b->pa)
			sift_preagg_v2_skip_granule(b->pa, g);
		return;
	}
	n = b->ncols + b->h.n_out;
	old = MemoryContextSwitchTo(b->granule);
	all = palloc_array(SiftColIn, n);
	adict = palloc0_array(const SiftDictEnc *, n);
	memcpy(all, cols, b->ncols * sizeof(*all));
	if (dicts)
		memcpy(adict, dicts, b->ncols * sizeof(*adict));
	if (!derive(b, cols, adict, nrows, all + b->ncols))
		b->skip = true;
	if (!b->skip && !b->pa)
	{
		SiftPreaggPlan plan = {0};
		SiftRows	rows = {.ncols = n,.nrows = nrows,.cols = all,.preagg_decl = b->decl};
		int			month = -1;

		for (int c = 0; c < b->ncols; c++)
			if (b->schema->cols[c].type == SIFT_COLT_DATE && cols[c].group1 == 0)
			{
				month = c;
				break;
			}
		if (sift_pag_plan_derived(&rows, adict, &plan, b->r.fk, month, b->h.n_out, b->r.raw, b->row_card))
		{
			MemoryContextSwitchTo(b->cx);
			b->budget.slack = DERIVED_ROW_SLACK;
			b->pa = sift_preagg_v2_begin(&plan, 1, &b->budget);
			MemoryContextSwitchTo(b->granule);
		}
	}
	if (b->pa && !b->skip)
	{
		const uint32 *off = cols[b->r.group].eoff;

		sift_preagg_v2_grow(b->pa, g + 1);

		sift_preagg_v2_add_granule(b->pa, g, all, nrows, adict, Max(bytes, (uint64) (off[nrows] - off[0]) * DERIVED_ELEMENT_BYTES));
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(b->granule);
}

static int
dict_cmp(const void *a, const void *b)
{
	const DictEntry *x = *(DictEntry *const *) a,
			   *y = *(DictEntry *const *) b;

	return strcmp(x->key.v[0], y->key.v[0]);
}

static uint32 *
put_dict(SiftPartBuf *dict, SiftPartBuf *out)
{
	uint32		n = dict->len / sizeof(DictEntry *);
	DictEntry **entries = (DictEntry **) dict->data;
	uint32	   *rank = palloc_array(uint32, Max(n, 1));
	uint32		off = 0;

	if (n > 1)
		qsort(entries, n, sizeof(*entries), dict_cmp);
	sift_part_buf_append(out, &n, sizeof(n));
	sift_part_buf_append(out, &off, sizeof(off));
	for (uint32 i = 0; i < n; i++)
	{
		off += strlen(entries[i]->key.v[0]);
		rank[entries[i]->code] = i;
		sift_part_buf_append(out, &off, sizeof(off));
	}
	for (uint32 i = 0; i < n; i++)
		sift_part_buf_append(out, entries[i]->key.v[0], strlen(entries[i]->key.v[0]));
	return rank;
}

static int
cell_cmp(const void *a, const void *b)
{
	const SiftPreaggGroupHdr *x = a,
			   *y = b;

	if (x->dim_null_mask != y->dim_null_mask)
		return x->dim_null_mask < y->dim_null_mask ? -1 : 1;
	for (int d = 0; d < SIFT_PREAGG_MAX_DIMS; d++)
		if (x->keys[d] != y->keys[d])
			return x->keys[d] < y->keys[d] ? -1 : 1;
	return 0;
}

static void
virtualize(SiftDerivedListBuild *b, SiftPreaggSecHdr *pa, uint32 **rank)
{
	SiftPreaggCubeDesc *cubes = (SiftPreaggCubeDesc *) ((char *) pa + pa->cubes_off);

	for (int c = 0; c < pa->ncubes; c++)
	{
		SiftPreaggCubeDesc *cd = &cubes[c];
		const uint32 *dir = (const uint32 *) ((char *) pa + cd->gran_dir_off);
		uint32		cell = sift_pag_cell_size(cd);
		char	   *cells = (char *) pa + cd->cells_off;

		for (int d = 0; d < cd->ndims; d++)
		{
			int			i = cd->dim_leaf[d] - b->ncols;

			if (i < 0)
				continue;
			cd->dim_leaf[d] = SIFT_DERIVED_LEAF(i);
			for (uint32 k = 0; k < dir[pa->ngranules]; k++)
			{
				SiftPreaggGroupHdr *gh = (SiftPreaggGroupHdr *) (cells + (uint64) k * cell);

				if (!(gh->dim_null_mask & (1 << d)))
					gh->keys[d] = rank[i][gh->keys[d]];
			}
		}
		for (uint32 g = 0; g < pa->ngranules; g++)
		{
			/* check-complexity: allow qsort-in-loop: each granule is a separate run of at most 8192 cells */
			qsort(cells + (uint64) dir[g] * cell, dir[g + 1] - dir[g], cell, cell_cmp);
		}
	}
}

static void
close_build(SiftDerivedListBuild *b, LOCKMODE lock)
{
	if (!b)
		return;
	ExecResetTupleTable(b->estate->es_tupleTable, false);
	FreeExecutorState(b->estate);
	if (b->btree)
		index_close(b->btree, lock);
	sift_list_lookup_resolved_close(&b->r, lock);
	UnregisterSnapshot(b->snap);
	MemoryContextDelete(b->cx);
}

void
sift_derived_list_abort(SiftDerivedListBuild *b)
{
	close_build(b, AccessShareLock);
}

void *
sift_derived_list_finish(SiftDerivedListBuild *b, uint32 ng, uint64 *len)
{
	SiftPartBuf out = {0};

	if (!b)
		return NULL;
	if (!b->skip && b->pa && ng > 0)
	{
		SiftDerivedListHdr *h = &b->h;
		uint32	   *rank[2];
		uint64		pa_len;
		void	   *pa = sift_preagg_v2_finish_ng(b->pa, ng, &pa_len);

		if (pa)
		{
			sift_part_buf_append(&out, h, sizeof(*h));
			if (b->r.where)
			{
				h->where_str_off = out.len;
				h->where_str_len = strlen(b->r.where);
				sift_part_buf_append(&out, b->r.where, h->where_str_len);
			}
			for (int i = 0; i < h->n_out; i++)
			{
				sift_part_buf_pad8(&out);
				h->dict_off[i] = out.len;
				rank[i] = put_dict(&b->dict_entries[i], &out);
				h->dict_len[i] = out.len - h->dict_off[i];
			}
			virtualize(b, pa, rank);
			sift_part_buf_pad8(&out);
			h->preagg_off = out.len;
			h->preagg_len = pa_len;
			sift_part_buf_append(&out, pa, pa_len);
			memcpy(out.data, h, sizeof(*h));
			for (int i = 0; i < h->n_out; i++)
				pfree(rank[i]);
			pfree(pa);
		}
	}
	close_build(b, out.data ? NoLock : AccessShareLock);
	*len = out.len;
	return out.data;
}

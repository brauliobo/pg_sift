/*
 * col/f2/scope/twohop.c - the pairs (member, scope key) of a scope of format major 2, read from the btrees its declaration records, as the snapshot sees them: the pairs relation itself, and for a
 * scope of two paths the union of those and of the members of the groups the joined path gives each key (the joined relation holds (group, key), the via relation (group, member)). The pairs are
 * collected within maintenance_work_mem: past it they go to sorts that write their runs to temporary files (spool.h), and the map is made from their sorted rows.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/visibilitymap.h"
#include "access/xact.h"
#include "catalog/pg_am_d.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "optimizer/optimizer.h"
#include "storage/bufmgr.h"
#include "storage/predicate.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"

#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/spool.h"
#include "col/scope/scope.h"
#include "core/cache_slot.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/store/ops.h"

bool
sift_f2s_int_type(Oid type)
{
	return type == INT2OID || type == INT4OID || type == INT8OID;
}

/* The rows (a, b) of the btree of rel under snap: the pairs when a is the member and b the key; the (group, key) or (group, member) rows of a hop. A string column is read as the codes of its map; out NULL: the rows are only met, so that a writer's map holds every key */
static void
scan_pairs(Oid btree, Relation rel, AttrNumber a, SiftKeyMap *ma, AttrNumber b, SiftKeyMap *mb, Snapshot snap, SiftScopeSpool *out)
{
	Relation	ix = index_open(btree, AccessShareLock);
	IndexScanDesc scan = sift_index_beginscan(rel, ix, snap, 0);
	TupleTableSlot *slot = table_slot_create(rel, NULL);
	const Oid	ta = TupleDescAttr(rel->rd_att, a - 1)->atttypid,
				tb = TupleDescAttr(rel->rd_att, b - 1)->atttypid;

	if (ma != NULL)
		sift_keymap_hold(ma);
	if (mb != NULL)
		sift_keymap_hold(mb);
	index_rescan(scan, NULL, 0, NULL, 0);
	while (index_getnext_slot(scan, ForwardScanDirection, slot))
	{
		bool		na,
					nb;
		const Datum x = slot_getattr(slot, a, &na),
					y = slot_getattr(slot, b, &nb);

		CHECK_FOR_INTERRUPTS();
		if (!na && !nb)
		{
			const int64 code_a = sift_scope_key_code(ta, ma, x),
						code_b = sift_scope_key_code(tb, mb, y);

			if (out != NULL)
				sift_scope_spool_put(out, code_a, code_b);
		}
	}
	if (mb != NULL)
		sift_keymap_release(mb);
	if (ma != NULL)
		sift_keymap_release(ma);
	ExecDropSingleTupleTableSlot(slot);
	index_endscan(scan);
	index_close(ix, NoLock);
}

/* The members of each group the joined path gives a key: the (group, member) rows of the via relation that meet the (group, key) rows, both read ascending (a group's keys once each) */
static void
join_via(SiftScopeSpool *groups, SiftScopeSpool *hop, SiftScopeSpool *out)
{
	int64	   *keys = NULL;
	int64		g,
				k,
				hg,
				member,
				run = 0;
	uint32		nk = 0,
				cap = 0;
	bool		have = false,
				more;

	sift_scope_spool_sort(groups);
	sift_scope_spool_sort(hop);
	more = sift_scope_spool_next(groups, &g, &k);
	while (sift_scope_spool_next(hop, &hg, &member))
	{
		CHECK_FOR_INTERRUPTS();
		while (more && g < hg)
			more = sift_scope_spool_next(groups, &g, &k);
		if (!have || run != hg)
		{
			nk = 0;
			for (; more && g == hg; more = sift_scope_spool_next(groups, &g, &k))
			{
				if (nk > 0 && keys[nk - 1] == k)
					continue;
				if (nk == cap)
					keys = keys ? repalloc(keys, sizeof(int64) * (cap *= 2)) : palloc(sizeof(int64) * (cap = 64));
				keys[nk++] = k;
			}
			run = hg;
			have = true;
		}
		for (uint32 i = 0; i < nk; i++)
			sift_scope_spool_put(out, member, keys[i]);
	}
	if (keys != NULL)
		pfree(keys);
}

/*
 * The pairs the joined path of a scope of two paths gives (the members of the via relation, coded by the member map mm, with the keys of their groups, coded by km), into pairs; NULL: the rows are
 * only met, so that a writer's maps hold every key and member
 */
static void
scan_hops(Relation heap, Relation index, const SiftScopeSpec *spec, SiftKeyMap *mm, SiftKeyMap *km, Snapshot snap, SiftMemTracker *mem, SiftScopeSpool *pairs)
{
	SiftScopeSpool *groups = pairs != NULL ? sift_scope_spool_new(mem) : NULL,
			   *hop = pairs != NULL ? sift_scope_spool_new(mem) : NULL;
	Relation	joined,
				via;
	AttrNumber	g1,
				k1,
				g2,
				m2;
	const Oid	b1 = sift_scope_hop_index(heap, index, spec, 1, &joined, &g1, &k1),
				b2 = sift_scope_hop_index(heap, index, spec, 2, &via, &g2, &m2);

	scan_pairs(b1, joined, g1, NULL, k1, km, snap, groups);
	scan_pairs(b2, via, g2, NULL, m2, mm, snap, hop);
	if (pairs != NULL)
	{
		join_via(groups, hop, pairs);
		sift_scope_spool_free(groups);
		sift_scope_spool_free(hop);
	}
	table_close(via, NoLock);
	table_close(joined, NoLock);
}

void *
sift_f2s_pairs_array(uint64 n, Size width)
{
	/* check-memory: allow pairmap arrays follow the scope pairs and need > 1 GiB past 134M members / 268M pairs */
	return MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(n, (uint64) 1) * width);
}

/* The distinct keys of the sorted (key, 0) rows */
static int64 *
distinct_keys(SiftScopeSpool *keys, uint32 *nk)
{
	int64	   *out;
	int64		a,
				b,
				prev = 0;

	*nk = 0;
	for (; sift_scope_spool_next(keys, &a, &b); prev = a)
	{
		CHECK_FOR_INTERRUPTS();
		*nk += *nk == 0 || a != prev;
	}
	out = sift_f2s_pairs_array(*nk, sizeof(int64));
	sift_scope_spool_rewind(keys);
	for (uint32 k = 0; sift_scope_spool_next(keys, &a, &b);)
		if (k == 0 || out[k - 1] != a)
			out[k++] = a;
	return out;
}

/*
 * The map of pairs that went to a sort, made as sift_spm_build makes it of the pairs of an array: the keys of the pairs sorted and distinct, then the keys of each member by their ordinals; a
 * multiset keeps the repeated pairs. A first read counts the members and the pairs and spools the keys, so that each array is allocated once at its size.
 */
static SiftScopePairMap *
sorted_map(SiftScopeSpool *pairs, SiftMemTracker *mem, bool multiset)
{
	SiftScopePairMap *pm = palloc0(sizeof(*pm));
	SiftScopeSpool *keys = sift_scope_spool_new(mem);
	uint32		nmem = 0;
	uint64		n = 0;
	int64		a,
				b,
				pa = 0,
				pb = 0;

	sift_scope_spool_sort(pairs);
	for (; sift_scope_spool_next(pairs, &a, &b); pa = a, pb = b)
	{
		CHECK_FOR_INTERRUPTS();
		if (!multiset && n > 0 && a == pa && b == pb)
			continue;
		nmem += n == 0 || a != pa;
		n++;
		sift_scope_spool_put(keys, b, 0);
	}
	sift_scope_spool_sort(keys);
	pm->scope_keys = distinct_keys(keys, &pm->nkeys);
	sift_scope_spool_free(keys);
	pm->member_ids = sift_f2s_pairs_array(nmem, sizeof(int64));
	pm->offsets = sift_f2s_pairs_array((uint64) nmem + 1, sizeof(uint64));
	pm->key_ordinals = sift_f2s_pairs_array(n, sizeof(uint32));
	sift_scope_spool_rewind(pairs);
	for (; sift_scope_spool_next(pairs, &a, &b); pa = a, pb = b)
	{
		CHECK_FOR_INTERRUPTS();
		if (!multiset && pm->npairs > 0 && a == pa && b == pb)
			continue;
		if (pm->npairs == 0 || a != pa)
		{
			pm->member_ids[pm->nmembers] = a;
			pm->offsets[pm->nmembers++] = pm->npairs;
		}
		pm->key_ordinals[pm->npairs++] = (uint32) sift_spm_key_ordinal(pm, b);
	}
	pm->offsets[pm->nmembers] = pm->npairs;
	return pm;
}

/* The map of the codes of the scope key of the pairs relation: NULL for an integer key; a writer's interns the keys the store lacks, all of them as one run (the pass that meets them comes first) */
SiftKeyMap *
sift_f2s_key_map(Relation heap, Relation index, const SiftScopeSpec *spec, bool write)
{
	Relation	rel;
	AttrNumber	member,
				key;
	SiftKeyMap *km;

	if (heap == index)
		(void) sift_scope_relation_index(heap, index, spec, &rel, &member, &key);
	else
		sift_scope_relation(heap, index, spec, &rel, &member, &key);
	km = sift_keymap_open(rel, key, write);
	table_close(rel, NoLock);
	return km;
}

static void
check_pair_types(Relation rel, AttrNumber member, AttrNumber key, const char *what)
{
	const Oid	tkey = TupleDescAttr(rel->rd_att, key - 1)->atttypid;

	if (!sift_f2s_pair_types(TupleDescAttr(rel->rd_att, member - 1)->atttypid, tkey))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("the pairs of scope \"%s\" are not integers or strings", what),
						errhint("Format major 2 summarizes scopes whose member is an integer, text, varchar or uuid column and whose key is an integer, date, timestamp, timestamptz, text, varchar or uuid column.")));
}

static void
collect(SiftKeyMap *m, bool on)
{
	if (m != NULL)
		sift_keymap_collect(m, on);
}

static SiftScopePairMap *
spool_map(SiftScopeSpool *pairs, SiftMemTracker *mem, bool multiset)
{
	SiftScopePairMap *pm;

	if (sift_scope_spool_spilled(pairs))
		pm = sorted_map(pairs, mem, multiset);
	else
	{
		uint32		n;
		SiftScopeMemberKey *rows = sift_scope_spool_rows(pairs, &n);

		pm = sift_spm_build(rows, n, multiset);
	}
	sift_scope_spool_free(pairs);
	sift_mem_end(mem);
	return pm;
}

SiftScopePairMap *
sift_f2s_load_pairs(Relation heap, Relation index, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km, bool intern)
{
	SiftMemTracker mem;
	SiftScopeSpool *pairs;
	Relation	rel;
	AttrNumber	m0,
				k0;
	const Oid	b0 = sift_scope_relation_index(heap, index, sc->spec, &rel, &m0, &k0);
	SiftKeyMap *mm = sift_f2s_mem_map(sc->mem);
	const bool	multiset = sift_scope_pairs_multiset(index, sc->spec);

	check_pair_types(rel, m0, k0, sc->spec->key_name);
	sift_mem_init(&mem, "scope pairs", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
	pairs = sift_scope_spool_new(&mem);
	if (intern && (km != NULL || mm != NULL))
	{
		collect(km, true);
		collect(mm, true);
		scan_pairs(b0, rel, m0, mm, k0, km, snap, NULL);
		if (sc->spec->joined != NULL)
			scan_hops(heap, index, sc->spec, mm, km, snap, &mem, NULL);
		collect(km, false);
		collect(mm, false);
	}
	scan_pairs(b0, rel, m0, mm, k0, km, snap, pairs);
	table_close(rel, NoLock);
	if (sc->spec->joined != NULL)
		scan_hops(heap, index, sc->spec, mm, km, snap, &mem, pairs);
	return spool_map(pairs, &mem, multiset);
}

static bool
key_leads(Relation ix, Form_pg_attribute key, Oid equality)
{
	const FormData_pg_index *i = ix->rd_index;

	if (ix->rd_rel->relam != BTREE_AM_OID || !i->indisvalid || !i->indisready || i->indkey.values[0] != key->attnum ||
		ix->rd_indcollation[0] != key->attcollation ||
		(i->indcheckxmin && !TransactionIdPrecedes(HeapTupleHeaderGetXmin(ix->rd_indextuple->t_data), TransactionXmin)))
		return false;
	return get_opcode(get_opfamily_member(ix->rd_opfamily[0], ix->rd_opcintype[0], ix->rd_opcintype[0], BTEqualStrategyNumber)) == equality;
}

static bool
same_predicate(Relation a, Relation b)
{
	List	   *ap = RelationGetIndexPredicate(a),
			   *bp = RelationGetIndexPredicate(b);

	return predicate_implied_by(ap, bp, false) && predicate_implied_by(bp, ap, false);
}

static int
index_att_pos(Relation ix, AttrNumber att)
{
	if (!OidIsValid(att))
		return 0;
	for (int i = 0; i < ix->rd_index->indnatts; i++)
		if (ix->rd_index->indkey.values[i] == att)
			return index_can_return(ix, i + 1) ? i + 1 : 0;
	return 0;
}

static Relation
key_index(Relation rel, Oid btree, Form_pg_attribute key, AttrNumber cover)
{
	Relation	def = index_open(btree, AccessShareLock);
	Relation	found = NULL;
	ScanKeyData sk;

	sift_scope_key_eq_init(&sk, 1, key->atttypid, key->attcollation, 0);
	if (key_leads(def, key, sk.sk_func.fn_oid))
	{
		if (cover == InvalidAttrNumber || (index_att_pos(def, key->attnum) > 0 && index_att_pos(def, cover) > 0))
			return def;
		found = def;
	}
	foreach_oid(oid, RelationGetIndexList(rel))
	{
		Relation	ix;

		if (oid == btree)
			continue;
		ix = index_open(oid, AccessShareLock);
		if (key_leads(ix, key, sk.sk_func.fn_oid) && same_predicate(ix, def))
		{
			if (cover != InvalidAttrNumber && index_att_pos(ix, key->attnum) > 0 && index_att_pos(ix, cover) > 0)
			{
				if (found != NULL)
					index_close(found, AccessShareLock);
				else
					index_close(def, AccessShareLock);
				return ix;
			}
			if (found == NULL)
			{
				found = ix;
				continue;
			}
		}
		index_close(ix, AccessShareLock);
	}
	if (found != def)
		index_close(def, AccessShareLock);
	return found;
}

static void
probe_emit(int64 key, int64 code, SiftScopeSpool *pairs, const int64 *filter, uint32 nfilter, bool reverse)
{
	if (filter == NULL || bsearch(&code, filter, nfilter, sizeof(code), sift_cmp_i64) != NULL)
		sift_scope_spool_put(pairs, reverse ? key : code, reverse ? code : key);
}

static void
probe_collect(int64 **collected, uint32 *cap, uint32 *nc, int64 code)
{
	if (*nc == *cap)
	{
		*cap = Max(*cap * 2, 16);
		/* check-memory: allow bounded per probe key */
		*collected = *collected == NULL ? palloc(sizeof(int64) * *cap) : repalloc(*collected, sizeof(int64) * *cap);
	}
	(*collected)[(*nc)++] = code;
}

#define PROBE_CACHE_COLLECT_MAX 65536U
#define PROBE_META_CHECK_AT     4096U

typedef struct ProbeBudget
{
	Relation	index;
	int			ord;
	uint64		limit;
	uint64		emitted;
	uint64		est;
	bool		exceeded;
	bool		checked_meta;
} ProbeBudget;

static bool key_members_over_budget(Relation index, int ord, Snapshot snap, const int64 *keys, uint32 nkeys, uint64 *est_out);

static inline bool
probe_budget_hit(ProbeBudget *b, Snapshot snap, const int64 *keys, uint32 nkeys, uint64 add)
{
	if (b == NULL)
		return false;
	b->emitted += add;
	if (b->emitted > b->limit)
	{
		b->est = b->emitted;
		b->exceeded = true;
		return true;
	}
	if (!b->checked_meta && b->emitted >= PROBE_META_CHECK_AT)
	{
		b->checked_meta = true;
		if (key_members_over_budget(b->index, b->ord, snap, keys, nkeys, &b->est))
		{
			b->exceeded = true;
			return true;
		}
	}
	return false;
}

static void
probe_keys(Relation rel, Relation ix, Form_pg_attribute a, Form_pg_attribute b, SiftKeyMap *mm, SiftKeyMap *km, Snapshot snap,
		   const int64 *keys, uint32 nkeys, SiftScopeSpool *pairs, const int64 *filter, uint32 nfilter, bool reverse, ProbeBudget *budget)
{
	const bool	cacheable = mm == NULL && km == NULL && snap != NULL && snap->snapshot_type == SNAPSHOT_MVCC && !IsolationIsSerializable();
	const uint32 cache_cap = PROBE_CACHE_COLLECT_MAX;
	const int	pos_a = index_att_pos(ix, a->attnum),
				pos_b = index_att_pos(ix, b->attnum);
	const bool	ios = pos_a > 0 && pos_b > 0 && rel->rd_rel->relam == HEAP_TABLE_AM_OID &&
		snap != NULL && snap->snapshot_type == SNAPSHOT_MVCC &&
		index_can_return(ix, pos_a) && index_can_return(ix, pos_b);
	IndexScanDesc scan = NULL;
	TupleTableSlot *slot = NULL;
	ScanKeyData sk;
	Buffer		vmbuf = InvalidBuffer;
	int64	   *collected = NULL;
	uint32		cap = 0;

	if (km != NULL)
		sift_keymap_hold(km);
	if (mm != NULL)
		sift_keymap_hold(mm);
	sift_scope_key_eq_init(&sk, 1, b->atttypid, b->attcollation, 0);
	for (uint32 k = 0; k < nkeys && (budget == NULL || !budget->exceeded); k++)
	{
		uint32		nhit = 0,
					nc = 0;
		bool		cache_this = cacheable && cache_cap > 0;
		const int64 *hit = NULL;
		SiftCachePin *pin;

		if (cacheable && sift_f2s_probe_cache_get(rel, ix, a->attnum, b->attnum, keys[k], snap, &hit, &nhit, &pin))
		{
			const bool	over = probe_budget_hit(budget, snap, keys, nkeys, nhit);

			for (uint32 i = 0; !over && i < nhit; i++)
				probe_emit(keys[k], hit[i], pairs, filter, nfilter, reverse);
			sift_pin_cache_unpin(pin);
			if (over)
				break;
			continue;
		}
		if (scan == NULL)
		{
			scan = sift_index_beginscan(rel, ix, snap, 1);
			slot = table_slot_create(rel, NULL);
			if (ios)
				scan->xs_want_itup = true;
		}
		sk.sk_argument = sift_scope_key_datum(b->atttypid, km, keys[k]);
		index_rescan(scan, &sk, 1, NULL, 0);
		if (ios)
		{
			for (ItemPointer tid; (tid = index_getnext_tid(scan, ForwardScanDirection)) != NULL;)
			{
				bool		null_a,
							null_b;
				Datum		x,
							y;

				CHECK_FOR_INTERRUPTS();
				if (VM_ALL_VISIBLE(rel, ItemPointerGetBlockNumber(tid), &vmbuf) && scan->xs_itup != NULL)
				{
					PredicateLockPage(rel, ItemPointerGetBlockNumber(tid), snap);
					x = index_getattr(scan->xs_itup, pos_a, scan->xs_itupdesc, &null_a);
					y = index_getattr(scan->xs_itup, pos_b, scan->xs_itupdesc, &null_b);
				}
				else
				{
					bool		got = false;

					do
					{
						if (index_fetch_heap(scan, slot))
						{
							got = true;
							break;
						}
					} while (scan->xs_heap_continue);
					if (!got)
						continue;
					x = slot_getattr(slot, a->attnum, &null_a);
					y = slot_getattr(slot, b->attnum, &null_b);
				}
				if (!null_a && !null_b && sift_scope_key_code(b->atttypid, km, y) == keys[k])
				{
					int64		code = sift_scope_key_code(a->atttypid, mm, x);

					if (probe_budget_hit(budget, snap, keys, nkeys, 1))
					{
						cache_this = false;
						break;
					}
					probe_emit(keys[k], code, pairs, filter, nfilter, reverse);
					if (cache_this)
					{
						if (nc < cache_cap)
							probe_collect(&collected, &cap, &nc, code);
						else
							cache_this = false;
					}
				}
			}
		}
		else
		{
			while (index_getnext_slot(scan, ForwardScanDirection, slot))
			{
				bool		null_a,
							null_b;
				Datum		x = slot_getattr(slot, a->attnum, &null_a),
							y = slot_getattr(slot, b->attnum, &null_b);

				CHECK_FOR_INTERRUPTS();
				if (!null_a && !null_b && sift_scope_key_code(b->atttypid, km, y) == keys[k])
				{
					int64		code = sift_scope_key_code(a->atttypid, mm, x);

					if (probe_budget_hit(budget, snap, keys, nkeys, 1))
					{
						cache_this = false;
						break;
					}
					probe_emit(keys[k], code, pairs, filter, nfilter, reverse);
					if (cache_this)
					{
						if (nc < cache_cap)
							probe_collect(&collected, &cap, &nc, code);
						else
							cache_this = false;
					}
				}
			}
		}
		if (cache_this)
			sift_f2s_probe_cache_put(rel, ix, a->attnum, b->attnum, keys[k], snap, collected, nc);
		if (!b->attbyval)
			pfree(DatumGetPointer(sk.sk_argument));
	}
	if (collected != NULL)
		pfree(collected);
	if (BufferIsValid(vmbuf))
		ReleaseBuffer(vmbuf);
	if (mm != NULL)
		sift_keymap_release(mm);
	if (km != NULL)
		sift_keymap_release(km);
	if (slot != NULL)
		ExecDropSingleTupleTableSlot(slot);
	if (scan != NULL)
		index_endscan(scan);
}

static void
probe_via(Relation via, Relation ix, Form_pg_attribute group, Form_pg_attribute member, SiftKeyMap *mm,
		  Snapshot snap, SiftScopeSpool *groups, SiftScopeSpool *pairs, const int64 *filter, uint32 nfilter, bool reverse)
{
	IndexScanDesc scan = sift_index_beginscan(via, ix, snap, 1);
	TupleTableSlot *slot = table_slot_create(via, NULL);
	ScanKeyData sk;
	int64		g, key, next, next_key;
	bool		more;
	uint32		cap = 0;
	int64	   *keys = NULL;

	if (mm != NULL)
		sift_keymap_hold(mm);
	sift_scope_key_eq_init(&sk, 1, group->atttypid, group->attcollation, 0);
	sift_scope_spool_sort(groups);
	more = sift_scope_spool_next(groups, &next, &next_key);
	while (more)
	{
		uint32		n = 0;

		g = next;
		do
		{
			key = next_key;
			if (n == 0 || keys[n - 1] != key)
			{
				if (n == cap)
				{
					cap = Max(cap * 2, 16);
					keys = keys == NULL ? palloc(sizeof(*keys) * cap) : repalloc(keys, sizeof(*keys) * cap);
				}
				keys[n++] = key;
			}
			more = sift_scope_spool_next(groups, &next, &next_key);
		} while (more && next == g);
		sk.sk_argument = sift_scope_key_datum(group->atttypid, NULL, g);
		index_rescan(scan, &sk, 1, NULL, 0);
		while (index_getnext_slot(scan, ForwardScanDirection, slot))
		{
			bool		isnull;
			Datum		value = slot_getattr(slot, member->attnum, &isnull);

			CHECK_FOR_INTERRUPTS();
			if (!isnull)
			{
				int64		code = sift_scope_key_code(member->atttypid, mm, value);

				if (filter == NULL || bsearch(&code, filter, nfilter, sizeof(code), sift_cmp_i64) != NULL)
					for (uint32 k = 0; k < n; k++)
						sift_scope_spool_put(pairs, reverse ? keys[k] : code, reverse ? code : keys[k]);
			}
		}
	}
	if (keys != NULL)
		pfree(keys);
	if (mm != NULL)
		sift_keymap_release(mm);
	ExecDropSingleTupleTableSlot(slot);
	index_endscan(scan);
}

static bool
probe_hops(Relation heap, Relation index, const SiftScopeSpec *spec, SiftKeyMap *mm, SiftKeyMap *km,
		   Snapshot snap, const int64 *keys, uint32 nkeys, SiftMemTracker *mem, SiftScopeSpool *pairs)
{
	Relation	joined,
				via;
	AttrNumber	g1, k1, g2, m2;
	Oid			b1 = sift_scope_hop_index(heap, index, spec, 1, &joined, &g1, &k1);
	Oid			b2 = sift_scope_hop_index(heap, index, spec, 2, &via, &g2, &m2);
	Relation	jix = key_index(joined, b1, TupleDescAttr(joined->rd_att, k1 - 1), g1);
	Relation	vix = key_index(via, b2, TupleDescAttr(via->rd_att, g2 - 1), m2);
	bool		probed = jix != NULL && vix != NULL;

	if (probed)
	{
		SiftScopeSpool *groups = sift_scope_spool_new(mem);

		probe_keys(joined, jix, TupleDescAttr(joined->rd_att, g1 - 1), TupleDescAttr(joined->rd_att, k1 - 1), NULL, km, snap, keys, nkeys, groups, NULL, 0, false, NULL);
		probe_via(via, vix, TupleDescAttr(via->rd_att, g2 - 1), TupleDescAttr(via->rd_att, m2 - 1), mm, snap, groups, pairs, NULL, 0, false);
		sift_scope_spool_free(groups);
	}
	if (jix != NULL)
		index_close(jix, NoLock);
	if (vix != NULL)
		index_close(vix, NoLock);
	table_close(via, NoLock);
	table_close(joined, NoLock);
	return probed;
}

static SiftScopePairMap *
probe_pairs_budgeted(Relation heap, Relation index, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km,
					 const int64 *keys, uint32 nkeys, ProbeBudget *budget)
{
	Relation	rel,
				ix;
	AttrNumber	member,
				key;
	Oid			btree;
	SiftMemTracker mem;
	SiftScopeSpool *pairs;
	SiftKeyMap *mm = sift_f2s_mem_map(sc->mem);

	if (nkeys == 0)
		return NULL;
	btree = sift_scope_relation_index(heap, index, sc->spec, &rel, &member, &key);
	check_pair_types(rel, member, key, sc->spec->key_name);
	ix = key_index(rel, btree, TupleDescAttr(rel->rd_att, key - 1), member);
	if (ix == NULL)
	{
		table_close(rel, NoLock);
		return NULL;
	}
	sift_mem_init(&mem, "scope pairs", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
	pairs = sift_scope_spool_new(&mem);
	probe_keys(rel, ix, TupleDescAttr(rel->rd_att, member - 1), TupleDescAttr(rel->rd_att, key - 1), mm, km, snap, keys, nkeys, pairs, NULL, 0, false, budget);
	index_close(ix, NoLock);
	table_close(rel, NoLock);
	if (budget != NULL && budget->exceeded)
	{
		sift_scope_spool_free(pairs);
		sift_mem_end(&mem);
		return NULL;
	}
	if (sc->spec->joined != NULL && !probe_hops(heap, index, sc->spec, mm, km, snap, keys, nkeys, &mem, pairs))
	{
		sift_scope_spool_free(pairs);
		sift_mem_end(&mem);
		return NULL;
	}
	return spool_map(pairs, &mem, sift_scope_pairs_multiset(index, sc->spec));
}

SiftScopePairMap *
sift_f2s_probe_pairs(Relation heap, Relation index, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km, const int64 *keys, uint32 nkeys)
{
	return probe_pairs_budgeted(heap, index, sc, snap, km, keys, nkeys, NULL);
}

SiftScopePairMap *
sift_f2s_probe_edited(SiftF2ScopeParts *p)
{
	Relation	direct, joined, via;
	AttrNumber	member, key, g1, k1, g2, m2;
	const SiftScopeSpec *spec = p->sc->spec;
	Oid			b0 = sift_scope_relation_index(p->heap, p->rel, spec, &direct, &member, &key);
	Oid			b1 = sift_scope_hop_index(p->heap, p->rel, spec, 1, &joined, &g1, &k1);
	Oid			b2 = sift_scope_hop_index(p->heap, p->rel, spec, 2, &via, &g2, &m2);
	Relation	dix = key_index(direct, b0, TupleDescAttr(direct->rd_att, member - 1), key);
	Relation	jix = key_index(joined, b1, TupleDescAttr(joined->rd_att, g1 - 1), k1);
	Relation	vix = key_index(via, b2, TupleDescAttr(via->rd_att, m2 - 1), g2);
	SiftScopePairMap *map = NULL;

	if (dix != NULL && jix != NULL && vix != NULL)
	{
		SiftMemTracker mem;
		SiftScopeSpool *pairs,
				   *groups;
		SiftKeyMap *mm = sift_f2s_mem_map(p->sc->mem);

		sift_mem_init(&mem, "scope pair edits", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
		pairs = sift_scope_spool_new(&mem);
		groups = sift_scope_spool_new(&mem);
		probe_keys(direct, dix, TupleDescAttr(direct->rd_att, key - 1), TupleDescAttr(direct->rd_att, member - 1),
				   p->km, mm, p->snap, p->pair_changed, p->npair_changed, pairs, p->fkeys, p->nfkeys, true, NULL);
		probe_keys(via, vix, TupleDescAttr(via->rd_att, g2 - 1), TupleDescAttr(via->rd_att, m2 - 1),
				   NULL, mm, p->snap, p->pair_changed, p->npair_changed, groups, NULL, 0, false, NULL);
		probe_via(joined, jix, TupleDescAttr(joined->rd_att, g1 - 1), TupleDescAttr(joined->rd_att, k1 - 1),
				  p->km, p->snap, groups, pairs, p->fkeys, p->nfkeys, true);
		sift_scope_spool_free(groups);
		map = spool_map(pairs, &mem, false);
	}
	if (vix != NULL)
		index_close(vix, NoLock);
	if (jix != NULL)
		index_close(jix, NoLock);
	if (dix != NULL)
		index_close(dix, NoLock);
	table_close(via, NoLock);
	table_close(joined, NoLock);
	table_close(direct, NoLock);
	return map;
}

static uint32
owned_keys(const SiftScopePairMap *pm, uint32 member, const int64 *keys, uint32 nkeys)
{
	uint32		c = 0,
				prev = UINT32_MAX;

	for (uint64 i = pm->offsets[member]; i < pm->offsets[member + 1]; i++)
	{
		const uint32 ord = pm->key_ordinals[i];

		if (ord != prev)
			c += bsearch(&pm->scope_keys[ord], keys, nkeys, sizeof(int64), sift_cmp_i64) != NULL;
		prev = ord;
	}
	return c;
}

/* Pre-check estimated group cardinality against work_mem before materializing 100K+ pairs */
static bool
key_members_over_budget(Relation index, int ord, Snapshot snap, const int64 *keys, uint32 nkeys, uint64 *est_out)
{
	const uint64 max_members = Max(((uint64) work_mem * 1024) / (sizeof(Datum) + sizeof(uint32)), 1);
	SiftScopeMeta meta;
	uint64		total = 0;

	if (nkeys == 0 || !sift_f2s_object(index, ord, &meta, SIFT_SMETA_OPEN_LAZY_TOPK))
		return false;
	if (sift_f2s_pairs_unchanged(index, ord, &meta, snap))
	{
		for (uint32 i = 0; i < nkeys; i++)
		{
			SiftScopeL2Root scratch;
			const SiftScopeL2Root *r = sift_scope_l2_find(&meta, keys[i], &scratch);

			if (r != NULL)
				total += r->member_count;
		}
	}
	sift_scope_meta_close(&meta);
	if (total > max_members)
	{
		*est_out = total;
		return true;
	}
	return false;
}

/* The members of the pairs of the scope keys as the snapshot sees them, ascending, as values of the member column (the codes of a string member decoded), and how many of the keys each has a pair
 * with: the pairs of the declaration, its predicates and both of its paths included */
static bool
pairs_table_large(Relation heap, Relation index, const SiftF2ScopeCfg *sc)
{
	Relation	rel;
	AttrNumber	member,
				key;
	bool		large;

	(void) sift_scope_relation_index(heap, index, sc->spec, &rel, &member, &key);
	large = RelationGetNumberOfBlocks(rel) > 16;
	table_close(rel, NoLock);
	return large;
}

void
sift_f2s_key_members(Relation heap, Relation index, int ord, Snapshot snap, SiftKeyMap *km, const int64 *keys, uint32 nkeys, Oid member_type, SiftScopeMembers *out)
{
	SiftF2ScopeCfg sc;
	SiftScopePairMap *pm;
	SiftKeyMap *mm;
	ProbeBudget budget = {
		.index = index,
		.ord = ord,
		.limit = Max(((uint64) work_mem * 1024) / (sizeof(Datum) + sizeof(uint32)), 1)
	};
	SiftF2Store *store = sift_f2_store_open(index);

	sift_f2s_cfg(index, store, ord, &sc);
	sc.mem = sift_f2s_mem_open(heap, index, store, &sc, false);
	pm = probe_pairs_budgeted(heap, index, &sc, snap, km, keys, nkeys, &budget);
	if (budget.exceeded)
	{
		out->member = NULL;
		out->nkeys = NULL;
		out->n = (uint32) Min(budget.est, (uint64) UINT32_MAX);
		return;
	}
	if (pm == NULL)
	{
		if (pairs_table_large(heap, index, &sc) && key_members_over_budget(index, ord, snap, keys, nkeys, &budget.est))
		{
			out->member = NULL;
			out->nkeys = NULL;
			out->n = (uint32) Min(budget.est, (uint64) UINT32_MAX);
			return;
		}
		pm = sift_f2s_load_pairs(heap, index, &sc, snap, km, false);
	}
	mm = sift_f2s_mem_map(sc.mem);
	out->member = palloc(Max(pm->nmembers, 1) * sizeof(Datum));
	out->nkeys = palloc(Max(pm->nmembers, 1) * sizeof(uint32));
	out->n = 0;
	for (uint32 i = 0; i < pm->nmembers; i++)
	{
		const uint32 c = owned_keys(pm, i, keys, nkeys);

		if (c == 0)
			continue;
		out->member[out->n] = sift_scope_key_datum(member_type, mm, pm->member_ids[i]);
		out->nkeys[out->n++] = c;
	}
	sift_spm_free(pm);
}

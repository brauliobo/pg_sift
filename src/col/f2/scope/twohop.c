/*
 * col/f2/scope/twohop.c - the pairs (member, scope key) of a scope of format major 2, read from the btrees its declaration records, as the snapshot sees them: the pairs relation itself, and for a
 * scope of two paths the union of those and of the members of the groups the joined path gives each key (the joined relation holds (group, key), the via relation (group, member)). The pairs are
 * collected within maintenance_work_mem: past it they go to sorts that write their runs to temporary files (spool.h), and the map is made from their sorted rows.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/pg_am_d.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"

#include "col/api/journal.h"
#include "col/api/predicate.h"
#include "col/ixscan.h"
#include "col/f2/scope/int.h"
#include "col/f2/cube/probe.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/members.h"
#include "col/f2/scope/probe.h"
#include "col/scope/scope.h"
#include "core/cache_slot.h"
#include "core/cmp.h"
#include "core/memtrack.h"

bool
sift_f2s_int_type(Oid type)
{
	return type == INT2OID || type == INT4OID || type == INT8OID;
}

static SiftScopeSpool *
scan_pairs(Oid btree, Relation rel, AttrNumber a, SiftKeyMap *ma, AttrNumber b, SiftKeyMap *mb, Snapshot snap, SiftScopeSpool *out, SiftF2MemberRead *read)
{
	Relation	ix = index_open(btree, AccessShareLock);
	const Oid	ta = TupleDescAttr(rel->rd_att, a - 1)->atttypid,
				tb = TupleDescAttr(rel->rd_att, b - 1)->atttypid;
	SiftIxScan s;
	Datum		x,
				y;
	bool		na,
				nb;

	if (out == NULL && (ix->rd_index->indkey.values[0] != a || (ix->rd_indoption[0] & INDOPTION_DESC)))
		out = sift_scope_spool_new(&read->mem, SIFT_RUN_READ);
	if (ma != NULL)
		sift_keymap_hold(ma);
	if (mb != NULL)
		sift_keymap_hold(mb);
#ifdef SIFT_TESTING
	uint64		visits = 0;
#endif
	sift_ixscan_init2(&s, rel, ix, snap, 0, a, b);
	sift_ixscan_rescan(&s, NULL);
	while (sift_ixscan_next(&s, &x, &na, &y, &nb))
	{
		CHECK_FOR_INTERRUPTS();
#ifdef SIFT_TESTING
		visits++;
#endif
		if (!na && !nb)
		{
			const int64 code_b = sift_scope_key_code(tb, mb, y);
			const int64 *match = read ? sift_f2s_selected_key(read, code_b) : NULL;
			int64		code_a;

			if (read != NULL && match == NULL)
				continue;
			code_a = sift_scope_key_code(ta, ma, x);
			if (out != NULL)
				sift_scope_spool_put(out, code_a, code_b);
			else if (!sift_f2s_member_add(read, code_a, match))
				break;
		}
	}
#ifdef SIFT_TESTING
	elog(DEBUG1, "scope pair source: visits=" UINT64_FORMAT, visits);
#endif
	if (mb != NULL)
		sift_keymap_release(mb);
	if (ma != NULL)
		sift_keymap_release(ma);
	if (read != NULL)
		(void) sift_mem_used(&read->mem);
	sift_ixscan_end(&s);
	index_close(ix, NoLock);
	return out;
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

static void
scan_hops(Relation heap, Relation index, const SiftScopeSpec *spec, SiftKeyMap *mm, SiftKeyMap *km, Snapshot snap,
		  SiftMemTracker *mem, SiftScopeSpool *pairs, SiftF2MemberRead *read, SiftScopeRun kind)
{
	SiftScopeSpool *groups = sift_scope_spool_new(mem, kind),
			   *hop = sift_scope_spool_new(mem, kind);
	Relation	joined,
				via;
	AttrNumber	g1,
				k1,
				g2,
				m2;
	const Oid	b1 = sift_scope_hop_index(heap, index, spec, 1, &joined, &g1, &k1),
				b2 = sift_scope_hop_index(heap, index, spec, 2, &via, &g2, &m2);

	scan_pairs(b1, joined, g1, NULL, k1, km, snap, groups, read);
	scan_pairs(b2, via, g2, NULL, m2, mm, snap, hop, NULL);
	join_via(groups, hop, pairs);
	sift_scope_spool_free(groups);
	sift_scope_spool_free(hop);
	table_close(via, NoLock);
	table_close(joined, NoLock);
}

void *
sift_f2s_pairs_array(uint64 n, Size width)
{
	/* check-memory: allow pairmap arrays follow the scope pairs and need > 1 GiB past 134M members / 268M pairs */
	return MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(n, (uint64) 1) * width);
}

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
	SiftScopeSpool *keys = sift_scope_spool_new(mem, SIFT_RUN_READ);
	uint32		nmem = 0;
	uint64		n = 0;
	int64		a,
				b,
				pa = 0,
				pb = 0;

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

static SiftScopePairMap *
spool_map(SiftScopeSpool *pairs, SiftMemTracker *mem, bool multiset)
{
	SiftScopePairMap *pm;

	if (sift_scope_spool_spilled(pairs))
	{
		SiftScopeSpool *keys = sift_scope_spool_sort(pairs);

		pm = keys ? sift_f2s_pair_pages(pairs, keys, multiset) : sorted_map(pairs, mem, multiset);
	}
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

static int64
resolve_code(const uint32 *codes, int64 code)
{
	return codes != NULL && code < 0 ? codes[-1 - code] : code;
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
	uint32	   *member_codes;
	uint32	   *key_codes;
	const bool	multiset = sift_scope_pairs_multiset(index, sc->spec);
	const bool	coded = intern && (mm != NULL || km != NULL);

	check_pair_types(rel, m0, k0, sc->spec->key_name);
	if (intern)
		sift_mem_init_sub(&mem, "scope pairs", sift_mem_allocset_exact_create(CurrentMemoryContext, "scope pairs"), true, 262144);
	else
		sift_mem_init(&mem, "scope pairs", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
	pairs = sift_scope_spool_new(&mem, !intern ? SIFT_RUN_READ : coded ? SIFT_RUN_BUILD : SIFT_RUN_INDEXED);
	if (intern && mm != NULL)
		sift_keymap_collect_begin(mm);
	if (intern && km != NULL)
		sift_keymap_collect_begin(km);
	scan_pairs(b0, rel, m0, mm, k0, km, snap, pairs, NULL);
	if (sc->spec->joined != NULL)
		scan_hops(heap, index, sc->spec, mm, km, snap, &mem, pairs, NULL, intern ? SIFT_RUN_BUILD : SIFT_RUN_READ);
	member_codes = intern && mm != NULL ? sift_keymap_collect_end(mm, true) : NULL;
	key_codes = intern && km != NULL ? sift_keymap_collect_end(km, true) : NULL;
	table_close(rel, NoLock);
	if (coded)
	{
		if (sift_scope_spool_spilled(pairs))
		{
			SiftScopeSpool *mapped = sift_scope_spool_new(&mem, SIFT_RUN_INDEXED);
			int64		a,
						b;

			sift_scope_spool_sort(pairs);
			while (sift_scope_spool_next(pairs, &a, &b))
			{
				CHECK_FOR_INTERRUPTS();
				sift_scope_spool_put(mapped, resolve_code(member_codes, a), resolve_code(key_codes, b));
			}
			sift_scope_spool_free(pairs);
			pairs = mapped;
		}
		else
		{
			uint32		n;
			SiftScopeMemberKey *rows = sift_scope_spool_rows(pairs, &n);

			for (uint32 i = 0; i < n; i++)
			{
				CHECK_FOR_INTERRUPTS();
				rows[i].member = resolve_code(member_codes, rows[i].member);
				rows[i].key = resolve_code(key_codes, rows[i].key);
			}
		}
	}
	if (member_codes != NULL)
		pfree(member_codes);
	if (key_codes != NULL)
		pfree(key_codes);
	return spool_map(pairs, &mem, multiset);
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

/* The predicate of a partial btree, and that the columns a scope reads are not NULL: the readers skip a row with a NULL in either */
static List *
read_predicate(Relation rel, Relation ix, AttrNumber key, AttrNumber cover)
{
	List	   *pred = RelationGetIndexPredicate(ix);

	for (int i = 0; i < 2; i++)
	{
		const AttrNumber att = i == 0 ? key : cover;
		Form_pg_attribute f;
		NullTest   *nt;

		if (att <= 0)
			continue;
		f = TupleDescAttr(rel->rd_att, att - 1);
		nt = makeNode(NullTest);
		nt->arg = (Expr *) makeVar(1, att, f->atttypid, f->atttypmod, f->attcollation, 0);
		nt->nulltesttype = IS_NOT_NULL;
		nt->location = -1;
		pred = lappend(pred, nt);
	}
	return pred;
}

static bool
same_predicate(Relation rel, Relation a, Relation b, AttrNumber key, AttrNumber cover)
{
	List	   *ap = read_predicate(rel, a, key, cover),
			   *bp = read_predicate(rel, b, key, cover);
	const bool	same = predicate_implied_by(ap, bp, false) && predicate_implied_by(bp, ap, false);

	list_free_deep(ap);
	list_free_deep(bp);
	return same;
}

static bool
covers(Relation ix, AttrNumber key, AttrNumber cover)
{
	return cover == InvalidAttrNumber || (sift_ix_att_pos(ix, key) > 0 && sift_ix_att_pos(ix, cover) > 0);
}

static Relation
key_index(Relation rel, Oid btree, Form_pg_attribute key, AttrNumber cover)
{
	Relation	def = index_open(btree, AccessShareLock);
	Relation	found = NULL,
				best = NULL;
	ScanKeyData sk;
	List	   *oids;

	sift_scope_key_eq_init(&sk, 1, key->atttypid, key->attcollation, 0);
	if (key_leads(def, key, sk.sk_func.fn_oid))
	{
		if (covers(def, key->attnum, cover))
			return def;
		found = def;
	}
	oids = RelationGetIndexList(rel);
	foreach_oid(oid, oids)
	{
		Relation	ix;

		if (oid == btree)
			continue;
		ix = index_open(oid, AccessShareLock);
		if (key_leads(ix, key, sk.sk_func.fn_oid) && same_predicate(rel, ix, def, key->attnum, cover))
		{
			if (covers(ix, key->attnum, cover))
			{
				best = ix;
				break;
			}
			if (found == NULL)
			{
				found = ix;
				continue;
			}
		}
		index_close(ix, AccessShareLock);
	}
	list_free(oids);
	if (best != NULL)
	{
		if (found != NULL && found != def)
			index_close(found, AccessShareLock);
		found = best;
	}
	if (found != def)
		index_close(def, AccessShareLock);
	return found;
}

#define PROBE_CACHE_COLLECT_MAX 65536U

/* The a of the rows of a btree led by b, for one b at a time: from the probe cache of the backend while the read is not SERIALIZABLE (whose probes take the predicate locks), else the btree */
typedef struct Prober
{
	SiftIxScan s;
	Form_pg_attribute a,
				b;
	SiftKeyMap *ma,
			   *mb;
	bool		cacheable;
	ScanKeyData sk;
	int64	   *collected;
	uint32		cap;
} Prober;

typedef void (*ProbeSink) (void *arg, int64 b, int64 a);

static void
prober_init(Prober *pr, Relation rel, Relation ix, Form_pg_attribute a, Form_pg_attribute b, SiftKeyMap *ma, SiftKeyMap *mb, Snapshot snap)
{
	*pr = (Prober) {.a = a,.b = b,.ma = ma,.mb = mb,
		.cacheable = ma == NULL && mb == NULL && snap != NULL && snap->snapshot_type == SNAPSHOT_MVCC && !IsolationIsSerializable()};
	sift_ixscan_init2(&pr->s, rel, ix, snap, 1, a->attnum, b->attnum);
	sift_scope_key_eq_init(&pr->sk, 1, b->atttypid, b->attcollation, 0);
	if (mb != NULL)
		sift_keymap_hold(mb);
	if (ma != NULL)
		sift_keymap_hold(ma);
}

static void
prober_end(Prober *pr)
{
	if (pr->collected != NULL)
		pfree(pr->collected);
	if (pr->ma != NULL)
		sift_keymap_release(pr->ma);
	if (pr->mb != NULL)
		sift_keymap_release(pr->mb);
	sift_ixscan_end(&pr->s);
}

static bool
prober_cached(Prober *pr, int64 key, ProbeSink sink, void *arg)
{
	const int64 *hit;
	uint32		nhit;
	SiftCachePin *pin;

	if (!pr->cacheable || !sift_f2s_probe_cache_get(pr->s.rel, pr->s.ix, pr->a->attnum, pr->b->attnum, key, pr->s.snap, &hit, &nhit, &pin))
		return false;
	for (uint32 i = 0; i < nhit; i++)
		sink(arg, key, hit[i]);
	sift_pin_cache_unpin(pin);
	return true;
}

/* Hands sink the a of each row whose b is key */
static void
prober_key(Prober *pr, int64 key, ProbeSink sink, void *arg)
{
	bool		cache_this = pr->cacheable,
				na,
				nb;
	uint32		nc = 0;
	Datum		x,
				y;

	if (prober_cached(pr, key, sink, arg))
		return;
	pr->sk.sk_argument = sift_scope_key_datum(pr->b->atttypid, pr->mb, key);
	sift_ixscan_rescan(&pr->s, &pr->sk);
	while (sift_ixscan_next(&pr->s, &x, &na, &y, &nb))
	{
		int64		code;

		CHECK_FOR_INTERRUPTS();
		if (na || nb || sift_scope_key_code(pr->b->atttypid, pr->mb, y) != key)
			continue;
		code = sift_scope_key_code(pr->a->atttypid, pr->ma, x);
		sink(arg, key, code);
		cache_this &= nc < PROBE_CACHE_COLLECT_MAX;
		if (cache_this)
			probe_collect(&pr->collected, &pr->cap, &nc, code);
	}
	if (cache_this)
		sift_f2s_probe_cache_put(pr->s.rel, pr->s.ix, pr->a->attnum, pr->b->attnum, key, pr->s.snap, pr->collected, nc);
	if (!pr->b->attbyval)
		pfree(DatumGetPointer(pr->sk.sk_argument));
}

typedef struct EmitArg
{
	SiftScopeSpool *pairs;
	const int64 *filter;
	uint32		nfilter;
	bool		reverse;
	const int64 *keys;			/* probe_via: the keys of the group probed */
	uint32		nkeys;
} EmitArg;

static bool
emit_wanted(const EmitArg *e, int64 code)
{
	return e->filter == NULL || bsearch(&code, e->filter, e->nfilter, sizeof(code), sift_cmp_i64) != NULL;
}

static void
emit_pair(void *arg, int64 key, int64 code)
{
	EmitArg    *e = arg;

	if (emit_wanted(e, code))
		sift_scope_spool_put(e->pairs, e->reverse ? key : code, e->reverse ? code : key);
}

static void
emit_group(void *arg, int64 group pg_attribute_unused(), int64 code)
{
	EmitArg    *e = arg;

	if (emit_wanted(e, code))
		for (uint32 k = 0; k < e->nkeys; k++)
			sift_scope_spool_put(e->pairs, e->reverse ? e->keys[k] : code, e->reverse ? code : e->keys[k]);
}

static void
probe_keys(Relation rel, Relation ix, Form_pg_attribute a, Form_pg_attribute b, SiftKeyMap *ma, SiftKeyMap *mb, Snapshot snap,
		   const int64 *keys, uint32 nkeys, SiftScopeSpool *pairs, const int64 *filter, uint32 nfilter, bool reverse, SiftMemTracker *mem)
{
	EmitArg		e = {.pairs = pairs,.filter = filter,.nfilter = nfilter,.reverse = reverse};
	Prober		pr;

	prober_init(&pr, rel, ix, a, b, ma, mb, snap);
	for (uint32 k = 0; k < nkeys; k++)
		prober_key(&pr, keys[k], emit_pair, &e);
	if (mem != NULL)
		(void) sift_mem_used(mem);
	prober_end(&pr);
}

/* The members of the groups of the (group, key) rows, paired with the keys of their group */
static void
probe_via(Relation via, Relation ix, Form_pg_attribute group, Form_pg_attribute member, SiftKeyMap *mm, Snapshot snap, SiftScopeSpool *groups,
		  SiftScopeSpool *pairs, const int64 *filter, uint32 nfilter, bool reverse)
{
	EmitArg		e = {.pairs = pairs,.filter = filter,.nfilter = nfilter,.reverse = reverse};
	Prober		pr;
	int64		g,
				next,
				next_key;
	uint32		cap = 0;
	int64	   *keys = NULL;
	bool		more;

	prober_init(&pr, via, ix, member, group, mm, NULL, snap);
	sift_scope_spool_sort(groups);
	more = sift_scope_spool_next(groups, &next, &next_key);
	while (more)
	{
		e.nkeys = 0;
		g = next;
		do
		{
			if (e.nkeys == 0 || keys[e.nkeys - 1] != next_key)
				probe_collect(&keys, &cap, &e.nkeys, next_key);
			more = sift_scope_spool_next(groups, &next, &next_key);
		} while (more && next == g);
		e.keys = keys;
		prober_key(&pr, g, emit_group, &e);
	}
	if (keys != NULL)
		pfree(keys);
	prober_end(&pr);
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
		SiftScopeSpool *groups = sift_scope_spool_new(mem, SIFT_RUN_READ);

		probe_keys(joined, jix, TupleDescAttr(joined->rd_att, g1 - 1), TupleDescAttr(joined->rd_att, k1 - 1), NULL, km, snap, keys, nkeys, groups, NULL, 0, false, mem);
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

SiftScopePairMap *
sift_f2s_probe_pairs(Relation heap, Relation index, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km,
					 const int64 *keys, uint32 nkeys)
{
	Relation	rel,
				ix;
	AttrNumber	member,
				key;
	Oid			btree;
	SiftMemTracker mem;
	SiftScopeSpool *pairs;
	SiftKeyMap *mm = sift_f2s_mem_map(sc->mem);
	bool		probed;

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
	pairs = sift_scope_spool_new(&mem, SIFT_RUN_READ);
	probe_keys(rel, ix, TupleDescAttr(rel->rd_att, member - 1), TupleDescAttr(rel->rd_att, key - 1), mm, km, snap, keys, nkeys, pairs, NULL, 0, false, &mem);
	index_close(ix, NoLock);
	table_close(rel, NoLock);
	probed = sc->spec->joined == NULL || probe_hops(heap, index, sc->spec, mm, km, snap, keys, nkeys, &mem, pairs);
	if (!probed)
	{
		sift_scope_spool_free(pairs);
		sift_mem_end(&mem);
		return NULL;
	}
	return spool_map(pairs, &mem, sift_scope_pairs_multiset(index, sc->spec));
}

typedef struct JournalGroups
{
	SiftConnPred pred;
	AttrNumber	group,
				member;
	SiftScopeSpool *out;
} JournalGroups;

static bool
journal_row(void *arg, TupleTableSlot *slot)
{
	JournalGroups *j = arg;
	int64		g,
				m;

	if (sift_conn_pred_test(&j->pred, slot) && sift_conn_slot_code(slot, j->group, NULL, &g) && sift_conn_slot_code(slot, j->member, NULL, &m))
		sift_scope_spool_put(j->out, g, m);
	return true;
}

/* The (group, member) rows of the integer members, asked of the journal of the via relation, which every scope of two paths has and which the member leads */
static void
journal_groups(Relation via, Oid journal, Oid btree, AttrNumber group, AttrNumber member, Snapshot snap, const int64 *members, uint32 n, SiftScopeSpool *out)
{
	SiftConnProbe *probe = sift_conn_probe_begin_on(CurrentMemoryContext, via, journal, member, snap);
	SiftConnProbeScan s;
	JournalGroups j = {.group = group,.member = member,.out = out};

	sift_conn_pred_begin(&j.pred, btree);
	sift_conn_probe_open(probe, &s);
	sift_conn_probe_keys(probe, &s, members, n, journal_row, &j);
	sift_conn_probe_close(&s);
	sift_conn_pred_end(&j.pred);
}

/* The direct pairs of the edited members: by member, else by the keys of the read */
static bool
edited_direct(SiftF2ScopeParts *p, Relation direct, Oid b0, AttrNumber member, AttrNumber key, SiftKeyMap *mm, SiftScopeSpool *pairs)
{
	Form_pg_attribute fm = TupleDescAttr(direct->rd_att, member - 1),
				fk = TupleDescAttr(direct->rd_att, key - 1);
	Relation	ix = key_index(direct, b0, fm, key);

	if (ix != NULL)
		probe_keys(direct, ix, fk, fm, p->km, mm, p->snap, p->pair_changed, p->npair_changed, pairs, p->fkeys, p->nfkeys, true, NULL);
	else if (p->nfkeys > 0 && (ix = key_index(direct, b0, fk, member)) != NULL)
		probe_keys(direct, ix, fm, fk, mm, p->km, p->snap, p->fkeys, p->nfkeys, pairs, p->pair_changed, p->npair_changed, false, NULL);
	if (ix == NULL)
		return false;
	index_close(ix, NoLock);
	return true;
}

/* The groups of the edited members: by member in a btree of the via relation, else in its journal */
static bool
edited_groups(SiftF2ScopeParts *p, Relation via, Oid b2, AttrNumber g2, AttrNumber m2, SiftKeyMap *mm, SiftScopeSpool *groups)
{
	Relation	ix = key_index(via, b2, TupleDescAttr(via->rd_att, m2 - 1), g2);
	Oid			journal;

	if (ix != NULL)
	{
		probe_keys(via, ix, TupleDescAttr(via->rd_att, g2 - 1), TupleDescAttr(via->rd_att, m2 - 1), NULL, mm, p->snap, p->pair_changed, p->npair_changed, groups, NULL, 0, false, NULL);
		index_close(ix, NoLock);
		return true;
	}
	if (mm != NULL || !OidIsValid(journal = sift_scope_hop_journal(via, 2, g2, m2, b2)))
		return false;
	journal_groups(via, journal, b2, g2, m2, p->snap, p->pair_changed, p->npair_changed, groups);
	return true;
}

SiftScopePairMap *
sift_f2s_probe_edited(SiftF2ScopeParts *p)
{
	Relation	direct, joined, via;
	AttrNumber	member, key, g1, k1, g2, m2;
	const SiftScopeSpec *spec = p->sc->spec;
	Relation	owner = p->sc->owner != NULL ? p->sc->owner : p->rel;
	Oid			b0 = sift_scope_relation_index(p->heap, owner, spec, &direct, &member, &key);
	Oid			b1, b2;
	Relation	jix;
	SiftKeyMap *mm = sift_f2s_mem_map(p->sc->mem);
	SiftScopePairMap *map = NULL;
	SiftMemTracker mem;
	SiftScopeSpool *pairs,
			   *groups;

	sift_mem_init(&mem, "scope pair edits", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
	pairs = sift_scope_spool_new(&mem, SIFT_RUN_READ);
	bool		ok = edited_direct(p, direct, b0, member, key, mm, pairs);

	table_close(direct, NoLock);
	if (!ok)
	{
		sift_scope_spool_free(pairs);
		sift_mem_end(&mem);
		return NULL;
	}
	if (spec->joined == NULL)
		return spool_map(pairs, &mem, false);
	b1 = sift_scope_hop_index(p->heap, owner, spec, 1, &joined, &g1, &k1);
	b2 = sift_scope_hop_index(p->heap, owner, spec, 2, &via, &g2, &m2);
	jix = key_index(joined, b1, TupleDescAttr(joined->rd_att, g1 - 1), k1);
	groups = sift_scope_spool_new(&mem, SIFT_RUN_READ);
	if (jix != NULL && edited_groups(p, via, b2, g2, m2, mm, groups))
	{
		probe_via(joined, jix, TupleDescAttr(joined->rd_att, g1 - 1), TupleDescAttr(joined->rd_att, k1 - 1),
				  p->km, p->snap, groups, pairs, p->fkeys, p->nfkeys, true);
		sift_scope_spool_free(groups);
		map = spool_map(pairs, &mem, false);
	}
	else
	{
		sift_scope_spool_free(groups);
		sift_scope_spool_free(pairs);
		sift_mem_end(&mem);
	}
	if (jix != NULL)
		index_close(jix, NoLock);
	table_close(via, NoLock);
	table_close(joined, NoLock);
	return map;
}

void
sift_f2s_read_members(SiftF2MemberRead *r, Relation heap, Relation index, const SiftScopeSpec *spec, Snapshot snap, SiftKeyMap *km)
{
	sift_phase_visit(sift_resource_id(scope_members_lookup, f2s_read_members_visits, count));
	Relation	rel;
	AttrNumber	member, key;
	const Oid	btree = sift_scope_relation_index(heap, index, spec, &rel, &member, &key);
	Form_pg_attribute fm = TupleDescAttr(rel->rd_att, member - 1),
				fk = TupleDescAttr(rel->rd_att, key - 1);
	Relation	ix = key_index(rel, btree, fk, member);
	SiftScopeSpool *pairs = ix || spec->joined || r->map ? sift_scope_spool_new(&r->mem, SIFT_RUN_READ) : NULL;

	if (ix != NULL)
	{
		probe_keys(rel, ix, fm, fk, r->map, km, snap, r->keys, r->nkeys, pairs, NULL, 0, false, &r->mem);
		index_close(ix, NoLock);
	}
	else
		pairs = scan_pairs(btree, rel, member, r->map, key, km, snap, pairs, r);
	table_close(rel, NoLock);
	if (spec->joined && !probe_hops(heap, index, spec, r->map, km, snap, r->keys, r->nkeys, &r->mem, pairs))
		scan_hops(heap, index, spec, r->map, km, snap, &r->mem, pairs, r, SIFT_RUN_READ);
	if (pairs != NULL)
	{
		int64		m, k;

		sift_scope_spool_sort(pairs);
		while (sift_scope_spool_next(pairs, &m, &k))
		{
			CHECK_FOR_INTERRUPTS();
			if (!sift_f2s_member_add(r, m, sift_f2s_selected_key(r, k)))
				break;
		}
		(void) sift_mem_used(&r->mem);
		sift_scope_spool_free(pairs);
	}
}

SiftScopePairMap *
sift_f2s_changed_pairs(Relation owner, int ord, const SiftScopeMeta *old, Snapshot snap, SiftConnKeys *changed)
{
	const SiftScopeSpec *spec = sift_scope_specs(owner)->s[ord];
	SiftF2ScopeCfg cfg = {.owner = owner,.spec = spec};
	SiftF2ScopeParts p = {.sc = &cfg,.snap = snap,.pair_changed = changed->keys,.npair_changed = changed->n};
	SiftScopePairMap *edits;

	if (changed->n == 0 || old->member_keys.len == 0 || (old->hdr.flags & (SIFT_SMETA_CODED_MEM | SIFT_SMETA_MULTISET)))
		return NULL;
	p.heap = table_open(sift_scope_fact_oid(owner), AccessShareLock);
	edits = sift_f2s_key_map(p.heap, owner, spec, false) == NULL ? sift_f2s_probe_edited(&p) : NULL;
	table_close(p.heap, NoLock);
	if (edits != NULL)
	{
		SiftScopeDirty *dirty;

		if (sift_scope_dirty_fast(old, edits, changed->keys, changed->n, &dirty) == 0)
			changed->n = 0;
	}
	return edits;
}

SiftScopePairMap *
sift_f2s_merge_pairs(SiftScopePairMap *base, const SiftScopePairMap *edits, const SiftConnKeys *changed)
{
	SiftMemTracker mem;
	SiftScopeSpool *pairs;

	sift_phase_visit(sift_resource_id(scope_refresh_incremental, f2s_merge_pairs_visits, count));
	sift_mem_init_sub(&mem, "scope pairs", sift_mem_allocset_exact_create(CurrentMemoryContext, "scope pairs"), true, 262144);
	pairs = sift_scope_spool_new(&mem, SIFT_RUN_INDEXED);
	for (int pass = 0; pass < 2; pass++)
	{
		const SiftScopePairMap *pm = pass == 0 ? base : edits;

		for (uint32 i = 0; i < pm->nmembers; i++)
		{
			SiftScopeMemberSpan span = sift_spm_member_at(pm, i);

			CHECK_FOR_INTERRUPTS();
			if (pass == 0 && sift_conn_has(changed, span.id))
				continue;
			for (uint64 j = span.first; j < span.end; j++)
				sift_scope_spool_put(pairs, span.id, sift_spm_key_of(pm, sift_spm_ordinal_at(pm, j)));
		}
	}
	sift_spm_free(base);
	return spool_map(pairs, &mem, false);
}

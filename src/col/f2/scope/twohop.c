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
#include "col/f2/scope/impact.h"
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

typedef struct GroupKeys
{
	SiftScopeSpool *rows;
	uint64		start;
	uint64		end;
	int64		group;
	int64		key;
	bool		more;
} GroupKeys;

static void
next_group(GroupKeys *keys)
{
	sift_phase_visit(sift_resource_id(scope_pair_join, next_group_visits, count));
	const int64 group = keys->group;

	keys->start = keys->end;
	do
	{
		CHECK_FOR_INTERRUPTS();
		keys->end++;
		keys->more = sift_scope_spool_next(keys->rows, &keys->group, &keys->key);
	} while (keys->more && keys->group == group);
}

static GroupKeys
group_keys(SiftScopeSpool *rows)
{
	GroupKeys	keys = {.rows = rows};

	sift_scope_spool_sort(rows);
	keys.more = sift_scope_spool_next(rows, &keys.group, &keys.key);
	return keys;
}

static void
emit_keys(const GroupKeys *keys, SiftScopeSpool *out, int64 member, bool reverse)
{
	sift_phase_visit(sift_resource_id(scope_pair_join, emit_keys_visits, count));
	int64		group, key, prev = 0;

	sift_scope_spool_seek(keys->rows, keys->start);
	for (uint64 i = keys->start; i < keys->end; i++)
	{
		CHECK_FOR_INTERRUPTS();
		SIFT_INVARIANT(sift_scope_spool_next(keys->rows, &group, &key), "short scope group run");
		if (i == keys->start || key != prev)
			sift_scope_spool_put(out, reverse ? key : member, reverse ? member : key);
		prev = key;
	}
	if (keys->more)
		sift_scope_spool_seek(keys->rows, keys->end + 1);
}

static void
join_via(SiftScopeSpool *groups, SiftScopeSpool *hop, SiftScopeSpool *out)
{
	sift_phase_visit(sift_resource_id(scope_pair_join, join_via_visits, count));
	GroupKeys	keys = group_keys(groups);
	int64		group, member, run = 0;
	bool		have = false;

	sift_scope_spool_sort(hop);
	while (sift_scope_spool_next(hop, &group, &member))
	{
		CHECK_FOR_INTERRUPTS();
		if (!have || group != run)
		{
			while (keys.more && keys.group < group)
				next_group(&keys);
			if (!keys.more || keys.group != group)
				continue;
			next_group(&keys);
			run = group;
			have = true;
		}
		emit_keys(&keys, out, member, false);
	}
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
spool_map(SiftScopeSpool *pairs, SiftMemTracker *mem, bool multiset, const char *scope)
{
	SiftScopePairMap *pm;

	if (sift_scope_spool_spilled(pairs))
	{
		SiftScopeSpool *keys = sift_scope_spool_sort(pairs);

		pm = sift_f2s_pair_pages(pairs, keys, multiset);
	}
	else
	{
		uint32		n;
		SiftScopeMemberKey *rows = sift_scope_spool_rows(pairs, &n);

		pm = sift_spm_build(rows, n, multiset);
	}
#ifdef SIFT_TESTING
	const Size	map_budget = mem->budget;
#endif

	sift_scope_spool_free(pairs);
	sift_mem_end(mem);
#ifdef SIFT_TESTING
	SiftMemTracker map;
	Size		held = pm->probe ? MemoryContextMemAllocated(GetMemoryChunkContext(pm->probe->arg), true) :
		GetMemoryChunkSpace(pm->member_ids) + GetMemoryChunkSpace(pm->scope_keys) +
		GetMemoryChunkSpace(pm->offsets) + GetMemoryChunkSpace(pm->key_ordinals);

	sift_mem_init_sub(&map, scope, CurrentMemoryContext, false, map_budget);
	sift_memtrack_note(&map, held + GetMemoryChunkSpace(pm));
	sift_mem_end(&map);
#endif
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
	sift_mem_init(&mem, "scope pairs", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, intern ? 4 : 1);
	pairs = sift_scope_spool_new(&mem, !intern ? SIFT_RUN_READ_INDEXED : coded ? SIFT_RUN_BUILD : SIFT_RUN_INDEXED);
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
	return spool_map(pairs, &mem, multiset, "scope pair map");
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
	uint64		visits;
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
	pr->visits += nhit;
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
		pr->visits++;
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
	GroupKeys	keys;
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
		emit_keys(&e->keys, e->pairs, code, e->reverse);
}

static uint64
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
	return pr.visits;
}

/* The members of the groups of the (group, key) rows, paired with the keys of their group */
static uint64
probe_via(Relation via, Relation ix, Form_pg_attribute group, Form_pg_attribute member, SiftKeyMap *mm, Snapshot snap, SiftScopeSpool *groups,
		  SiftScopeSpool *pairs, const int64 *filter, uint32 nfilter, bool reverse)
{
	sift_phase_visit(sift_resource_id(scope_pair_join, probe_via_visits, count));
	EmitArg		e = {.pairs = pairs,.filter = filter,.nfilter = nfilter,.reverse = reverse};
	Prober		pr;

	prober_init(&pr, via, ix, member, group, mm, NULL, snap);
	e.keys = group_keys(groups);
	while (e.keys.more)
	{
		int64		g = e.keys.group;

		next_group(&e.keys);
		prober_key(&pr, g, emit_group, &e);
	}
	prober_end(&pr);
	return pr.visits;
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
	pairs = sift_scope_spool_new(&mem, SIFT_RUN_READ_INDEXED);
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
	return spool_map(pairs, &mem, sift_scope_pairs_multiset(index, sc->spec), "scope pair map");
}

typedef struct JournalProbeCtx
{
	SiftConnPred pred;
	AttrNumber	att_a,
				att_b;
	SiftKeyMap *ma,
			   *mb;
	const int64 *filter;
	uint32		nfilter;
	bool		reverse;
	SiftScopeSpool *out;
	uint64		visits;
} JournalProbeCtx;

static bool
journal_row(void *arg, TupleTableSlot *slot)
{
	JournalProbeCtx *j = arg;
	bool		na,
				nb;
	Datum		da,
				db;
	int64		a,
				b;

	if (!sift_conn_pred_test(&j->pred, slot))
		return true;
	da = slot_getattr(slot, j->att_a, &na);
	db = slot_getattr(slot, j->att_b, &nb);
	if (na || nb)
		return true;
	a = sift_scope_key_code(TupleDescAttr(slot->tts_tupleDescriptor, j->att_a - 1)->atttypid, j->ma, da);
	b = sift_scope_key_code(TupleDescAttr(slot->tts_tupleDescriptor, j->att_b - 1)->atttypid, j->mb, db);
	j->visits++;
	if (j->filter != NULL && bsearch(&b, j->filter, j->nfilter, sizeof(int64), sift_cmp_i64) == NULL)
		return true;
	sift_scope_spool_put(j->out, j->reverse ? b : a, j->reverse ? a : b);
	return true;
}

static uint64
journal_probe(Relation rel, Oid journal, Oid btree, AttrNumber att_a, AttrNumber att_b, AttrNumber probe_att,
			  SiftKeyMap *ma, SiftKeyMap *mb, Snapshot snap, const int64 *keys, uint32 n,
			  const int64 *filter, uint32 nfilter, bool reverse, SiftScopeSpool *out)
{
	SiftConnProbe *probe = sift_conn_probe_begin_on(CurrentMemoryContext, rel, journal, probe_att, snap);
	SiftConnProbeScan s;
	JournalProbeCtx j = {.att_a = att_a,.att_b = att_b,.ma = ma,.mb = mb,
						 .filter = filter,.nfilter = nfilter,.reverse = reverse,.out = out};

	if (ma != NULL)
		sift_keymap_hold(ma);
	if (mb != NULL)
		sift_keymap_hold(mb);
	if (probe_att == att_a && ma != NULL)
		sift_conn_probe_codec(probe, ma);
	else if (probe_att == att_b && mb != NULL)
		sift_conn_probe_codec(probe, mb);
	sift_conn_pred_begin(&j.pred, btree);
	sift_conn_probe_open(probe, &s);
	sift_conn_probe_keys(probe, &s, keys, n, journal_row, &j);
	sift_conn_probe_close(&s);
	sift_conn_pred_end(&j.pred);
	if (mb != NULL)
		sift_keymap_release(mb);
	if (ma != NULL)
		sift_keymap_release(ma);
	return j.visits;
}

/* The keys the edited pairs are kept for: those of the read, or every key for a read of all of them */
static const int64 *
key_filter(const SiftF2ScopeParts *p)
{
	return p->nfkeys > 0 ? p->fkeys : NULL;
}

/* The direct pairs of the edited members: by member btree, by read keys, else via the member-led journal index */
static bool
edited_direct(SiftF2ScopeParts *p, Relation direct, Oid b0, AttrNumber member, AttrNumber key, SiftKeyMap *mm, SiftScopeSpool *pairs, uint64 *visits)
{
	Form_pg_attribute fm = TupleDescAttr(direct->rd_att, member - 1),
				fk = TupleDescAttr(direct->rd_att, key - 1);
	Relation	ix = NULL;
	Oid			journal;

	if (p->nfkeys > 0 && (ix = key_index(direct, b0, fk, member)) != NULL)
		*visits += probe_keys(direct, ix, fm, fk, mm, p->km, p->snap, p->fkeys, p->nfkeys, pairs, p->pair_changed, p->npair_changed, false, NULL);
	else if ((ix = key_index(direct, b0, fm, key)) != NULL)
		*visits += probe_keys(direct, ix, fk, fm, p->km, mm, p->snap, p->pair_changed, p->npair_changed, pairs, key_filter(p), p->nfkeys, true, NULL);
	if (ix != NULL)
	{
		index_close(ix, NoLock);
		return true;
	}
	journal = p->sc->spec->joined != NULL ? sift_scope_hop_journal(direct, 0, member, key, b0) : sift_scope_journal_index(direct, member, key, b0);
	if (!OidIsValid(journal))
		return false;
	*visits += journal_probe(direct, journal, b0, member, key, member, mm, p->km, p->snap, p->pair_changed, p->npair_changed, key_filter(p), p->nfkeys, false, pairs);
	return true;
}

/* The groups of the edited members: by member in a btree of the via relation, else in its journal */
static bool
edited_groups(SiftF2ScopeParts *p, Relation via, Oid b2, AttrNumber g2, AttrNumber m2, SiftKeyMap *mm, SiftScopeSpool *groups, uint64 *visits)
{
	Relation	ix = key_index(via, b2, TupleDescAttr(via->rd_att, m2 - 1), g2);
	Oid			journal;

	if (ix != NULL)
	{
		*visits += probe_keys(via, ix, TupleDescAttr(via->rd_att, g2 - 1), TupleDescAttr(via->rd_att, m2 - 1), NULL, mm, p->snap, p->pair_changed, p->npair_changed, groups, NULL, 0, false, NULL);
		index_close(ix, NoLock);
		return true;
	}
	if (!OidIsValid(journal = sift_scope_hop_journal(via, 2, g2, m2, b2)))
		return false;
	*visits += journal_probe(via, journal, b2, g2, m2, m2, NULL, mm, p->snap, p->pair_changed, p->npair_changed, NULL, 0, false, groups);
	return true;
}

static uint64
joined_journal_pairs(SiftF2ScopeParts *p, Relation joined, Oid jjournal, Oid b1, AttrNumber g1, AttrNumber k1,
					 SiftMemTracker *mem, SiftScopeSpool *groups, SiftScopeSpool *pairs)
{
	SiftScopeSpool *gkeys = sift_scope_spool_new(mem, SIFT_RUN_READ);
	int64	   *gids = NULL;
	uint32		ng = 0,
				cap = 0;
	int64		g, m;
	uint64		visits = 0;

	sift_scope_spool_sort(groups);
	while (sift_scope_spool_next(groups, &g, &m))
	{
		if (ng == 0 || gids[ng - 1] != g)
			probe_collect(&gids, &cap, &ng, g);
	}
	if (ng > 0)
	{
		visits = journal_probe(joined, jjournal, b1, g1, k1, g1, NULL, p->km, p->snap, gids, ng, key_filter(p), p->nfkeys, false, gkeys);
		join_via(gkeys, groups, pairs);
		pfree(gids);
	}
	sift_scope_spool_free(gkeys);
	return visits;
}

SiftScopePairMap *
sift_f2s_probe_edited(SiftF2ScopeParts *p)
{
	Relation	direct, joined, via;
	AttrNumber	member, key, g1, k1, g2, m2;
	const SiftScopeSpec *spec = p->sc->spec;
	Relation	owner = p->sc->owner != NULL ? p->sc->owner : p->rel;
	const bool	multiset = sift_scope_pairs_multiset(owner, spec);
	Oid			b0 = sift_scope_relation_index(p->heap, owner, spec, &direct, &member, &key);
	Oid			b1, b2, jjournal = InvalidOid;
	Relation	jix;
	SiftKeyMap *mm = sift_f2s_mem_map(p->sc->mem);
	SiftScopePairMap *map = NULL;
	SiftMemTracker mem;
	SiftScopeSpool *pairs,
			   *groups;
	uint64		visits = 0;

	sift_mem_init(&mem, "scope pair edits", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
	pairs = sift_scope_spool_new(&mem, SIFT_RUN_READ_INDEXED);
	bool		ok = edited_direct(p, direct, b0, member, key, mm, pairs, &visits);

	table_close(direct, NoLock);
	if (!ok)
	{
		sift_scope_spool_free(pairs);
		sift_mem_end(&mem);
		return NULL;
	}
	if (spec->joined == NULL)
	{
		map = spool_map(pairs, &mem, multiset, "scope pair edit map");
#ifdef SIFT_TESTING
		elog(DEBUG1, "scope pair edit probe: changed=%u visits=" UINT64_FORMAT " pairs=" UINT64_FORMAT " multiset=%d coded=%d",
			 p->npair_changed, visits, map->npairs, (int) multiset, (int) (mm != NULL));
#endif
		return map;
	}
	b1 = sift_scope_hop_index(p->heap, owner, spec, 1, &joined, &g1, &k1);
	b2 = sift_scope_hop_index(p->heap, owner, spec, 2, &via, &g2, &m2);
	jix = p->nfkeys > 0 ? key_index(joined, b1, TupleDescAttr(joined->rd_att, k1 - 1), g1) : NULL;
	bool		by_key = jix != NULL;

	if (!by_key)
		jix = key_index(joined, b1, TupleDescAttr(joined->rd_att, g1 - 1), k1);
	if (jix == NULL)
		jjournal = sift_scope_hop_journal(joined, 1, g1, k1, b1);
	groups = sift_scope_spool_new(&mem, SIFT_RUN_READ);
	if ((jix != NULL || OidIsValid(jjournal)) && edited_groups(p, via, b2, g2, m2, mm, groups, &visits))
	{
		if (by_key)
		{
			SiftScopeSpool *gkeys = sift_scope_spool_new(&mem, SIFT_RUN_READ);

			visits += probe_keys(joined, jix, TupleDescAttr(joined->rd_att, g1 - 1), TupleDescAttr(joined->rd_att, k1 - 1),
								 NULL, p->km, p->snap, p->fkeys, p->nfkeys, gkeys, NULL, 0, false, NULL);
			join_via(gkeys, groups, pairs);
			sift_scope_spool_free(gkeys);
		}
		else if (jix != NULL)
			visits += probe_via(joined, jix, TupleDescAttr(joined->rd_att, g1 - 1), TupleDescAttr(joined->rd_att, k1 - 1),
								p->km, p->snap, groups, pairs, key_filter(p), p->nfkeys, true);
		else
			visits += joined_journal_pairs(p, joined, jjournal, b1, g1, k1, &mem, groups, pairs);
		sift_scope_spool_free(groups);
		map = spool_map(pairs, &mem, multiset, "scope pair edit map");
#ifdef SIFT_TESTING
		elog(DEBUG1, "scope pair edit probe: changed=%u visits=" UINT64_FORMAT " pairs=" UINT64_FORMAT " multiset=%d coded=%d",
			 p->npair_changed, visits, map->npairs, (int) multiset, (int) (mm != NULL));
#endif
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
sift_f2s_merge_pairs(SiftScopePairMap *base, const SiftScopePairMap *edits, const SiftConnKeys *changed, bool multiset)
{
	SiftMemTracker mem;
	SiftScopeSpool *pairs;

	sift_phase_visit(sift_resource_id(scope_refresh_incremental, f2s_merge_pairs_visits, count));
	sift_mem_init(&mem, "scope pairs", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 4);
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
	return spool_map(pairs, &mem, multiset, "scope pair merge map");
}

SiftScopePairMap *
sift_f2s_changed_pairs(Relation owner, int ord, const SiftScopeMeta *old, Snapshot snap,
					   SiftConnKeys *changed, bool allow_write, const char **fallback_out)
{
	Relation	heap;
	SiftScopePairMap *edits;

	if (changed->n == 0)
	{
		if (fallback_out != NULL) *fallback_out = NULL;
		return NULL;
	}
	heap = table_open(sift_scope_fact_oid(owner), AccessShareLock);
	edits = sift_f2s_changed_pairs_open(owner, heap, ord, old, snap, changed, allow_write, fallback_out);
	table_close(heap, NoLock);
	return edits;
}

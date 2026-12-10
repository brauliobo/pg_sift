/*
 * col/f2/scope/probe.c - the pairs (member, scope key) of a scope for a build, held as the keys of the scope and not as its pairs. One pass over the btree of the pairs, which is led by the
 * member, counts the members and the pairs and meets the distinct keys; a member is then one probe of the btree for its keys (col/f2/cube/meta.h, SiftScopePairProbe), so a build holds what
 * follows the keys of the scope, whatever the number of its pairs. A scope of two paths, or one whose member is a text, varchar or uuid column (its members are codes of a map held in
 * memory), keeps its pairs in memory (sift_f2s_load_pairs).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/skey.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "utils/fmgroids.h"

#include "col/f2/part/idx.h"
#include "col/ixscan.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/spool.h"
#include "col/scope/scope.h"
#include "col/f2/cube/probe.h"
#include "core/cmp.h"
#include "core/compat.h"
#include "core/limits.h"
#include "core/memtrack.h"

typedef struct IntOps
{
	RegProcedure eq;
	RegProcedure ge;
	RegProcedure le;
	int64		min;
	int64		max;
} IntOps;

static IntOps
int_ops(Oid type)
{
	switch (type)
	{
		case INT2OID:
			return (IntOps) {F_INT2EQ, F_INT2GE, F_INT2LE, PG_INT16_MIN, PG_INT16_MAX};
		case INT4OID:
			return (IntOps) {F_INT4EQ, F_INT4GE, F_INT4LE, PG_INT32_MIN, PG_INT32_MAX};
		default:
			return (IntOps) {F_INT8EQ, F_INT8GE, F_INT8LE, PG_INT64_MIN, PG_INT64_MAX};
	}
}

static Datum
int_datum(Oid type, int64 v)
{
	return type == INT2OID ? Int16GetDatum((int16) v) : type == INT4OID ? Int32GetDatum((int32) v) : Int64GetDatum(v);
}

typedef struct PairSource
{
	Relation	rel;
	Relation	ix;
	SiftIxScan scan;			/* one key: the member */
	SiftIxScan range;		/* two keys: the least and the greatest member */
	AttrNumber	member;
	AttrNumber	key;
	Oid			mtype;
	Oid			ktype;
	IntOps		ops;
	SiftKeyMap *km;
	bool		multiset;
	MemoryContext cx;
	int64	   *keys;
	uint32		capkeys;
} PairSource;

static void
keys_add(PairSource *s, uint32 n, int64 key)
{
	if (n == s->capkeys)
	{
		const Size	bytes = sift_alloc_grow(sizeof(int64) * s->capkeys, sizeof(int64) * ((Size) n + 1), "the keys of a member of a scope");

		s->keys = s->keys == NULL ? MemoryContextAlloc(s->cx, bytes) : repalloc(s->keys, bytes);
		s->capkeys = bytes / sizeof(int64);
	}
	s->keys[n] = key;
}

/* The keys ascending, one for each pair of a multiset and one for each distinct key of a set: the new count */
static uint32
keys_settle(int64 *keys, uint32 n, bool multiset, bool *repeat)
{
	uint32		u = 0;

	qsort(keys, n, sizeof(int64), sift_cmp_i64);
	for (uint32 i = 0; i < n; i++)
	{
		if (i > 0 && keys[i] == keys[i - 1])
			*repeat |= multiset;
		if (multiset || i == 0 || keys[i] != keys[i - 1])
			keys[u++] = keys[i];
	}
	return u;
}

static uint32
source_member_keys(void *arg, int64 member, const int64 **keys)
{
	PairSource *s = arg;
	ScanKeyData skey;
	uint32		n = 0;
	bool		repeat = false;
	MemoryContext old = MemoryContextSwitchTo(s->cx);

	if (member >= s->ops.min && member <= s->ops.max)
	{
		ScanKeyEntryInitialize(&skey, 0, 1, BTEqualStrategyNumber, InvalidOid, InvalidOid, s->ops.eq, int_datum(s->mtype, member));
		Datum		m,
					key;
		bool		nm,
					isnull;

		sift_ixscan_rescan(&s->scan, &skey);
		while (sift_ixscan_next(&s->scan, &m, &nm, &key, &isnull))
		{
			CHECK_FOR_INTERRUPTS();
			if (!isnull)
				keys_add(s, n++, sift_scope_key_code(s->ktype, s->km, key));
		}
	}
	MemoryContextSwitchTo(old);
	n = keys_settle(s->keys, n, s->multiset, &repeat);
	*keys = s->keys;
	return n;
}

static bool
source_range_hits(void *arg, int64 lo, int64 hi)
{
	PairSource *s = arg;
	ScanKeyData skey[2];
	MemoryContext old;
	Datum		m,
				k;
	bool		nm,
				nk,
				hit;

	if (lo > hi || hi < s->ops.min || lo > s->ops.max)
		return false;
	ScanKeyEntryInitialize(&skey[0], 0, 1, BTGreaterEqualStrategyNumber, InvalidOid, InvalidOid, s->ops.ge, int_datum(s->mtype, Max(lo, s->ops.min)));
	ScanKeyEntryInitialize(&skey[1], 0, 1, BTLessEqualStrategyNumber, InvalidOid, InvalidOid, s->ops.le, int_datum(s->mtype, Min(hi, s->ops.max)));
	old = MemoryContextSwitchTo(s->cx);
	sift_ixscan_rescan(&s->range, skey);
	hit = sift_ixscan_next(&s->range, &m, &nm, &k, &nk);
	MemoryContextSwitchTo(old);
	return hit;
}

static void
source_close(void *arg)
{
	PairSource *s = arg;

	sift_ixscan_end(&s->scan);
	sift_ixscan_end(&s->range);
	index_close(s->ix, NoLock);
	table_close(s->rel, NoLock);
	if (s->keys != NULL)
		pfree(s->keys);
	pfree(s);
}

/* What one pass over the pairs finds: the distinct keys, the totals, the members that have one key or more, a member at a time (the btree is led by the member) */
typedef struct Survey
{
	SiftU64Set	keys;
	SiftScopeSpool *spill;		/* the keys past the budget of the set, as (key, 0) */
	SiftMemTracker *mem;
	uint32		check_at;
	int64		member;
	uint32		nrun;
	uint32		nmembers;
	uint64		npairs;
	SiftScopePairProbe *probe;
	PairSource *s;
} Survey;

/* The keys of the set go to a spool, which takes the keys that follow */
static void
survey_spill(Survey *sv)
{
	sv->spill = sift_scope_spool_new(sv->mem);
	for (uint32 i = 0; i <= sv->keys.mask; i++)
	{
		CHECK_FOR_INTERRUPTS();
		if (sv->keys.keys[i] != 0)
			sift_scope_spool_put(sv->spill, (int64) sv->keys.keys[i], 0);
	}
	if (sv->keys.has_zero)
		sift_scope_spool_put(sv->spill, 0, 0);
	sift_u64_set_free(&sv->keys);
}

static void
survey_key(Survey *sv, int64 key)
{
	if (sv->spill != NULL)
	{
		sift_scope_spool_put(sv->spill, key, 0);
		return;
	}
	sift_u64_set_add(&sv->keys, (uint64) key);
	if (sv->keys.count >= sv->check_at)
	{
		sv->check_at *= 2;
		if (sift_mem_would_exceed(sv->mem, (Size) sv->keys.count * 4 * sizeof(uint64)))
			survey_spill(sv);
	}
}

static void
survey_run(Survey *sv)
{
	uint32		n = keys_settle(sv->s->keys, sv->nrun, sv->s->multiset, &sv->probe->repeat);

	sv->nmembers++;
	sv->npairs += n;
	sv->probe->nsingle += n == 1;
	if (n > 1 && !sv->probe->has_multi)
	{
		sv->probe->has_multi = true;
		sv->probe->first_multi = sv->member;
	}
	for (uint32 i = 0; i < n; i++)
		survey_key(sv, sv->s->keys[i]);
	sv->nrun = 0;
}

/* The rows of the btree in its order: sv NULL, the keys are only met, so that a writer's map holds every one of them */
static void
survey_pass(PairSource *s, Snapshot snap, Survey *sv)
{
	SiftIxScan scan;
	Datum		m,
				k;
	bool		nm,
				nk;

	sift_ixscan_init2(&scan, s->rel, s->ix, snap, 0, s->member, s->key);
	sift_ixscan_rescan(&scan, NULL);
	while (sift_ixscan_next(&scan, &m, &nm, &k, &nk))
	{
		int64		kcode,
					mcode;

		CHECK_FOR_INTERRUPTS();
		if (nm || nk)
			continue;
		kcode = sift_scope_key_code(s->ktype, s->km, k);
		if (sv == NULL)
			continue;
		mcode = sift_scope_key_code(s->mtype, NULL, m);
		if (sv->nrun > 0 && mcode != sv->member)
			survey_run(sv);
		sv->member = mcode;
		keys_add(s, sv->nrun++, kcode);
	}
	if (sv != NULL && sv->nrun > 0)
		survey_run(sv);
	sift_ixscan_end(&scan);
}

static PairSource *
source_open(Relation rel, Oid btree, AttrNumber member, AttrNumber key, SiftKeyMap *km, bool multiset, Snapshot snap)
{
	PairSource *s = palloc0(sizeof(PairSource));

	s->rel = rel;
	s->ix = index_open(btree, AccessShareLock);
	s->member = member;
	s->key = key;
	s->mtype = TupleDescAttr(rel->rd_att, member - 1)->atttypid;
	s->ktype = TupleDescAttr(rel->rd_att, key - 1)->atttypid;
	s->ops = int_ops(s->mtype);
	s->km = km;
	s->multiset = multiset;
	s->cx = CurrentMemoryContext;
	sift_ixscan_init2(&s->scan, rel, s->ix, snap, 1, member, key);
	sift_ixscan_init2(&s->range, rel, s->ix, snap, 2, member, key);
	return s;
}

static SiftScopePairProbe *
probe_new(PairSource *source)
{
	SiftScopePairProbe *probe = palloc0(sizeof(*probe));

	probe->arg = source;
	probe->member_keys = source_member_keys;
	probe->range_hits = source_range_hits;
	probe->close = source_close;
	return probe;
}

SiftScopePairProbe *
sift_f2s_open_pair_probe(Relation heap, Relation index, const SiftF2ScopeCfg *sc, Snapshot snap)
{
	Relation	rel;
	AttrNumber	member,
				key;
	const Oid	btree = sift_scope_relation_index(heap, index, sc->spec, &rel, &member, &key);
	SiftKeyMap *km = sift_keymap_open(rel, key, false);

	return probe_new(source_open(rel, btree, member, key, km, sift_scope_pairs_multiset(index, sc->spec), snap));
}

/* The distinct keys of the sorted (key, 0) rows of the spool, counted by a first read so that the array is allocated once at its size */
static int64 *
spilled_keys(SiftScopeSpool *spill, uint32 *n)
{
	int64	   *keys;
	int64		a,
				b,
				prev = 0;

	sift_scope_spool_sort(spill);
	for (*n = 0; sift_scope_spool_next(spill, &a, &b); prev = a)
	{
		CHECK_FOR_INTERRUPTS();
		*n += *n == 0 || a != prev;
	}
	/* check-memory: allow the distinct keys are the map a probe searches, one allocation at their size that sift_alloc_grow fails cleanly past 1 GB */
	keys = palloc(sift_alloc_grow(0, sizeof(int64) * Max(*n, 1), "the keys of a scope"));
	sift_scope_spool_rewind(spill);
	for (uint32 k = 0; sift_scope_spool_next(spill, &a, &b);)
	{
		CHECK_FOR_INTERRUPTS();
		if (k == 0 || keys[k - 1] != a)
			keys[k++] = a;
	}
	sift_scope_spool_free(spill);
	return keys;
}

/* The distinct keys ascending, in the current context */
static int64 *
set_keys(Survey *sv, uint32 *n)
{
	int64	   *keys;

	if (sv->spill != NULL)
		return spilled_keys(sv->spill, n);
	*n = 0;
	keys = palloc(sizeof(int64) * Max(sv->keys.count, 1));
	for (uint32 i = 0; i <= sv->keys.mask; i++)
	{
		CHECK_FOR_INTERRUPTS();
		if (sv->keys.keys[i] != 0)
			keys[(*n)++] = (int64) sv->keys.keys[i];
	}
	if (sv->keys.has_zero)
		keys[(*n)++] = 0;
	qsort(keys, *n, sizeof(int64), sift_cmp_i64);
	return keys;
}

static bool
member_leads(Oid btree, AttrNumber member)
{
	Relation	ix = index_open(btree, AccessShareLock);
	bool		leads = ix->rd_index->indkey.values[0] == member;

	index_close(ix, NoLock);
	return leads;
}

SiftScopePairMap *
sift_f2s_build_pairs(Relation heap, Relation index, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km)
{
	Relation	rel;
	AttrNumber	member,
				key;
	const Oid	btree = sift_scope_relation_index(heap, index, sc->spec, &rel, &member, &key);
	PairSource *s;
	Survey		sv = {0};
	SiftMemTracker mem;
	SiftScopePairProbe *probe;
	SiftScopePairMap *pm;
	MemoryContext old;
	int64	   *keys;
	uint32		nkeys;

	const bool	pair_fit_csr =
		(rel->rd_rel->reltuples > 0.0
		 ? (uint64) rel->rd_rel->reltuples * 24ULL
		 : (uint64) RelationGetNumberOfBlocks(rel) * 160ULL * 24ULL) <=
		(uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1);
	const bool	probes = sc->spec->joined == NULL && sift_f2s_mem_map(sc->mem) == NULL &&
		sift_f2s_int_type(TupleDescAttr(rel->rd_att, member - 1)->atttypid) &&
		sift_f2s_pair_types(TupleDescAttr(rel->rd_att, member - 1)->atttypid, TupleDescAttr(rel->rd_att, key - 1)->atttypid) &&
		member_leads(btree, member);

	if (!probes || pair_fit_csr)
	{
		table_close(rel, NoLock);
		pm = sift_f2s_load_pairs(heap, index, sc, snap, km, true);
		pm->from_btree = probes;
		return pm;
	}
	s = source_open(rel, btree, member, key, km, sift_scope_pairs_multiset(index, sc->spec), snap);
	if (km != NULL)
	{
		sift_keymap_collect_begin(km);
		survey_pass(s, snap, NULL);
		(void) sift_keymap_collect_end(km, false);
	}
	probe = probe_new(s);
	sift_mem_init(&mem, "scope pair keys", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
	old = MemoryContextSwitchTo(mem.root_cx);
	sift_u64_set_init(&sv.keys, 16);
	MemoryContextSwitchTo(old);
	sv.mem = &mem;
	sv.check_at = 1024;
	sv.probe = probe;
	sv.s = s;
	old = MemoryContextSwitchTo(mem.root_cx);
	survey_pass(s, snap, &sv);
	MemoryContextSwitchTo(old);
	keys = set_keys(&sv, &nkeys);
	sift_mem_end(&mem);
	pm = sift_spm_probed(keys, nkeys, sv.nmembers, sv.npairs, probe);
	return pm;
}

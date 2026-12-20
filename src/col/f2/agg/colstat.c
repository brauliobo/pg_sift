/*
 * col/f2/agg/colstat.c - the visibility map of a relation and the totals of the columns of its parts (col/f2/agg/colstat.h).
 */
#include "postgres.h"

#include "access/visibilitymap.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "miscadmin.h"
#include "utils/snapmgr.h"

#include "agg/group/int.h"
#include "col/am.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/f2.h"
#include "col/f2/part/vis.h"
#include "core/cachebudget.h"

/* ---- the visibility map ---- */

void
sift_agg_vis_init(AggVisMap *m, MemoryContext cx)
{
	*m = (AggVisMap) {.cx = cx,.vmbuf = InvalidBuffer};
}

void
sift_agg_vis_fence(AggVisMap *m, Relation index, Snapshot snap, uint64 manifest_ver)
{
	m->fenced = true;
	m->mvcc = IsMVCCSnapshot(snap);
	sift_vis_f2_begin(&m->guard, index, manifest_ver);
}

void
sift_agg_vis_open(AggVisMap *m, SiftAggVet *v, Relation index)
{
	sift_agg_vis_init(m, CurrentMemoryContext);
	if (index == NULL || v->heap == NULL)
		return;
	sift_agg_vis_fence(m, index, v->snap, sift_agg_vis_ask_index_ver(v, index));
	sift_agg_vet_fence(v, sift_agg_vis_trusted, m);
}

void
sift_agg_vis_part(AggVisMap *m, const SiftPartDesc *d)
{
	if (m->fenced && (d == NULL || m->guard.part_gen != d->part_gen))
		sift_vis_f2_desc(&m->guard, d);
}

bool
sift_agg_vis_trusted(void *arg)
{
	AggVisMap  *m = arg;

	return m->fenced && m->mvcc && sift_vis_f2_current(&m->guard);
}

void
sift_agg_vis_set_sparse(AggVisMap *m, bool sparse)
{
	m->sparse = sparse;
}

static void
vis_build(AggVisMap *m, Relation heap)
{
	MemoryContext old;

	if (m->built)
		return;
	old = MemoryContextSwitchTo(m->cx);
	sift_vm_dirty_build(&m->dirty, heap);
	MemoryContextSwitchTo(old);
	m->built = true;
}

static bool
vis_range_lazy(AggVisMap *m, Relation heap, BlockNumber lo, BlockNumber hi, BlockNumber max_blocks)
{
	if (heap == NULL || heap->rd_rel->relam != HEAP_TABLE_AM_OID || hi < lo || hi - lo > max_blocks)
		return false;
	for (BlockNumber b = lo;; b++)
	{
		if ((visibilitymap_get_status(heap, b, &m->vmbuf) & VISIBILITYMAP_ALL_VISIBLE) == 0)
			return false;
		if (b == hi)
			break;
		if ((b & 0xFFFF) == 0)
			CHECK_FOR_INTERRUPTS();
	}
	return true;
}

void
sift_agg_vis_ask_index(SiftAggVet *v, Relation index)
{
	const SiftColFormatOps *ops = sift_col_ops(index);

	if (ops->deletes_heard != NULL && ops->deletes_heard(index, v->heap, v->snap))
		v->heard_xmin = sift_vis_snap_xmin(v->snap);
}

uint64
sift_agg_vis_ask_index_ver(SiftAggVet *v, Relation index)
{
	uint64		ver = 0;
	bool		have_ver = false;

	if (sift_f2_deletes_heard_ver(index, v->heap, v->snap, &ver, &have_ver))
		v->heard_xmin = sift_vis_snap_xmin(v->snap);
	return have_ver ? ver : sift_vis_f2_manifest_now(index);
}

bool
sift_agg_vis_part_settled(const SiftAggVet *v, const SiftPartDesc *d)
{
	return d != NULL && sift_vis_part_inserts_settled(d, v->heard_xmin);
}

bool
sift_agg_vet_f2_row(SiftAggVet *v, SiftVisF2Guard *guard, BlockNumber *vm_blk, bool *vm_visible, uint64 addr)
{
	const BlockNumber blk = (BlockNumber) (addr >> 16);

	if (blk != *vm_blk)
	{
		*vm_blk = blk;
		*vm_visible = IsMVCCSnapshot(v->snap) && VM_ALL_VISIBLE(v->heap, blk, &v->vmbuf) && !guard->remapped && sift_vis_f2_current(guard);
	}
	return *vm_visible || sift_agg_vet_fetch(v, addr);
}

static bool
range_all_visible(AggVisMap *m, Relation heap, uint64 tid_min, uint64 tid_max, BlockNumber sparse_max)
{
	if (tid_max == 0 || tid_max < tid_min)
		return false;
	if (m->sparse)
		return vis_range_lazy(m, heap, (BlockNumber) (tid_min >> 16), (BlockNumber) (tid_max >> 16), sparse_max);
	vis_build(m, heap);
	return !sift_vm_dirty_overlaps(&m->dirty, (BlockNumber) (tid_min >> 16), (BlockNumber) (tid_max >> 16));
}

bool
sift_agg_vis_range_all_visible(AggVisMap *m, Relation heap, const SiftPartDesc *d, uint64 tid_min, uint64 tid_max, BlockNumber sparse_max)
{
	sift_agg_vis_part(m, d);
	return range_all_visible(m, heap, tid_min, tid_max, sparse_max) && !m->guard.remapped && sift_agg_vis_trusted(m);
}

bool
sift_agg_vis_part_all_visible(AggVisMap *m, Relation heap, const SiftPartDesc *d)
{
	return sift_agg_vis_range_all_visible(m, heap, d, d->tid_min, d->tid_max, 256);
}

bool
sift_agg_vis_part_visible(AggVisMap *m, const SiftAggVet *v, const SiftPartDesc *d)
{
	return d != NULL && (sift_agg_vis_part_settled(v, d) || sift_agg_vis_part_all_visible(m, v->heap, d));
}

void
sift_agg_vis_free(AggVisMap *m)
{
	if (BufferIsValid(m->vmbuf))
	{
		ReleaseBuffer(m->vmbuf);
		m->vmbuf = InvalidBuffer;
	}
	if (m->built)
		sift_vm_dirty_free(&m->dirty);
	m->built = false;
}

/* ---- what a spec asks of whole parts ---- */

static bool
integer_arg(const SiftAggCol *c)
{
	return c->derive == 0 && c->jleaf == 0 && c->scale == 0 && (c->typid == INT2OID || c->typid == INT4OID || c->typid == INT8OID);
}

static bool
plain_spec(const SiftAggSpec *spec)
{
	return spec->naggs > 0 && spec->vqual == NIL && spec->nkeys == 0 && spec->nsets == 0 && spec->nbins == 0 && spec->nfilters == 0 && spec->nderive == 0 && !spec->affine && spec->ext == NULL && !spec->constant_groups;
}

bool
sift_agg_spec_minmax_only(const SiftAggSpec *spec)
{
	bool		only = plain_spec(spec);

	for (int j = 0; only && j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		only = (a->kind == SAGG_MIN || a->kind == SAGG_MAX) && a->fclause == 0 && a->arg.jleaf == 0 && a->arg.scale == 0 && sift_agg_class(a->arg.typid) != SAGG_C_F64 &&
			sift_agg_class(a->arg.typid) != SAGG_C_TEXT && sift_agg_class(a->arg.typid) != SAGG_C_BOOL && a->arg.typid != NUMERICOID;
	}
	return only;
}

static bool
totals_of(const SiftAggCall *a)
{
	if (a->fclause != 0 || a->nxcols != 0)
		return false;
	if (a->kind == SAGG_COUNT_STAR)
		return true;
	return (a->kind == SAGG_COUNT || a->kind == SAGG_SUM || a->kind == SAGG_AVG || a->kind == SAGG_MIN || a->kind == SAGG_MAX) && integer_arg(&a->arg);
}

static bool
totals_spec(const SiftAggSpec *spec)
{
	bool		ok = plain_spec(spec);

	for (int j = 0; ok && j < spec->naggs; j++)
		ok = totals_of(&spec->agg[j]);
	return ok;
}

/* ---- the totals of a column of a part, kept by the backend ---- */

typedef struct ColTotals
{
	uint64		nn;				/* the rows with a value */
	SiftI128	sum;
	int64		min;
	int64		max;
} ColTotals;

typedef struct StatEnt
{
	RelFileLocator rel;
	uint64		part_gen;
	uint64		nrows;
	uint64		used;			/* sift_cache_tick(); 0: the slot is empty */
	BlockNumber header_blk;
	int			leaf;
	ColTotals	tot;
} StatEnt;

#define STAT_SLOTS	1024		/* direct mapped: a part and a column have one slot, the one they replace is a part read again */

static StatEnt *stat_slots;
static MemoryContext stat_cx;
static uint64 stat_tick;

static uint64
stat_oldest(void *ctx pg_attribute_unused())
{
	return stat_slots != NULL ? stat_tick : UINT64_MAX;
}

static bool
stat_evict_one(void *ctx pg_attribute_unused())
{
	if (stat_slots == NULL)
		return false;
	sift_cache_delete_context(stat_cx);
	stat_slots = NULL;
	return true;
}

static StatEnt *
stat_slot(const RelFileLocator *rel, uint64 part_gen, int leaf)
{
	static bool registered;
	static const SiftCacheKind kind = {"part column totals", stat_oldest, stat_evict_one, NULL};
	const uint64 h = (part_gen * UINT64CONST(0x9E3779B97F4A7C15) ^ (uint64) leaf * UINT64CONST(0xC2B2AE3D27D4EB4F) ^ rel->relNumber) * UINT64CONST(0x9E3779B97F4A7C15);

	if (stat_slots == NULL)
	{
		if (!sift_cache_room(STAT_SLOTS * sizeof(StatEnt)))
			return NULL;
		stat_cx = sift_cache_create_context("sift cache part column totals");
		stat_slots = MemoryContextAllocAligned(stat_cx, STAT_SLOTS * sizeof(StatEnt), 32, MCXT_ALLOC_ZERO);
		if (!registered)
		{
			sift_cache_register(&kind);
			registered = true;
		}
	}
	stat_tick = sift_cache_tick();
	return &stat_slots[h >> 54];
}

static bool
stat_is(const StatEnt *e, const RelFileLocator *rel, const SiftPartDesc *d, int leaf)
{
	return e->used != 0 && e->part_gen == d->part_gen && e->leaf == leaf && e->header_blk == d->header_blk && e->nrows == d->nrows && RelFileLocatorEquals(e->rel, *rel);
}

void
sift_agg_colstat_forget(const RelFileLocator *rel)
{
	for (int i = 0; stat_slots != NULL && i < STAT_SLOTS; i++)
		if (RelFileLocatorEquals(stat_slots[i].rel, *rel))
			stat_slots[i].used = 0;
}

/* ---- the scan's view of them ---- */

struct AggColStat
{
	const SiftAggSpec *spec;
	SiftAggGroup *g;
	RelFileLocator rel;
	int			nleaf;
	int		   *leaf;
	int		   *at;				/* of aggregate j: its place among leaf, -1 for COUNT(*) */
	SiftPartDesc part;			/* the part being read, when whole */
	bool		whole;
	uint64		rows;
	ColTotals  *tot;			/* of the part being read */
	ColTotals  *known;			/* of a part the cache answers */
};

AggColStat *
sift_agg_colstat_begin(const SiftAggSpec *spec, SiftAggGroup *g, Relation index, const int *first, MemoryContext cx)
{
	AggColStat  *cs;

	if (!totals_spec(spec) || sift_agg_spec_count_only(spec))
		return NULL;
	cs = MemoryContextAllocZero(cx, sizeof(AggColStat));
	cs->spec = spec;
	cs->g = g;
	cs->rel = index->rd_locator;
	cs->leaf = MemoryContextAlloc(cx, spec->naggs * sizeof(int));
	cs->at = MemoryContextAlloc(cx, spec->naggs * sizeof(int));
	cs->tot = MemoryContextAllocAligned(cx, spec->naggs * sizeof(ColTotals), 32, 0);
	cs->known = MemoryContextAllocAligned(cx, spec->naggs * sizeof(ColTotals), 32, 0);
	for (int j = 0; j < spec->naggs; j++)
	{
		const int	leaf = spec->agg[j].kind == SAGG_COUNT_STAR ? -1 : first[spec->agg[j].arg.attno];
		int			k = 0;

		while (k < cs->nleaf && cs->leaf[k] != leaf)
			k++;
		if (leaf >= 0 && k == cs->nleaf)
			cs->leaf[cs->nleaf++] = leaf;
		cs->at[j] = leaf >= 0 ? k : -1;
	}
	return cs;
}

static void
fold_totals(const AggColStat *cs, uint64 nrows, const ColTotals *tot)
{
	for (int j = 0; j < cs->spec->naggs; j++)
	{
		const SiftAggCall *a = &cs->spec->agg[j];
		const ColTotals *t = cs->at[j] >= 0 ? &tot[cs->at[j]] : NULL;
		AggAcc		acc = {.n = t != NULL ? (int64) t->nn : (int64) nrows};

		if ((a->kind == SAGG_SUM || a->kind == SAGG_AVG) && t != NULL)
			acc_set_i128(&acc, t->sum);
		else if ((a->kind == SAGG_MIN || a->kind == SAGG_MAX) && t != NULL)
			acc.v0 = (uint64) (a->kind == SAGG_MIN ? t->min : t->max);
		sift_agg_acc_combine(group_acc_op(a), sift_agg_nan_op(a), &cs->g->set[0].plain[j], &acc);
	}
}

/* The part read whole is over: its totals go into the group, and are kept when every row of it was live */
static void
keep_part(AggColStat *cs)
{
	if (!cs->whole)
		return;
	fold_totals(cs, cs->rows, cs->tot);
	if (cs->rows != cs->part.nrows)
		return;
	for (int k = 0; k < cs->nleaf; k++)
	{
		StatEnt    *e = stat_slot(&cs->rel, cs->part.part_gen, cs->leaf[k]);

		if (e == NULL)
			return;
		*e = (StatEnt) {.rel = cs->rel,.part_gen = cs->part.part_gen,.nrows = cs->part.nrows,.header_blk = cs->part.header_blk,.leaf = cs->leaf[k],.tot = cs->tot[k],.used = sift_cache_tick()};
	}
	if (!sift_cache_commit())
		(void) stat_evict_one(NULL);
}

bool
sift_agg_colstat_offer(AggColStat *cs, const SiftPartDesc *d, bool whole)
{
	bool		known = whole;

	keep_part(cs);
	cs->whole = false;
	for (int k = 0; known && k < cs->nleaf; k++)
	{
		StatEnt    *e = stat_slot(&cs->rel, d->part_gen, cs->leaf[k]);

		known = e != NULL && stat_is(e, &cs->rel, d, cs->leaf[k]);
		if (known)
		{
			e->used = sift_cache_tick();
			cs->known[k] = e->tot;
		}
	}
	if (known)
	{
		fold_totals(cs, d->nrows, cs->known);
		return true;
	}
	cs->part = *d;
	cs->whole = whole;
	cs->rows = 0;
	for (int k = 0; k < cs->nleaf; k++)
		cs->tot[k] = (ColTotals) {.min = PG_INT64_MAX,.max = PG_INT64_MIN};
	return false;
}

/* The rows of the slice that are live and have a value, folded into t */
static void
slice_totals(ColTotals *t, const ColView *cv, const uint64 *live, int off, int n)
{
	const int64 *x = cv->i + off;
	const bool *isnull = cv->isnull + off;
	int64		hi = 0,
				lo = 0,
				mn = t->min,
				mx = t->max;
	uint64		nn = 0;

	for (int i = 0; i < n; i++)
	{
		const int64 take = (int64) ((live[(off + i) >> 6] >> ((off + i) & 63)) & 1) & !isnull[i];
		const int64 v = x[i];

		nn += take;
		hi += take * (v >> 32);
		lo += take * (v & 0xFFFFFFFF);
		mn = take && v < mn ? v : mn;
		mx = take && v > mx ? v : mx;
	}
	t->nn += nn;
	sift_i128_add(&t->sum, (SiftI128) {.lo = (uint64) hi << 32,.hi = hi >> 32});
	sift_i128_add(&t->sum, (SiftI128) {.lo = (uint64) lo,.hi = 0});
	t->min = mn;
	t->max = mx;
}

uint64
sift_agg_colstat_note(AggColStat *cs, const SiftF2Batch *b)
{
	uint64		live = 0;

	if (!cs->whole || b->part == NULL || b->part->part_gen != cs->part.part_gen)
		return UINT64_MAX;
	for (int w = 0; w < (b->n + 63) / 64; w++)
		live += pg_popcount64(b->live[w]);
	cs->rows += live;
	for (int k = 0; k < cs->nleaf; k++)
		for (int off = 0; off < b->n; off += SIFT_VEC_LEN)
			slice_totals(&cs->tot[k], &b->views[cs->leaf[k]], b->live, off, Min(SIFT_VEC_LEN, b->n - off));
	return live;
}

void
sift_agg_colstat_end(AggColStat *cs)
{
	keep_part(cs);
	cs->whole = false;
}

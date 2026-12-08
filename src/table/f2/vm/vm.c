/*
 * table/f2/vm/vm.c - the visibility map of a sift_table (table/f2/vm/vm.h): the clear before a delete or an update, and the pass of VACUUM that sets the bits.
 *
 * The pass works on spans of vblocks: a part says it holds rows in [tid_min, tid_max] (its envelope), so a part that is not clean makes the whole envelope unfit and a part that is makes it a
 * candidate. A vblock gets its bits when it is below the floor of the leases, a clean part covers it, no unfit span does and it is full: an address that no row has is one a transaction took
 * and gave up (an abort drops its staged rows, the index entries it made stay) and only a vblock without such a hole is sure to have no index entry for a row that is not there. The same words say
 * it for 32 vblocks at a time (two bits each, the layout of the page of the map), so a page of the map is built by OR-ing spans into arrays of words and combining them.
 * Recycling an empty vblock (table/f2/vm/recycle.c) needs the same proof: a table with indexes recycles only with the map on, where aborts are counted and swept out of the indexes,
 * else a new row would take the address of an aborted one whose index entry still names another key.
 */
#include "postgres.h"

#include <math.h>

#include "access/genam.h"
#include "access/transam.h"
#include "access/visibilitymap.h"
#include "access/xlog.h"
#include "access/xact.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "col/f2/meta.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/tier/host.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/l0/slab.h"
#include "col/f2/del/pend.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/compat.h"
#include "core/f2/vm_xlog.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/part_lock.h"
#include "core/shm/lease.h"
#include "core/shm/manifest.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/tbl.h"
#include "table/f2/vacuum_index.h"
#include "table/f2/vm/int.h"

#define EVEN_BITS	UINT64CONST(0x5555555555555555)

/* ---- the spans ---- */

typedef struct VmPlan
{
	Spans		clean;			/* the envelopes of the parts that are fit */
	Spans		unfit;			/* what a part or a slab or a delete that is not settled may touch */
	Spans		unfrozen;		/* the vblocks that are visible but not frozen */
	uint64		floor;
	uint64		limit;			/* the vblocks reserved so far */
	FullTransactionId next;		/* the next transaction of the server when the pass began: what the transaction ids of the plan are told apart from */
	Size		bytes;			/* what the spans and the descriptors they point to take */
	Size		budget;			/* what they may take: past it the plan is not whole, and no bit is set on it */
	bool		incomplete;
	uint64		changes[SIFT_VM_LOCK_SLOTS];
} VmPlan;

static bool
vm_plan_start(Relation rel, VmPlan *plan, SiftColMetaPageData *meta)
{
	*meta = sift_col_meta_read(rel);
	plan->limit = Min(meta->next_vblock, InvalidBlockNumber);
	plan->next = ReadNextFullTransactionId();
	for (uint32 i = 0; i < SIFT_VM_LOCK_SLOTS; i++)
		plan->changes[i] = sift_shm_tid_vm_changes(&rel->rd_locator, i, false);
	return (meta->common.ro_compat_flags & SIFT_ROCOMPAT_TTL) == 0 &&
		sift_shm_tid_lease_floor(&rel->rd_locator, plan->limit, &plan->floor) && plan->floor > 0;
}

/* Every vblock an orphan may hide in was judged by the plan: none handed out past the floor of the leases since (the next_vblock of the meta bounds a file whose slot has no chunk), and
 * no unfit span, whose orphans the sweep never meets */
static bool
all_vblocks_swept(Relation rel, const VmPlan *plan)
{
	uint64		cursor = sift_lease_vblock_cursor(&rel->rd_locator);

	return !plan->incomplete && plan->unfit.n == 0 && plan->floor >= (cursor != UINT64_MAX ? cursor : sift_col_meta_read(rel).next_vblock);
}

static bool
vm_lock_range(Relation rel, const VmPlan *plan, uint32 stripe)
{
	if (!ConditionalLockPage(rel, SIFT_VM_LOCK_BASE + stripe, ExclusiveLock))
		return false;
	if (sift_shm_tid_vm_changes(&rel->rd_locator, stripe, false) == plan->changes[stripe])
		return true;
	UnlockPage(rel, SIFT_VM_LOCK_BASE + stripe, ExclusiveLock);
	return false;
}

static void
span_add(VmPlan *plan, Spans *s, uint64 lo, uint64 hi, TransactionId xid, uint32 part_id, const SiftPartDesc *part)
{
	if (s->n == s->cap)
	{
		const Size	cap = s->cap ? (Size) s->cap * 2 : 64;

		if (cap > PG_INT32_MAX || (plan->bytes += sizeof(Span) * (cap - (Size) s->cap)) > plan->budget)
		{
			plan->incomplete = true;
			return;
		}
		s->cap = (int) cap;
		/* check-memory: allow bounded by plan->budget */
		s->v = s->v == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, sizeof(Span) * cap) : repalloc_huge(s->v, sizeof(Span) * cap);
	}
	s->v[s->n++] = (Span) {lo, hi, xid, part_id, part};
}

/* The 32 bits of a transaction id name one transaction only within 2^31 of the next one; an older transaction is older than every snapshot, and its low bits would read as a future one */
#define XID_SPAN	(UINT64CONST(1) << 31)

TransactionId
sift_vm_horizon_xid(FullTransactionId fx, FullTransactionId next)
{
	uint64		age = U64FromFullTransactionId(next) > U64FromFullTransactionId(fx) ? U64FromFullTransactionId(next) - U64FromFullTransactionId(fx) : 0;

	return FullTransactionIdIsValid(fx) && age < XID_SPAN ? XidFromFullTransactionId(fx) : InvalidTransactionId;
}

static int
u64_cmp(const void *a, const void *b)
{
	uint64		x = *(const uint64 *) a,
				y = *(const uint64 *) b;

	return x < y ? -1 : x > y;
}

static void
span_of_tids(VmPlan *plan, const uint64 *tids, int n, size_t stride)
{
	uint64		stk[256];
	uint64	   *vb;
	uint64		lo,
				hi;

	if (n <= 0 || plan->incomplete)
		return;
	/* check-memory: allow vblock numbers of the slab or pending deletes already loaded */
	vb = n <= 256 ? stk : MemoryContextAllocHuge(CurrentMemoryContext, sizeof(uint64) * (Size) n);
	for (int i = 0; i < n; i++)
	{
		uint64		t = *(const uint64 *) ((const char *) tids + i * stride);

		vb[i] = (t & SIFT_PD_TID_MASK) >> 16;
	}
	if (n > 1)
		qsort(vb, n, sizeof(uint64), u64_cmp);
	lo = hi = vb[0];
	for (int i = 1; i < n && !plan->incomplete; i++)
	{
		if (vb[i] <= hi + 1)
			hi = vb[i];
		else
		{
			span_add(plan, &plan->unfit, lo, hi, InvalidTransactionId, 0, NULL);
			lo = hi = vb[i];
		}
	}
	if (!plan->incomplete)
		span_add(plan, &plan->unfit, lo, hi, InvalidTransactionId, 0, NULL);
	if (vb != stk)
		pfree(vb);
}

/* The vblocks of the rows a slab or the pending deletes of the partition name: they are not in a part yet, or still stand for a row of one. What they were read into goes when the span is made */
static void
unfit_unsettled(Relation rel, SiftF2Store *store, const SiftPartitionEntry *e, const SiftPartTailView *tv, VmPlan *plan)
{
	MemoryContext keep = CurrentMemoryContext;
	MemoryContext cx = sift_mem_allocset_create(keep, "sift vm unsettled");
	BlockNumber *pages;
	int			npages;

	if (tv->l0_head != InvalidBlockNumber)
	{
		SiftRowBuf *rb;

		MemoryContextSwitchTo(cx);
		rb = sift_rowbuf_new(&store->spec);
		sift_l0_slab_read(rel, e->part_id, tv->l0_head, rb, &store->spec, SnapshotAny, &pages, &npages);
		MemoryContextSwitchTo(keep);
		span_of_tids(plan, rb->tid, rb->n, sizeof(uint64));
		sift_rowbuf_free(rb);
		sift_mem_release_os(MemoryContextMemAllocated(cx, true));
		MemoryContextReset(cx);
	}
	if (tv->pd_head != InvalidBlockNumber)
	{
		int			n;
		SiftPendDelRec *recs;

		MemoryContextSwitchTo(cx);
		recs = sift_pend_del_read(rel, e->part_id, tv->pd_head, &n, &pages, &npages);
		MemoryContextSwitchTo(keep);
		span_of_tids(plan, &recs->tid, n, sizeof(SiftPendDelRec));
	}
	MemoryContextDelete(cx);
}

static bool
part_clean(const SiftPartDesc *d, bool deltas_settled, FullTransactionId oldest, bool pre_settle, bool keep_dead)
{
	bool		inserts_sealed = (d->flags & SIFT_PART_FLAG_UNFROZEN) == 0 ||
		((pre_settle || (d->flags & SIFT_PART_FLAG_ALL_VISIBLE) != 0) && FullTransactionIdPrecedes(d->max_xid, oldest));
	bool		deletes_cleaned = d->dv_blk == InvalidBlockNumber ||
		(!keep_dead && (pre_settle || (d->flags & SIFT_PART_FLAG_DV_SETTLED) != 0) && FullTransactionIdPrecedes(d->dv_max_xid, oldest));

	return inserts_sealed && deletes_cleaned && deltas_settled && (d->ext_flags & SIFT_PART_EXT_EXPIRED) == 0 && d->tid_max != 0;
}

static TransactionId
newest_xid(TransactionId a, TransactionId b)
{
	return TransactionIdFollows(b, a) ? b : a;
}

static void
plan_partition(Relation rel, SiftF2Store *store, const SiftPartitionEntry *e, FullTransactionId oldest, FullTransactionId freeze, VmPlan *plan, bool pre_settle, bool keep_dead)
{
	int			np;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	SiftPartTailView tv;
	FullTransactionId newest;
	bool		loaded = sift_vm_col_delta_newest(rel, e, &newest);
	bool		deltas_settled;
	TransactionId delta_xid = sift_vm_horizon_xid(newest, plan->next);

	sift_part_tail_read(rel, e, &tv);
	deltas_settled = loaded && (!tv.has_col_delta || (FullTransactionIdIsValid(newest) && FullTransactionIdPrecedes(newest, oldest)));
	plan->bytes += sizeof(SiftPartDesc) * (Size) np;
	unfit_unsettled(rel, store, e, &tv, plan);
	for (int i = 0; i < np; i++)
	{
		SiftPartDesc *d = &parts[i];

		sift_dv_refresh_desc(rel, d);
		uint64		lo = d->tid_max != 0 ? d->tid_min >> 16 : 0,
					hi = d->tid_max != 0 ? d->tid_max >> 16 : UINT64_MAX;
		TransactionId xid = sift_vm_horizon_xid(d->max_xid, plan->next),
					dv_xid = sift_vm_horizon_xid(d->dv_max_xid, plan->next);
		bool		frozen = (d->flags & SIFT_PART_FLAG_UNFROZEN) == 0 && d->dv_blk == InvalidBlockNumber &&
			(!FullTransactionIdIsValid(d->max_xid) || FullTransactionIdPrecedes(d->max_xid, freeze));

		if (!part_clean(d, deltas_settled, oldest, pre_settle, keep_dead))
			span_add(plan, &plan->unfit, lo, hi, InvalidTransactionId, 0, NULL);
		else
		{
			span_add(plan, &plan->clean, lo, hi, newest_xid(newest_xid(xid, dv_xid), delta_xid), (uint32) e->part_id, d);
			if (!frozen)
				span_add(plan, &plan->unfrozen, lo, hi, InvalidTransactionId, 0, NULL);
		}
	}
}

static void
plan_relation(Relation rel, SiftF2Store *store, FullTransactionId oldest, FullTransactionId freeze, VmPlan *plan, bool pre_settle, bool keep_dead)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

	for (int i = 0; i < mr.n && !plan->incomplete; i++)
	{
		sift_vacuum_delay_point();
		plan_partition(rel, store, &mr.entries[i], oldest, freeze, plan, pre_settle, keep_dead);
	}
}

/* ---- the words of a page of the map ---- */

void
sift_vm_words_mark(uint64 *words, uint64 base, uint64 lo, uint64 hi)
{
	uint64		last = base + SIFT_VM_BLOCKS_PER_PAGE - 1;

	if (hi < base || lo > last)
		return;
	lo = Max(lo, base) - base;
	hi = Min(hi, last) - base;
	for (uint64 w = lo / SIFT_VM_BLOCKS_PER_WORD; w < hi / SIFT_VM_BLOCKS_PER_WORD + 1; w++)
	{
		uint64		m = EVEN_BITS;

		if (w == lo / SIFT_VM_BLOCKS_PER_WORD)
			m &= ~UINT64CONST(0) << ((lo % SIFT_VM_BLOCKS_PER_WORD) * BITS_PER_HEAPBLOCK);
		if (w == hi / SIFT_VM_BLOCKS_PER_WORD)
			m &= ~UINT64CONST(0) >> ((SIFT_VM_BLOCKS_PER_WORD - 1 - hi % SIFT_VM_BLOCKS_PER_WORD) * BITS_PER_HEAPBLOCK);
		words[w] |= m;
	}
}

static int
span_cmp(const void *a, const void *b)
{
	const Span *x = a,
			   *y = b;

	if (x->lo != y->lo)
		return x->lo < y->lo ? -1 : 1;
	return x->hi < y->hi ? -1 : x->hi > y->hi;
}

static void
spans_coalesce(Spans *s)
{
	int			k = 0;

	if (s->n < 2)
		return;
	qsort(s->v, s->n, sizeof(Span), span_cmp);
	for (int i = 1; i < s->n; i++)
		if (s->v[k].hi == UINT64_MAX || s->v[i].lo <= s->v[k].hi + 1)
			s->v[k].hi = Max(s->v[k].hi, s->v[i].hi);
		else
			s->v[++k] = s->v[i];
	s->n = k + 1;
}

static void
plan_prepare(VmPlan *plan)
{
	if (plan->clean.n > 1)
		qsort(plan->clean.v, plan->clean.n, sizeof(Span), span_cmp);
	spans_coalesce(&plan->unfit);
	spans_coalesce(&plan->unfrozen);
}

typedef struct VmSweep
{
	int			clean_next;
	int			unfit_pos;
	int			unfrozen_pos;
	int		   *active;
	int			nactive;
	int			cap;
} VmSweep;

static void
sweep_clean(const Spans *s, VmSweep *sw, uint64 *words, uint64 base, TransactionId *horizon)
{
	uint64		last = base + SIFT_VM_BLOCKS_PER_PAGE - 1;
	int			keep = 0;

	for (int k = 0; k < sw->nactive; k++)
		if (s->v[sw->active[k]].hi >= base)
			sw->active[keep++] = sw->active[k];
	sw->nactive = keep;
	for (; sw->clean_next < s->n && s->v[sw->clean_next].lo <= last; sw->clean_next++)
	{
		if (s->v[sw->clean_next].hi < base)
			continue;
		if (sw->nactive == sw->cap)
		{
			sw->cap = Max(sw->cap * 2, 16);
			/* check-memory: allow active clean spans overlapping one VM page, bounded by plan->clean.n */
			sw->active = sw->active ? repalloc_huge(sw->active, sizeof(int) * (Size) sw->cap) : MemoryContextAllocHuge(CurrentMemoryContext, sizeof(int) * (Size) sw->cap);
		}
		sw->active[sw->nactive++] = sw->clean_next;
	}
	for (int k = 0; k < sw->nactive; k++)
	{
		const Span *sp = &s->v[sw->active[k]];

		if (TransactionIdIsNormal(sp->xid) && TransactionIdFollows(sp->xid, *horizon))
			*horizon = sp->xid;
		sift_vm_words_mark(words, base, sp->lo, sp->hi);
	}
}

static void
sweep_disjoint(const Spans *s, int *pos, uint64 *words, uint64 base)
{
	uint64		last = base + SIFT_VM_BLOCKS_PER_PAGE - 1;

	while (*pos < s->n && s->v[*pos].hi < base)
		(*pos)++;
	for (int i = *pos; i < s->n && s->v[i].lo <= last; i++)
	{
		sift_vm_words_mark(words, base, s->v[i].lo, s->v[i].hi);
		if (s->v[i].hi <= last)
			*pos = i + 1;
	}
}

static uint64
sweep_next_base(const VmPlan *plan, const VmSweep *sw, uint64 from)
{
	uint64		nxt = UINT64_MAX;

	if (from >= plan->limit)
		return plan->limit;
	for (int k = 0; k < sw->nactive; k++)
		if (plan->clean.v[sw->active[k]].hi >= from)
			return from;
	if (sw->clean_next < plan->clean.n)
		nxt = Min(nxt, Max(from, plan->clean.v[sw->clean_next].lo));
	for (int u = sw->unfit_pos; u < plan->unfit.n; u++)
		if (plan->unfit.v[u].hi >= from)
		{
			nxt = Min(nxt, Max(from, plan->unfit.v[u].lo));
			break;
		}
	return nxt >= plan->limit ? plan->limit : (nxt / SIFT_VM_BLOCKS_PER_PAGE) * SIFT_VM_BLOCKS_PER_PAGE;
}

/* The pages of the map whose vblocks are counted together: the rows the clean parts have in each of them, from one reading of the addresses of each part for all of them */
typedef struct CountWindow
{
	uint64		base;			/* the first vblock */
	uint64		nvblocks;
	uint16	   *counts;
	bool		counted;
} CountWindow;

/* The window of the vblocks a quarter of the budget counts, in whole pages of the map: no more than the table has, nor than one palloc makes */
static CountWindow
window_make(Size budget, uint64 limit)
{
	uint64		pages = Min(Min(budget / 4, MaxAllocSize) / sizeof(uint16) / SIFT_VM_BLOCKS_PER_PAGE, (limit + SIFT_VM_BLOCKS_PER_PAGE - 1) / SIFT_VM_BLOCKS_PER_PAGE);
	CountWindow win = {.nvblocks = Max(pages, 1) * SIFT_VM_BLOCKS_PER_PAGE};

	win.counts = palloc(sizeof(uint16) * win.nvblocks);
	return win;
}

static void
window_open(CountWindow *win, uint64 base)
{
	win->base = base;
	win->counted = false;
}

/* The addresses of the granules of one part that lie in the window, and nothing else of them: no column is read */
static void
count_part(Relation rel, SiftF2Store *store, const Span *s, CountWindow *win, uint64 *tids)
{
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(rel, store, s->part, s->part_id));
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift vm granule");

	for (uint32 g = 0; g < pin->part->hdr.ngranules; g++)
	{
		const SiftGranuleDesc *gd = &pin->gdir[g];
		MemoryContext old;

		sift_vacuum_delay_point();
		if ((gd->tid_max >> 16) < win->base || (gd->tid_min >> 16) >= win->base + win->nvblocks)
			continue;
		old = MemoryContextSwitchTo(cx);
		sift_f2_pin_granule_tids(rel, pin, g, tids);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
		for (uint16 r = 0; r < gd->nrows; r++)
			if ((tids[r] >> 16) >= win->base && (tids[r] >> 16) < win->base + win->nvblocks)
				win->counts[(tids[r] >> 16) - win->base]++;
	}
	sift_f2_pin_unhold(pin);
	MemoryContextDelete(cx);
}

static void
count_window(Relation rel, SiftF2Store *store, const VmPlan *plan, CountWindow *win)
{
	uint64	   *tids = palloc(sizeof(uint64) * SIFT_GRANULE_ROWS);

	memset(win->counts, 0, sizeof(uint16) * win->nvblocks);
	for (int i = 0; i < plan->clean.n && plan->clean.v[i].lo < win->base + win->nvblocks; i++)
		if (plan->clean.v[i].hi >= win->base)
			count_part(rel, store, &plan->clean.v[i], win, tids);
	pfree(tids);
	win->counted = true;
}

typedef struct VmPartials
{
	VmPartial  *entries;
	uint32		n;
	uint32		cap;
	uint32		max;
} VmPartials;

typedef struct VmFlushCtx
{
	Relation	rel;
	SiftF2Store *store;
	const VmPlan *plan;
	VmPartials *partial;
	Relation   *indexes;
	int			nindexes;
	IndexBulkDeleteResult **stats;
	BufferAccessStrategy bstrategy;
	VmOrphanSweep *orphans;
	bool		skip_partial;
	bool		deferred;
} VmFlushCtx;

static bool sweep_orphans(VmFlushCtx *fc);
static void publish_partial(Relation rel, const VmPlan *plan, const VmPartials *partial);

static void
flush_partial(VmFlushCtx *fc, MemoryContext old)
{
	MemoryContext cur;

	if (fc->deferred || (fc->partial->n == 0 && (fc->orphans == NULL || fc->orphans->ngaps == 0)))
		return;
	cur = MemoryContextSwitchTo(old);
	if (fc->orphans != NULL)
		fc->deferred = !sweep_orphans(fc);
	if (!fc->deferred)
		publish_partial(fc->rel, fc->plan, fc->partial);
	MemoryContextSwitchTo(cur);
	fc->partial->n = 0;
}

static void
partial_add(VmPartials *p, VmFlushCtx *fc, MemoryContext old, BlockNumber vblock, TransactionId horizon, bool frozen, bool publish, bool *overflow)
{
	if (p->n == p->max)
	{
		if (fc == NULL)
		{
			if (overflow != NULL)
				*overflow = true;
			return;
		}
		flush_partial(fc, old);
	}
	if (fc != NULL && fc->deferred)
		return;
	if (p->n == p->cap)
	{
		p->cap = Min(Max(2 * p->cap, 64), p->max);
		p->entries = p->entries != NULL ? repalloc(p->entries, p->cap * sizeof(VmPartial)) : palloc(p->cap * sizeof(VmPartial));
	}
	p->entries[p->n++] = (VmPartial) {.vblock = vblock,.horizon = horizon,.frozen = frozen,.publish = publish};
}

static int32
swept_find(const VmPartial *entries, uint32 n, BlockNumber blk)
{
	uint32		lo = 0,
				hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (entries[mid].vblock < blk)
			lo = mid + 1;
		else if (entries[mid].vblock > blk)
			hi = mid;
		else
			return (int32) mid;
	}
	return -1;
}

static bool
vm_orphan_reaped(ItemPointer itemptr, const VmOrphanSweep *sw)
{
	BlockNumber blk = ItemPointerGetBlockNumber(itemptr);
	OffsetNumber off = ItemPointerGetOffsetNumber(itemptr);
	int32		idx = swept_find(sw->entries, sw->n, blk);

	if (idx < 0)
		return sift_vm_orphan_gap(sw, blk);
	if (off < 1 || off > SIFT_TBL_ROWS_PER_VBLOCK)
		return true;
	return (sw->live[(uint64) idx * SIFT_TBL_OFFMASK_WORDS + off / 64] & (UINT64CONST(1) << (off % 64))) == 0;
}

static void
mark_live_part(Relation rel, SiftF2Store *store, const Span *s, const VmPartial *entries, uint32 n, uint64 *live, uint64 *tids)
{
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(rel, store, s->part, s->part_id));
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift vm live");
	uint64		lo = entries[0].vblock,
				hi = entries[n - 1].vblock;

	for (uint32 g = 0; g < pin->part->hdr.ngranules; g++)
	{
		const SiftGranuleDesc *gd = &pin->gdir[g];
		MemoryContext old;

		sift_vacuum_delay_point();
		if ((gd->tid_max >> 16) < lo || (gd->tid_min >> 16) > hi)
			continue;
		old = MemoryContextSwitchTo(cx);
		sift_f2_pin_granule_tids(rel, pin, g, tids);
		MemoryContextSwitchTo(old);
		MemoryContextReset(cx);
		for (uint16 r = 0; r < gd->nrows; r++)
		{
			BlockNumber blk = (BlockNumber) (tids[r] >> 16);
			OffsetNumber off = (OffsetNumber) (tids[r] & 0xFFFF);
			int32		idx;

			if (blk < lo || blk > hi || off < 1 || off > SIFT_TBL_ROWS_PER_VBLOCK)
				continue;
			idx = swept_find(entries, n, blk);
			if (idx >= 0)
				live[(uint64) idx * SIFT_TBL_OFFMASK_WORDS + off / 64] |= UINT64CONST(1) << (off % 64);
		}
	}
	sift_f2_pin_unhold(pin);
	MemoryContextDelete(cx);
}

static void
publish_page(Relation rel, const VmPlan *plan, uint64 base, const uint64 *visible, const uint64 *unfrozen, TransactionId horizon)
{
	uint64		bits[SIFT_VM_WORDS_PER_PAGE];
	uint16		idx[SIFT_VM_WORDS_PER_PAGE];
	uint64		checked = 0, locked = 0;
	Buffer		vmbuf;
	int			n = 0;
	uint8		flags = VISIBILITYMAP_ALL_VISIBLE;

	for (int w = 0; w < (int) SIFT_VM_WORDS_PER_PAGE; w++)
	{
		uint64		frozen = visible[w] & ~unfrozen[w];
		uint32		stripe = sift_vm_stripe((BlockNumber) (base + w * SIFT_VM_BLOCKS_PER_WORD));
		uint64		bit = UINT64CONST(1) << stripe;

		if (visible[w] == 0)
			continue;
		if (!(checked & bit))
		{
			checked |= bit;
			if (vm_lock_range(rel, plan, stripe))
				locked |= bit;
		}
		if (!(locked & bit))
			continue;
		idx[n] = w;
		bits[n++] = visible[w] | (frozen << 1);
		flags |= frozen != 0 ? VISIBILITYMAP_ALL_FROZEN : 0;
	}
	if (n > 0)
	{
		vmbuf = InvalidBuffer;
		visibilitymap_pin(rel, (BlockNumber) base, &vmbuf);
		(void) sift_vm_apply_set(rel, vmbuf, flags, horizon, idx, bits, n);
		ReleaseBuffer(vmbuf);
	}
	for (uint32 i = 0; i < SIFT_VM_LOCK_SLOTS; i++)
		if (locked & (UINT64CONST(1) << i))
			UnlockPage(rel, SIFT_VM_LOCK_BASE + i, ExclusiveLock);
}

/* The page of the map that covers base set to what the plan allows; the vblocks of the page that hold rows */
static uint64
set_page(Relation rel, SiftF2Store *store, VmPlan *plan, VmSweep *sw, uint64 base, CountWindow *win, VmPartials *partial, VmFlushCtx *fc, MemoryContext old, bool *overflow)
{
	uint64		clean[SIFT_VM_WORDS_PER_PAGE] = {0},
				unfit[SIFT_VM_WORDS_PER_PAGE] = {0},
				unfrozen[SIFT_VM_WORDS_PER_PAGE] = {0},
				below[SIFT_VM_WORDS_PER_PAGE] = {0},
				vis[SIFT_VM_WORDS_PER_PAGE] = {0},
				frz[SIFT_VM_WORDS_PER_PAGE] = {0};
	TransactionId horizon = InvalidTransactionId;
	uint64		occupied = 0,
				clean_any = 0,
				need_any = 0;
	Buffer		vmbuf = InvalidBuffer;

	sweep_clean(&plan->clean, sw, clean, base, &horizon);
	sweep_disjoint(&plan->unfit, &sw->unfit_pos, unfit, base);
	sweep_disjoint(&plan->unfrozen, &sw->unfrozen_pos, unfrozen, base);
	sift_vm_words_mark(below, base, 0, Min(plan->floor, plan->limit) - 1);
	for (int w = 0; w < (int) SIFT_VM_WORDS_PER_PAGE; w++)
	{
		occupied += pg_popcount64(clean[w] | unfit[w]);
		clean[w] = clean[w] & below[w] & ~unfit[w];
		clean_any |= clean[w];
	}
	if (clean_any == 0)
		return occupied;
	(void) visibilitymap_get_status(rel, (BlockNumber) base, &vmbuf);
	if (BufferIsValid(vmbuf))
	{
		for (int w = 0; w < (int) SIFT_VM_WORDS_PER_PAGE; w++)
		{
			uint64		word = sift_vm_page_word(BufferGetPage(vmbuf), w);

			vis[w] = word & EVEN_BITS;
			frz[w] = (word >> 1) & EVEN_BITS;
		}
		ReleaseBuffer(vmbuf);
		vmbuf = InvalidBuffer;
	}
	for (int w = 0; w < (int) SIFT_VM_WORDS_PER_PAGE; w++)
		need_any |= (clean[w] & ~vis[w]) | ((clean[w] & ~unfrozen[w]) & ~frz[w]);
	if (need_any == 0)
		return occupied;
	need_any = 0;
	for (int w = 0; w < (int) SIFT_VM_WORDS_PER_PAGE; w++)
	{
		for (uint64 fresh = clean[w] & ~vis[w]; fresh != 0; fresh &= fresh - 1)
		{
			const uint64 bit = fresh & -fresh;
			const uint32 v = w * SIFT_VM_BLOCKS_PER_WORD + pg_rightmost_one_pos64(bit) / BITS_PER_HEAPBLOCK;

			if (!win->counted)
				count_window(rel, store, plan, win);
			const uint16 rows = win->counts[base - win->base + v];

			if (rows == SIFT_TBL_ROWS_PER_VBLOCK)
				continue;
			clean[w] &= ~bit;
			if (fc != NULL && fc->skip_partial)
				continue;
			if (rows > 0 || fc == NULL || fc->orphans != NULL)
				partial_add(partial, fc, old, (BlockNumber) (base + v), horizon, (unfrozen[w] & bit) == 0, rows > 0, overflow);
		}
		need_any |= (clean[w] & ~vis[w]) | ((clean[w] & ~unfrozen[w]) & ~frz[w]);
	}
	if (fc != NULL && need_any != 0)
		publish_page(rel, plan, base, clean, unfrozen, horizon);
	return occupied;
}

/* ---- orphan sweep and publish ---- */

static void
orphan_live(VmOrphanSweep *sw, Relation rel, SiftF2Store *store, const Spans *clean, const VmPartials *partial)
{
	sw->entries = partial->entries;
	sw->n = partial->n;
	if (partial->n == 0)
		return;
	uint64 *tids = palloc(sizeof(uint64) * SIFT_GRANULE_ROWS);

	/* check-memory: allow partial.n <= partial.max (bounded to budget / 4) */
	sw->live = palloc0((Size) partial->n * SIFT_TBL_OFFMASK_WORDS * sizeof(uint64));
	for (int i = 0; i < clean->n && clean->v[i].lo <= partial->entries[partial->n - 1].vblock; i++)
		if (clean->v[i].hi >= partial->entries[0].vblock)
			mark_live_part(rel, store, &clean->v[i], partial->entries, partial->n, sw->live, tids);
	pfree(tids);
}

typedef struct VmOrphanReap
{
	VmOrphanSweep *sw;
	SiftVacOrphanBatch batch;
} VmOrphanReap;

static bool
vm_orphan_batch_reaped(ItemPointer itemptr, void *state)
{
	VmOrphanReap *reap = state;

	return vm_orphan_reaped(itemptr, reap->sw) && sift_tbl_vacuum_orphan_batch_take(&reap->batch, itemptr);
}

static bool
sweep_orphans(VmFlushCtx *fc)
{
	VmOrphanSweep *sw = fc->orphans;
	VmOrphanReap reap = {.sw = sw};
	int			i = 0;

	if (fc->nindexes == 0)
		return true;
	const uint64 cap = sift_f2_step_budget();
	const uint64 limit = sift_tbl_vacuum_tid_limit(cap, fc->nindexes);
	if (limit == 0)
		return false;
	orphan_live(sw, fc->rel, fc->store, &fc->plan->clean, fc->partial);
	sift_tbl_vacuum_orphan_batch_init(&reap.batch, limit);
	for (; i < fc->nindexes && !sift_maint_step_spent(cap); i++)
	{
		IndexVacuumInfo ivinfo = {.index = fc->indexes[i],.heaprel = fc->rel,.estimated_count = true,.message_level = DEBUG2,.strategy = fc->bstrategy};

		fc->stats[i] = index_bulk_delete(&ivinfo, fc->stats[i], vm_orphan_batch_reaped, &reap);
	}
	sift_tbl_vacuum_orphan_batch_free(&reap.batch);
	if (sw->live != NULL)
		pfree(sw->live);
	sw->live = NULL;
	sw->ngaps = 0;
	sift_f2_pace_pay();
	return i == fc->nindexes && !reap.batch.deferred;
}

static void
publish_partial(Relation rel, const VmPlan *plan, const VmPartials *partial)
{
	for (uint32 i = 0; i < partial->n;)
	{
		uint64		visible[SIFT_VM_WORDS_PER_PAGE] = {0},
					unfrozen[SIFT_VM_WORDS_PER_PAGE] = {0};
		const uint64 base = (uint64) SIFT_VM_PAGE_OF(partial->entries[i].vblock) * SIFT_VM_BLOCKS_PER_PAGE;
		TransactionId horizon = InvalidTransactionId;
		bool		any = false;

		for (; i < partial->n && partial->entries[i].vblock < base + SIFT_VM_BLOCKS_PER_PAGE; i++)
		{
			const VmPartial *p = &partial->entries[i];

			if (!p->publish)
				continue;
			any = true;
			sift_vm_words_mark(visible, base, p->vblock, p->vblock);
			if (!p->frozen)
				sift_vm_words_mark(unfrozen, base, p->vblock, p->vblock);
			horizon = newest_xid(horizon, p->horizon);
		}
		if (any)
			publish_page(rel, plan, base, visible, unfrozen, horizon);
	}
}

struct SiftVmOrphanPrep
{
	MemoryContext cx;
	VmOrphanSweep sw;
	bool		complete;
};

SiftVmOrphanPrep *
sift_tbl_vm_orphan_prep(Relation rel, FullTransactionId oldest, uint32 *seen_orphans)
{
	SiftColMetaPageData meta;
	VmPlan		plan = {0};
	uint32		now_orphans;
	SiftF2Store *store;
	const Size	budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2);
	const Size	row_bytes = sizeof(VmPartial) + SIFT_TBL_OFFMASK_WORDS * sizeof(uint64);
	MemoryContext cx, plan_cx, old;
	CountWindow win;
	VmPartials	partial = {.max = Min(Max(budget / 4 / row_bytes, 1), MaxAllocSize / row_bytes)};
	bool		overflow = false;
	SiftVmOrphanPrep *prep;

	*seen_orphans = 0;
	if (!sift_tbl_vm_active(rel) || !vm_plan_start(rel, &plan, &meta))
		return NULL;
	now_orphans = sift_shm_tid_vm_orphan_read(&rel->rd_locator);
	if (now_orphans == 0 && (meta.state_flags & SIFT_META_FLAG_VM_ORPHANS) == 0)
		return NULL;
	*seen_orphans = now_orphans;
	store = sift_f2_store_open(rel);
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift vm orphan prep");
	plan_cx = sift_mem_allocset_create(cx, "sift vm orphan plan");
	old = MemoryContextSwitchTo(plan_cx);
	plan.budget = Min(budget - budget / 4, MaxAllocSize);
	win = window_make(budget, plan.limit);
	plan_relation(rel, store, oldest, oldest, &plan, true, false);
	if (!plan.incomplete)
	{
		VmSweep		sw = {0};

		plan_prepare(&plan);
		MemoryContextSwitchTo(cx);
		for (uint64 base = sweep_next_base(&plan, &sw, 0); base < plan.limit && !overflow; base = sweep_next_base(&plan, &sw, base + SIFT_VM_BLOCKS_PER_PAGE))
		{
			sift_vacuum_delay_point();
			if (base < win.base || base >= win.base + win.nvblocks)
				window_open(&win, (base / win.nvblocks) * win.nvblocks);
			(void) set_page(rel, store, &plan, &sw, base, &win, &partial, NULL, cx, &overflow);
		}
		if (sw.active != NULL)
			pfree(sw.active);
	}
	MemoryContextSwitchTo(cx);
	prep = palloc0(sizeof(*prep));
	prep->cx = cx;
	prep->complete = !overflow && all_vblocks_swept(rel, &plan);
	if (!plan.incomplete)
		sift_vm_orphan_gaps(&prep->sw, &plan.clean, &plan.unfit, Min(plan.floor, plan.limit));
	orphan_live(&prep->sw, rel, store, &plan.clean, &partial);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(plan_cx);
	return prep;
}

bool
sift_tbl_vm_orphan_prep_reaped(ItemPointer itemptr, const SiftVmOrphanPrep *prep)
{
	return prep != NULL && vm_orphan_reaped(itemptr, &prep->sw);
}

bool
sift_tbl_vm_orphan_prep_complete(const SiftVmOrphanPrep *prep)
{
	return prep != NULL && prep->complete;
}

void
sift_tbl_vm_orphan_prep_free(SiftVmOrphanPrep *prep)
{
	if (prep != NULL)
		MemoryContextDelete(prep->cx);
}

bool
sift_tbl_vm_vacuum_opts(Relation rel, FullTransactionId oldest, FullTransactionId freeze, Relation *indexes, int nindexes, IndexBulkDeleteResult **stats, BufferAccessStrategy bstrategy, bool already_swept, uint32 seen_orphans, bool skip_indexes)
{
	SiftColMetaPageData meta;
	SiftF2Store *store;
	MemoryContext cx, old;
	VmPlan		plan = {0};
	CountWindow win;
	BlockNumber all_visible, all_frozen;
	uint64		total = 0;
	const Size	budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2);
	uint32		now_orphans;
	uint64		recycle_gen_start;
	bool		orphan_flag;
	const bool	vm_on = sift_tbl_vm_active(rel);

	if (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP || RecoveryInProgress())
		return true;
	if (sift_maint_step_spent(sift_f2_step_budget()))
		return false;
	if (vm_on)
		(void) sift_ttl_rearm_rocompat(rel);
	recycle_gen_start = sift_tbl_vm_recycle_gen(rel);
	now_orphans = sift_shm_tid_vm_orphan_read(&rel->rd_locator);
	if (!vm_plan_start(rel, &plan, &meta))
	{
		if (now_orphans != 0 && !(meta.state_flags & SIFT_META_FLAG_VM_ORPHANS))
			sift_vm_store_counts(rel, false, 0, 0, 0, SIFT_META_FLAG_VM_ORPHANS, 0);
		return true;
	}
	orphan_flag = now_orphans != 0 || (meta.state_flags & SIFT_META_FLAG_VM_ORPHANS) != 0;
	store = sift_f2_store_open(rel);
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift vm plan");
	old = MemoryContextSwitchTo(cx);
	plan.budget = Min(budget - budget / 4, MaxAllocSize);
	win = window_make(budget, plan.limit);
	plan_relation(rel, store, oldest, freeze, &plan, false, skip_indexes && rel->rd_rel->relhasindex);
	MemoryContextSwitchTo(old);
	if (plan.incomplete)
	{
		if (vm_on)
		{
			ereport(WARNING, (errmsg("the visibility map of \"%s\" is left as it was: the parts take more memory than this VACUUM has", RelationGetRelationName(rel)),
							  errhint("Raise maintenance_work_mem.")));
			if ((now_orphans != 0 || sift_shm_tid_vm_orphan_read(&rel->rd_locator) != 0) && !(meta.state_flags & SIFT_META_FLAG_VM_ORPHANS))
				sift_vm_store_counts(rel, false, 0, 0, 0, SIFT_META_FLAG_VM_ORPHANS, 0);
		}
	}
	else
	{
		if (vm_on)
		{
			const Size	row_bytes = sizeof(VmPartial) + SIFT_TBL_OFFMASK_WORDS * sizeof(uint64);
			VmPartials	partial = {.max = Min(Max(budget / 4 / row_bytes, 1), MaxAllocSize / row_bytes)};
			bool		need_sweep = !skip_indexes && orphan_flag && !(already_swept && now_orphans == seen_orphans);
			VmOrphanSweep orphans = {0};
			VmFlushCtx	fc = {.rel = rel,.store = store,.plan = &plan,.partial = &partial,.indexes = indexes,.nindexes = nindexes,.stats = stats,.bstrategy = bstrategy,.orphans = need_sweep ? &orphans : NULL,.skip_partial = skip_indexes && rel->rd_rel->relhasindex};
			uint32		set_flags = 0, clear_flags = 0;
			VmSweep		sw = {0};

			plan_prepare(&plan);
			MemoryContextSwitchTo(cx);
			if (need_sweep)
				sift_vm_orphan_gaps(&orphans, &plan.clean, &plan.unfit, Min(plan.floor, plan.limit));
			if (!(meta.common.ro_compat_flags & SIFT_ROCOMPAT_TABLE_VM))
				sift_vm_store_counts(rel, false, 0, 0, 0, 0, 0);
			for (uint64 base = sweep_next_base(&plan, &sw, 0); base < plan.limit && !fc.deferred; base = sweep_next_base(&plan, &sw, base + SIFT_VM_BLOCKS_PER_PAGE))
			{
				sift_vacuum_delay_point();
				if (base < win.base || base >= win.base + win.nvblocks)
					window_open(&win, (base / win.nvblocks) * win.nvblocks);
				total += set_page(rel, store, &plan, &sw, base, &win, &partial, &fc, old, NULL);
			}
			flush_partial(&fc, old);
			MemoryContextSwitchTo(old);
			if (fc.deferred)
			{
				MemoryContextDelete(cx);
				return false;
			}
			visibilitymap_count(rel, &all_visible, &all_frozen);
			if (!skip_indexes && all_vblocks_swept(rel, &plan) && sift_shm_tid_vm_orphan_clear(&rel->rd_locator, now_orphans))
				clear_flags = SIFT_META_FLAG_VM_ORPHANS;
			else if (now_orphans != 0 || sift_shm_tid_vm_orphan_read(&rel->rd_locator) != 0)
				set_flags = SIFT_META_FLAG_VM_ORPHANS;
			sift_vm_store_counts(rel, true, all_visible, all_frozen, total, set_flags, clear_flags);
		}
		if (plan.floor > 0 && !skip_indexes && (nindexes == 0 || (vm_on && (!orphan_flag || already_swept))))
		{
			int nocc = plan.clean.n + plan.unfit.n;
			SiftVmClearRange *occ = MemoryContextAlloc(cx, Max(nocc, 1) * sizeof(SiftVmClearRange));
			for (int i = 0; i < plan.clean.n; i++) occ[i] = (SiftVmClearRange) {plan.clean.v[i].lo, plan.clean.v[i].hi};
			for (int i = 0; i < plan.unfit.n; i++) occ[plan.clean.n + i] = (SiftVmClearRange) {plan.unfit.v[i].lo, plan.unfit.v[i].hi};
			sift_tbl_vm_recycle_sweep(rel, Min(plan.floor, plan.limit), recycle_gen_start, occ, nocc);
		}
	}
	MemoryContextDelete(cx);
	return true;
}

/*
 * core/f2/fsm/slab_reclaim.c - plan-once empty-slab recycling, safe unused-suffix trimming,
 * and bounded online sparse list-page repacking across root and chained directory pages.
 */
#include "core/host.h"

#include "miscadmin.h"

#include "core/damage.h"
#include "core/f2/fsm/int.h"
#include "core/limits.h"
#include "core/page_io.h"

#define SIFT_FSM_RECYCLE_PLAN_MAX	64
#define SIFT_FSM_SUFFIX_PLAN_MAX	32

typedef struct SparseScanCursor
{
	RelFileLocator locator;
	XLogRecPtr	root_lsn;
	BlockNumber floor;
	int			cls;
	uint32		skip;
	BlockNumber prev_blk;
	BlockNumber next_blk;
	bool		any_moved;
	bool		parked;
} SparseScanCursor;

static SparseScanCursor sparse_cursors[16];
static uint32 sparse_cursor_clock;

SiftFsmRecycleCounters sift_fsm_recycle_counters;

typedef struct EmptyVictim
{
	BlockNumber start;
	uint32		nblocks;
	BlockNumber owner_blk;
	BlockNumber prev_blk;
	bool		lone_host;
	uint32		nslabs_after;
} EmptyVictim;

typedef struct SuffixVictim
{
	BlockNumber start;
	uint32		old_nblocks;
	uint32		keep;
	BlockNumber owner_blk;
	uint32		nslabs;
} SuffixVictim;

static SiftFsmSlabTable *
dir_table(const SiftFsmSlabDir *d, int p)
{
	return p == 0 ? SLABS(d->page[0]) : &SIFT_FSM_CHAINP(d->page[p])->slabs;
}

static bool
is_chain_host(const SiftFsmSlabDir *d, int k)
{
	return d->on[k] > 0 && d->slab[k] == &dir_table(d, d->on[k])->slab[0];
}

static bool
is_root_kept(const SiftFsmSlabDir *d, int k)
{
	return d->on[k] == 0 && (uint32) (d->slab[k] - SLABS(d->page[0])->slab) < SIFT_FSM_KEEP_SLABS;
}

bool
sift_fsm_may_recycle_empty(FsmCtx *c)
{
	Buffer		rootbuf = sift_fsm_share_root(c->rel);
	Page		root = BufferGetPage(rootbuf);
	const SiftFsmSlabTable *t = SLABS(root);
	uint32		meta_free = FSMM(root)->meta_free_count;
	bool		may;

	may = (t->chain != 0 || t->nslabs > SIFT_FSM_KEEP_SLABS) &&
		meta_free > sift_fsm_meta_reserve(t->nslabs);
	if (!may && (t->chain != 0 || t->nslabs > 1))
		may = meta_free >= sift_fsm_meta_reserve(t->nslabs) + SIFT_TAIL_SHRINK_MIN_BLOCKS;
	UnlockReleaseBuffer(rootbuf);
	return may;
}

static bool
plan_add_empty(const SiftFsmSlabDir *d, int k, bool truncating, bool *taken, uint32 *page_nslabs,
			   uint32 *sim_nslabs, uint32 *sim_meta_free, BlockNumber *sim_hw,
			   EmptyVictim *plan, uint32 *nplan)
{
	const SiftFsmSlab *s = d->slab[k];
	int			p = d->on[k];
	bool		host = is_chain_host(d, k);
	bool		lone = host && page_nslabs[p] == 1 && sift_fsm_slab_used(s) == 1;
	uint32		loss;
	uint32		need;
	uint32		reserve;
	bool		at_end;

	if (taken[k] || *sim_nslabs <= (truncating && p > 0 ? 1U : (uint32) SIFT_FSM_KEEP_SLABS))
		return false;
	if (!truncating && is_root_kept(d, k))
		return false;
	if (!sift_fsm_slab_all_free(s) && !lone)
		return false;
	loss = lone ? s->nblocks - 1 : s->nblocks;
	at_end = s->start + s->nblocks == *sim_hw;
	need = at_end ? 0 : (uint32) pg_popcount32(s->nblocks);
	reserve = truncating ? (p > 0 && at_end ? 0 : SIFT_FSM_REHOME_SLACK) : sift_fsm_meta_reserve(*sim_nslabs - 1);
	if (*sim_meta_free < loss + need + reserve)
		return false;
	plan[*nplan] = (EmptyVictim) {
		.start = s->start,
		.nblocks = s->nblocks,
		.owner_blk = d->blk[p],
		.prev_blk = p > 0 ? d->blk[p - 1] : InvalidBlockNumber,
		.lone_host = lone,
		.nslabs_after = *sim_nslabs - 1
	};
	(*nplan)++;
	taken[k] = true;
	*sim_meta_free -= loss;
	(*sim_nslabs)--;
	page_nslabs[p]--;
	if (at_end)
		*sim_hw = s->start;
	return true;
}

static uint32
plan_empty_dir(const SiftFsmSlabDir *d, BlockNumber hw, bool truncating, EmptyVictim *plan, uint32 cap)
{
	uint32		nplan = 0;
	uint32		sim_nslabs = d->n;
	uint32		sim_meta_free = FSMM(d->page[0])->meta_free_count;
	BlockNumber sim_hw = hw;
	bool	   *taken = palloc0(Max(d->n, 1) * sizeof(bool));
	uint32	   *page_nslabs = palloc(Max(d->npages, 1) * sizeof(uint32));

	for (int p = 0; p < d->npages; p++)
		page_nslabs[p] = dir_table(d, p)->nslabs;
	for (int k = (int) d->n - 1; k >= 1 && nplan < cap; k--)
		if (d->slab[k]->start + d->slab[k]->nblocks == sim_hw)
			(void) plan_add_empty(d, k, truncating, taken, page_nslabs,
								  &sim_nslabs, &sim_meta_free, &sim_hw, plan, &nplan);
	if (!truncating)
	{
		for (int k = (int) d->n - 1; k >= 0 && nplan < cap; k--)
			if (d->on[k] > 0 && !is_chain_host(d, k))
				(void) plan_add_empty(d, k, false, taken, page_nslabs,
									  &sim_nslabs, &sim_meta_free, &sim_hw, plan, &nplan);
		for (int k = (int) d->n - 1; k >= 0 && nplan < cap; k--)
			if (d->on[k] > 0 && is_chain_host(d, k))
				(void) plan_add_empty(d, k, false, taken, page_nslabs,
									  &sim_nslabs, &sim_meta_free, &sim_hw, plan, &nplan);
		for (int k = (int) d->n - 1; k >= 0 && nplan < cap; k--)
			if (d->on[k] == 0)
				(void) plan_add_empty(d, k, false, taken, page_nslabs,
									  &sim_nslabs, &sim_meta_free, &sim_hw, plan, &nplan);
	}
	pfree(page_nslabs);
	pfree(taken);
	return nplan;
}

static pg_noinline void
with_root_share(Relation rel, void (*fn) (Relation, Page, void *), void *arg, uint32 holdoff)
{
	Buffer		rootbuf = sift_fsm_share_root(rel);

	PG_TRY();
	{
		fn(rel, BufferGetPage(rootbuf), arg);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, rootbuf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(rootbuf);
}

static SiftFsmSlabTable *
lock_owner_table(FsmCtx *c, SiftXlog *x, BlockNumber owner_blk, Page *root_out, Buffer volatile *extra_buf)
{
	Page		root;

	*x = sift_xlog_start(c->rel);
	(void) sift_xlog_register(x, c->buf0, 0);
	root = sift_xlog_register(x, sift_fsm_lock_root(c->rel), 0);
	*root_out = root;
	if (owner_blk == SIFT_FSM_BLKNO)
		return SLABS(root);
	*extra_buf = sift_fsm_chain_read_buf(c->rel, owner_blk, BUFFER_LOCK_EXCLUSIVE);
	return &SIFT_FSM_CHAINP(BufferGetPage(*extra_buf))->slabs;
}

typedef struct EmptyPlanArg
{
	BlockNumber hw;
	bool		truncating;
	EmptyVictim *plan;
	uint32		cap;
	uint32		nplan;
} EmptyPlanArg;

static void
plan_empty_cb(Relation rel, Page root, void *arg)
{
	EmptyPlanArg *a = arg;
	const SiftFsmSlabTable *rt = SLABS(root);

	if (rt->chain != 0 || rt->nslabs > SIFT_FSM_KEEP_SLABS)
	{
		SiftFsmSlabDir d = sift_fsm_dir_read(rel, root, NULL);

		sift_fsm_recycle_counters.dir_scans++;
		a->nplan = plan_empty_dir(&d, a->hw, a->truncating, a->plan, a->cap);
		sift_fsm_dir_free(&d);
	}
}

/* Plan up to cap empty-slab victims in one directory scan (tail first, then chain, then root). */
static uint32
plan_empty_batch(FsmCtx *c, EmptyVictim *plan, uint32 cap, bool truncating, uint32 holdoff)
{
	EmptyPlanArg a = {.hw = sift_fsm_high_water(c), .truncating = truncating, .plan = plan, .cap = cap};

	with_root_share(c->rel, plan_empty_cb, &a, holdoff);
	return a.nplan;
}

typedef uint32 (*OwnerXlogFn) (FsmCtx *c, SiftXlog *x, Page root, SiftFsmSlabTable *t, Buffer volatile *extra_buf, const void *arg);

static pg_noinline uint32
exec_owner_xlog_try(FsmCtx *c, SiftXlog *x, BlockNumber owner_blk, OwnerXlogFn fn, const void *arg, uint32 holdoff)
{
	uint32		got = 0;
	Buffer volatile extra_buf = InvalidBuffer;

	PG_TRY();
	{
		Page		root;
		SiftFsmSlabTable *t = lock_owner_table(c, x, owner_blk, &root, &extra_buf);

		got = fn(c, x, root, t, &extra_buf, arg);
		if (BufferIsValid(extra_buf))
		{
			UnlockReleaseBuffer(extra_buf);
			extra_buf = InvalidBuffer;
		}
	}
	PG_CATCH();
	{
		if (BufferIsValid(extra_buf))
			sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, extra_buf);
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return got;
}

typedef struct EmptyExecArg
{
	const EmptyVictim *v;
	bool		truncating;
} EmptyExecArg;

static SiftFsmSlabTable *
lock_prev_chain(FsmCtx *c, SiftXlog *x, Page root,
				BlockNumber prev_blk, BlockNumber owner_blk, Page *prev_page_out)
{
	SiftFsmSlabTable *pt;
	Page		prev_page = root;

	if (prev_blk == SIFT_FSM_BLKNO)
		pt = SLABS(root);
	else
	{
		Buffer		prev_buf = sift_fsm_chain_read_buf(c->rel, prev_blk, BUFFER_LOCK_EXCLUSIVE);

		prev_page = sift_xlog_register(x, prev_buf, 0);
		pt = &SIFT_FSM_CHAINP(prev_page)->slabs;
	}
	if (pt->chain != owner_blk)
	{
		sift_fsm_xlog_abort_own(c, x);
		return NULL;
	}
	*prev_page_out = prev_page;
	return pt;
}

/* Execute one planned empty-slab drop with direct page access and full ownership revalidation. */
static uint32
exec_empty_victim_fn(FsmCtx *c, SiftXlog *x, Page root, SiftFsmSlabTable *t, Buffer volatile *extra_buf, const void *arg)
{
	const EmptyExecArg *ea = arg;
	const EmptyVictim *v = ea->v;
	Page		owner_page = NULL;
	BlockNumber hw = sift_fsm_high_water(c);
	int			at = sift_fsm_table_find(t, v->start);
	bool		lone, at_end;
	uint32		loss, need, reserve;

	if (at < 0 || t->slab[at].nblocks != v->nblocks)
	{
		sift_fsm_xlog_abort_own(c, x);
		return PG_UINT32_MAX;
	}
	lone = v->owner_blk != SIFT_FSM_BLKNO && t->nslabs == 1 && sift_fsm_slab_used(&t->slab[at]) == 1;
	loss = lone ? v->nblocks - 1 : v->nblocks;
	at_end = v->start + v->nblocks == hw;
	need = at_end ? 0 : (uint32) pg_popcount32(v->nblocks);
	reserve = ea->truncating ? (v->owner_blk != SIFT_FSM_BLKNO && at_end ? 0 : SIFT_FSM_REHOME_SLACK) : sift_fsm_meta_reserve(v->nslabs_after);
	if (lone != v->lone_host || (!sift_fsm_slab_all_free(&t->slab[at]) && !lone) ||
		FSMM(root)->meta_free_count < loss + need + reserve)
	{
		sift_fsm_xlog_abort_own(c, x);
		return PG_UINT32_MAX;
	}
	if (lone)
	{
		BlockNumber next = t->chain;
		Page		prev_page;
		SiftFsmSlabTable *pt = lock_prev_chain(c, x, root, v->prev_blk, v->owner_blk, &prev_page);

		if (pt == NULL)
			return PG_UINT32_MAX;
		pt->chain = next;
		if (prev_page != root)
			sift_fsm_slab_page_seal(prev_page);
		if (SLABS(root)->chain == 0)
			sift_fsm_set_chain_flag(c, x, false);
		UnlockReleaseBuffer(*extra_buf);
		*extra_buf = InvalidBuffer;
	}
	else
	{
		if (v->owner_blk != SIFT_FSM_BLKNO)
		{
			owner_page = sift_xlog_register(x, *extra_buf, 0);
			*extra_buf = InvalidBuffer;
			t = &SIFT_FSM_CHAINP(owner_page)->slabs;
		}
		memmove(&t->slab[at], &t->slab[at + 1], (t->nslabs - at - 1) * sizeof(SiftFsmSlab));
		memset(&t->slab[--t->nslabs], 0, sizeof(SiftFsmSlab));
		if (owner_page != NULL)
			sift_fsm_slab_page_seal(owner_page);
	}
	FSMM(root)->meta_free_count -= loss;
	if (v->owner_blk != SIFT_FSM_BLKNO)
		++*sift_fsm_chain_stamp(root);
	sift_fsm_root_seal(root);
	if (at_end)
		sift_fsm_set_high_water(c, x, v->start);
	sift_fsm_xlog_done(c, x);
	SIFT_POINT("sift-fsm-recycle-after-unlink");
	if (!at_end)
		sift_fsm_push_free_run(c, v->start, v->nblocks);
	sift_fsm_recycle_counters.slabs_recycled++;
	sift_fsm_recycle_counters.pages_recycled += v->nblocks;
	return v->nblocks;
}

typedef struct HostMovePlan
{
	BlockNumber owner_blk;
	BlockNumber prev_blk;
	BlockNumber target_start;
} HostMovePlan;

static void
plan_host_move_cb(Relation rel, Page root, void *arg)
{
	HostMovePlan *p = arg;
	const SiftFsmSlabTable *rt = SLABS(root);

	if (rt->chain == 0)
		return;
	SiftFsmSlabDir d = sift_fsm_dir_read(rel, root, NULL);

	for (uint32 page = 1; page < d.npages; page++)
	{
		const SiftFsmSlabTable *t = dir_table(&d, (int) page);

		if (t->nslabs <= 1 || sift_fsm_slab_used(&t->slab[0]) != 1)
			continue;
		for (uint32 j = 1; j < t->nslabs; j++)
		{
			if (t->slab[j].start < t->slab[0].start &&
				sift_fsm_slab_used(&t->slab[j]) < t->slab[j].nblocks)
			{
				p->owner_blk = d.blk[page];
				p->prev_blk = d.blk[page - 1];
				p->target_start = t->slab[j].start;
				break;
			}
		}
		if (p->owner_blk != InvalidBlockNumber)
			break;
	}
	sift_fsm_dir_free(&d);
}

static BlockNumber
slab_first_free(const SiftFsmSlab *s)
{
	for (uint32 w = 0; w * 64 < s->nblocks; w++)
	{
		uint64		bits = s->free[w];

		if (bits != 0)
		{
			uint32		bit = w * 64 + (uint32) pg_rightmost_one_pos64(bits);

			if (bit < s->nblocks)
				return s->start + bit;
		}
	}
	return InvalidBlockNumber;
}

static uint32
exec_host_move_fn(FsmCtx *c, SiftXlog *x, Page root, SiftFsmSlabTable *t, Buffer volatile *extra_buf, const void *arg)
{
	const HostMovePlan *p = arg;
	int			at = sift_fsm_table_find(t, p->target_start);
	BlockNumber new_blk;
	Page		prev_page = root;
	SiftFsmSlabTable *pt;
	Page		new_page;
	SiftFsmSlabTable *nt;
	SiftFsmSlab old_host,
				new_host;
	uint32		old_off,
				new_off;

	if (t->nslabs <= 1 || sift_fsm_slab_used(&t->slab[0]) != 1 || at <= 0 ||
		t->slab[at].start >= t->slab[0].start ||
		(new_blk = slab_first_free(&t->slab[at])) == InvalidBlockNumber)
	{
		sift_fsm_xlog_abort_own(c, x);
		return 0;
	}
	pt = lock_prev_chain(c, x, root, p->prev_blk, p->owner_blk, &prev_page);
	if (pt == NULL)
		return 0;
	old_host = t->slab[0];
	new_host = t->slab[at];
	old_off = p->owner_blk - old_host.start;
	new_off = new_blk - new_host.start;
	old_host.free[old_off / 64] |= UINT64CONST(1) << (old_off % 64);
	new_host.free[new_off / 64] &= ~(UINT64CONST(1) << (new_off % 64));

	new_page = sift_xlog_register(x, sift_blk_new(c->rel, new_blk), GENERIC_XLOG_FULL_IMAGE);
	sift_page_init_part(new_page, SIFT_PT_FSM_SLABS, 0, 0);
	SIFT_FSM_CHAINP(new_page)->magic = SIFT_FSM_CHAIN_MAGIC;
	nt = &SIFT_FSM_CHAINP(new_page)->slabs;
	nt->chain = t->chain;
	nt->nslabs = 1;
	nt->slab[0] = new_host;
	for (uint32 k = 1; k < t->nslabs; k++)
	{
		SiftFsmSlab s = (int) k == at ? old_host : t->slab[k];

		*sift_fsm_slab_insert(nt, s.start, s.nblocks) = s;
	}
	sift_fsm_slab_page_seal(new_page);
	pt->chain = new_blk;
	if (prev_page != root)
		sift_fsm_slab_page_seal(prev_page);
	++*sift_fsm_chain_stamp(root);
	sift_fsm_root_seal(root);
	sift_fsm_xlog_done(c, x);
	return 1;
}

/* Move a chain page whose host slab holds only itself into a lower slab on the same page so its empty host slab can be recycled. */
static bool
relocate_empty_chain_host(FsmCtx *c)
{
	HostMovePlan plan = {.owner_blk = InvalidBlockNumber};
	SiftXlog	x = {0};

	with_root_share(c->rel, plan_host_move_cb, &plan, InterruptHoldoffCount);
	if (plan.owner_blk == InvalidBlockNumber)
		return false;
	return exec_owner_xlog_try(c, &x, plan.owner_blk, exec_host_move_fn, &plan, InterruptHoldoffCount) > 0;
}

uint32
sift_fsm_recycle_slabs_batch(FsmCtx *c, uint32 limit, bool truncating)
{
	uint32		returned = 0;
	uint32		left = limit;

	while (left > 0)
	{
		EmptyVictim plan[SIFT_FSM_RECYCLE_PLAN_MAX];
		uint32		cap = Min(left, (uint32) lengthof(plan));
		uint32		nplan = plan_empty_batch(c, plan, cap, truncating, InterruptHoldoffCount);
		uint32		batch_got = 0;

		if (nplan == 0)
		{
			if (truncating && relocate_empty_chain_host(c))
				continue;
			break;
		}
		for (uint32 i = 0; i < nplan; i++)
		{
			SiftXlog	x = {0};
			EmptyExecArg ea = {&plan[i], truncating};
			uint32		got;

			CHECK_FOR_INTERRUPTS();
			got = exec_owner_xlog_try(c, &x, plan[i].owner_blk, exec_empty_victim_fn, &ea, InterruptHoldoffCount);
			if (got == PG_UINT32_MAX)
				return returned + batch_got;
			batch_got += got;
			if (plan[i].lone_host)
			{
				for (uint32 j = i + 1; j < nplan; j++)
					if (plan[j].prev_blk == plan[i].owner_blk)
						plan[j].prev_blk = plan[i].prev_blk;
			}
		}
		returned += batch_got;
		if (nplan < cap)
		{
			if (truncating && relocate_empty_chain_host(c))
				continue;
			break;
		}
		left -= nplan;
	}
	return returned;
}

typedef struct SuffixPlanArg
{
	BlockNumber hw;
	SuffixVictim *plan;
	uint32		cap;
	uint32		nplan;
} SuffixPlanArg;

static void
plan_suffix_cb(Relation rel, Page root, void *arg)
{
	SuffixPlanArg *a = arg;
	const SiftFsmSlabTable *rt = SLABS(root);
	uint32		sim_meta_free = FSMM(root)->meta_free_count;

	if ((rt->chain == 0 && rt->nslabs <= 1) ||
		sim_meta_free < sift_fsm_meta_reserve(rt->nslabs) + SIFT_TAIL_SHRINK_MIN_BLOCKS)
		return;
	{
		SiftFsmSlabDir d = sift_fsm_dir_read(rel, root, NULL);
		BlockNumber sim_hw = a->hw;
		uint32		reserve = sift_fsm_meta_reserve(d.n) + SIFT_FSM_META_RESERVE;

		sift_fsm_recycle_counters.dir_scans++;
		for (int k = (int) d.n - 1; k >= 1 && a->nplan < a->cap; k--)
		{
			const SiftFsmSlab *s = d.slab[k];
			uint32		used = sift_fsm_slab_used(s);
			uint32		prefix, elsewhere, need_here, keep, trim, list_need;
			bool		at_end;

			if (d.on[k] == 0 && s == &SLABS(root)->slab[0])
				continue;
			if (used == 0)
				continue;
			prefix = sift_fsm_slab_used_prefix(s);
			elsewhere = sim_meta_free - (s->nblocks - used);
			need_here = reserve > elsewhere ? reserve - elsewhere : 0;
			keep = Max(Max(prefix, used + need_here), (uint32) SIFT_FSM_SLAB_FIRST);
			at_end = s->start + s->nblocks == sim_hw;
			if (!at_end && (s->nblocks < 64 || prefix * 4 > s->nblocks))
				continue;
			if (s->nblocks <= keep || (!at_end && s->nblocks < keep + SIFT_TAIL_SHRINK_MIN_BLOCKS))
				continue;
			trim = s->nblocks - keep;
			list_need = at_end ? 0 : (uint32) pg_popcount32(trim);
			if (sim_meta_free < trim + list_need + reserve)
				continue;
			if (a->nplan >= a->cap)
				break;
			a->plan[a->nplan++] = (SuffixVictim) {
				.start = s->start,
				.old_nblocks = s->nblocks,
				.keep = keep,
				.owner_blk = d.blk[d.on[k]],
				.nslabs = d.n
			};
			sim_meta_free -= trim + list_need;
			if (at_end)
				sim_hw = s->start + keep;
		}
		sift_fsm_dir_free(&d);
	}
}

/* Plan safe unused-suffix trims across both root and chained directory pages in one directory scan. */
static uint32
plan_suffix_batch(FsmCtx *c, SuffixVictim *plan, uint32 cap, uint32 holdoff)
{
	SuffixPlanArg a = {.hw = sift_fsm_high_water(c), .plan = plan, .cap = cap};

	with_root_share(c->rel, plan_suffix_cb, &a, holdoff);
	return a.nplan;
}

static uint32
exec_suffix_victim_fn(FsmCtx *c, SiftXlog *x, Page root, SiftFsmSlabTable *t, Buffer volatile *extra_buf, const void *arg)
{
	const SuffixVictim *v = arg;
	Page		owner_page = NULL;
	BlockNumber hw = sift_fsm_high_water(c);
	int			at = sift_fsm_table_find(t, v->start);
	uint32		trim = v->old_nblocks - v->keep;
	uint32		reserve = sift_fsm_meta_reserve(v->nslabs) + SIFT_FSM_META_RESERVE;
	bool		at_end = v->start + v->old_nblocks == hw;
	uint32		list_need = at_end ? 0 : (uint32) pg_popcount32(trim);
	SiftFsmSlab *s;

	if (at < 0 || t->slab[at].nblocks != v->old_nblocks ||
		sift_fsm_slab_used_prefix(&t->slab[at]) > v->keep ||
		FSMM(root)->meta_free_count < trim + list_need + reserve)
	{
		sift_fsm_xlog_abort_own(c, x);
		return 0;
	}
	if (v->owner_blk != SIFT_FSM_BLKNO)
	{
		owner_page = sift_xlog_register(x, *extra_buf, 0);
		*extra_buf = InvalidBuffer;
		t = &SIFT_FSM_CHAINP(owner_page)->slabs;
	}
	s = &t->slab[at];
	s->nblocks = v->keep;
	for (uint32 b = v->keep; b < v->old_nblocks; b++)
		s->free[b / 64] &= ~(UINT64CONST(1) << (b % 64));
	FSMM(root)->meta_free_count -= trim;
	if (owner_page != NULL)
	{
		++*sift_fsm_chain_stamp(root);
		sift_fsm_slab_page_seal(owner_page);
	}
	sift_fsm_root_seal(root);
	if (at_end)
		sift_fsm_set_high_water(c, x, v->start + v->keep);
	sift_fsm_xlog_done(c, x);
	if (!at_end)
		sift_fsm_push_free_run(c, v->start + v->keep, trim);
	sift_fsm_recycle_counters.suffix_blocks_recycled += trim;
	sift_fsm_recycle_counters.pages_recycled += trim;
	return trim;
}

uint32
sift_fsm_trim_slab_suffixes(FsmCtx *c, uint32 limit)
{
	SuffixVictim plan[SIFT_FSM_SUFFIX_PLAN_MAX];
	uint32		cap = Min(limit, (uint32) lengthof(plan));
	uint32		nplan = plan_suffix_batch(c, plan, cap, InterruptHoldoffCount);
	uint32		returned = 0;

	for (uint32 i = 0; i < nplan; i++)
	{
		SiftXlog	x = {0};

		CHECK_FOR_INTERRUPTS();
		returned += exec_owner_xlog_try(c, &x, plan[i].owner_blk, exec_suffix_victim_fn, &plan[i], InterruptHoldoffCount);
	}
	return returned;
}

static void
sparse_floor_cb(Relation rel, Page root, void *arg)
{
	BlockNumber *floor = arg;
	const SiftFsmSlabTable *rt = SLABS(root);

	if ((rt->chain == 0 && rt->nslabs <= SIFT_FSM_KEEP_SLABS) ||
		FSMM(root)->meta_free_count <= sift_fsm_meta_reserve(rt->nslabs))
		return;
	{
		SiftFsmSlabDir d = sift_fsm_dir_read(rel, root, NULL);
		uint32		room_below = 0;
		uint32		reserve = sift_fsm_meta_reserve(d.n);

		sift_fsm_recycle_counters.dir_scans++;
		for (uint32 k = 0; k < d.n; k++)
		{
			const SiftFsmSlab *s = d.slab[k];
			uint32		used = sift_fsm_slab_used(s);
			uint32		host = is_chain_host(&d, (int) k) ? 1 : 0;

			if (!is_root_kept(&d, (int) k) && used > host &&
				s->nblocks >= used + SIFT_TAIL_SHRINK_MIN_BLOCKS &&
				room_below > reserve)
			{
				*floor = s->start;
				break;
			}
			room_below += s->nblocks - used;
		}
		sift_fsm_dir_free(&d);
	}
}

/* Lowest start of a sparse recyclable slab (root or chain) with free room below it, or InvalidBlockNumber. */
static BlockNumber
sparse_repack_floor(FsmCtx *c, uint32 holdoff)
{
	BlockNumber floor = InvalidBlockNumber;

	with_root_share(c->rel, sparse_floor_cb, &floor, holdoff);
	return floor;
}

static BlockNumber
list_head_of(Relation rel, int cls)
{
	Buffer		rootbuf = sift_fsm_share_root(rel);
	Page		root = BufferGetPage(rootbuf);
	BlockNumber head;

	if (cls == SIFT_FSM_CLASS_STRUCT_Q)
		head = sift_fsm_root_has_struct(root) ? FSMSTRUCT(root)->head : InvalidBlockNumber;
	else if (cls == SIFT_FSM_CLASS_QUEUE)
		head = FSMM(root)->quarantine_head == FSMM(root)->quarantine_tail ?
			FSMM(root)->quarantine_head : InvalidBlockNumber;
	else
		head = FSMM(root)->class_head[cls];
	UnlockReleaseBuffer(rootbuf);
	return head;
}

static BlockNumber
list_next_of(Relation rel, int cls, BlockNumber blk)
{
	Buffer		buf = sift_fsm_share_list_page(rel, blk, cls);
	BlockNumber next = FSMP(BufferGetPage(buf))->next_blk;

	UnlockReleaseBuffer(buf);
	return next;
}

static SparseScanCursor *
sparse_cursor_get(const RelFileLocator *loc)
{
	SparseScanCursor *slot;

	for (uint32 i = 0; i < lengthof(sparse_cursors); i++)
		if (RelFileLocatorEquals(sparse_cursors[i].locator, *loc))
			return &sparse_cursors[i];
	slot = &sparse_cursors[sparse_cursor_clock++ % lengthof(sparse_cursors)];
	memset(slot, 0, sizeof(*slot));
	slot->locator = *loc;
	slot->floor = InvalidBlockNumber;
	slot->prev_blk = InvalidBlockNumber;
	slot->next_blk = InvalidBlockNumber;
	return slot;
}

static XLogRecPtr
root_lsn_of(Relation rel)
{
	Buffer		rootbuf = sift_fsm_share_root(rel);
	XLogRecPtr	lsn = PageGetLSN(BufferGetPage(rootbuf));

	UnlockReleaseBuffer(rootbuf);
	return lsn;
}

static void
sparse_cursor_reset(SparseScanCursor *cur, BlockNumber floor, bool parked)
{
	cur->floor = floor;
	cur->cls = 0;
	cur->skip = 0;
	cur->prev_blk = InvalidBlockNumber;
	cur->next_blk = InvalidBlockNumber;
	cur->any_moved = false;
	cur->parked = parked;
}

/* Bounded online sparse repacking of allocator list pages with cross-invocation continuation and idle parking. */
uint32
sift_fsm_rehome_sparse_lists(FsmCtx *c, uint32 max_pages)
{
	SparseScanCursor *cur;
	XLogRecPtr	lsn;
	BlockNumber from;
	uint32		scan_max;
	uint32		moved = 0, visited = 0;

	if (max_pages == 0)
		return 0;
	lsn = root_lsn_of(c->rel);
	cur = sparse_cursor_get(&c->rel->rd_locator);
	if (cur->parked && lsn != InvalidXLogRecPtr && cur->root_lsn == lsn)
		return 0;
	from = sparse_repack_floor(c, InterruptHoldoffCount);
	if (!BlockNumberIsValid(from))
	{
		sparse_cursor_reset(cur, InvalidBlockNumber, true);
		cur->root_lsn = lsn;
		return 0;
	}
	if (cur->parked || cur->floor != from)
		sparse_cursor_reset(cur, from, false);
	scan_max = (uint32) sift_limit(fsm_sparse_scan, SIFT_FSM_SPARSE_SCAN_MAX);
	while (cur->cls <= SIFT_FSM_CLASS_STRUCT_Q && moved < max_pages && visited < scan_max)
	{
		BlockNumber prev = InvalidBlockNumber;
		BlockNumber blk;

		if (cur->next_blk != InvalidBlockNumber && lsn != InvalidXLogRecPtr && cur->root_lsn == lsn)
		{
			prev = cur->prev_blk;
			blk = cur->next_blk;
		}
		else
		{
			blk = list_head_of(c->rel, cur->cls);
			for (uint32 s = 0; s < cur->skip && blk != InvalidBlockNumber; s++)
			{
				prev = blk;
				blk = list_next_of(c->rel, cur->cls, blk);
			}
		}
		while (blk != InvalidBlockNumber && moved < max_pages && visited < scan_max)
		{
			BlockNumber next = list_next_of(c->rel, cur->cls, blk);
			BlockNumber at = blk >= from ? sift_fsm_rehome_list_page(c, cur->cls, prev, blk) : blk;

			visited++;
			cur->skip++;
			if (at != blk)
			{
				moved++;
				cur->any_moved = true;
			}
			prev = at;
			blk = next;
		}
		if (blk == InvalidBlockNumber)
		{
			cur->cls++;
			cur->skip = 0;
			cur->prev_blk = InvalidBlockNumber;
			cur->next_blk = InvalidBlockNumber;
		}
		else
		{
			cur->prev_blk = prev;
			cur->next_blk = blk;
		}
	}
	cur->root_lsn = root_lsn_of(c->rel);
	if (cur->cls > SIFT_FSM_CLASS_STRUCT_Q)
		sparse_cursor_reset(cur, from, !cur->any_moved);
	sift_fsm_recycle_counters.sparse_pages_rehomed += moved;
	return moved;
}

/* Recycle empty slabs and trim free slab suffixes in one pass. */
uint32
sift_fsm_recycle_and_trim_slabs(FsmCtx *c, uint32 limit)
{
	uint32		got;

	if (c->keep_empty || sift_fsm_meta_move_active(c->rel))
		return 0;
	sift_fsm_ctx_exclusive(c);
	got = sift_fsm_recycle_empty_slabs(c, limit);
	got += sift_fsm_trim_slab_suffixes(c, limit);
	return got;
}

/* Priority-ordered online slab reclamation: empty slabs + safe unused suffixes -> sparse list repacking. */
uint32
sift_fsm_reclaim_online_slabs(FsmCtx *c, uint32 limit)
{
	uint32		got = sift_fsm_recycle_and_trim_slabs(c, limit);

	if (got == 0 && !c->keep_empty && !sift_fsm_meta_move_active(c->rel) &&
		sift_fsm_rehome_sparse_lists(c, 8) > 0)
		got = sift_fsm_recycle_and_trim_slabs(c, limit);
	return got;
}

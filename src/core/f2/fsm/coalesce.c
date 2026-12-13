#include "core/host.h"
#include "core/bounds.h"

#include "miscadmin.h"

#include "core/damage.h"
#include "core/f2/fsm/int.h"
#include "core/memtrack.h"

#define SIFT_FSM_WINDOW_MAX_PAGES 8
#define WINDOW_PAGE_CAP (SIFT_FSM_WINDOW_CLASSES * SIFT_FSM_WINDOW_MAX_PAGES + SIFT_FSM_NCLASSES)

typedef struct FsmWindow
{
	BlockNumber prev;
	BlockNumber next;
	BlockNumber before_last;
	BlockNumber replacement;
	BlockNumber replacement_before_last;
	uint32		nentries;
	bool		finished;
} FsmWindow;

typedef struct FsmWindowPlan
{
	FsmWindow	window[SIFT_FSM_NCLASSES];
	ExtVec		data;
	ExtVec		byclass[SIFT_FSM_NCLASSES];
	BlockNumber pagelist[WINDOW_PAGE_CAP];
	BlockNumber newpages[WINDOW_PAGE_CAP + SIFT_FSM_NCLASSES];
	BlockNumber heads[SIFT_FSM_NCLASSES];
	uint32		npages;
	uint32		nnew;
	int			first;
	int			target;
	bool		merge;
} FsmWindowPlan;

static void
read_window(Relation rel, Page root, FsmWindowPlan *p, int cls, int limit, BlockNumber cursor)
{
	FsmWindow  *w = &p->window[cls];
	BlockNumber blk = FSMM(root)->class_head[cls];
	BlockNumber prev;

	w->finished = cursor == 0;
	w->prev = w->finished ? InvalidBlockNumber : cursor;
	prev = w->before_last = w->replacement_before_last = w->prev;
	if (w->prev != InvalidBlockNumber)
	{
		Buffer		buf = sift_fsm_share_list_page(rel, w->prev, cls);

		blk = FSMP(BufferGetPage(buf))->next_blk;
		UnlockReleaseBuffer(buf);
	}
	for (int i = 0; i < limit && blk != InvalidBlockNumber; i++)
	{
		Buffer		buf = sift_fsm_share_list_page(rel, blk, cls);
		const SiftFsmPageData *page = FSMP(BufferGetPage(buf));

		SIFT_INVARIANT(p->npages < lengthof(p->pagelist), "a coalescing pass exceeded its page budget");
		p->pagelist[p->npages++] = blk;
		w->before_last = prev;
		prev = blk;
		w->nentries += page->nentries;
		for (uint32 j = 0; j < page->nentries; j++)
			sift_fsm_extvec_add(&p->data, page->ext[j].start, page->ext[j].nblocks, InvalidFullTransactionId);
		blk = page->next_blk;
		UnlockReleaseBuffer(buf);
	}
	w->replacement = w->next = blk;
}

static bool
plan_window(FsmCtx *c, FsmWindowPlan *p, int target)
{
	Relation	rel = c->rel;
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		buf = sift_fsm_share_root(rel);
	bool		room = true;

	PG_TRY();
	{
		Page		root = BufferGetPage(buf);
		Size		entries, merged = 0;

		bool		resume = FSMM(root)->window_target == target;

		p->target = target;
		p->first = resume ? FSMM(root)->window_first : Max(0, target - SIFT_FSM_WINDOW_CLASSES);
		for (int k = 0; k < target; k++)
		{
			int			slot = k - p->first;
			bool		active = slot >= 0 && slot < SIFT_FSM_WINDOW_CLASSES;
			BlockNumber cursor = resume && active ? FSMV2(root)->window_prev[slot] : InvalidBlockNumber;
			int			limit = active && cursor != 0 ? SIFT_FSM_WINDOW_MAX_PAGES : 1;

			read_window(rel, root, p, k, limit, cursor);
		}
		entries = p->data.n;
		sift_fsm_coalesce_classes(rel, &p->data, p->byclass);
		for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		{
			merged += p->byclass[k].n;
			p->nnew += sift_fsm_pages_for(p->byclass[k].n);
			p->heads[k] = FSMM(root)->class_head[k];
		}
		p->merge = merged < entries;
		room = !p->merge || p->nnew <= FSMM(root)->meta_free_count;
		if (p->merge && room)
		{
			PGAlignedBlock copy;
			SiftFsmSlabDir dir;

			memcpy(copy.data, root, BLCKSZ);
			dir = sift_fsm_dir_read(rel, copy.data, NULL);
			for (uint32 i = 0; i < p->nnew; i++)
				p->newpages[i] = sift_fsm_dir_take(&dir);
			sift_fsm_dir_free(&dir);
		}
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(buf);
	return room;
}

static void
write_window_lists(Relation rel, FsmWindowPlan *p, SiftNewPageLog *log)
{
	uint32		at = 0;

	*log = SIFT_NEWLOG_BEGIN(rel);
	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
	{
		const ExtVec *ext = &p->byclass[k];
		FsmWindow  *w = k < p->target ? &p->window[k] : NULL;
		BlockNumber next = w != NULL ? w->next : p->heads[k];

		int			last = sift_fsm_pages_for(ext->n) - 1;

		for (int i = last; i >= 0; i--)
		{
			Size		first = (Size) i * SIFT_FSM_PAGE_CAP;
			uint32		count = Min((Size) SIFT_FSM_PAGE_CAP, ext->n - first);
			BlockNumber blk = p->newpages[at++];
			Page		page = sift_newlog_page(log, blk);

			if (w != NULL && i == last - 1)
				w->replacement_before_last = blk;
			sift_fsm_init_list_page(page, k, 0, next);
			for (uint32 j = 0; j < count; j++)
				FSMP(page)->ext[j] = ext->v[first + count - 1 - j];
			FSMP(page)->nentries = count;
			sift_fsm_list_seal(page);
			next = blk;
		}
		if (w != NULL)
			w->replacement = next;
		else
			p->heads[k] = next;
	}
	sift_newlog_end(log);
}

static void
swap_window(FsmCtx *c, FsmWindowPlan *p, SiftXlog *x)
{
	Relation	rel = c->rel;
	Page		root;
	SiftFsmMetaPageData *m;
	bool		changed = p->merge;

	*x = sift_xlog_start(rel);
	root = sift_xlog_register(x, sift_fsm_lock_root(rel), 0);
	m = FSMM(root);
	for (int k = 0; k < p->target && p->merge; k++)
	{
		const FsmWindow *w = &p->window[k];

		if (w->prev == InvalidBlockNumber)
			m->class_head[k] = w->replacement;
		else
		{
			Page		prev = sift_xlog_register(x, sift_fsm_lock_list_page(rel, w->prev, k), 0);

			FSMP(prev)->next_blk = w->replacement;
			sift_fsm_list_seal(prev);
		}
		m->class_free_extents[k] -= w->nentries;
	}
	{
		BlockNumber next[SIFT_FSM_WINDOW_CLASSES];
		bool		finished = true;
		int			first = p->first;

		for (int i = 0; i < SIFT_FSM_WINDOW_CLASSES; i++)
		{
			int			k = first + i;
			const FsmWindow *w = &p->window[k];

			next[i] = k >= p->target || w->finished || w->next == InvalidBlockNumber ? 0 :
				(p->merge ? w->replacement_before_last : w->before_last);
			finished &= next[i] == 0;
		}
		if (finished)
		{
			first = first == 0 ? Max(0, p->target - SIFT_FSM_WINDOW_CLASSES) : Max(0, first - SIFT_FSM_WINDOW_CLASSES);
			for (int i = 0; i < SIFT_FSM_WINDOW_CLASSES; i++)
				next[i] = InvalidBlockNumber;
		}
		changed |= m->window_target != p->target || m->window_first != first ||
			memcmp(FSMV2(root)->window_prev, next, sizeof(next)) != 0;
		m->window_first = first;
		m->window_target = p->target;
		memcpy(FSMV2(root)->window_prev, next, sizeof(next));
	}
	if (p->merge)
		for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		{
			if (k >= p->target)
				m->class_head[k] = p->heads[k];
			m->class_free_extents[k] += p->byclass[k].n;
		}
	if (changed)
	{
		sift_fsm_root_seal(root);
		sift_fsm_xlog_done(c, x);
	}
	else
		sift_fsm_xlog_abort_own(c, x);
}

bool
sift_fsm_coalesce_window(FsmCtx *c, int target)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift fsm window");
	MemoryContext old = MemoryContextSwitchTo(cx);
	FsmWindowPlan *p;
	uint32		holdoff = InterruptHoldoffCount;
	SiftNewPageLog *log;
	SiftXlog   *swap;
	bool		merged;
	Buffer		rootbuf = sift_fsm_share_root(c->rel);
	bool		v2 = sift_fsm_root_v2(BufferGetPage(rootbuf));

	UnlockReleaseBuffer(rootbuf);
	if (!v2)
		sift_fsm_quarantine_upgrade(c);
	for (;;)
	{
		p = palloc0(sizeof(*p));
		if (plan_window(c, p, target))
			break;
		MemoryContextReset(cx);
		sift_fsm_claim_slab(c);
	}
	log = palloc0(sizeof(*log));
	swap = palloc0(sizeof(*swap));
	PG_TRY();
	{
		if (p->merge)
		{
			sift_fsm_slab_mark(c->rel, p->newpages, p->nnew, false);
			write_window_lists(c->rel, p, log);
		}
		swap_window(c, p, swap);
		if (p->merge)
			sift_fsm_slab_mark(c->rel, p->pagelist, p->npages, true);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&log->x, holdoff, InvalidBuffer);
		sift_fsm_xlog_catch(c, swap, holdoff);
		sift_fsm_note_orphans(&c->rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	merged = p->merge;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return merged;
}

/* The extents [start, start + n) cut into the largest classes that fit, each as the entry of its class */
static void
cut_into_classes(ExtVec *byclass, BlockNumber start, uint64 n)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, cut_into_classes_visits, count));
	while (n > 0)
	{
		int			c = sift_fsm_class_floor(n);
		sift_fsm_extvec_add(&byclass[c], start, SIFT_FSM_CLASS_BLOCKS(c), InvalidFullTransactionId);
		start += SIFT_FSM_CLASS_BLOCKS(c);
		n -= SIFT_FSM_CLASS_BLOCKS(c);
	}
}

/* Sorts the extents and joins the adjacent ones; an extent that is used up is dropped */
static void
coalesce(Relation rel, ExtVec *v)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, coalesce_visits, count));
	Size		n = 0;
	for (Size i = 0; i < v->n; i++)
		if (v->v[i].nblocks > 0)
			v->v[n++] = v->v[i];
	v->n = n;
	sift_fsm_ext_sort(v);
	n = 0;
	for (Size i = 0; i < v->n;)
	{
		SiftFsmExtent run = v->v[i];
		uint64		end = (uint64) run.start + run.nblocks;
		for (i++; i < v->n && v->v[i].start <= end; i++)
		{
			if (v->v[i].start < end)
				SIFT_CORRUPT(rel, "Free extents overlap at block %u.", v->v[i].start);
			end += v->v[i].nblocks;
		}
		run.nblocks = (uint32) (end - run.start);
		v->v[n++] = run;
	}
	v->n = n;
}

void
sift_fsm_coalesce_classes(Relation rel, ExtVec *data, ExtVec *byclass)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, fsm_coalesce_classes_visits, count));
	coalesce(rel, data);
	for (Size i = 0; i < data->n; i++)
		cut_into_classes(byclass, data->v[i].start, data->v[i].nblocks);
}

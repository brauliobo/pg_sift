#include "core/host.h"

#include "core/f2/fsm/int.h"

void
sift_fsm_ext_sort(ExtVec *v)
{
	if (v->n > 1)
		qsort(v->v, v->n, sizeof(SiftFsmExtent), sift_fsm_ext_cmp);
}

bool
sift_fsm_list_page_ok(Page page, uint16 size_class)
{
	const SiftFsmPageData *p = FSMP(page);

	return p->magic == SIFT_FSM_MAGIC && p->size_class == size_class && sift_page_sum_ok(page) && p->nentries <= SIFT_FSM_PAGE_CAP &&
		SiftPageGetUsed(page) == offsetof(SiftFsmPageData, ext) + p->nentries * sizeof(SiftFsmExtent) &&
		(p->nentries > 0 || size_class == SIFT_FSM_CLASS_QUEUE);
}

static int
descending_extent(const void *a, const void *b)
{
	return sift_fsm_ext_cmp(b, a);
}

int
sift_fsm_push_class_in(FsmCtx *c, SiftXlog *x, Page root, int cls, const SiftFsmExtent *ext, int n)
{
	SiftFsmMetaPageData *m = FSMM(root);
	BlockNumber head = m->class_head[cls];
	Page		page = NULL;
	int			room = 0;
	int			take;

	if (head != InvalidBlockNumber)
	{
		Buffer		hbuf = sift_fsm_lock_list_page(c->rel, head, cls);

		room = SIFT_FSM_PAGE_CAP - FSMP(BufferGetPage(hbuf))->nentries;
		if (room > 0)
			page = sift_xlog_register(x, hbuf, 0);
		else
			UnlockReleaseBuffer(hbuf);
	}
	if (page == NULL)
	{
		BlockNumber blk;

		if (x->n == MAX_GENERIC_XLOG_PAGES - 1 && SLABS(root)->chain != 0)
			return 0;
		blk = sift_fsm_slab_take(c->rel, x, root);
		if (blk == InvalidBlockNumber)
			return 0;
		page = sift_xlog_register(x, sift_blk_new(c->rel, blk), GENERIC_XLOG_FULL_IMAGE);
		sift_fsm_init_list_page(page, cls, 0, head);
		m->class_head[cls] = blk;
		room = SIFT_FSM_PAGE_CAP;
	}
	take = Min(room, n);
	if (take == 1 && FSMP(page)->nentries > 0)
	{
		uint32		at = 0;

		while (at < FSMP(page)->nentries && FSMP(page)->ext[at].start > ext->start)
			at++;
		memmove(&FSMP(page)->ext[at + 1], &FSMP(page)->ext[at], (FSMP(page)->nentries - at) * sizeof(SiftFsmExtent));
		FSMP(page)->ext[at] = *ext;
	}
	else
	{
		memcpy(&FSMP(page)->ext[FSMP(page)->nentries], ext, take * sizeof(SiftFsmExtent));
		if (take > 1)
			qsort(FSMP(page)->ext, FSMP(page)->nentries + take, sizeof(SiftFsmExtent), descending_extent);
	}
	FSMP(page)->nentries += take;
	m->class_free_extents[cls] += take;
	sift_fsm_list_seal(page);
	return take;
}

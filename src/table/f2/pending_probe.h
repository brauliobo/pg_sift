typedef struct PendingPage
{
	BlockNumber blk;
	uint16		held;
	uint64		lo;
	uint64		hi;
} PendingPage;

typedef struct PendingProbe
{
	Relation	rel;
	uint32		part_id;
	PendingPage *pages;
	int			npages;
	bool		reverse;
	int			page;
	int			width;
	int			nresult;
	BlockNumber loaded;
	uint64		tid;
	SiftPendDelRec pair[2];
	int			at;
	SiftPendDelRec recs[SIFT_PEND_DEL_CAP];
} PendingProbe;

static bool
pd_pages(Relation rel, const SiftPartitionEntry *entry, BlockNumber head, Slot *s)
{
	PendingProbe *p = palloc0(sizeof(*p));
	SiftWalk	w = SIFT_WALK_INIT(rel, "the pending deletes");
	int			cap = 8;

	sift_phase_visit(sift_resource_id(table_visibility_probe, pd_pages_visits, count));
#ifdef SIFT_TESTING
	sift_pend_del_reads++;
#endif
	s->log.pd.probe = p;
	p->part_id = entry->part_id;
	p->rel = rel;
	p->loaded = InvalidBlockNumber;
	p->pages = palloc(cap * sizeof(PendingPage));
	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = sift_pd_lock_page(rel, blk, p->part_id, BUFFER_LOCK_SHARE);
		Page		page = BufferGetPage(buf);
		const SiftPendDelPageData *pd = (const SiftPendDelPageData *) SiftPageGetData(page);
		PendingPage range = {.blk = blk,.lo = PG_UINT64_MAX};
		int			count = 0;

		range.held = (SiftPageGetUsed(page) - offsetof(SiftPendDelPageData, recs)) / sizeof(SiftPendDelRec);
		for (int i = 0; i < range.held; i++)
		{
			const SiftPendDelRec *r = &pd->recs[i];
			uint64		key = pd_key(r);
			uint32		n = 1;

			if ((r->tid & SIFT_PD_TID_UPDATED) && (i + 1 == range.held || !(r[1].tid & SIFT_PD_TID_SUCC)))
				SIFT_CORRUPT(rel, "Invalid pending delete pair on block %u.", blk);
			if (r->tid & SIFT_PD_TID_RUN)
			{
				if (++i == range.held || (n = r[1].xmax) > (pd->nrecs - count) / 2 || n == 0)
					SIFT_CORRUPT(rel, "Invalid pending delete run on block %u.", blk);
				count += 2 * n;
			}
			else
				count++;
			if ((r->tid & SIFT_PD_TID_SUCC) == 0)
			{
				range.lo = Min(range.lo, key);
				range.hi = Max(range.hi, key + n - 1);
			}
		}
		if (count != pd->nrecs)
			SIFT_CORRUPT(rel, "Invalid pending delete count on block %u.", blk);
		if (p->npages == 0)
			p->reverse = (pd->flags & SIFT_PEND_DEL_REV) != 0;
		if (!p->reverse || p->npages == 0)
			s->stamp = stamp_of_page(page, blk);
		blk = pd->next_blk;
		UnlockReleaseBuffer(buf);
		if (p->npages == cap)
		{
			cap *= 2;
			p->pages = repalloc(p->pages, cap * sizeof(PendingPage));
		}
		p->pages[p->npages++] = range;
	}
	PendingPage *leaves = p->pages;

	p->width = pg_nextpower2_32(p->npages);
	p->pages = palloc0(sizeof(PendingPage) * 2 * p->width);
	for (int i = 0; i < p->width; i++)
	{
		PendingPage *dst = &p->pages[p->width + i];

		if (i < p->npages)
			*dst = leaves[p->reverse ? i : p->npages - 1 - i];
		else
			dst->lo = PG_UINT64_MAX;
	}
	pfree(leaves);
	for (int i = p->width - 1; i > 0; i--)
	{
		p->pages[i].lo = Min(p->pages[2 * i].lo, p->pages[2 * i + 1].lo);
		p->pages[i].hi = Max(p->pages[2 * i].hi, p->pages[2 * i + 1].hi);
	}
	SIFT_POINT("sift-pend-del-loaded");
	return true;
}

static int
pd_next(PendingProbe *p)
{
	sift_phase_visit(sift_resource_id(table_visibility_probe, pd_next_visits, count));
	for (;;)
	{
		while (p->at > 0)
		{
			const SiftPendDelRec *r = &p->recs[--p->at];
			uint64		offset = p->tid - pd_key(r);
			bool		run = (r->tid & SIFT_PD_TID_RUN) != 0;

			if ((r->tid & SIFT_PD_TID_SUCC) || offset >= (run ? r[1].xmax : 1))
				continue;
			p->pair[0] = *r;
			p->pair[0].tid = (r->tid & ~SIFT_PD_TID_RUN) + offset;
			p->nresult = (r->tid & SIFT_PD_TID_UPDATED) ? 2 : 1;
			if (p->nresult == 2)
				p->pair[1] = (SiftPendDelRec) {.tid = r[1].tid + offset};
			return 0;
		}
		while (p->page)
		{
			PendingPage *range = &p->pages[p->page];
			bool		match = p->tid >= range->lo && p->tid <= range->hi;

			if (match && p->page < p->width)
			{
				p->page *= 2;
				continue;
			}
			while (p->page & 1)
				p->page /= 2;
			if (p->page)
				p->page++;
			if (!match)
				continue;
			if (range->blk != p->loaded)
			{
				Buffer		buf = sift_pd_lock_page(p->rel, range->blk, p->part_id, BUFFER_LOCK_SHARE);
				const SiftPendDelPageData *pd = (const SiftPendDelPageData *) SiftPageGetData(BufferGetPage(buf));

				memcpy(p->recs, pd->recs, range->held * sizeof(SiftPendDelRec));
				UnlockReleaseBuffer(buf);
				p->loaded = range->blk;
			}
			p->at = range->held;
			break;
		}
		if (!p->at)
			return -1;
	}
}

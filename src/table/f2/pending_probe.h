#define SIFT_PD_PROBE_LOAD (-2)

typedef struct PendingProbe
{
	Relation	rel;
	uint32		part_id;
	void	   *rs;
	MemoryContextCallback cb;
	int			nresult;
	SiftPendDelRec pair[2];
} PendingProbe;

extern void *sift_rs_pend_probe_new(void);
extern void sift_rs_pend_probe_free(void *rs);
extern const char *sift_rs_pend_probe_page(void *rs, BlockNumber blk, const SiftPendDelRec *recs, size_t held, uint16 nrecs);
extern void sift_rs_pend_probe_seal(void *rs, bool reverse);
extern void sift_rs_pend_probe_start(void *rs, uint64 tid);
extern int	sift_rs_pend_probe_step(void *rs, SiftPendDelRec *pair, int *count, BlockNumber *blk, size_t *held);
extern void sift_rs_pend_probe_load(void *rs, const SiftPendDelRec *recs, size_t held);

static void
pd_drop(void *arg)
{
	sift_rs_pend_probe_free(((PendingProbe *) arg)->rs);
}

static bool
pd_pages(Relation rel, const SiftPartitionEntry *entry, BlockNumber head, Slot *s)
{
	PendingProbe *p = palloc0(sizeof(*p));
	SiftWalk	w = SIFT_WALK_INIT(rel, "the pending deletes");
	bool		reverse = false;
	int			npages = 0;

	sift_phase_visit(sift_resource_id(table_visibility_probe, pd_pages_visits, count));
#ifdef SIFT_TESTING
	sift_pend_del_reads++;
#endif
	s->log.pd.probe = p;
	p->part_id = entry->part_id;
	p->rel = rel;
	p->rs = sift_rs_pend_probe_new();
	p->cb = (MemoryContextCallback) {.func = pd_drop,.arg = p};
	MemoryContextRegisterResetCallback(CurrentMemoryContext, &p->cb);
	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = sift_pd_lock_page(rel, blk, p->part_id, BUFFER_LOCK_SHARE);
		Page		page = BufferGetPage(buf);
		const SiftPendDelPageData *pd = (const SiftPendDelPageData *) SiftPageGetData(page);
		size_t		held = (SiftPageGetUsed(page) - offsetof(SiftPendDelPageData, recs)) / sizeof(SiftPendDelRec);
		const char *why = sift_rs_pend_probe_page(p->rs, blk, pd->recs, held, pd->nrecs);

		if (why)
			SIFT_CORRUPT(rel, "%s on block %u.", why, blk);
		if (npages++ == 0)
			reverse = (pd->flags & SIFT_PEND_DEL_REV) != 0;
		if (!reverse || npages == 1)
			s->stamp = stamp_of_page(page, blk);
		blk = pd->next_blk;
		UnlockReleaseBuffer(buf);
	}
	sift_rs_pend_probe_seal(p->rs, reverse);
	SIFT_POINT("sift-pend-del-loaded");
	return true;
}

static int
pd_next(PendingProbe *p)
{
	BlockNumber blk;
	size_t		held;
	int			step;

	sift_phase_visit(sift_resource_id(table_visibility_probe, pd_next_visits, count));
	while ((step = sift_rs_pend_probe_step(p->rs, p->pair, &p->nresult, &blk, &held)) == SIFT_PD_PROBE_LOAD)
	{
		Buffer		buf = sift_pd_lock_page(p->rel, blk, p->part_id, BUFFER_LOCK_SHARE);
		const SiftPendDelPageData *pd = (const SiftPendDelPageData *) SiftPageGetData(BufferGetPage(buf));

		sift_rs_pend_probe_load(p->rs, pd->recs, held);
		UnlockReleaseBuffer(buf);
	}
	return step;
}

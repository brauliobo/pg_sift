static void
count_page(void *ctx, SiftColDeltaBatch *page)
{
	(*(int *) ctx)++;
	sift_col_delta_batch_free(page);
}

static void
replace_segment(Relation rel, const SiftPartitionEntry *e, Trail *t, const SiftColDeltaPageSource *src,
				const SiftColDeltaCompactPlan *plan, SiftColDeltaAnchor prefix)
{
	SiftColDeltaAnchor anchor;
	SiftColDeltaChainOut *out = sift_col_delta_chain_out_begin(rel, e, &anchor);
	SiftColDeltaDiskChain *d = sift_col_delta_chain_out_disk(out);
	volatile bool committed = false;
	MemoryContext old_cx = CurrentMemoryContext;
	uint32		holdoff = InterruptHoldoffCount;

	sift_phase_visit(sift_resource_id(table_delta_maintenance, replace_segment_visits, count));
	anchor = prefix;
	PG_TRY();
	{
		SiftExtent *release;
		int			ndir = t->from ? 1 : t->ndir;
		SiftManifestEdit edit = {.part_id = e->part_id,.key_lo = e->key_lo,.set_col_delta = true,.committed = &committed};

		sift_col_delta_chain_out_feed(out, plan, src, ReadNextFullTransactionId(), NULL);
		sift_col_delta_chain_out_seal(out);
		release = palloc(sizeof(SiftExtent) * src->npages);
		for (int i = 0; i < src->npages; i++)
			release[i] = (SiftExtent) {t->pages[t->from + i].blk, 1};
		edit.new_col_delta = anchor;
		edit.release = release;
		edit.nrelease = src->npages;
		edit.struct_release = t->dir_blks;
		edit.nstruct_release = ndir + d->nreplace;
		SIFT_INVARIANT(edit.nstruct_release <= t->ndir &&
					   (d->nreplace == 0 || (d->nreplace == 1 && d->replace_blks[0] == t->dir_blks[ndir])),
					   "column delta directory replacement is outside the retired segment");
		(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, plan->stripped);
		sift_manifest_commit(rel, &edit);
		d->nreplace = 0;
		sift_col_delta_disk_finish(d);
		pfree(release);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		sift_xlog_catch_release(&d->new_pages.x, holdoff, InvalidBuffer);
		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		d->committed = committed;
		sift_col_delta_disk_abort(d);
		sift_fsm_note_orphans(&rel->rd_locator);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	sift_col_delta_chain_out_free(out);
}

/* Depth and predecessor links make the newest directory span independently replaceable. */
static void
shrink_chain(Relation rel, const SiftPartitionEntry *e, Trail *t, SiftColDeltaPageSource *src,
			 SiftColDeltaCompactPlan *plan, const uint64 *live, int nparts, const SiftColDeltaHorizon *hz)
{
	SiftColDeltaAnchor prefix = sift_col_delta_anchor_none();
	int			pages = 0;

	if (t->ndir > 1)
	{
		int			hi;
		const char *why = t->reader.read_dir(t->reader.ctx, t->dir_blks[0], t->page.data);

		if (why == NULL)
			why = sift_cddir_page_span(t->page.data, t->npages, true, &t->from, &hi);
		if (why != NULL)
			SIFT_CORRUPT(rel, "%s (partition %llu).", why, (unsigned long long) e->part_id);
		prefix = sift_manifest_read_col_delta(rel, e);
		prefix.delta_head_blkno = t->dir_blks[1];
		prefix.npages = t->from;
		src->npages = hi - t->from;
		sift_col_delta_compact_plan_free(plan);
		sift_col_delta_compact_stream(src, NULL, 0, live, nparts, hz, UINT32_MAX, plan);
		if (!plan->ndropped)
			return;
	}
	sift_col_delta_compact_carry(plan, src, ReadNextFullTransactionId(), NULL, count_page, &pages);
	if ((src->npages - pages) * 8 >= src->npages)
		replace_segment(rel, e, t, src, plan, prefix);
}

/*
 * table/v1/vacuum/vacuum.c - VACUUM of a sift_table: dead rows, tombstones, indexes, the space step and the report
 * (docs/COL-TAM.md). The passes of the maintenance worker are in vacuum_maint.c, VACUUM FULL / CLUSTER in vacuum_copy.c.
 */
#include "table/v1/vacuum/int.h"
#include "utils/timestamp.h"
#include "core/maint/vacuum.h"
#include "core/maint/dir_maint.h"
#include "core/memtrack.h"

/* A worker's limit, from sift.table_auto_defrag_max_active (a VACUUM of a session has none): clients running a statement above which the merges of a pass stop */
int	pass_max_active = 0;

/* A VACUUM or a pass is at work in this backend: closing the write buffer it takes must not ask for a worker */
bool maintaining = false;
/* The bytes the space step may copy under the lock of the table; a worker lowers it */
uint64 space_cap = PG_UINT64_MAX;
/* The bytes the merge steps of a pass may rewrite (a worker lowers it to sift.table_auto_defrag_budget), and whether the last run of steps stopped at a limit with merges left */
uint64 merge_cap = PG_UINT64_MAX;
bool merge_capped = false;
static uint64 merge_bytes;

/* The next free slot */
ItemPointer
tid_push(TidList *d)
{
	if (d->n == d->cap)
	{
		d->cap = Max(1024, d->cap * 2);
		if (d->max > 0)
			d->cap = Min(d->cap, d->max);
		d->tid = d->tid ? repalloc_huge(d->tid, d->cap * sizeof(ItemPointerData)) :
			palloc_extended(d->cap * sizeof(ItemPointerData), MCXT_ALLOC_HUGE);
	}
	return &d->tid[d->n++];
}

static int
cmp_tid(const void *a, const void *b)
{
	return ItemPointerCompare((ItemPointer) a, (ItemPointer) b);
}

static void
tid_sort(TidList *d)
{
	qsort(d->tid, d->n, sizeof(ItemPointerData), cmp_tid);
}

/* In the sorted list? */
bool
tid_has(ItemPointer itemptr, void *state)
{
	TidList    *d = state;

	return d->n > 0 && bsearch(itemptr, d->tid, d->n, sizeof(ItemPointerData), cmp_tid) != NULL;
}

static void
note_xid(VacState *v, TransactionId xid)
{
	if (TransactionIdIsNormal(xid) && TransactionIdPrecedes(xid, v->newest_kept))
		v->newest_kept = xid;
}

/* Is the deletion or update del tells of committed and older than every snapshot */
static bool
del_removable(const VacState *v, const SiftTblDel *del)
{
	return (del->state == SIFT_TBL_DEL_DELETED || del->state == SIFT_TBL_DEL_UPDATED) && TransactionIdPrecedes(del->xid, v->oldest);
}

/* Is the entry a committed update that every snapshot sees */
static bool
removable(const VacState *v, const SiftTomb *e)
{
	return TransactionIdDidCommit(e->xid) && TransactionIdPrecedes(e->xid, v->oldest);
}

/*
 * The chain that goes on at key (the new version of a HOT update) is dead: its end is deleted or updated otherwise, for good. *key: the first link that is not removable;
 * passed, when given, gets the links before it
 */
static bool
chain_dead(const SiftTblRel *st, const VacState *v, uint64 *key, TidList *passed)
{
	for (;;)
	{
		SiftTblDel	del;

		sift_tbl_del_state(st, *key, &del);
		if (!del_removable(v, &del))
			return false;
		if (!del.hot)
			return true;
		if (passed)
			sift_key_to_tid(*key, tid_push(passed));
		*key = del.succ;
	}
}

/*
 * The members of HOT chains that the entries of their roots lead past once rewritten: the links of the removable updates from the root on. A member after the first update
 * that is not removable is not among them even when its own update is (a transaction that took its xid before the updates before it): the link before it leads there
 */
static void
note_passed(SiftTblRel *st, VacState *v)
{
	SiftTombWalk w;
	const SiftTomb *e;

	sift_tomb_walk_begin(&w, &st->tomb);
	while ((e = sift_tomb_walk_next(&w)) != NULL)
	{
		uint64		next = e->succ;

		if (e->kind == SIFT_TOMB_UPDATE && (e->flags & SIFT_TOMB_HOT) && removable(v, e) && !sift_tomb_hot_member(&st->tomb, e->key))
			(void) chain_dead(st, v, &next, &v->passed);
	}
	sift_tomb_walk_end(&w);
	tid_sort(&v->passed);
}

/* Does the entry of its root lead past the member key */
static bool
passed(VacState *v, uint64 key)
{
	ItemPointerData tid;

	sift_key_to_tid(key, &tid);
	return tid_has(&tid, &v->passed);
}

/*
 * Is the tombstone entry removable now: aborted, a lock of a finished transaction, or a delete whose row VACUUM has just flagged. The HOT update of
 * a chain member that the entry of its root leads past goes with the row (note_passed); the one of a root whose chain lives stays, moved past the
 * removable links, and so does the one of a member the root does not lead past, both with a frozen xid (a log entry is read as the update of a
 * transaction every snapshot sees, and holds no xid back)
 */
static bool
tomb_keep(SiftTomb *e, void *arg)
{
	VacState   *v = arg;

	if (sift_tbl_xid_aborted(e->xid))
		return false;
	if (e->kind == SIFT_TOMB_LOCK)
	{
		if (TransactionIdIsInProgress(e->xid) || TransactionIdIsCurrentTransactionId(e->xid))
		{
			note_xid(v, e->xid);
			return true;
		}
		return false;
	}
	if (removable(v, e))
	{
		uint64		next = e->succ;

		if (e->kind != SIFT_TOMB_UPDATE || !(e->flags & SIFT_TOMB_HOT))
			return false;
		if (sift_tomb_hot_member(&v->st->tomb, e->key) ? passed(v, e->key) : chain_dead(v->st, v, &next, NULL))
			return false;
		e->succ = next;
		e->xid = FrozenTransactionId;
		e->cid = 0;
		return true;
	}
	note_xid(v, e->xid);
	return true;
}

/* Vacuums one write buffer page: flags dead rows, freezes old insertions; one WAL record */
static void
vacuum_page(Relation rel, SiftTblRel *st, const SiftTblSeg *seg, uint32 idx, VacState *v)
{
	Buffer		buf = sift_tbl_lock_page(rel, seg, idx);
	SiftXlog state = sift_xlog_start(rel);
	Page		page = sift_xlog_register(&state, buf, 0);
	SiftTblPageHdr *ph = TBL_PAGE(page);
	bool		changed = false;

	if (!(ph->flags & SIFT_TBL_PAGE_OVFDATA))
		for (uint32 off = 1; off <= ph->nrows; off++)
		{
			SiftTblRec *rec;
			SiftTblDel	del;
			uint64		key = ((uint64) ph->vblock << 16) | off;
			bool		dead = false;

			rec = (SiftTblRec *) sift_tbl_page_rec(page, SiftPageGetOpaque(page)->gen, off);
			if (rec == NULL || (rec->flags & SIFT_TBL_REC_DEAD))
				continue;
			if (TransactionIdIsNormal(rec->xmin) && sift_tbl_xid_aborted(rec->xmin))
				dead = true;
			else
			{
				sift_tbl_del_state(st, key, &del);
				if (del_removable(v, &del))
				{
					uint64		next = del.succ;

					dead = true;
					if (del.hot && !chain_dead(st, v, &next, NULL))
						ItemPointerSet(tid_push(&v->redirects), ph->vblock, off);
				}
				else if (del.state == SIFT_TBL_DEL_DELETED || del.state == SIFT_TBL_DEL_UPDATED)
					v->dead += 1;
				else if (!TransactionIdIsNormal(rec->xmin) || !TransactionIdIsInProgress(rec->xmin))
					v->live += 1;
			}
			if (dead)
			{
				rec->flags |= SIFT_TBL_REC_DEAD;
				changed = true;
				ItemPointerSet(tid_push(&v->dead_tids), ph->vblock, off);
				continue;
			}
			if (TransactionIdIsNormal(rec->xmin) && !TransactionIdIsCurrentTransactionId(rec->xmin) &&
				!TransactionIdIsInProgress(rec->xmin) && TransactionIdPrecedes(rec->xmin, v->oldest))
			{
				rec->xmin = FrozenTransactionId;
				changed = true;
			}
			note_xid(v, rec->xmin);
		}
	if (changed)
		sift_xlog_finish(&state);
	else
		sift_xlog_abort(&state);
	UnlockReleaseBuffer(buf);
}

/* Is the vblock in a write buffer (whose rows vacuum_page judges) */
static bool
in_wbuf(const SiftTblRel *st, uint64 vblock)
{
	for (int i = 0; i < st->nwbuf; i++)
		if (vblock >= st->wbuf[i].vbase && vblock < st->wbuf[i].vbase + st->wbuf[i].vcap)
			return true;
	return false;
}

#ifdef SIFT_TESTING
int			sift_test_vacuum_batch_bytes = 0;
#endif

/* The memory of maintenance as lazy VACUUM takes it: a batch of dead rows holds half, the lists double as they grow */
static uint64
batch_budget(void)
{
#ifdef SIFT_TESTING
	if (sift_test_vacuum_batch_bytes > 0)
		return sift_test_vacuum_batch_bytes;
#endif
	return sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2;
}

static void
batch_begin(VacState *v)
{
	v->budget = batch_budget();
	v->sb_lo = PG_UINT32_MAX;
	v->sb_hi = 0;
}

static uint64
batch_bytes(const VacState *v)
{
	return (v->dead_tids.n + v->redirects.n) * sizeof(ItemPointerData) + (uint64) v->dead_runs.n * sizeof(SiftKey[2]);
}

/* The runs the batch may take before it is full */
static int
runs_room(const VacState *v)
{
	uint64		used = batch_bytes(v);

	return used >= v->budget ? 0 : (int) Min(INT_MAX - v->dead_runs.n, (v->budget - used) / sizeof(SiftKey[2]));
}

/* Is the row dead for the indexes: a dead TID, or a row of an aborted writer in a group (a key in one of the runs) */
static bool
dead_has(ItemPointer itemptr, void *state)
{
	VacState   *v = state;
	SiftKey		key = sift_key_from_tid(itemptr);
	int			lo = 0,
				hi = v->dead_runs.n;

	if (tid_has(itemptr, &v->dead_tids))
		return true;
	SIFT_BISECT(int, mid, lo, hi, v->dead_runs.run[mid][0] <= key);
	return lo > 0 && key <= v->dead_runs.run[lo - 1][1];
}

/* A dead TID that VACUUM may tell the indexes of: not the root of a chain that goes on */
static bool
index_dead_has(ItemPointer itemptr, void *state)
{
	VacState   *v = state;

	return dead_has(itemptr, v) && !tid_has(itemptr, &v->redirects);
}

/*
 * Ends a batch: the liveness of its group rows is cleared, every index goes through its dead rows (one pass for each, as the index passes of a lazy
 * VACUUM whose dead TID list filled maintenance_work_mem), and the lists start again. A TID is never given to another row (the vblocks only grow), so
 * no index can find a TID of a batch handed to a row of the next, and the log, which keeps the dead set of the group rows until the end
 * (sift_tomb_rewrite, after the last pass), gives a VACUUM that stops between two batches the same rows again.
 */
static void
batch_drain(Relation rel, SiftTblRel *st, VacState *v)
{
	if (v->dead_tids.n == 0 && v->dead_runs.n == 0)
		return;
	tid_sort(&v->dead_tids);
	tid_sort(&v->redirects);
	if (v->dead_runs.n > 0)
		qsort(v->dead_runs.run, v->dead_runs.n, sizeof(SiftKey[2]), sift_cmp_u64);
	if (v->sb_lo <= v->sb_hi)
	{
		v->cleared += sift_tbl_group_bulkdelete(rel, st, dead_has, v, v->sb_lo, v->sb_hi);
		/* the bulk delete flagged the segments dirty: their liveness is read from entries that say so */
		sift_tbl_refresh(rel, st);
	}
	for (int i = 0; i < v->nindexes; i++)
	{
		IndexVacuumInfo ivinfo = {.index = v->irel[i],.heaprel = rel,.analyze_only = false,.report_progress = false,
		.estimated_count = true,.message_level = DEBUG2,.num_heap_tuples = rel->rd_rel->reltuples,.strategy = v->bstrategy};

		v->istat[i] = index_bulk_delete(&ivinfo, v->istat[i], index_dead_has, v);
	}
	v->removed += v->dead_tids.n;
	v->batches++;
	v->dead_tids.n = v->redirects.n = v->dead_runs.n = 0;
	v->sb_lo = PG_UINT32_MAX;
	v->sb_hi = 0;
}

static void
batch_drain_full(Relation rel, SiftTblRel *st, VacState *v)
{
	if (batch_bytes(v) >= v->budget)
		batch_drain(rel, st, v);
}

/*
 * The dead TIDs the tombstones say for rows of the column groups: committed deletions older than OldestXmin; the superblocks of the batch are
 * widened to theirs. Committed deletions not old enough yet are counted as recently dead. A row has one committed deletion at most.
 */
static void
group_dead(Relation rel, SiftTblRel *st, VacState *v)
{
	SiftTombWalk w;
	const SiftTomb *e;

	sift_tomb_walk_begin(&w, &st->tomb);
	while ((e = sift_tomb_walk_next(&w)) != NULL)
	{
		uint32		sb = (e->key >> 16) / SIFT_SB_PAGES;

		batch_drain_full(rel, st, v);
		if (e->kind == SIFT_TOMB_LOCK || in_wbuf(st, e->key >> 16) || !TransactionIdDidCommit(e->xid))
			continue;
		if (!TransactionIdPrecedes(e->xid, v->oldest))
		{
			v->dead += 1;
			v->group_dead += 1;
			continue;
		}
		sift_key_to_tid(e->key, tid_push(&v->dead_tids));
		if (e->kind == SIFT_TOMB_UPDATE && (e->flags & SIFT_TOMB_HOT))
		{
			uint64		next = e->succ;

			if (!chain_dead(st, v, &next, NULL))
				sift_key_to_tid(e->key, tid_push(&v->redirects));
		}
		v->sb_lo = Min(v->sb_lo, sb);
		v->sb_hi = Max(v->sb_hi, sb);
	}
	sift_tomb_walk_end(&w);
}

/* The writers of the groups with unfrozen rows hold the oldest xid back */
static void
note_groups(const SiftTblRel *st, VacState *v)
{
	for (int i = 0; i < st->dir->nsegs; i++)
		if (sift_tbl_seg_unfrozen(&st->dir->segs[i]))
			note_xid(v, st->dir->segs[i].reserved);
}

/*
 * Steps 1 to 3: flags the dead write buffer rows, clears the liveness of the dead group rows, tells the indexes, counts the rows. The dead rows are
 * held a batch at a time (batch_drain): the write buffers, then the log of tombstones, then the aborted rows of the groups, each in the order of
 * its keys, so that a batch covers a few superblocks and the groups it clears are read once for the batches.
 */
static void
vacuum_rows(Relation rel, SiftTblRel *st, VacState *v)
{
	SiftTblAbortScan scan = {0};
	bool		done;

	sift_tomb_sync_all(rel, &st->tomb);
	for (int i = 0; i < st->nwbuf; i++)
	{
		SiftTblSeg	seg = st->wbuf[i];

		sift_tbl_seg_load(rel, &seg);
		for (uint32 p = 0; p < seg.npages; p++)
		{
			CHECK_FOR_INTERRUPTS();
			batch_drain_full(rel, st, v);
			vacuum_page(rel, st, &seg, p, v);
			COST_DELAY();
		}
	}
	group_dead(rel, st, v);
	v->dead_runs.mcxt = CurrentMemoryContext;
	do
	{
		done = sift_tbl_aborted_runs(rel, st, &v->dead_runs, &scan, v->dead_runs.n + runs_room(v), &v->sb_lo, &v->sb_hi);
		batch_drain_full(rel, st, v);
	} while (!done);
	batch_drain(rel, st, v);
	v->live += sift_tbl_group_live_rows(rel, st) - v->group_dead;
}

/* Step 3, the end: the indexes are cleaned up and closed */
static void
vacuum_cleanup(Relation rel, VacState *v)
{
	for (int i = 0; i < v->nindexes; i++)
	{
		IndexVacuumInfo ivinfo = {.index = v->irel[i],.heaprel = rel,.analyze_only = false,.report_progress = false,
		.estimated_count = false,.message_level = DEBUG2,.num_heap_tuples = v->live + v->dead,.strategy = v->bstrategy};
		IndexBulkDeleteResult *res = index_vacuum_cleanup(&ivinfo, v->istat[i]);

		if (res)
			pfree(res);
	}
	vac_close_indexes(v->nindexes, v->irel, NoLock);
}

/* Would the tombstone rewrite change the log, by dropping an entry or freezing a root? tomb_keep notes the xids of the entries kept either way */
static bool
tomb_changes(SiftTblRel *st, VacState *v)
{
	bool		changes = false;
	SiftTombWalk w;
	SiftTomb   *e;

	sift_tomb_walk_begin(&w, &st->tomb);
	while ((e = sift_tomb_walk_next(&w)) != NULL)
	{
		TransactionId xid = e->xid;

		changes |= !tomb_keep(e, v) || e->xid != xid;
	}
	sift_tomb_walk_end(&w);
	return changes;
}

/* The table buffer adds a virtual-to-physical page vector and overflow links to the common lane layout. */
void
relocate_page(Page page, const SiftRelocMap *map)
{
	if (SiftPageGetOpaque(page)->type == SIFT_PT_WBUFHEADER)
	{
		SiftTblWbufHdr *h = TBL_WBUF_HDR(page);

		for (uint32 i = 0; i < h->npages; i++)
			h->page[i] = sift_store_relocated_block(h->page[i], map);
	}
	else if (SiftPageGetOpaque(page)->type == SIFT_PT_WBUFDATA)
	{
		SiftTblPageHdr *h = TBL_PAGE(page);

		if (h->flags & SIFT_TBL_PAGE_OVFDATA)
			h->ovf_next = sift_store_relocated_block(h->ovf_next, map);
		else
			for (uint32 i = 1; i <= h->nrows; i++)
			{
				SiftTblRec *rec = (SiftTblRec *) sift_tbl_page_rec(page, SiftPageGetOpaque(page)->gen, i);

				if (rec && (rec->flags & SIFT_TBL_REC_OVF))
					rec->aux = sift_store_relocated_block(rec->aux, map);
			}
	}
}

/* Merge steps while they find something: the first always, then while the bytes they rewrote are under cap (sift.vacuum_rewrite_limit, a worker's budget), a cost delay after each; the steps made */
int
merge_steps(Relation rel, SiftTblRel *st, TransactionId oldest, uint64 cap)
{
	uint64		bytes = 0,
				done;
	int			steps = 0;

	while ((steps == 0 || bytes < cap) && !sift_maint_busy(pass_max_active) && (done = sift_tbl_merge(rel, st, oldest)) > 0)
	{
		bytes += done;
		steps++;
		sift_mem_trim_os();
		COST_DELAY();
	}
	merge_capped = bytes >= cap;
	merge_bytes = bytes;
	return steps;
}

/*
 * Steps 4 and 5, then the space: the blocks released before (by earlier VACUUMs and writers) are recycled, and the end of the file is
 * given back (sift_maint_space): under AccessExclusiveLock, which keeps every reader out, what this VACUUM released is reusable at once
 * (a lazy VACUUM's own xid is in no snapshot or horizon, so outside that lock it is reused once another transaction has ended), so the
 * segments that end the file are written again into the free blocks below them and the cut finds the end free.
 */
static void
vacuum_space(Relation rel, SiftTblRel *st, VacState *v, bool truncate, bool aggressive, int elevel)
{
	uint64		budget = sift_vacuum_rewrite_budget(aggressive);

	(void) sift_tbl_drop_dead_groups(rel, st);
	sift_tbl_close_wbuf(rel, st, VACUUM_CLOSE_PAGES);
	(void) sift_tbl_promote(rel, st, v->oldest, true);
	(void) sift_tbl_freeze_groups(rel, st, v->oldest);
	(void) merge_steps(rel, st, v->oldest, Min(merge_cap, budget));
	if (merge_capped && budget < merge_cap)
		sift_vacuum_say_deferred(elevel, merge_bytes);
	sift_tbl_net_refresh(rel, st);
	note_passed(st, v);
	if (tomb_changes(st, v))
	{
		(void) sift_tomb_rewrite(rel, &st->tomb, tomb_keep, v);
		sift_tbl_refresh(rel, st);
	}
	(void) sift_recycle(rel);
	(void) sift_maint_orphan_sweep(rel);
	if (truncate)
		sift_maint_space_budget(rel, relocate_page, elevel, Min(sift_vacuum_rewrite_cap(), space_cap));
}

/* Step 6, with the counts of a heap: reltuples and the live rows, the recently dead ones for autovacuum */
static void
vacuum_report(Relation rel, const VacState *v, const struct VacuumCutoffs *cutoffs, bool hasindex, TimestampTz start, int elevel)
{
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
	bool		fz,
				mz;

#if PG_VERSION_NUM >= 180000
	vac_update_relstats(rel, nblocks, v->live, 0, 0, hasindex, v->newest_kept, cutoffs->OldestMxact, &fz, &mz, false);
#else
	vac_update_relstats(rel, nblocks, v->live, 0, hasindex, v->newest_kept, cutoffs->OldestMxact, &fz, &mz, false);
#endif
	sift_pgstat_report_vacuum(rel, (PgStat_Counter) v->live, (PgStat_Counter) v->dead, start);
	ereport(elevel, (errmsg("table \"%s\": rows: %llu removed in %d batches, %.0f remain, %.0f are dead but not yet removable",
							RelationGetRelationName(rel), (unsigned long long) v->removed, v->batches, v->live, v->dead)));
}

void
sift_tbl_relation_vacuum(Relation rel, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bstrategy)
{
	VacState	v = {0};
	struct VacuumCutoffs cutoffs;
	SiftTblRel *st = sift_tbl_rel(rel);
	TimestampTz start = GetCurrentTimestamp();
	int			elevel = (params->options & VACOPT_VERBOSE) ? INFO : DEBUG2;
	bool		aggressive = vacuum_get_cutoffs(rel, params, &cutoffs);

	v.st = st;
	v.oldest = cutoffs.OldestXmin;
	v.newest_kept = cutoffs.OldestXmin;
	v.bstrategy = bstrategy;
	batch_begin(&v);
	sift_tbl_maint_lock(rel, st, true, v.oldest);
	maintaining = true;
	PG_TRY();
	{
		vac_open_indexes(rel, RowExclusiveLock, &v.nindexes, &v.irel);
		v.istat = palloc0(Max(v.nindexes, 1) * sizeof(IndexBulkDeleteResult *));
		if (st->initialized)
			vacuum_rows(rel, st, &v);
		vacuum_cleanup(rel, &v);
		if (st->initialized)
		{
			/* STOR[STOR-TBL-14]: v1 vacuum tail truncate gate: vacuum_rel passes the resolved ENABLED/DISABLED, so the gate stays as it is (shrink of the free file tail) */
			vacuum_space(rel, st, &v, params->truncate == VACOPTVALUE_ENABLED, aggressive, elevel);
			note_groups(st, &v);
		}
	}
	PG_FINALLY();
	{
		maintaining = false;
	}
	PG_END_TRY();
	sift_maint_unlock(rel);
	vacuum_report(rel, &v, &cutoffs, v.nindexes > 0, start, elevel);
	sift_tbl_key_order_vacuum(rel, st);
}

bool		sift_tbl_auto_defrag = true;
int			sift_tbl_auto_defrag_free_pct = 25;
int			sift_tbl_auto_defrag_budget = 128;
int			sift_tbl_auto_defrag_max_active = 0;
bool		sift_tbl_auto_defrag_coalesce = true;
bool		sift_tbl_auto_defrag_indexes = true;

/*
 * The heap reloption vacuum_truncate (a table access method has no options of its own, so the heap ones apply), read from the catalog row
 * because the struct that holds it changes between releases
 */
bool
tbl_truncates(Relation rel)
{
	HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum(RelationGetRelid(rel)));
	bool		truncates = true;

	if (HeapTupleIsValid(tup))
	{
		bool		isnull;
		Datum		opts = SysCacheGetAttr(RELOID, tup, Anum_pg_class_reloptions, &isnull);

		if (!isnull)
			foreach_ptr(DefElem, e, untransformRelOptions(opts))
			{
				if (e->defnamespace == NULL && strcmp(e->defname, "vacuum_truncate") == 0)
					truncates = defGetBoolean(e);
			}
		ReleaseSysCache(tup);
	}
	return truncates;
}

/*
 * Step 2 of VACUUM alone: the liveness bits of the group rows whose deletion is committed and older than the horizon are cleared. The
 * tombstone entries stay, and with them the dead set of the next VACUUM, which still hands every one of these TIDs to the indexes (this one
 * does not touch them; it finds the entries as the rows of a VACUUM that stopped before its index cleanup). The rows of an aborted writer
 * are not cleared: only the live bits say which they are, so the dead set would be lost.
 */
int64
clear_removable(Relation rel, SiftTblRel *st, VacState *v)
{
	batch_begin(v);
	sift_tomb_sync_all(rel, &st->tomb);
	group_dead(rel, st, v);
	batch_drain(rel, st, v);
	return v->cleared;
}

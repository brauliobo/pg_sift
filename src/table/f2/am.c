/*
 * table/f2/am.c - the relation of a sift_table as the table access method asks for it: its slots, its files, TRUNCATE, copies, its size, and the scans that build indexes.
 *
 * A row is a virtual tuple: the scan fills its values from a granule, so the slot is the plain virtual one. The layout of Format 2.0 (block 0, the empty partition directory, the
 * allocator) is written when the file is made, with the file's own locator; a table has no TOAST table, and its visibility map is indexed by the virtual block of a row (table/f2/vm/vm.h).
 */
#include "postgres.h"
#include "core/limits.h"

#include "access/genam.h"
#include "access/multixact.h"
#include "access/subtrans.h"
#include "access/tableam.h"
#include "access/transam.h"
#include "access/xlogutils.h"
#include "catalog/index.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "commands/progress.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "optimizer/plancat.h"
#include "pgstat.h"
#include "storage/bufmgr.h"
#include "storage/procarray.h"
#include "storage/smgr.h"
#include "utils/builtins.h"
#include "utils/inval.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/tuplesort.h"

#include "core/catalog.h"
#include "core/dispatch.h"
#include "core/memtrack.h"
#include "core/shm/manifest.h"
#include "core/compat.h"
#include "core/part_lock.h"
#include "col/f2/build/build.h"
#include "col/f2/cache.h"
#include "col/f2/derived/derived.h"
#include "col/f2/l0/shard_dir.h"
#include "table/f2/col_delta/io.h"
#include "table/f2/gcache.h"
#include "table/f2/row/state.h"
#include "table/f2/slot.h"
#include "table/f2/tbl.h"
#include "table/f2/vm/vm.h"
#include "table/dispatch.h"

/* The rows of an index build between two reports of its progress: a report is a write to the shared counters, which a parallel build pays for every row of every worker */
#define SIFT_TBL_PROGRESS_ROWS	4096

const TupleTableSlotOps *
sift_tbl_f2_slot_callbacks(Relation rel pg_attribute_unused())
{
	return sift_f2_slot_ops();
}

/* ---- files ---- */

#ifdef SIFT_TESTING
bool		sift_test_headered_strings = false;
#define NEW_TABLE_COMPAT()	(sift_tbl_host_ops.base_compat_flags & ~(sift_test_headered_strings ? SIFT_COMPAT_NATIVE_STRINGS : 0))
#else
#define NEW_TABLE_COMPAT()	(sift_tbl_host_ops.base_compat_flags)
#endif

static void
init_pages(Relation rel)
{
	sift_col_meta_init(rel, SIFT_AM_TABLE, NEW_TABLE_COMPAT(), 0, 0);
	if (rel->rd_rel->relpersistence == RELPERSISTENCE_UNLOGGED)
		sift_col_meta_init_fork(rel, SIFT_AM_TABLE, NEW_TABLE_COMPAT(), 0, 0);
}

void
sift_tbl_f2_relation_set_new_filelocator(Relation rel, const RelFileLocator *newrlocator, char persistence, TransactionId *freezeXid, MultiXactId *minmulti)
{
	SMgrRelation srel;

	if (BLCKSZ != 8192)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_table needs BLCKSZ 8192"), errdetail("This server has BLCKSZ %d.", BLCKSZ),
						errhint("Use a PostgreSQL build with the default 8 kB block size.")));
	{
		TupleDesc	desc = RelationGetDescr(rel);
		int			live = 0;

		for (int a = 1; a <= desc->natts; a++)
			if (!TupleDescAttr(desc, a - 1)->attisdropped)
				live++;
		sift_tbl_f2_check_ncols(rel, live);
	}
	sift_tbl_f2_guard_publication(rel);
	sift_xact_touch();
	*freezeXid = RecentXmin;
	*minmulti = GetOldestMultiXactId();
	srel = RelationCreateStorage(*newrlocator, persistence, true);
	if (persistence == RELPERSISTENCE_UNLOGGED)
	{
		smgrcreate(srel, INIT_FORKNUM, false);
		log_smgrcreate(newrlocator, INIT_FORKNUM);
	}
	if (persistence == RELPERSISTENCE_TEMP)
		sift_col_meta_init_smgr(srel, MAIN_FORKNUM, false, SIFT_AM_TABLE, NEW_TABLE_COMPAT(), 0, 0);
	smgrclose(srel);
	sift_stage_flush_with_deletes(rel);
	sift_stage_discard(rel);
	sift_fsm_cache_discard_rel(rel);
	sift_shm_manifest_invalidate(&rel->rd_locator, false);
	sift_xact_track_file(newrlocator);
	if (persistence != RELPERSISTENCE_TEMP)
	{
		Relation	fake = CreateFakeRelcacheEntry(*newrlocator);

		fake->rd_rel->relpersistence = persistence;
		fake->rd_createSubid = GetCurrentSubTransactionId();
		init_pages(fake);
		FreeFakeRelcacheEntry(fake);
	}
}

static void
forget_file(Relation rel)
{
	sift_f2_forget_file(rel);
	sift_f2_gcache_forget(&rel->rd_locator);
	sift_col_delta_foreign_forget(&rel->rd_locator);
	sift_tbl_vm_recycle_drop_rel(&rel->rd_locator);
}

void
sift_tbl_f2_relation_nontransactional_truncate(Relation rel)
{
	forget_file(rel);
	sift_tbl_rowlock_drop_rel(&rel->rd_locator);
	RelationTruncate(rel, 0);
	init_pages(rel);
	sift_tbl_f2_tid_reset(sift_f2_store_open(rel));
	sift_tbl_vm_lease_release(rel);
	CacheInvalidateRelcache(rel);
}

/* What the transaction staged is written to the old file, each row and delete with the xid of its (sub)transaction, and the copy takes it: a rollback to a savepoint gives back the old file as the
 * transaction left it, with the row locks that name it */
void
sift_tbl_f2_relation_copy_data(Relation rel, const RelFileLocator *newrlocator)
{
	SMgrRelation dstrel = smgropen(*newrlocator, rel->rd_backend);

	sift_stage_flush_with_deletes(rel);
	forget_file(rel);
	RelationCreateStorage(*newrlocator, rel->rd_rel->relpersistence, true);
	FlushRelationBuffers(rel);
	RelationCopyStorage(RelationGetSmgr(rel), dstrel, MAIN_FORKNUM, rel->rd_rel->relpersistence);
	for (ForkNumber fork = MAIN_FORKNUM + 1; fork <= MAX_FORKNUM; fork++)
		if (smgrexists(RelationGetSmgr(rel), fork))
		{
			smgrcreate(dstrel, fork, false);
			if (rel->rd_rel->relpersistence == RELPERSISTENCE_PERMANENT || (rel->rd_rel->relpersistence == RELPERSISTENCE_UNLOGGED && fork == INIT_FORKNUM))
				log_smgrcreate(newrlocator, fork);
			RelationCopyStorage(RelationGetSmgr(rel), dstrel, fork, rel->rd_rel->relpersistence);
		}
	RelationDropStorage(rel);
	smgrclose(dstrel);
}

uint64
sift_tbl_f2_relation_size(Relation rel, ForkNumber forkNumber)
{
	return table_block_relation_size(rel, forkNumber);
}

bool
sift_tbl_f2_relation_needs_toast_table(Relation rel pg_attribute_unused())
{
	return false;
}

/* ---- the planner ---- */

void
sift_tbl_f2_relation_estimate_size(Relation rel, int32 *attr_widths, BlockNumber *pages, double *tuples, double *allvisfrac)
{
	SiftShmIndexMeta peek;
	BlockNumber unused,
				also_unused;
	uint64		total = 0,
				dead = 0;
	uint64		rows = 0;

	/* IndexOnlyNext asks the map fork by the vblock of an address: the fraction is that of the vblocks VACUUM found all visible, and 0 where the server cannot log the map */
	sift_tbl_vm_fractions(rel, 0, &unused, &also_unused, allvisfrac);
	if (RelationGetNumberOfBlocks(rel) > 0)
	{
		if (sift_shm_manifest_peek(&rel->rd_locator, &peek))
		{
			total = peek.total_rows;
			dead = peek.total_dead;
		}
		else
		{
			SiftColMetaPageData meta = sift_col_meta_read(rel);

			total = meta.total_rows;
			dead = meta.total_dead;
		}
		rows = total - dead;
		/* a table whose parts count no row has its rows in the slabs of its partitions, which the rows ANALYZE counted stand for; one whose part rows are all dead is empty */
		if (total == 0 && rel->rd_rel->reltuples > 0)
			rows = (uint64) rel->rd_rel->reltuples;
	}
	(void) get_rel_data_width(rel, attr_widths);
	*tuples = (double) rows;
	*pages = rows == 0 ? 0 : Max(1, RelationGetNumberOfBlocks(rel));
}

/* ---- rewrites ---- */

/*
 * VACUUM FULL and CLUSTER keep every version of a row that a snapshot still open may read, as the heap does. The table is locked against every writer, so each writer of the old table has
 * committed or aborted: a version is gone when its deleter is older than the horizon (every snapshot sees the delete), and its inserter is kept unless it is older than the horizon (then it is
 * frozen); CLUSTER in a transaction block keeps the versions the transaction deleted or replaced, with it as their deleter. A column delta newer than the horizon is a version of its own: the
 * one before it ends where the delta begins, read with a snapshot that does not see the delta.
 */
typedef struct SiftTblDeadVersion
{
	uint8		key[SIFT_BOUND_BYTES];	/* routes the delete to the partition of the row */
	SiftPendDelRec rec;
} SiftTblDeadVersion;

typedef struct SiftTblRewrite
{
	Relation	old;
	TransactionId oldest;
	SiftTblF2Bulk bulk;
	TupleTableSlot *before;		/* a version that a delta replaced */
	TransactionId *hide;		/* the writers the snapshot of the version before does not see */
	int			nhide;
	int			caphide;
	SiftTblDeadVersion *dead;	/* the versions of the new table and who ended them, written to it when maxdead are held */
	int			ndead;
	int			capdead;
	int			maxdead;
	double		live;
	double		vacuumed;
	double		recently_dead;
} SiftTblRewrite;

/* Every snapshot sees what committed before the horizon */
static bool
seen_by_all(const SiftTblRewrite *r, TransactionId xid)
{
	return !TransactionIdIsNormal(xid) || TransactionIdPrecedes(xid, r->oldest);
}

/*
 * The top transaction of a writer: the subtransactions of a committed transaction commit with it, so no snapshot sees a state between two of them. pg_subtrans answers for the ids from
 * TransactionXmin on; an older one stays apart, which keeps a version no snapshot reads, as the heap keeps a recently dead one
 */
static TransactionId
xact_of(TransactionId xid)
{
	return TransactionIdFollowsOrEquals(xid, TransactionXmin) ? SubTransGetTopmostTransaction(xid) : xid;
}

static bool
same_xact(TransactionId a, TransactionId b)
{
	return a == b || (TransactionIdIsNormal(a) && TransactionIdIsNormal(b) && xact_of(a) == xact_of(b));
}

static void
hide_writer(SiftTblRewrite *r, TransactionId xid)
{
	if (r->nhide == r->caphide)
	{
		r->caphide = Min(Max(r->caphide * 2, 8), (int) (MaxAllocSize / sizeof(TransactionId)));
		r->hide = r->hide != NULL ? repalloc(r->hide, sizeof(TransactionId) * r->caphide) : palloc(sizeof(TransactionId) * r->caphide);
	}
	r->hide[r->nhide++] = xid;
}

/* The snapshot that sees every transaction that committed but the writers hidden, and of this transaction the commands before curcid: the version of the row before the oldest of them */
static Snapshot
snapshot_before(const SiftTblRewrite *r, CommandId curcid)
{
	Snapshot	snap = palloc0(sizeof(SnapshotData) + sizeof(TransactionId) * r->nhide);

	snap->snapshot_type = SNAPSHOT_MVCC;
	snap->xmin = r->oldest;
	snap->xmax = ReadNextTransactionId();
	snap->xip = (TransactionId *) (snap + 1);
	if (r->nhide > 0)
		memcpy(snap->xip, r->hide, sizeof(TransactionId) * r->nhide);
	snap->xcnt = (uint32) r->nhide;
	snap->curcid = curcid;
	snap->copied = true;
	return snap;
}

static int
dead_cmp(const void *a, const void *b)
{
	return memcmp(((const SiftTblDeadVersion *) a)->key, ((const SiftTblDeadVersion *) b)->key, SIFT_BOUND_BYTES);
}

/* The smallest key above key: the upper bound of a read that ends with it */
static void
key_after(const uint8 *key, uint8 *after)
{
	int			i = SIFT_BOUND_BYTES - 1;

	memcpy(after, key, SIFT_BOUND_BYTES);
	while (i >= 0 && ++after[i] == 0)
		i--;
	SIFT_INVARIANT(i >= 0, "no key follows the largest one");
}

/*
 * The deletes of the versions held, written to the partitions of the new table that hold them, under the lock of each: the rows are written first, so that the deletes find them. The
 * manifest is read for the keys of the deletes only, sorted, one run of them for each partition.
 */
static void
write_deletes(SiftTblRewrite *r)
{
	Relation	rel = r->bulk.rel;
	SiftPendDelRec *recs = palloc(sizeof(SiftPendDelRec) * r->ndead);
	uint8		hi[SIFT_BOUND_BYTES];
	SiftManifestRead mr;

	sift_stage_flush(rel);
	qsort(r->dead, r->ndead, sizeof(SiftTblDeadVersion), dead_cmp);
	key_after(r->dead[r->ndead - 1].key, hi);
	mr = sift_manifest_read_range(rel, r->dead[0].key, hi);
	for (int i = 0, j, m = 0; i < r->ndead; i = j)
	{
		SiftPartitionEntry e;
		bool		locked;
		BlockNumber blocked_slab;

		CHECK_FOR_INTERRUPTS();
		while (m + 1 < mr.n && memcmp(mr.entries[m + 1].key_lo, r->dead[i].key, SIFT_BOUND_BYTES) <= 0)
			m++;
		for (j = i; j < r->ndead && (m + 1 >= mr.n || memcmp(r->dead[j].key, mr.entries[m + 1].key_lo, SIFT_BOUND_BYTES) < 0); j++)
			recs[j - i] = r->dead[j].rec;
		locked = sift_l0_lock_range(rel, mr.entries[m].part_id, mr.entries[m].key_lo, m + 1 < mr.n ? mr.entries[m + 1].key_lo : NULL, &e);
		SIFT_INVARIANT(locked, "partition " UINT64_FORMAT " of the new table \"%s\" changed during its rewrite", mr.entries[m].part_id, RelationGetRelationName(rel));
		blocked_slab = sift_del_route(rel, e.part_id, e.key_lo, recs, j - i, &r->bulk.store->spec);
		sift_part_lock_release(rel, e.part_id, SIFT_PART_CHANGE, ExclusiveLock);
		sift_del_route_finish(rel, e.part_id, e.key_lo, &r->bulk.store->spec, blocked_slab);
	}
	r->recently_dead += r->ndead;
	r->ndead = 0;
	pfree(recs);
	pfree(mr.entries);
}

/* The versions a rewrite holds before it writes their deletes: a quarter of the maintenance budget, in one allocation */
static int
dead_versions_max(void)
{
	return (int) Max(Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4), MaxAllocSize) / sizeof(SiftTblDeadVersion), 64);
}

/* The command of a write of this transaction, which its later snapshots tell apart; 0 for any other's */
static CommandId
own_cid(TransactionId xid, CommandId cid)
{
	return TransactionIdIsCurrentTransactionId(xid) ? cid : 0;
}

static void
put_version(SiftTblRewrite *r, TupleTableSlot *slot, SiftRowState ins, TransactionId xmax, CommandId cmax)
{
	ItemPointerData tid;
	uint8		key[SIFT_BOUND_BYTES];
	bool		frozen = seen_by_all(r, ins.xmin);

	sift_tbl_f2_bulk_add(&r->bulk, slot, frozen ? FrozenTransactionId : ins.xmin, frozen ? 0 : own_cid(ins.xmin, ins.cmin), &tid, key);
	if (!TransactionIdIsValid(xmax))
	{
		r->live++;
		return;
	}
	if (r->ndead == r->maxdead)
		write_deletes(r);
	if (r->ndead == r->capdead)
	{
		r->capdead = Min(Max(r->capdead * 2, 64), r->maxdead);
		r->dead = r->dead != NULL ? repalloc(r->dead, sizeof(SiftTblDeadVersion) * r->capdead) : palloc(sizeof(SiftTblDeadVersion) * r->capdead);
	}
	memcpy(r->dead[r->ndead].key, key, SIFT_BOUND_BYTES);
	r->dead[r->ndead++].rec = (SiftPendDelRec) {.tid = sift_tbl_tid_pack(&tid),.xmax = xmax,.cmax = own_cid(xmax, cmax)};
}

/*
 * A snapshot may read the version of the row before the delta of writer: one of this transaction only at a command after the insert of a row it inserted (a delta of a subtransaction
 * may share the command of the insert), one of another transaction until every snapshot sees it, never one of the transaction that inserted the row (the others see the insert with its
 * deltas or nothing). The ids are compared as transactions, the snapshot before hides the writer's own id: the visibility of a delta asks for that one
 */
static bool
before_readable(const SiftTblRewrite *r, const SiftRowState *row, const SiftRowState *writer)
{
	if (TransactionIdIsCurrentTransactionId(writer->xmin))
		return !TransactionIdIsCurrentTransactionId(row->xmin) || writer->cmin > row->cmin;
	return !same_xact(writer->xmin, row->xmin) && !seen_by_all(r, writer->xmin);
}

/* The row the scan read, as the newest delta that committed made it, and the versions before it that a snapshot may still read; none of a row its inserter deleted, which no other snapshot sees */
static void
rewrite_row(SiftTblRewrite *r, TupleTableSlot *slot, const SiftF2Loc *loc)
{
	ItemPointerData at = slot->tts_tid;
	uint64		tid = sift_tbl_tid_pack(&at);
	SiftRowState rs = sift_row_state_at(r->old, tid, loc);
	TransactionId xmax = TransactionIdIsValid(rs.xmax) && (TransactionIdIsCurrentTransactionId(rs.xmax) || TransactionIdDidCommit(rs.xmax)) ? rs.xmax : InvalidTransactionId;
	SiftRowState ins;
	CommandId	curcid = FirstCommandId;

	CHECK_FOR_INTERRUPTS();
	if (TransactionIdIsValid(xmax) && (seen_by_all(r, xmax) || (same_xact(xmax, rs.xmin) && !TransactionIdIsCurrentTransactionId(xmax))))
	{
		r->vacuumed++;
		return;
	}
	ins = sift_row_version_at(r->old, tid, SnapshotAny, loc, rs);
	put_version(r, slot, ins, xmax, rs.cmax);
	r->nhide = 0;
	if (TransactionIdIsValid(xmax))
		hide_writer(r, xmax);
	while (before_readable(r, &rs, &ins))
	{
		SiftRowState replaced = ins;
		Snapshot	snap;
		bool		found;

		if (TransactionIdIsCurrentTransactionId(replaced.xmin))
			curcid = replaced.cmin;
		else
			hide_writer(r, replaced.xmin);
		snap = snapshot_before(r, curcid);
		found = table_tuple_fetch_row_version(r->old, &at, snap, r->before);
		SIFT_INVARIANT(found, "the version of (%u,%u) of \"%s\" before its delta of xid %u is gone",
					   ItemPointerGetBlockNumber(&at), ItemPointerGetOffsetNumber(&at), RelationGetRelationName(r->old), replaced.xmin);
		ins = sift_row_version_at(r->old, tid, snap, loc, rs);
		put_version(r, r->before, ins, replaced.xmin, replaced.cmin);
		pfree(snap);
	}
}

/* The versions of a Format 2 table, each row as its newest delta that committed made it, with the versions before it that a snapshot may still read */
static void
copy_versions(SiftTblRewrite *r)
{
	TableScanDesc scan = sift_table_beginscan(r->old, SnapshotAny, 0, NULL);
	TupleTableSlot *slot = table_slot_create(r->old, NULL);

	r->before = table_slot_create(r->old, NULL);
	while (table_scan_getnextslot(scan, ForwardScanDirection, slot))
	{
		SiftF2Loc	loc = sift_tbl_f2_scan_location(scan);

		rewrite_row(r, slot, &loc);
	}
	ExecDropSingleTupleTableSlot(r->before);
	ExecDropSingleTupleTableSlot(slot);
	table_endscan(scan);
}

/*
 * The versions of a table of any format that a snapshot may still read (SnapshotNonVacuumable), each with the inserter and the deleter its slot reads. The latest version a reader of this
 * transaction sees has no deleter: the last tombstone of a row may be a lock or an aborted delete.
 */
static void
copy_readable(SiftTblRewrite *r)
{
	SnapshotData readable;
	TableScanDesc scan;
	TupleTableSlot *slot = table_slot_create(r->old, NULL);
	bool		isnull;

	InitNonVacuumableSnapshot(readable, GlobalVisTestFor(r->old));
	scan = sift_table_beginscan(r->old, &readable, 0, NULL);
	while (table_scan_getnextslot(scan, ForwardScanDirection, slot))
	{
		SiftRowState ins = {.xmin = DatumGetTransactionId(slot_getsysattr(slot, MinTransactionIdAttributeNumber, &isnull)),
		.cmin = DatumGetCommandId(slot_getsysattr(slot, MinCommandIdAttributeNumber, &isnull))};
		bool		deleted = !table_tuple_satisfies_snapshot(r->old, slot, SnapshotSelf);

		CHECK_FOR_INTERRUPTS();
		put_version(r, slot, ins, deleted ? DatumGetTransactionId(slot_getsysattr(slot, MaxTransactionIdAttributeNumber, &isnull)) : InvalidTransactionId,
					deleted ? DatumGetCommandId(slot_getsysattr(slot, MaxCommandIdAttributeNumber, &isnull)) : 0);
	}
	ExecDropSingleTupleTableSlot(slot);
	table_endscan(scan);
}

/* The rows of OldTable that copy reads, written to NewTable in the layout of OldTable, with the deletes of the versions that ended */
static SiftTblRewrite
rewrite(Relation OldTable, Relation NewTable, TransactionId OldestXmin, void (*copy) (SiftTblRewrite *r))
{
	SiftTblRewrite r = {.old = OldTable,.oldest = OldestXmin,.maxdead = dead_versions_max()};

	sift_tbl_f2_adopt_layout(NewTable, sift_f2_store_open(NewTable), sift_f2_store_open(OldTable));
	sift_tbl_f2_bulk_begin(&r.bulk, NewTable);
	copy(&r);
	if (r.ndead > 0)
		write_deletes(&r);
	sift_tbl_f2_bulk_end(&r.bulk);
	if (r.dead != NULL)
		pfree(r.dead);
	if (r.hide != NULL)
		pfree(r.hide);
	return r;
}

/* sift.upgrade_table: the rows of a table of any format, as the rewrite of CLUSTER keeps them */
double
sift_tbl_f2_rewrite_rows(Relation OldTable, Relation NewTable, TransactionId OldestXmin)
{
	SiftTblRewrite r = rewrite(OldTable, NewTable, OldestXmin, copy_readable);

	return r.live + r.recently_dead;
}

/* A Format 1 table has no column deltas to walk: its versions are the ones its slots read */
void
sift_tbl_f2_relation_copy_for_cluster(Relation OldTable, Relation NewTable, Relation OldIndex pg_attribute_unused(), bool use_sort pg_attribute_unused(), TransactionId OldestXmin,
									  SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xid_cutoff, MultiXactId *multi_cutoff, double *num_tuples, double *tups_vacuumed, double *tups_recently_dead)
{
	SiftTblRewrite r = rewrite(OldTable, NewTable, OldestXmin, sift_tbl_ops(OldTable)->format_major == SIFT_FORMAT2_MAJOR ? copy_versions : copy_readable);

	*xid_cutoff = OldestXmin;
	*multi_cutoff = GetOldestMultiXactId();
	*num_tuples = r.live + r.recently_dead;
	*tups_vacuumed = r.vacuumed;
	*tups_recently_dead = r.recently_dead;
}

/* ---- index builds ---- */

double
sift_tbl_f2_index_build_range_scan(Relation table_rel, Relation index_rel, struct IndexInfo *index_info, bool allow_sync, bool anyvisible pg_attribute_unused(), bool progress,
								   BlockNumber start_blockno, BlockNumber numblocks, IndexBuildCallback callback, void *callback_state, TableScanDesc scan)
{
	EState	   *estate = CreateExecutorState();
	ExprContext *econtext = GetPerTupleExprContext(estate);
	TupleTableSlot *slot = table_slot_create(table_rel, NULL);
	ExprState  *predicate = ExecPrepareQual(index_info->ii_Predicate, estate);
	SnapshotData any_snapshot;
	Snapshot	snapshot = &any_snapshot;
	bool		own_scan = scan == NULL;
	bool		judge_alive = !index_info->ii_Concurrent && (index_info->ii_Unique || index_info->ii_ExclusionOps != NULL);
	int64		reltuples = 0;
	int64		reported = 0;
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];

	econtext->ecxt_scantuple = slot;
	InitNonVacuumableSnapshot(any_snapshot, GlobalVisTestFor(table_rel));
	if (own_scan)
	{
		if (index_info->ii_Concurrent)
			snapshot = RegisterSnapshot(GetTransactionSnapshot());
		SIFT_POINT("sift-tbl-index-build-snapshot");
		scan = table_beginscan_strat(table_rel, snapshot, 0, NULL, true, allow_sync);
		if (start_blockno != 0 || numblocks != InvalidBlockNumber)
		{
			ItemPointerData lo,
						hi;

			ItemPointerSet(&lo, start_blockno, FirstOffsetNumber);
			ItemPointerSet(&hi, numblocks == InvalidBlockNumber ? MaxBlockNumber : start_blockno + numblocks - 1, MaxOffsetNumber);
			sift_tbl_f2_scan_set_tidrange(scan, &lo, &hi);
		}
	}
	else if (scan->rs_snapshot->snapshot_type == SNAPSHOT_ANY)
		sift_tbl_f2_scan_set_snapshot(scan, &any_snapshot);
	if (judge_alive)
		sift_tbl_f2_scan_judge_alive(scan, SnapshotSelf);
	progress = (progress || scan->rs_parallel != NULL) && index_rel->rd_rel->relam != sift_catalog()->am;
	while (table_scan_getnextslot(scan, ForwardScanDirection, slot))
	{
		CHECK_FOR_INTERRUPTS();
		reltuples++;
		if (progress && reltuples - reported == SIFT_TBL_PROGRESS_ROWS)
		{
			pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, reltuples - reported);
			reported = reltuples;
		}
		MemoryContextReset(econtext->ecxt_per_tuple_memory);
		if (predicate != NULL && !ExecQual(predicate, econtext))
			continue;
		FormIndexDatum(index_info, slot, estate, values, isnull);
		callback(index_rel, &slot->tts_tid, values, isnull, !judge_alive || sift_tbl_f2_scan_row_alive(scan), callback_state);
	}
	if (progress && reltuples > reported)
		pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, reltuples - reported);
	/* a column delta changed a row in place, as a HOT update of a heap: the index misses the old value a snapshot older than the delta reads (a broken HOT chain) */
	if (!index_info->ii_Concurrent && sift_tbl_f2_scan_saw_col_delta(scan))
		index_info->ii_BrokenHotChain = true;
	table_endscan(scan);
	if (own_scan && index_info->ii_Concurrent)
		UnregisterSnapshot(snapshot);
	ExecDropSingleTupleTableSlot(slot);
	FreeExecutorState(estate);
	index_info->ii_ExpressionsState = NIL;
	index_info->ii_PredicateState = NULL;
	return reltuples;
}

static uint64
validate_window_bit(BlockNumber from, ItemPointer tid)
{
	return (uint64) (ItemPointerGetBlockNumber(tid) - from) * SIFT_TBL_ROWS_PER_VBLOCK + ItemPointerGetOffsetNumber(tid) - FirstOffsetNumber;
}

void
sift_tbl_f2_index_validate_scan(Relation table_rel, Relation index_rel, struct IndexInfo *index_info, Snapshot snapshot, struct ValidateIndexState *state)
{
	if (sift_am_is_derived(sift_derived_kind(index_rel->rd_rel->relam)))
	{
		const SiftDerivedOps *ops = sift_derived_ops(index_rel);

		if (ops->validate_concurrent != NULL)
			ops->validate_concurrent(index_rel);
		return;
	}
	TableScanDesc scan = sift_table_beginscan(table_rel, snapshot, 0, NULL);
	TupleTableSlot *slot = table_slot_create(table_rel, NULL);
	EState	   *estate = CreateExecutorState();
	ExprContext *econtext = GetPerTupleExprContext(estate);
	ExprState  *predicate = ExecPrepareQual(index_info->ii_Predicate, estate);
	uint64		nblocks = sift_tbl_f2_nvblocks(table_rel);
	/* One bit per virtual address while PostgreSQL's full-budget index sort is read. */
	Size		budget = Min((uint64) sift_mem_maint_kb() * 1024 / 3, MaxAllocSize);
	uint64		step = Max(Min(nblocks, budget * UINT64CONST(8) / SIFT_TBL_ROWS_PER_VBLOCK), 1);
	Size		bytes = (step * SIFT_TBL_ROWS_PER_VBLOCK + 7) / 8;
	uint8	   *present = palloc(bytes);
	Datum		idx_val;
	bool		idx_null;
	bool		have_idx = tuplesort_getdatum(state->tuplesort, true, false, &idx_val, &idx_null, NULL);
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];

	econtext->ecxt_scantuple = slot;
	for (uint64 from = 0; from < nblocks;)
	{
		uint64		first = have_idx ? (uint64) DatumGetInt64(idx_val) >> 16 : nblocks;
		uint64		to = first > from ? first : Min(from + step, nblocks);
		ItemPointerData lo, hi;

		ItemPointerSet(&lo, (BlockNumber) from, FirstOffsetNumber);
		ItemPointerSet(&hi, (BlockNumber) (to - 1), SIFT_TBL_ROWS_PER_VBLOCK);
		if (first == from)
			memset(present, 0, bytes);
		while (have_idx && DatumGetInt64(idx_val) < (to << 16))
		{
			ItemPointerData tid;
			uint64		bit;

			itemptr_decode(&tid, DatumGetInt64(idx_val));
			bit = validate_window_bit((BlockNumber) from, &tid);
			present[bit / 8] |= 1 << (bit % 8);
			have_idx = tuplesort_getdatum(state->tuplesort, true, false, &idx_val, &idx_null, NULL);
		}
		sift_tbl_f2_validate_window(scan, &lo, &hi);
		while (table_scan_getnextslot(scan, ForwardScanDirection, slot))
		{
			uint64		bit = validate_window_bit((BlockNumber) from, &slot->tts_tid);

			CHECK_FOR_INTERRUPTS();
			state->htups += 1;
			if (first == from && (present[bit / 8] & (1 << (bit % 8))))
				continue;
			MemoryContextReset(econtext->ecxt_per_tuple_memory);
			if (predicate != NULL && !ExecQual(predicate, econtext))
				continue;
			FormIndexDatum(index_info, slot, estate, values, isnull);
			SIFT_POINT("sift-tbl-validate-insert");
			index_insert(index_rel, values, isnull, &slot->tts_tid, table_rel, index_info->ii_Unique ? UNIQUE_CHECK_YES : UNIQUE_CHECK_NO, false, index_info);
			state->tups_inserted += 1;
		}
		from = to;
	}
	pfree(present);
	table_endscan(scan);
	ExecDropSingleTupleTableSlot(slot);
	FreeExecutorState(estate);
	index_info->ii_ExpressionsState = NIL;
	index_info->ii_PredicateState = NULL;
}

#include "postgres.h"

#include "access/transam.h"
#include "commands/vacuum.h"
#include "mb/pg_wchar.h"
#include "storage/lmgr.h"
#include "storage/lock.h"

#include "col/f2/compact/compact.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/l0/slab.h"
#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/scope.h"
#include "col/f2/vacuum/run.h"
#include "core/compat.h"
#include "core/derived.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/inspect.h"
#include "core/f2/manifest/walk.h"
#include "core/granule_rows.h"
#include "core/horizon.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/ops.h"
#include "core/popcount.h"
#include "core/shm/lease.h"
#include "core/sql/inspect_ops.h"
#include "table/f2/tbl.h"
#include "table/f2/col_delta/col_delta.h"

SiftF2Free
sift_f2_inspect_free(Relation rel)
{
	SiftFsmStats st = sift_fsm_stats_fast(rel);
	SiftF2Free free = {.quarantine_blocks = st.quarantine_blocks, .struct_pending_blocks = st.struct_pending_blocks,
		.quarantine_extents = st.quarantine_extents, .meta_free_blocks = st.meta_free, .tail_blocks = st.tail_blocks};

	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
	{
		free.reusable_blocks += st.class_blocks[k];
		free.reusable_extents += st.class_extents[k];
		if (st.class_extents[k] > 0)
			free.largest_extent = SIFT_FSM_CLASS_BLOCKS(k);
	}
	return free;
}

typedef struct InspectPartitions
{
	SiftF2Counts count;
	bool read_lists;
	SiftF2PartitionFn visit;
	void *arg;
	MemoryContext scratch;
} InspectPartitions;

static bool
inspect_partition(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tail, uint64 version pg_attribute_unused(), void *arg)
{
	InspectPartitions *p = arg;
	MemoryContext old;
	int			n;
	SiftPartDesc *parts;
	bool		more;

	p->count.parts += e->nparts;
	p->count.slabs += BlockNumberIsValid(tail->l0_head);
	if (!p->read_lists)
		return false;
	old = MemoryContextSwitchTo(p->scratch);
	parts = sift_manifest_read_parts(rel, e, &n);
	more = p->visit == NULL || p->visit(rel, e, tail, parts, n, p->arg);
	MemoryContextSwitchTo(old);
	MemoryContextReset(p->scratch);
	return !more;
}

SiftF2Counts
sift_f2_inspect_partitions(Relation rel, bool read_lists, SiftF2PartitionFn visit, void *arg)
{
	InspectPartitions p = {.read_lists = read_lists, .visit = visit, .arg = arg};
	SiftStructRead read;
	bool guarded = sift_horizon_read_guard(rel);

	if (read_lists)
		p.scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift inspect partition");
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		SiftManifestWalk walk = sift_manifest_walk_open(&read);

		p.count.partitions = walk.npartitions;
		(void) sift_manifest_walk_partitions(&walk, inspect_partition, &p);
		sift_manifest_walk_close(&walk);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
		sift_horizon_read_unguard(rel, guarded);
	}
	PG_END_TRY();
	if (p.scratch != NULL)
		MemoryContextDelete(p.scratch);
	return p.count;
}

bool
sift_f2_maintenance_busy(Relation rel)
{
	LOCKTAG		tag;
	LOCKTAG		reltag;
	SiftMaintShmem *m = sift_maint_table();

	if (m != NULL && sift_maint_rel_claimed(m, MyDatabaseId, RelationGetRelid(rel)))
		return true;
	SET_LOCKTAG_RELATION(reltag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId);
	SET_LOCKTAG_PAGE(tag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId, SIFT_F2_MAINT_LOCK_BLKNO);
	return sift_inspect_lock_busy(&reltag, ShareUpdateExclusiveLock) || sift_inspect_lock_busy(&tag, ExclusiveLock);
}

typedef struct ScopeCowDeadAcc
{
	bool		done;
	uint64		dead_bytes;
	uint64		total_bytes;
} ScopeCowDeadAcc;

static void
scope_cow_dead_visit(Relation rel, uint64 part_id, const SiftPartDesc *part, void *arg)
{
	ScopeCowDeadAcc *acc = arg;

	(void) part_id;
	if (acc->done)
		return;
	acc->done = true;
	sift_scope_cow_dead_bytes(rel, part, &acc->dead_bytes, &acc->total_bytes);
}

/* sift_col and sift_table of Format 2.0: the metapage, the allocator and the manifest */
static void
space_f2(const SiftApiRel *r, SiftApiSpace *s)
{
	bool		derived = sift_api_am_is_derived(r->am);
	bool		guarded = derived && sift_horizon_read_guard(r->rel);
	SiftColMetaPageData meta = sift_col_meta_read(r->rel);
	SiftF2Free st = sift_f2_inspect_free(r->rel);
	ScopeCowDeadAcc cow = {0};

	s->has_largest = true;
	s->reusable_blocks = st.reusable_blocks;
	s->largest_free_extent = st.largest_extent;
	s->free_extents = st.reusable_extents + st.quarantine_extents + st.struct_pending_blocks;
	s->struct_pending_blocks = st.struct_pending_blocks;
	s->pending_blocks = st.quarantine_blocks + st.struct_pending_blocks;
	s->tail_blocks = (int64) sift_fsm_tail_blocks_fast(r->rel, meta.high_water, (BlockNumber) s->relation_blocks);
	s->free_blocks = s->reusable_blocks + s->pending_blocks;
	s->high_water = sift_fsm_effective_high_water(r->rel, meta.high_water, (BlockNumber) s->relation_blocks);
	s->used_blocks = sift_f2_used_blocks((BlockNumber) s->high_water, (BlockNumber) s->relation_blocks, (uint64) s->free_blocks);
	s->parts = derived ? sift_derived_inspect_parts(r->rel, &meta, r->am == SIFT_API_SCOPE ? scope_cow_dead_visit : NULL, &cow) :
		(int32) sift_f2_inspect_partitions(r->rel, false, NULL, NULL).parts;
	if (cow.dead_bytes > 0)
	{
		const int64 dead_blocks = Min(s->used_blocks, (int64) (cow.dead_bytes / BLCKSZ));

		s->free_blocks += dead_blocks;
		s->used_blocks -= dead_blocks;
	}
	sift_horizon_read_unguard(r->rel, guarded);
	s->rows = (int64) meta.total_rows;
	s->dead_rows = (int64) meta.total_dead;
	s->bytes = (int64) meta.total_bytes;
	s->last_shrink = meta.last_shrink_at;
	s->shrink_blocked_by = sift_api_shrink_blocked_by(sift_fsm_shrink_block(r->rel, meta.shrink_blocked));
	if (r->am == SIFT_API_TABLE)
	{
		uint64		used = Min(meta.next_vblock, sift_lease_vblock_cursor(&r->rel->rd_locator));

		s->has_vblocks = true;
		/* the blocks the lease slot of the file handed out, not the chunk Block 0 gave the slot */
		s->vblocks_left = (int64) MaxBlockNumber - (int64) Min(used, (uint64) MaxBlockNumber);
	}
	sift_inspect_set_busy(s, sift_f2_maintenance_busy(r->rel));
}

/* the bytes of the sections that hold the pre-aggregates of a part of Format 2.0 */
static uint64
preagg_bytes(const SiftPart *part)
{
	uint64		n = 0;

	for (int i = 0; i < part->hdr.nsec; i++)
		switch (part->secdir[i].tag)
		{
			case SEC_DERIVED_LIST:
			case SEC_LOOKUP_DEPS:
			case SEC_LOOKUP_RAW_CUBE:
			case SEC_LOOKUP_ROUTE:
			case SEC_PREAGG_CONTRIB:
			case SEC_PREAGG_CELL_COUNTS:
			case SEC_PREAGG:
			case SEC_PREAGG_SUPER:
			case SEC_PREAGG_ROLLUP:
			case SEC_PREAGG_EXCEPT:
				n += part->secdir[i].len;
		}
	return n;
}

static void
emit_part(Relation rel, uint64 part_id, const SiftPartDesc *d, void *arg)
{
	PartRow	   *row = arg;
	SiftPart   *part = sift_part_open_desc(rel, d, (uint32) part_id);

	part_row_begin(row, sift_part_section(part, SEC_SCOPE_COW_EM) != NULL ? "scope_entity_month" :
				   sift_part_section(part, SEC_SCOPE_COW_MM) != NULL ? "scope_monthmap" :
				   sift_part_section(part, SEC_SCOPE_COW_CHUNK) != NULL ? "scope_chunk" : "immutable");
	part_row_set(row, PC_PART_ID, Int64GetDatum((int64) part_id));
	part_row_set(row, PC_PART_GEN, Int64GetDatum((int64) d->part_gen));
	part_row_set(row, PC_LEVEL, Int16GetDatum((int16) d->level));
	part_row_set(row, PC_ROWS, Int64GetDatum((int64) d->nrows));
	part_row_set(row, PC_DEAD_ROWS, Int64GetDatum((int64) sift_dv_part_ndead(rel, d)));
	part_row_set(row, PC_BYTES, Int64GetDatum((int64) d->nbytes));
	part_row_set(row, PC_GRANULES, Int32GetDatum((int32) part->hdr.ngranules));
	part_row_set(row, PC_EXTENTS, Int32GetDatum((int32) part->hdr.total_extents));
	part_row_set(row, PC_HAS_DV, BoolGetDatum(d->dv_blk != InvalidBlockNumber));
	part_row_set(row, PC_UNFROZEN, BoolGetDatum((d->flags & SIFT_PART_FLAG_UNFROZEN) != 0));
	part_row_set(row, PC_MIN_XID, TransactionIdGetDatum(XidFromFullTransactionId(d->min_xid)));
	part_row_set(row, PC_MAX_XID, TransactionIdGetDatum(XidFromFullTransactionId(d->max_xid)));
	part_row_set(row, PC_PREAGG_BYTES, Int64GetDatum((int64) preagg_bytes(part)));
	part_row_emit(row);
}

static bool
emit_partition(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tail, const SiftPartDesc *pd, int np, void *arg)
{
	PartRow	   *row = arg;

	for (int p = 0; p < np; p++)
		emit_part(rel, e->part_id, &pd[p], row);
	if (BlockNumberIsValid(tail->l0_head))
	{
		part_row_begin(row, "buffer");
		part_row_set(row, PC_PART_ID, Int64GetDatum((int64) e->part_id));
		part_row_set(row, PC_PART_GEN, Int64GetDatum(0));
		part_row_set(row, PC_LEVEL, Int16GetDatum(0));
		part_row_emit(row);
	}
	return true;
}

static void
parts_f2(PartRow *row, Relation rel)
{
	if (sift_am_oid_is_derived(rel->rd_rel->relam))
	{
		bool		guarded = sift_horizon_read_guard(rel);
		SiftColMetaPageData meta = sift_col_meta_read(rel);

		sift_derived_inspect_parts(rel, &meta, emit_part, row);
		sift_horizon_read_unguard(rel, guarded);
	}
	else
		(void) sift_f2_inspect_partitions(rel, true, emit_partition, row);
}

/* What a Format 2.0 relation holds, from the manifest and the headers of its parts */
typedef enum Due
{
	DUE_NONE,
	DUE_SLAB_FLUSH,
	DUE_PEND_DEL,
	DUE_COL_DELTA_FOLD,
	DUE_L0_COMPACT,
	DUE_DEAD_REWRITE,
	DUE_PEND_DEL_SHORT,
	DUE_SCOPE_REFRESH,
	DUE_SPLIT,
	DUE_MERGE,
	DUE_TAIL_SHRINK
} Due;

static const char *const due_names[] = {
	[DUE_NONE] = NULL,
	[DUE_SLAB_FLUSH] = "slab_flush",
	[DUE_PEND_DEL] = "pend_del",
	[DUE_COL_DELTA_FOLD] = "col_delta_fold",
	[DUE_L0_COMPACT] = "l0_compact",
	[DUE_DEAD_REWRITE] = "dead_rewrite",
	[DUE_PEND_DEL_SHORT] = "pend_del",
	[DUE_SCOPE_REFRESH] = "scope_refresh",
	[DUE_SPLIT] = "split",
	[DUE_MERGE] = "merge",
	[DUE_TAIL_SHRINK] = "tail_shrink"
};

typedef struct F2Tally
{
	int32		l0_parts;
	int32		l1_parts;
	int32		l2_parts;
	int32		hot_parts;
	int32		cold_parts;
	int32		scopes;
	int32		stale_scopes;
	int64		granules;
	int64		dirty_granules;
	int64		dirty_rows;
	int64		data_bytes;
	int64		skip_bytes;
	int64		scope_bytes;
	int64		slack_bytes;
	Due			due;
	bool		l0_crowded;
} F2Tally;

/* A reason noted already comes before d in the Due order: noting d would change nothing */
static bool
due_ranked(const F2Tally *t, Due d)
{
	return t->due != DUE_NONE && t->due < d;
}

static void
due_note(F2Tally *t, Due d)
{
	if (t->due == DUE_NONE || d < t->due)
		t->due = d;
}

/* The stream of a part by its section directory: the granules, the skipping indexes, and the pages of the stream left over by the sections as slack */
static void
part_sizes(const SiftPart *part, F2Tally *t)
{
	uint64		counted = 0;

	for (int i = 0; i < part->hdr.nsec; i++)
	{
		const SiftSecDirEntry *s = &part->secdir[i];

		if (s->flags & SIFT_SEC_FLAG_INLINE)
			continue;
		counted += s->len;
		if (s->tag == SEC_GRANULES)
			t->data_bytes += s->len;
		else if (s->tag == SEC_SKIP_INDEX)
			t->skip_bytes += s->len;
	}
	t->slack_bytes += (int64) (SIFT_PAYLOAD_PAGES(part->hdr.stream_bytes) * BLCKSZ - counted);
	t->granules += part->hdr.ngranules;
}

static int
pend_del_pages(Relation rel, uint64 part_id, BlockNumber pd_head)
{
	int			n,
				npages;
	BlockNumber *pages;

	pfree(sift_pend_del_read(rel, part_id, pd_head, &n, &pages, &npages));
	pfree(pages);
	return npages;
}

/* Each reason is noted only when it outranks the one noted already (due_note keeps the first of the Due order): the plans that cost a scan of the parts of the partition are made only for a reason that could still win */
static void
partition_due(F2Tally *t, Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, const SiftPartDesc *pd, int np)
{
	int			ngroups = 0,
				ncand = 0;
	bool		has_l0 = false;

	if (tv->l0_head != InvalidBlockNumber)
		due_note(t, DUE_SLAB_FLUSH);
	if (tv->pd_head != InvalidBlockNumber)
		due_note(t, pend_del_pages(rel, e->part_id, tv->pd_head) >= SIFT_PEND_DEL_FOLD_PAGES ? DUE_PEND_DEL : DUE_PEND_DEL_SHORT);
	if (tv->has_col_delta && sift_f2_fold_due(rel, tv->col_delta, e->total_bytes))
		due_note(t, DUE_COL_DELTA_FOLD);
	if (e->flags & SIFT_PARTENTRY_SPLITTING)
		due_note(t, DUE_SPLIT);
	if (np == 0)
		return;
	for (int p = 0; p < np; p++)
		has_l0 |= pd[p].level == 0;
	if (!due_ranked(t, has_l0 ? DUE_L0_COMPACT : DUE_MERGE))
	{
		SiftCompactCut cut = sift_col_is_index(rel) ? sift_f2_rel_cut(sift_f2_rel(rel)) : sift_f2_store_cut(sift_f2_store_open(rel));

		(void) sift_compact_plan_chained_cut(pd, np, UINT64_MAX, &cut, &(SiftCompactChain) {.l0_crowded = t->l0_crowded,.rel = rel,.part_id = e->part_id}, &ngroups);
		if (ngroups > 0)
			due_note(t, has_l0 ? DUE_L0_COMPACT : DUE_MERGE);
	}
	if (!due_ranked(t, DUE_DEAD_REWRITE))
	{
		(void) sift_compact_candidates(pd, np, &ncand);
		if (ncand > 0)
			due_note(t, DUE_DEAD_REWRITE);
	}
}

/* What waits for a flush or a fold: the rows of the slab, and the deletes of the pending chain (the successor record of an UPDATE is not one) */
static int64
partition_dirty_rows(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint32 *slab_rows)
{
	int64		dirty = 0;
	uint32		srows = 0;

	if (tv->l0_head != InvalidBlockNumber)
	{
		srows = sift_l0_slab_rows(rel, e->part_id, tv->l0_head);
		dirty += (int64) srows;
	}
	*slab_rows = srows;
	if (tv->pd_head != InvalidBlockNumber)
	{
		int			n;
		SiftPendDelRec *recs = sift_pend_del_read_live(rel, e->part_id, tv->pd_head, &n);

		for (int i = 0; i < n; i++)
			dirty += (recs[i].tid & SIFT_PD_TID_SUCC) == 0;
		pfree(recs);
	}
	return dirty;
}

static SiftPendDelIndex *
partition_pend_index(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv)
{
	int			n;
	SiftPendDelRec *recs;
	uint64	   *tids;
	int			ntids = 0;
	SiftPendDelIndex *px;

	if (tv->pd_head == InvalidBlockNumber)
		return NULL;
	recs = sift_pend_del_read_live(rel, e->part_id, tv->pd_head, &n);
	tids = palloc(Max(n, 1) * sizeof(uint64));
	for (int i = 0; i < n; i++)
		if ((recs[i].tid & SIFT_PD_TID_SUCC) == 0)
			tids[ntids++] = recs[i].tid & SIFT_PD_TID_MASK;
	px = ntids > 0 ? sift_pdel_idx_build(tids, ntids) : NULL;
	pfree(tids);
	pfree(recs);
	return px;
}

static uint32
part_dirty_granules(Relation rel, const SiftPartDesc *d, const SiftPart *part, const SiftPendDelIndex *pend_px)
{
	uint32		ng = part != NULL ? part->hdr.ngranules : d->ngranules;
	bool		pend_hits = pend_px != NULL && !sift_part_tid_excludes(d, pend_px->tid_min, pend_px->tid_max);

	if (ng == 0)
		return 0;
	if (d->level == 0)
		return ng;
	if (d->dv_blk == InvalidBlockNumber && !pend_hits)
		return 0;
	if (!pend_hits)
		return sift_dv_dirty_granules(rel, d, NULL, ng, NULL);
	{
		uint32		words = (ng + 63) / 64;
		uint64	   *bits = palloc0(words * sizeof(uint64));
		uint32		dirty = 0;

		if (d->dv_blk != InvalidBlockNumber)
		{
			uint16	   *grows = NULL;

			if (d->dv_nblocks > 1 && part != NULL)
			{
				const SiftGranuleDesc *dir = sift_part_granule_dir(rel, part);

				grows = palloc(ng * sizeof(uint16));
				for (uint32 g = 0; g < ng; g++)
					grows[g] = dir[g].nrows;
			}
			(void) sift_dv_dirty_granules(rel, d, grows, ng, bits);
			if (grows != NULL)
				pfree(grows);
		}
		if (ng == 1)
			bits[0] |= 1;
		else if (part != NULL)
		{
			uint64		len;
			const SiftTidIndexEntry *tix = sift_part_read_section(rel, part, SEC_TID_INDEX, &len);

			if (tix != NULL && len == (uint64) ng * sizeof(*tix))
				for (uint32 g = 0; g < ng; g++)
					if (!(bits[g >> 6] & (UINT64CONST(1) << (g & 63))) && sift_pdel_idx_may_hit_granule(pend_px, &tix[g]))
						bits[g >> 6] |= UINT64CONST(1) << (g & 63);
		}
		for (uint32 w = 0; w < words; w++)
			dirty += sift_pc64(bits[w]);
		pfree(bits);
		return dirty;
	}
}

static bool
tally_partition(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tail, const SiftPartDesc *pd, int np, void *arg)
{
	F2Tally	   *t = arg;
	SiftPendDelIndex *pend_px;
	uint32		slab_rows = 0, hot_parts = 0;

	pend_px = partition_pend_index(rel, e, tail);
	t->dirty_rows += partition_dirty_rows(rel, e, tail, &slab_rows);
	if (slab_rows > 0)
		t->dirty_granules += (int64) ((slab_rows + SIFT_GRANULE_ROWS - 1) / SIFT_GRANULE_ROWS);
	for (int p = 0; p < np; p++)
	{
		SiftPart   *part = NULL;

		t->l0_parts += pd[p].level == 0;
		t->l1_parts += pd[p].level == 1;
		t->l2_parts += pd[p].level >= 2;
		hot_parts += (pd[p].flags & SIFT_PART_FLAG_TIME_HOT) != 0;
		t->cold_parts += (pd[p].flags & SIFT_PART_FLAG_TIME_COLD) != 0;
		if (!(pd[p].ext_flags & SIFT_PART_EXT_REMOTE))
		{
			part = sift_part_open_desc(rel, &pd[p], (uint32) e->part_id);
			part_sizes(part, t);
		}
		t->dirty_granules += part_dirty_granules(rel, &pd[p], part, pend_px);
	}
	t->hot_parts += Min(hot_parts, (uint32) PG_UINT16_MAX);
	sift_pdel_idx_free(pend_px);
	partition_due(t, rel, e, tail, pd, np);
	return true;
}

static void
tally_scopes(const SiftApiRel *r, const SiftColMetaPageData *meta, F2Tally *t)
{
	int			nref;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(r->rel, meta, &nref);
	bool		current;

	for (int i = 0; i < nref; i++)
	{
		if (!(refs[i].flags & SIFT_SCOPEREF_ACTIVE) || refs[i].header_blk == InvalidBlockNumber)
			continue;
		t->scopes++;
		t->scope_bytes += (int64) sift_part_open(r->rel, refs[i].header_blk, refs[i].meta_gen, 0)->hdr.stream_bytes;
		if (sift_f2_scope_current_nowait(r->rel, refs[i].scope_ord, &current) && !current)
		{
			t->stale_scopes++;
			due_note(t, DUE_SCOPE_REFRESH);
		}
	}
}

static void
fill_shm(StatusRow *row, Relation rel, uint64 version)
{
	(void) rel;
	(void) version;
	put_bool(row, ST_SHM_MANIFEST_CACHED, false);
	put_i64(row, ST_SHM_MANIFEST_BYTES, 0);
}

static void
fill_f2(StatusRow *row, const SiftApiRel *r, const SiftApiSpace *sp)
{
	SiftColMetaPageData meta = sift_col_meta_read(r->rel);
	F2Tally		t = {.l0_crowded = sift_f2_l0_crowded(r->rel)};
	SiftF2Counts count = sift_f2_inspect_partitions(r->rel, true, tally_partition, &t);
	int64		size = sp->relation_blocks * BLCKSZ;
	int64		free_bytes = sp->free_blocks * BLCKSZ;

	tally_scopes(r, &meta, &t);
	if ((meta.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) &&
		sp->reusable_blocks >= SIFT_TAIL_SHRINK_MIN_BLOCKS && sp->reusable_blocks * 100 >= (int64) SIFT_TAIL_SHRINK_FREE_PCT * sp->high_water &&
		(sp->tail_blocks > 0 || sp->relation_blocks > sp->high_water))
		due_note(&t, DUE_TAIL_SHRINK);
	put_i64(row, ST_DATA_BYTES, t.data_bytes);
	put_i64(row, ST_META_BYTES, Max(0, size - t.data_bytes - t.scope_bytes - t.skip_bytes - free_bytes - t.slack_bytes));
	put_i64(row, ST_SCOPE_BYTES, t.scope_bytes);
	put_i64(row, ST_SKIP_BYTES, t.skip_bytes);
	put_i64(row, ST_SLACK_BYTES, t.slack_bytes);
	put_percent(row, ST_UTIL_PCT, size - free_bytes - t.slack_bytes, size);
	put_i32(row, ST_PARTITIONS, (int32) count.partitions);
	put_i32(row, ST_L0_SLABS, (int32) count.slabs);
	put_i32(row, ST_L0_PARTS, t.l0_parts);
	put_i32(row, ST_L1_PARTS, t.l1_parts);
	put_i32(row, ST_L2_PARTS, t.l2_parts);
	put_i32(row, ST_HOT_PARTS, t.hot_parts);
	put_i32(row, ST_COLD_PARTS, t.cold_parts);
	put_i64(row, ST_GRANULES, t.granules);
	put_i64(row, ST_DIRTY_ROWS, t.dirty_rows);
	put(row, ST_SCOPES, Int16GetDatum((int16) t.scopes));
	if (t.due != DUE_NONE)
		put_text(row, ST_MAINT_DUE, due_names[t.due]);
	put_i32(row, ST_MAINT_FAILURES, (int32) meta.failures_consec);
	put_ts(row, ST_LAST_MAINT_AT, meta.maint_ok_at);
	fill_shm(row, r->rel, meta.manifest_version);
	put_i64(row, ST_DIRTY_GRANULES, t.dirty_granules);
	put(row, ST_STALE_SCOPES, Int16GetDatum((int16) t.stale_scopes));
	put_i64(row, ST_STRUCT_PENDING_BLOCKS, sp->struct_pending_blocks);
}

/* What a step of Format 2.0 changed in the manifest: the dead rows and the parts counted by the metapage and the manifest */
typedef struct F2Shape
{
	uint64		dead;
	SiftF2Counts count;
	int64		blocks;
} F2Shape;

static F2Shape
f2_shape(Relation rel)
{
	return (F2Shape) {sift_col_meta_read(rel).total_dead, sift_f2_inspect_partitions(rel, false, NULL, NULL), RelationGetNumberOfBlocks(rel)};
}

static void
f2_result(const F2Shape *before, const F2Shape *after, MaintainResult *res)
{
	res->blocks_before = before->blocks;
	res->blocks_after = after->blocks;
	res->dead_rows = before->dead > after->dead ? (int64) (before->dead - after->dead) : 0;
	res->promoted = (int32) Max(0, before->count.slabs - after->count.slabs);
	res->merged = (int32) Max(0, before->count.parts + res->promoted - after->count.parts);
}

/* A format 2 metapage keeps the flag in state_flags, under the checksum of its struct: one generic WAL record stamps it (and first-cause diagnosis) and seals the page again */
static void
stamp_flag(Relation index, int sqlerrcode, const char *reason)
{
	Buffer		buf = sift_col_meta_lock(index, BUFFER_LOCK_EXCLUSIVE);
	SiftXlog	x = sift_xlog_start(index);
	Page		page = sift_xlog_register(&x, buf, 0);
	SiftColMetaPageData *m = SIFT_COL_META(page);

	m->state_flags |= SIFT_META_FLAG_QUARANTINED;
	if (sqlerrcode != 0 || (reason != NULL && reason[0] != '\0'))
	{
		m->state_flags |= SIFT_META_FLAG_QUARANTINE_INFO;
		m->maint_errcode = (uint32) sqlerrcode;
		memset(m->maint_errmsg, 0, sizeof(m->maint_errmsg));
		if (reason != NULL)
			memcpy(m->maint_errmsg, reason, pg_mbcliplen(reason, strlen(reason), sizeof(m->maint_errmsg) - 1));
	}
	sift_meta_seal(page, m->common.struct_size);
	sift_xlog_done(&x);
}

static void
maintain_f2(const SiftApiRel *r, MaintainResult *res, bool force)
{
	Relation	rel = r->rel;
	bool		col = r->am == SIFT_API_COL;
	Oid			heapoid = col ? rel->rd_index->indrelid : RelationGetRelid(rel);

	/* Format major 2 on a sift (BM25) index is a metapage that does not belong to this access method. The table path reads rd_amcache as a table header. */
	if (!col && r->am != SIFT_API_TABLE)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a sift_col index or a sift_table", RelationGetRelationName(rel))));
	F2Shape		before,
				after;

	if (col)
		sift_check_maintain(RelationGetRelid(rel));
	else
		sift_inspect_maintain_table_acl(rel);
	if (sift_f2_maintenance_busy(rel) || !sift_f2_maint_lock_try(rel))
	{
		res->busy = true;
		res->step = SIFT_MSTEP_BUSY;
		res->blocks_before = res->blocks_after = RelationGetNumberOfBlocks(rel);
		return;
	}
	if (!ConditionalLockRelationOid(heapoid, ShareUpdateExclusiveLock))
	{
		sift_f2_maint_lock_release(rel);
		res->busy = true;
		res->step = SIFT_MSTEP_BUSY;
		res->blocks_before = res->blocks_after = RelationGetNumberOfBlocks(rel);
		return;
	}
	before = f2_shape(rel);
	if (col)
	{
		IndexVacuumInfo info = {.index = rel};
		SiftMaintStep step = SIFT_MSTEP_DONE;

		(void) sift_f2_vacuum_run_step(&info, NULL, force ? SIFT_F2_VACUUM_MERGE_ALL : SIFT_F2_VACUUM_MAINTAIN, &step);
		res->step = step;
	}
	else
	{
		VacuumParams params = {
			.options = VACOPT_VACUUM | (force ? VACOPT_FREEZE | VACOPT_DISABLE_PAGE_SKIPPING : 0),
			.freeze_min_age = force ? 0 : -1,
			.freeze_table_age = force ? 0 : -1,
			.multixact_freeze_min_age = force ? 0 : -1,
			.multixact_freeze_table_age = force ? 0 : -1,
			.SIFT_VACPARAM_LOG_MIN_DURATION = -1,
			.index_cleanup = VACOPTVALUE_ENABLED,
			.truncate = VACOPTVALUE_ENABLED
		};

		sift_tbl_f2_vacuum(rel, &params, GetAccessStrategy(BAS_VACUUM), true);
	}
	after = f2_shape(rel);
	res->shrink_blocked = (uint16) sift_fsm_shrink_block(rel, sift_col_meta_read(rel).shrink_blocked);
	UnlockRelationOid(heapoid, ShareUpdateExclusiveLock);
	sift_f2_maint_lock_release(rel);
	f2_result(&before, &after, res);
}

static bool
l0_backlog_visit(Relation rel pg_attribute_unused(), const SiftPartitionEntry *e, const SiftPartTailView *tv pg_attribute_unused(),
				 const SiftPartDesc *pd, int np, void *arg)
{
	bool	   *due = arg;
	int			l0_count = 0;
	uint64		l0_bytes = 0,
				settled = 0;

	for (int i = 0; i < np; i++)
	{
		if (pd[i].level == 0)
		{
			l0_count++;
			l0_bytes += pd[i].nbytes;
		}
		else
			settled += pd[i].nbytes;
	}
	if (l0_count > 0 && sift_compact_l0_due(l0_count, l0_bytes, settled, false, 0))
	{
		*due = true;
		return false;
	}
	return true;
}

bool
sift_f2_l0_backlog_due(Relation rel)
{
	bool		due = false;

	(void) sift_f2_inspect_partitions(rel, true, l0_backlog_visit, &due);
	return due;
}

static int64
progress_total(Relation rel, bool promote)
{
	return sift_f2_inspect_partitions(rel, false, NULL, NULL).parts;
}

bool
sift_f2_quarantine_info(Relation index, int *sqlerrcode, char *reason, Size reason_len)
{
	SiftColMetaPageData m;

	if (!sift_col_meta_read_now(index, &m))
		return false;
	if ((m.state_flags & (SIFT_META_FLAG_QUARANTINED | SIFT_META_FLAG_QUARANTINE_INFO)) !=
		(SIFT_META_FLAG_QUARANTINED | SIFT_META_FLAG_QUARANTINE_INFO))
		return false;
	if (sqlerrcode != NULL)
		*sqlerrcode = (int) m.maint_errcode;
	if (reason != NULL && reason_len > 0)
	{
		Size		n = strnlen(m.maint_errmsg, sizeof(m.maint_errmsg));

		n = Min(n, reason_len - 1);
		memcpy(reason, m.maint_errmsg, n);
		reason[n] = '\0';
	}
	return true;
}

static void
quarantine_mark(Relation rel, bool already_flagged, int sqlerrcode, const char *reason)
{
	if (!already_flagged)
		stamp_flag(rel, sqlerrcode, reason);
	sift_shm_manifest_invalidate(&rel->rd_locator);
}

const SiftInspectOps sift_f2_inspect_ops = {
	.space = space_f2,
	.parts = parts_f2,
	.status = fill_f2,
	.maintain = maintain_f2,
	.progress_total = progress_total,
	.quarantine_mark = quarantine_mark,
	.l0_backlog_due = sift_f2_l0_backlog_due,
	.maintain_with_promote = true,
	.quarantine_on_write = true
};

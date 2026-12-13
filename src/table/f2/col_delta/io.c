/*
 * table/f2/col_delta/io.c - the chain of column delta pages on disk, and what the table asks of it: the plan of an UPDATE (its stage is written by flush.c), and the verdict of a modify.
 *
 * The pages are read through the buffers and copied (no buffer stays pinned), changed only through generic WAL (core/xlog.h) and published by the manifest: the anchor of a partition
 * names the newest page. A page is appended to in place under the partition lock; a new page is allocated from the metadata slab and committed with the manifest.
 */
#include "postgres.h"
#include "fmgr.h"

#include "access/detoast.h"
#include "access/htup_details.h"
#include "access/genam.h"
#include "access/transam.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/pg_type.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/derived/derived.h"
#include "col/f2/meta.h"
#include "col/f2/scope/int.h"
#include "core/cachebudget.h"
#include "col/f2/cache.h"
#include "core/catalog.h"
#include "core/errctx.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/walk.h"
#include "core/f2/manifest/manifest.h"
#include "core/limits.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/worker.h"
#include "col/f2/store/schema.h"
#include "table/f2/chain_cache.h"
#include "table/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/cddir_xlog.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/io.h"
#include "table/f2/gcache.h"

#ifdef SIFT_TESTING
bool		sift_test_col_delta = true;
static uint64 col_delta_reads;

PG_FUNCTION_INFO_V1(sift_test_f2_cd_reads);
Datum
sift_test_f2_cd_reads(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64((int64) col_delta_reads);
}
#endif

/* ---- the transactions of a chain ---- */

static bool
op_visible(void *ctx, TransactionId xmin, CommandId cid)
{
	SIFT_INVARIANT(ctx != NULL, "a column delta was asked for its visibility without a snapshot");
	return sift_tbl_f2_delta_visible((SiftTblVis *) ctx, xmin, cid);
}

static bool
op_is_current(void *ctx pg_attribute_unused(), TransactionId xid)
{
	return TransactionIdIsCurrentTransactionId(xid);
}

static bool
op_in_progress(void *ctx pg_attribute_unused(), TransactionId xid)
{
	return TransactionIdIsInProgress(xid);
}

static bool
op_is_aborted(void *ctx pg_attribute_unused(), TransactionId xid)
{
	return !TransactionIdIsCurrentTransactionId(xid) && !TransactionIdDidCommit(xid) && !TransactionIdIsInProgress(xid);
}

void
sift_col_delta_ops_make(SiftColDeltaOps *ops, void *ctx, bool (*visible) (void *ctx, TransactionId xmin, CommandId cid))
{
	*ops = (SiftColDeltaOps) {.ctx = ctx,.visible = visible,.is_current = op_is_current,.in_progress = op_in_progress,.is_aborted = op_is_aborted};
}

void
sift_col_delta_ops_init(SiftColDeltaOps *ops, SiftTblVis *vis)
{
	sift_col_delta_ops_make(ops, vis, op_visible);
}

/* ---- the pages of a chain ---- */

/* A standby replays the records that recycle a page of the chain while a scan reads it: a retry, not damage, unless the block fails again unchanged (sift_standby_recycled) */
static void
retry_if_recycled(Relation rel, BlockNumber blk, uint64 stamp, uint64 snap_manifest_ver)
{
	if (sift_standby_recycled(rel, blk, stamp, snap_manifest_ver))
		ereport(ERROR,
				(errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
				 errmsg("sift table \"%s\": a column delta page was recycled during the scan, retry", RelationGetRelationName(rel)),
				 errhint("Set hot_standby_feedback = on, or keep sift.standby_conflicts on at the primary.")));
}

static const char *
read_typed(SiftColDeltaDiskReader *d, SiftPageType type, BlockNumber blk, char *dst)
{
	Buffer		buf = sift_blk_read(d->rel, blk, BUFFER_LOCK_SHARE);
	Page		page = dst;
	memcpy(page, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect_snap(d->rel, page, blk, type, 0, d->part_id, d->snap_manifest_ver);
	if (!sift_page_sum_ok(page))
		retry_if_recycled(d->rel, blk, PageGetLSN(page), d->snap_manifest_ver);
	return NULL;
}

static const char *
read_page(void *ctx, BlockNumber blk, char *dst)
{
#ifdef SIFT_TESTING
	col_delta_reads++;
#endif
	return read_typed(ctx, SIFT_PT_COL_DELTA, blk, dst);
}

static const char *
read_dir_page(void *ctx, BlockNumber blk, char *dst)
{
	SiftColDeltaDiskReader *d = ctx;

	read_typed(d, SIFT_PT_COL_DELTA_DIR, blk, dst);
	if (d->head_mask != NULL)
	{
		*d->head_mask = sift_cddir_prefix(sift_cddir_page_hdr(dst));
		d->head_mask = NULL;
	}
	return NULL;
}

SiftColDeltaPageReader
sift_col_delta_disk_reader(SiftColDeltaDiskReader *d)
{
	return (SiftColDeltaPageReader) {.read = read_page,.read_dir = read_dir_page,.ctx = d};
}

uint32
sift_col_delta_head_mask(SiftColDeltaDiskReader *d, const SiftPartTailView *tv)
{
	const SiftColDeltaAnchor *a = &tv->col_delta;
	const bool dir = (a->flags & SIFT_CDLA_INDEXED_DIR) != 0;
	PGAlignedBlock block;

	if (tv->cd_mask != 0)
		return tv->cd_mask;
	if (tv->cd_entries != NULL)
		return PG_UINT32_MAX;
	read_typed(d, dir ? SIFT_PT_COL_DELTA_DIR : SIFT_PT_COL_DELTA, a->delta_head_blkno, block.data);
	if (!sift_page_sum_ok(block.data))
		return PG_UINT32_MAX;
	if (dir)
	{
		const SiftColDeltaDirHdr *h = sift_cddir_page_hdr(block.data);

		return SiftPageGetUsed(block.data) >= sizeof(*h) && h->magic == SIFT_CDDIR_MAGIC && h->version == SIFT_CDDIR_VER && h->total_delta_pages >= a->npages &&
			h->flags == SIFT_CDDIR_CHAIN_MASK ? h->chain_mask : PG_UINT32_MAX;
	}
	else
	{
		const SiftColDeltaPageData *h = sift_col_delta_page_hdr(block.data);

		return SiftPageGetUsed(block.data) >= sizeof(*h) && h->magic == SIFT_COL_DELTA_MAGIC && h->version == SIFT_COL_DELTA_VERSION && h->chain_pages == a->npages &&
			(h->flags & SIFT_CDPG_CHAIN_MASK) != 0 && (h->flags & ~SIFT_CDPG_KNOWN) == 0 ? h->chain_mask : PG_UINT32_MAX;
	}
}

bool
sift_col_delta_read_captured_chain(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv,
								  uint64 snap_manifest_ver, const SiftColDeltaPrune *prune, SiftColDeltaChain *chain)
{
	SiftColDeltaDiskReader d = {.rel = rel,.part_id = (uint32) entry->part_id,.snap_manifest_ver = snap_manifest_ver};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&d);
	const char *why;
	bool		recycled;

	memset(chain, 0, sizeof(*chain));
	if (tv->has_col_delta && prune != NULL && prune->attnum_bloom != 0 &&
		(sift_col_delta_head_mask(&d, tv) & sift_cd_chain_mask(prune->attnum_bloom)) == 0)
		return false;
	if (!sift_col_delta_load_chain_view(rel, entry, tv, &reader, prune, snap_manifest_ver, chain, &why, &recycled))
		return false;
	if (why != NULL)
	{
		if (recycled)
			retry_if_recycled(rel, tv->col_delta.delta_head_blkno, sift_col_delta_anchor_stamp(&tv->col_delta), snap_manifest_ver);
		SIFT_CORRUPT(rel, "%s (partition %llu).", why, (unsigned long long) entry->part_id);
	}
	return true;
}

static bool
load_chain_pruned(Relation rel, const SiftPartitionEntry *entry, uint64 snap_manifest_ver, const SiftColDeltaPrune *prune, SiftColDeltaChain *chain)
{
	SiftPartTailView tv;
	SiftPartitionEntry now = *entry;
	SiftStructRead read;
	bool volatile loaded = false;

	memset(chain, 0, sizeof(*chain));
	if ((entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
		return false;
	if (!sift_partentry_is_tail_backed(entry))
	{
		sift_part_tail_read(rel, entry, &tv);
		return sift_col_delta_read_captured_chain(rel, entry, &tv, snap_manifest_ver, prune, chain);
	}
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		if (!sift_part_tail_read_chain_at(&read, &now, snap_manifest_ver, prune != NULL ? prune->part_gen : 0, &tv))
			ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
							errmsg("sift table \"%s\": column delta anchor of partition %llu moved during read, retry",
								   RelationGetRelationName(rel), (unsigned long long) entry->part_id)));
		loaded = sift_col_delta_read_captured_chain(rel, &now, &tv, snap_manifest_ver, prune, chain);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return loaded;
}

bool
sift_col_delta_load_chain(Relation rel, const SiftPartitionEntry *entry, uint64 snap_manifest_ver, SiftColDeltaChain *chain)
{
	return load_chain_pruned(rel, entry, snap_manifest_ver, NULL, chain);
}

/* The visibility of a chain's records as one snapshot has it, and whether it can still change: a writer that is in progress, and that is not this transaction, may commit */
typedef struct SettledOps
{
	SiftTblVis *vis;
	TransactionId last_xid;
	bool		unsettled;
} SettledOps;

static bool
settled_visible(void *ctx, TransactionId xmin, CommandId cid)
{
	SettledOps *so = ctx;
	if (so->vis->snap->snapshot_type == SNAPSHOT_ANY && xmin != so->last_xid && TransactionIdIsNormal(xmin) && !TransactionIdIsCurrentTransactionId(xmin))
	{
		so->last_xid = xmin;
		so->unsettled |= TransactionIdIsInProgress(xmin);
	}
	return sift_tbl_f2_delta_visible(so->vis, xmin, cid);
}

SiftColDeltaPartMap *
sift_col_delta_load_map_pruned(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftColDeltaPrune *prune, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver, bool *settled)
{
	SiftColDeltaChain chain;
	SiftColDeltaOps ops;
	SettledOps	so = {.vis = vis};
	SiftColDeltaPartMap *map;
	const char *why = NULL;

	if (!(tv != NULL ? sift_col_delta_read_captured_chain(rel, entry, tv, snap_manifest_ver, prune, &chain) :
		  load_chain_pruned(rel, entry, snap_manifest_ver, prune, &chain)))
		return NULL;
	sift_col_delta_ops_make(&ops, &so, settled_visible);
	map = sift_col_delta_build_part_map(&chain, prune->part_gen, ngranules, &ops, &why, NULL);
	if (why != NULL)
		SIFT_CORRUPT(rel, "%s (partition %llu).", why, (unsigned long long) entry->part_id);
	if (settled != NULL)
		*settled = !so.unsettled;
	return map;
}

SiftColDeltaPartMap *
sift_col_delta_load_part_map(Relation rel, const SiftPartitionEntry *entry, uint64 part_gen, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver)
{
	SiftColDeltaPrune prune = {.part_gen = part_gen};
	return sift_col_delta_load_map_pruned(rel, entry, NULL, &prune, ngranules, vis, snap_manifest_ver, NULL);
}

SiftColDeltaPartMap *
sift_col_delta_load_part_map_view(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 part_gen, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver)
{
	SiftColDeltaPrune prune = {.part_gen = part_gen};
	return sift_col_delta_load_map_pruned(rel, entry, tv, &prune, ngranules, vis, snap_manifest_ver, NULL);
}

uint64
sift_col_delta_part_att_bloom(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftPartDesc *part, SiftTblVis *vis, uint64 manifest_ver, uint64 inputs)
{
	SiftColDeltaPrune prune = {.part_gen = part->part_gen,.attnum_bloom = inputs};
	SiftColDeltaPartMap *map = sift_col_delta_load_map_pruned(rel, entry, tv, &prune, part->ngranules, vis, manifest_ver, NULL);
	uint64      bloom = map != NULL ? map->dirty_attnum_bloom : 0;

	if (map != NULL)
		sift_col_delta_part_map_free(map);
	return bloom;
}

static SiftColDeltaTarget
target_of(const SiftF2Loc *loc, uint64 tid)
{
	return (SiftColDeltaTarget) {.part_gen = loc->gb->pin->part_gen,.granule_id = loc->gb->granule_id,.row_ordinal = loc->row,.tid = tid};
}

static SiftColDeltaWriters
writers_of_chain(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftColDeltaTarget *t, const SiftColDeltaOps *ops, uint64 appends)
{
	SiftColDeltaWriters w = {0};
	const SiftColDeltaLog *log;

	if (!sift_col_delta_log_fits(rel, entry, &tv->col_delta))
	{
		SIFT_F2_GATE(SIFT_F2_GATE_CD_WRITERS);
		return sift_col_delta_foreign_writers(rel, entry, &tv->col_delta, t, ops, appends);
	}
	log = sift_col_delta_log(rel, entry, tv, appends);
	for (int i = sift_col_delta_log_newest(log, t->tid); i >= 0; i = sift_col_delta_log_prev(log, i))
	{
		const SiftColDeltaEntryHdr *h = sift_col_delta_log_hdr(log, i);

		if (sift_col_delta_rec_is_of_row(h, t) && sift_col_delta_writers_add(&w, h, ops))
			break;
	}
	return w;
}

SiftColDeltaWriters
sift_col_delta_writers_of(Relation rel, const SiftF2Loc *loc, uint64 tid, const SiftColDeltaOps *ops)
{
	SiftColDeltaWriters w = {0};
	SiftPartitionEntry entry = loc->entry;
	SiftPartTailView tv;
	SiftStructRead read;
	SiftColDeltaTarget t;

	if ((entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 || loc->gb == NULL || loc->gb->pin == NULL || loc->gb->pin->part_gen == 0)
		return w;
	t = target_of(loc, tid);
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		uint64		appends = sift_part_appends(&rel->rd_locator, (uint32) entry.part_id);

		if (loc->captured_version != 0)
			sift_part_tail_read_captured(rel, &entry, loc->captured_version, &tv);
		else if (!sift_part_tail_read_chain_at(&read, &entry, 0, t.part_gen, &tv))
			tv.has_col_delta = false;
		if (tv.has_col_delta)
			w = writers_of_chain(rel, &entry, &tv, &t, ops, appends);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return w;
}

SiftColDeltaLast
sift_col_delta_latest_of(Relation rel, const SiftF2Loc *loc, uint64 tid)
{
	SiftColDeltaOps ops;

	sift_col_delta_ops_init(&ops, NULL);
	return sift_col_delta_writers_of(rel, loc, tid, &ops).newest;
}

SiftColDeltaVerdict
sift_col_delta_modify_verdict(Relation rel, const SiftF2Loc *loc, uint64 tid, CommandId cid, Snapshot snap)
{
	SiftTblVis	vis;
	SiftColDeltaOps ops;
	SiftColDeltaLast last;

	sift_col_delta_ops_init(&ops, NULL);
	last = sift_col_delta_writers_of(rel, loc, tid, &ops).newest;
	if (!last.found)
		return (SiftColDeltaVerdict) {.result = TM_Ok};
	sift_tbl_f2_vis_begin(&vis, rel, snap);
	ops.ctx = &vis;
	return sift_col_delta_judge(&rel->rd_locator, tid, cid, &last, &ops);
}

/* ---- the plan of an UPDATE ---- */

static Bitmapset *
protect_declared(Bitmapset *s, Relation rel, const SiftF2Store *store)
{
	if (store->opts.connect[0] != '\0')
	{
		for (int l = 0; l < store->ncols; l++)
			s = bms_add_member(s, store->leaf_attno[l] - FirstLowInvalidHeapAttributeNumber);
		return s;
	}
	for (int i = 0; i < store->nscopes; i++)
	{
		const struct SiftScopeDecl *d = &store->scopes[i];

		s = bms_add_member(s, store->leaf_attno[d->member_leaf] - FirstLowInvalidHeapAttributeNumber);
		if (d->time_leaf >= 0)
			s = bms_add_member(s, store->leaf_attno[d->time_leaf] - FirstLowInvalidHeapAttributeNumber);
		for (int l = 0; l < store->ncols; l++)
			if (sift_f2s_kept(store, d->spec, l))
				s = bms_add_member(s, store->leaf_attno[l] - FirstLowInvalidHeapAttributeNumber);
	}
	List *indexes = RelationGetIndexList(rel);

	foreach_oid(oid, indexes)
		if (sift_derived_kind(sift_relid_relam(oid)) == SIFT_AM_SCOPE)
		{
			Relation index = try_index_open(oid, AccessShareLock);
			SiftScopeOptions options;
			SiftF2ScopeCfg cfg;

			if (index == NULL)
				continue;
			sift_scope_am_options(index, &options);
			if (sift_f2s_cfg_options(rel, store, 0, &options, &cfg, true))
				s = bms_join(s, sift_f2s_index_attrs(rel, store, &cfg));
			index_close(index, AccessShareLock);
		}
	list_free(indexes);
	return s;
}

Bitmapset *
sift_col_delta_protected_attrs(Relation rel, const SiftF2Store *store)
{
	Bitmapset  *s = protect_declared(NULL, rel, store);

	for (int k = 0; k < store->nkey; k++)
		s = bms_add_member(s, store->leaf_attno[store->key_cols[k]] - FirstLowInvalidHeapAttributeNumber);
	for (int l = 0; l < store->ncols; l++)
		if (store->att_first[store->leaf_attno[l]] != l)
			s = bms_add_member(s, store->leaf_attno[l] - FirstLowInvalidHeapAttributeNumber);
	return s;
}

static int
live_attrs(const SiftF2Store *store)
{
	int			n = 0;

	for (int a = 1; a <= store->natts; a++)
		n += store->att_first[a] >= 0;
	return n;
}

static bool
after_update_triggers(Relation rel)
{
	const TriggerDesc *td = rel->trigdesc;

	return td != NULL && (td->trig_update_after_row || td->trig_update_old_table || td->trig_update_new_table);
}

static bool
too_big(Form_pg_attribute att, Datum d)
{
	if (att->attlen > 0)
		return false;
	if (att->attlen == -1)
		return toast_raw_datum_size(d) > SIFT_COL_DELTA_MAX_PAYLOAD;
	return strlen(DatumGetCString(d)) + 1 > SIFT_COL_DELTA_MAX_PAYLOAD;
}

static uint8
time_flag_of(const SiftF2Store *store, int16 attnum)
{
	uint8		f = 0;

	for (int k = 0; k < SIFT_MANIFEST_TIME_COLS; k++)
		if (store->spec.time_cols[k] > 0 && store->leaf_attno[store->spec.time_cols[k] - 1] == attnum)
			f |= k == 0 ? SIFT_CDENT_FLAG_HAS_TIME0 : SIFT_CDENT_FLAG_HAS_TIME1;
	return f;
}

static bool
member_of(const Bitmapset *s, int attnum)
{
	return bms_is_member(attnum - FirstLowInvalidHeapAttributeNumber, s);
}

typedef struct Diff
{
	int			nchanged;
	bool		hits_index;
	bool		hits_summarized;
	bool		hits_protected;
	bool		oversize;
} Diff;

static void
diff_row(Relation rel, SiftF2Store *store, TupleTableSlot *old, TupleTableSlot *new, SiftColDeltaPlan *plan, Diff *d)
{
	TupleDesc	desc = RelationGetDescr(rel);
	SiftTblF2Extra *x = sift_tbl_extra(store);

	slot_getallattrs(old);
	slot_getallattrs(new);
	for (int a = 1; a <= store->natts; a++)
	{
		Form_pg_attribute att = TupleDescAttr(desc, a - 1);
		int			leaf = store->att_first[a];

		if (leaf < 0 || sift_tbl_f2_attr_equal(att, old->tts_values[a - 1], old->tts_isnull[a - 1], new->tts_values[a - 1], new->tts_isnull[a - 1]))
			continue;
		d->hits_index |= member_of(x->hot_blocking_attrs, a);
		d->hits_summarized |= member_of(x->summarized_attrs, a);
		d->hits_protected |= member_of(x->protected_attrs, a);
		d->oversize |= !new->tts_isnull[a - 1] && too_big(att, new->tts_values[a - 1]);
		plan->flags |= time_flag_of(store, (int16) a);
		if (d->nchanged < SIFT_COL_DELTA_MAX_COLS_PER_REC && !d->oversize)
		{
			SiftColDeltaCol *c = &plan->cols[d->nchanged];

			c->attnum = (int16) a;
			c->kind = store->kinds[leaf];
			c->cell = (SiftCell) {.isnull = new->tts_isnull[a - 1]};
			if (!c->cell.isnull)
				sift_f2_cell_of_datum(store, att, new->tts_values[a - 1], CurrentMemoryContext, false, &c->cell);
			/* a value the record cannot carry: a null cell that keeps the datum in an exception (a NaN or an infinity of a numeric) */
			d->oversize |= c->cell.isnull != new->tts_isnull[a - 1];
		}
		d->nchanged++;
	}
}

void
sift_col_delta_plan(Relation rel, SiftF2Store *store, const SiftF2Loc *loc, TupleTableSlot *old, TupleTableSlot *new, SiftColDeltaPlan *plan)
{
	Diff		d = {0};
	SiftColDeltaPolicyIn in = {0};
	SiftColDeltaStage *staged = sift_stage_get(rel, &store->spec)->host_stage;

	memset(plan, 0, sizeof(*plan));
	diff_row(rel, store, old, new, plan, &d);
	in.live_attrs = live_attrs(store);
	in.row_in_part = loc->gb != NULL && loc->gb->pin != NULL && loc->gb->pin->part_gen != 0;
	in.after_update_triggers = after_update_triggers(rel);
	in.nchanged = d.nchanged;
	in.hits_index = d.hits_index;
	in.hits_protected = d.hits_protected;
	in.payload_bytes = d.oversize || d.nchanged > SIFT_COL_DELTA_MAX_COLS_PER_REC ? UINT32_MAX : sift_col_delta_payload_bytes(plan->cols, d.nchanged);
	if (in.row_in_part)
	{
		SiftPartitionEntry cur;

		if (sift_manifest_find_entry(rel, loc->entry.part_id, loc->entry.key_lo, &cur) &&
			(cur.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
			in.chain_pages = sift_manifest_read_col_delta(rel, &cur).npages;
		else if ((loc->entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
			in.chain_pages = sift_manifest_read_col_delta(rel, &loc->entry).npages;
	}
	if (staged != NULL)
		in.staged_pages = (uint32) ((sift_col_delta_stage_part_bytes(staged, loc->entry.part_id) + SIFT_COL_DELTA_PAGE_ROOM - 1) / SIFT_COL_DELTA_PAGE_ROOM);
	plan->reason = sift_col_delta_admit(&in);
	if (plan->reason == SIFT_CD_OK && in.chain_pages + in.staged_pages >= (uint32) sift_limit(col_delta_max_pages, SIFT_COL_DELTA_MAX_PAGES))
		plan->reason = SIFT_CD_CHAIN_FULL;
	if (plan->reason != SIFT_CD_OK)
		return;
	plan->nchanged = d.nchanged;
	plan->summarizing = d.hits_summarized;
	plan->part_id = loc->entry.part_id;
	memcpy(plan->key_lo, loc->entry.key_lo, SIFT_BOUND_BYTES);
	plan->target = target_of(loc, sift_tbl_tid_pack(&old->tts_tid));
}

void
sift_col_delta_stage_plan(Relation rel, const SiftColDeltaPlan *plan, CommandId cid)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	SiftTxnStage *st = sift_stage_get(rel, &store->spec);
	uint8		rec[SIFT_COL_DELTA_MAX_REC_BYTES];
	uint8		flags = plan->flags | (GetCurrentTransactionNestLevel() > 1 ? SIFT_CDENT_FLAG_SUBXID : 0);
	uint32		n = sift_col_delta_encode(rec, sizeof(rec), &plan->target, GetCurrentTransactionId(), cid, flags | (plan->nchanged == 0 ? SIFT_CDENT_FLAG_NOOP : 0), plan->cols, plan->nchanged);

	SIFT_INVARIANT(n > 0, "an admitted column delta does not fit a record");
	if (st->host_stage == NULL)
	{
		/* MEM[MEM-TBL-16]: TopTransactionContext staged col_deltas (items[] + rec copies) */
		st->host_stage = MemoryContextAllocZero(TopTransactionContext, sizeof(SiftColDeltaStage));
		st->host_event = sift_col_delta_stage_event;
		st->host_holds_in = sift_col_delta_stage_holds_in;
	}
	else if (((const SiftColDeltaStage *) st->host_stage)->bytes + n >= SIFT_COL_DELTA_TBL_STAGE_BYTES)
		sift_col_delta_stage_event(rel, st, SIFT_STAGE_FLUSH, 0, 0);
	sift_col_delta_stage_add(st->host_stage, plan->part_id, plan->key_lo, GetCurrentSubTransactionId(), rec);
	st->host_pending++;
	sift_stage_host_staged(st, ((const SiftColDeltaStage *) st->host_stage)->bytes);
}

/* ---- writing the stage ---- */

SiftPartitionEntry
sift_col_delta_fresh_entry(Relation rel, uint64 part_id, const uint8 *key_lo)
{
	SiftPartitionEntry e;

	if (!sift_manifest_find_entry(rel, part_id, key_lo, &e))
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("sift: partition %llu is not in the manifest", (unsigned long long) part_id)));
	return e;
}

struct SiftColDeltaChainOut
{
	SiftColDeltaDiskChain d;
	SiftColDeltaWriter w;
	SiftColDeltaAnchor *anchor;
	FullTransactionId next;
	SiftColDeltaCarry *carry;
};

static void
chain_out_page(void *ctx, SiftColDeltaBatch *page)
{
	SiftColDeltaChainOut *o = ctx;

	sift_col_delta_chain_append(&o->w, o->anchor, page, o->next, PG_UINT32_MAX);
	sift_col_delta_batch_free(page);
}

SiftColDeltaChainOut *
sift_col_delta_chain_out_begin(Relation rel, const SiftPartitionEntry *entry, SiftColDeltaAnchor *anchor)
{
	SiftColDeltaChainOut *o = palloc0(sizeof(SiftColDeltaChainOut));

	o->d = (SiftColDeltaDiskChain) {.rel = rel,.entry = entry,.capture = anchor};
	o->w = sift_col_delta_disk_writer(&o->d);
	o->anchor = anchor;
	o->carry = sift_col_delta_carry_begin(chain_out_page, o);
	*anchor = sift_col_delta_anchor_none();
	return o;
}

/* The records that stay never need more pages than the chain they stay of has: the generations of the pages are reserved once a feed */
void
sift_col_delta_chain_out_feed(SiftColDeltaChainOut *o, const SiftColDeltaCompactPlan *plan, const SiftColDeltaPageSource *src, FullTransactionId next, const SiftColDeltaRemap *remap)
{
	if (src->npages > 0)
	{
		o->d.gen_next = sift_manifest_new_gen(o->d.rel, src->npages);
		o->d.gen_left = src->npages;
	}
	o->next = next;
	sift_col_delta_carry_feed(o->carry, plan, src, next, remap);
}

void
sift_col_delta_chain_out_seal(SiftColDeltaChainOut *o)
{
	sift_col_delta_carry_end(o->carry);
	o->carry = NULL;
}

void
sift_col_delta_chain_out_free(SiftColDeltaChainOut *o)
{
	if (o->carry)
		sift_col_delta_carry_free(o->carry);
	pfree(o);
}

SiftColDeltaDiskChain *
sift_col_delta_chain_out_disk(SiftColDeltaChainOut *o)
{
	return &o->d;
}

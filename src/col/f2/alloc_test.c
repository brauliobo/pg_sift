/*
 * col/f2/alloc_test.c - test-only SQL functions sift._test_f2_*: the allocator and the free space map, the dump of a part, the L0 stage and slab, the deletion vectors, the visibility rules and the pre-aggregates of a granule (col/f2/core_test.c has the shared helpers)
 */
#include "postgres.h"

#include "port/pg_bswap.h"
#include "utils/snapmgr.h"

#ifdef SIFT_TESTING

#include "executor/instrument.h"

#include "col/f2/test_int.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/pin_win.h"
#include "col/f2/store/store.h"
#include "core/catname.h"
#include "core/cmp.h"
#include "core/f2/fsm/int.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/manifest/int.h"
#include "core/horizon.h"
#include "core/shm/struct_epoch.h"
#include "core/visibility/visibility.h"

PG_FUNCTION_INFO_V1(sift_test_f2_alloc);
PG_FUNCTION_INFO_V1(sift_test_f2_pin_scale);
PG_FUNCTION_INFO_V1(sift_test_f2_pin_codec);
PG_FUNCTION_INFO_V1(sift_test_f2_pack_tails);
PG_FUNCTION_INFO_V1(sift_test_f2_state_flags);
PG_FUNCTION_INFO_V1(sift_test_f2_pack_info);
PG_FUNCTION_INFO_V1(sift_test_f2_alloc_stream);
PG_FUNCTION_INFO_V1(sift_test_f2_alloc_below);
PG_FUNCTION_INFO_V1(sift_test_f2_release);
PG_FUNCTION_INFO_V1(sift_test_f2_release_retry);
PG_FUNCTION_INFO_V1(sift_test_f2_legacy_root_full);
PG_FUNCTION_INFO_V1(sift_test_f2_v2_root_full);
PG_FUNCTION_INFO_V1(sift_test_f2_struct_batch);
PG_FUNCTION_INFO_V1(sift_test_f2_wide_manifest);
PG_FUNCTION_INFO_V1(sift_test_f2_epoch_unwind);
PG_FUNCTION_INFO_V1(sift_test_f2_reclaim);
PG_FUNCTION_INFO_V1(sift_test_f2_reclaim_batch);
PG_FUNCTION_INFO_V1(sift_test_f2_sweep);
PG_FUNCTION_INFO_V1(sift_test_f2_extend_file);
PG_FUNCTION_INFO_V1(sift_test_f2_bulk_extent);
PG_FUNCTION_INFO_V1(sift_test_f2_tail_shrink);
PG_FUNCTION_INFO_V1(sift_test_f2_tail_relocate);
PG_FUNCTION_INFO_V1(sift_test_f2_part_blocks);
PG_FUNCTION_INFO_V1(sift_test_f2_meta_inline);
PG_FUNCTION_INFO_V1(sift_test_f2_fsm);
PG_FUNCTION_INFO_V1(sift_test_f2_meta_alloc);
PG_FUNCTION_INFO_V1(sift_test_f2_dump);
PG_FUNCTION_INFO_V1(sift_test_f2_encs);
PG_FUNCTION_INFO_V1(sift_test_f2_leaf_zones);
PG_FUNCTION_INFO_V1(sift_test_f2_stage);
PG_FUNCTION_INFO_V1(sift_test_f2_stage_flush);
PG_FUNCTION_INFO_V1(sift_test_f2_stage_rows);
PG_FUNCTION_INFO_V1(sift_test_f2_slab);
PG_FUNCTION_INFO_V1(sift_test_f2_slab_flush);
PG_FUNCTION_INFO_V1(sift_test_f2_delete);
PG_FUNCTION_INFO_V1(sift_test_f2_pending);
PG_FUNCTION_INFO_V1(sift_test_f2_dv);
PG_FUNCTION_INFO_V1(sift_test_f2_visible);

/* The spec the rows of the relation are made with: a heap-reference slab holds the index's own, whatever a test makes up */
static SiftPartSpec
slab_spec(Relation rel)
{
	return sift_col_is_index(rel) && sift_col_format_major(rel) == SIFT_FORMAT2_MAJOR ? sift_f2_rel(rel)->spec : f2t_spec(false);
}

Datum
sift_test_f2_alloc(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	SiftExtent	e = sift_fsm_alloc(rel, PG_GETARG_INT32(1));
	Datum		v[2] = {Int64GetDatum(e.start), Int32GetDatum(e.nblocks)};
	bool		n[2] = {0};

	index_close(rel, NoLock);
	return f2t_record_result(fcinfo, v, n);
}

/* (index, nblocks): the extents of a stream of exactly nblocks blocks */
Datum
sift_test_f2_alloc_below(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	SiftExtent	ext[SIFT_FSM_NCLASSES + 1];
	int			n = sift_fsm_alloc_below(rel, PG_GETARG_INT64(1), PG_GETARG_INT64(2), false, ext, SIFT_FSM_NCLASSES + 1);

	for (int i = 0; i < n; i++)
	{
		Datum		v[2] = {Int64GetDatum(ext[i].start), Int32GetDatum(ext[i].nblocks)};
		bool		nl[2] = {0};

		f2t_srf_put(rsi, v, nl);
	}
	index_close(rel, NoLock);
	return (Datum) 0;
}

Datum
sift_test_f2_alloc_stream(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	uint64		nblocks = PG_GETARG_INT64(1);
	/* check-memory: allow a test function: the caller names the blocks it allocates */
	SiftExtent *ext = palloc((nblocks + 1) * sizeof(SiftExtent));
	int			n = sift_fsm_alloc_stream(rel, nblocks, ext, (int) nblocks + 1);

	for (int i = 0; i < n; i++)
	{
		Datum		v[2] = {Int64GetDatum(ext[i].start), Int32GetDatum(ext[i].nblocks)};
		bool		nl[2] = {0};

		f2t_srf_put(rsi, v, nl);
	}
	index_close(rel, NoLock);
	return (Datum) 0;
}

Datum
sift_test_f2_meta_alloc(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	BlockNumber blk = sift_fsm_alloc_meta_page(rel);

	index_close(rel, NoLock);
	PG_RETURN_INT64(blk);
}

/* safe: 'old' (reusable at once), 'now' (the xid of this transaction: reusable once it ends), 'future' (never) */
Datum
sift_test_f2_release(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	SiftExtent	e = {PG_GETARG_INT64(1), PG_GETARG_INT32(2)};
	char	   *safe = text_to_cstring(PG_GETARG_TEXT_PP(3));
	FullTransactionId x = InvalidFullTransactionId;

	if (strcmp(safe, "now") == 0)
		x = GetTopFullTransactionId();
	else if (strcmp(safe, "future") == 0)
		x = FullTransactionIdFromU64(U64FromFullTransactionId(ReadNextFullTransactionId()) + 1000000);
	sift_fsm_release(rel, &e, 1, x);
	index_close(rel, NoLock);
	PG_RETURN_VOID();
}

Datum
sift_test_f2_release_retry(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	SiftUncommittedGuard *guard = palloc(sizeof(*guard));
	SiftExtent	ext[2] = {{PG_GETARG_INT64(1), 31}, {PG_GETARG_INT64(2), 1}};

	sift_uncommitted_guard_init(guard, rel);
	sift_uncommitted_guard_track_extents(guard, ext, lengthof(ext));
	SIFT_PG_TRY_QUIET();
	{
		sift_fsm_release_unpublished(rel, guard->ext, &guard->next);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		SIFT_INVARIANT(guard->next == 1 && guard->ext[0].nblocks < 31, "the interrupted release must have one partial extent left");
		SIFT_POINT("sift-test-fsm-release-retry");
		sift_fsm_release_unpublished(rel, guard->ext, &guard->next);
	}
	SIFT_PG_END_TRY_QUIET();
	sift_uncommitted_guard_disarm(guard);
	index_close(rel, NoLock);
	PG_RETURN_VOID();
}

static void
make_full_root(Relation rel, bool legacy)
{
	FsmCtx		c = sift_fsm_ctx_open(rel);
	SiftXlog	x = sift_xlog_start(rel);
	Page		meta = sift_xlog_register(&x, c.buf0, 0);
	Page		root = sift_xlog_register(&x, sift_fsm_lock_root(rel), 0);
	BlockNumber start = sift_fsm_high_water(&c);
	uint32		capacity = legacy ? SIFT_FSM_ROOT_SLABS_LEGACY : SIFT_FSM_ROOT_SLABS_V2;
	uint32		blocks = (capacity - SLABS(root)->nslabs) * SIFT_FSM_SLAB_FIRST;
	BlockNumber last = start + blocks - 1;
	SiftFsmSlab *slab;
	Page		queue;

	sift_fsm_high_water_check(rel, start, blocks);
	sift_fsm_set_high_water(&c, &x, last + 1);
	for (uint32 k = 0; k < blocks; k += SIFT_FSM_SLAB_FIRST)
		sift_fsm_slab_add(root, start + k, SIFT_FSM_SLAB_FIRST);
	slab = &SLABS(root)->slab[SLABS(root)->nslabs - 1];
	slab->free[0] &= ~UINT64CONST(1);
	FSMM(root)->meta_free_count--;
	if (legacy)
	{
		FSMM(root)->quarantine_head = FSMM(root)->quarantine_tail = slab->start;
		queue = sift_xlog_register(&x, sift_blk_new(rel, slab->start), GENERIC_XLOG_FULL_IMAGE);
		sift_fsm_init_list_page(queue, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, InvalidBlockNumber);
		sift_fsm_list_seal(queue);
		SIFT_COL_META(meta)->common.ro_compat_flags &= ~SIFT_ROCOMPAT_FSM_ROOT_V2;
	}
	FSMM(root)->version = legacy ? SIFT_FSM_VERSION_LEGACY : SIFT_FSM_VERSION_V2;
	SIFT_COL_META(meta)->common.compat_flags &= ~SIFT_COMPAT_FSM_STRUCT_Q;
	sift_meta_seal(meta, SIFT_COL_META(meta)->common.struct_size);
	sift_fsm_root_seal(root);
	sift_fsm_xlog_done(&c, &x);
	sift_fsm_ctx_close(&c);
	sift_blk_cover(rel, &last, 1);
}

Datum
sift_test_f2_legacy_root_full(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessExclusiveLock);

	if (PG_GETARG_BOOL(1))
		sift_fsm_ensure_root_v2(rel);
	else
		make_full_root(rel, true);
	index_close(rel, NoLock);
	PG_RETURN_VOID();
}

Datum
sift_test_f2_v2_root_full(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessExclusiveLock);

	if (PG_GETARG_BOOL(1))
		SIFT_INVARIANT(sift_fsm_prepare_struct_release(rel, 1), "the structural epoch is available");
	else
		make_full_root(rel, false);
	index_close(rel, NoLock);
	PG_RETURN_VOID();
}

Datum
sift_test_f2_struct_batch(PG_FUNCTION_ARGS)
{
	Relation rel = f2t_open_index(fcinfo, AccessExclusiveLock);
	SiftExtent retired[SIFT_FSM_PAGE_CAP + 1];
	BlockNumber queue_pages[2];
	FsmCtx c;
	SiftXlog x;

	for (int i = 0; i < lengthof(retired); i++)
		retired[i] = (SiftExtent) {sift_fsm_alloc_meta_page(rel), 1};
	for (int i = 0; i < lengthof(queue_pages); i++)
		queue_pages[i] = sift_fsm_alloc_meta_page(rel);
	SIFT_INVARIANT(sift_fsm_prepare_struct_release(rel, lengthof(retired)), "the structural epoch is available");
	c = sift_fsm_ctx_open(rel);
	x = sift_xlog_start(rel);
	(void) sift_xlog_register(&x, c.buf0, 0);
	sift_fsm_publish_release_in(rel, &x, retired, lengthof(retired), lengthof(retired), queue_pages, InvalidFullTransactionId);
	sift_fsm_xlog_done(&c, &x);
	sift_fsm_ctx_close(&c);
	index_close(rel, NoLock);
	PG_RETURN_VOID();
}

static void
wide_manifest(Relation rel, Tree *t, Change *ch, BlkVec *created, void *arg)
{
	bool seed = *(bool *) arg;
	int n = (SIFT_FSM_PAGE_CAP + 1) * SIFT_PARTDIR_LEAF_CAP;

	sift_mf_read_leaves(rel, t, 0, t->nleaves, ch, seed ? n : 0);
	if (seed)
	{
		SiftPartitionEntry empty = ch->ents[0];

		SIFT_INVARIANT(ch->nents == 1 && empty.nparts == 0, "the wide manifest fixture starts with an empty index");
		for (int i = 0; i < n; i++)
		{
			SiftPartitionEntry *e = &ch->ents[i];
			uint32 lo = pg_hton32(i), hi = pg_hton32(i + 1);

			*e = empty;
			e->part_id = i + 1;
			memcpy(e->key_lo, &lo, sizeof(lo));
			if (i + 1 < n)
				memcpy(e->key_hi, &hi, sizeof(hi));
		}
		ch->nents = n;
		ch->d_partitions = n - 1;
	}
}

Datum
sift_test_f2_wide_manifest(PG_FUNCTION_ARGS)
{
	Relation rel = f2t_open_index(fcinfo, AccessExclusiveLock);
	bool seed = PG_GETARG_BOOL(1);

	(void) sift_mf_run_change(rel, NULL, 0, wide_manifest, &seed, NULL, false);
	index_close(rel, NoLock);
	PG_RETURN_VOID();
}

Datum
sift_test_f2_epoch_unwind(PG_FUNCTION_ARGS)
{
	if (PG_GETARG_BOOL(0))
		PG_RETURN_BOOL(sift_struct_epoch_enter());
	PG_RETURN_BOOL(sift_struct_epoch_floor() == PG_UINT64_MAX);
}

Datum
sift_test_f2_reclaim(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	uint64		n = sift_fsm_reclaim(rel);

	index_close(rel, NoLock);
	PG_RETURN_INT64(n);
}

static void
test_reclaim_batch(FsmCtx *c, void *arg)
{
	sift_fsm_reclaim_batch(c);
}

Datum
sift_test_f2_reclaim_batch(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	uint32		holdoff = InterruptHoldoffCount;
	FsmCtx		c = {.rel = rel};

	sift_fsm_ctx_horizon(&c);
	c.buf0 = sift_fsm_ctx_open(rel).buf0;
	sift_fsm_ctx_try(&c, test_reclaim_batch, NULL, holdoff);
	sift_fsm_ctx_close(&c);
	index_close(rel, NoLock);
	PG_RETURN_VOID();
}

/* (index or sift_table): the blocks the orphan sweep frees; 0 when it does not run */
Datum
sift_test_f2_sweep(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock);
	uint64		n = sift_fsm_sweep_orphans(rel);

	relation_close(rel, NoLock);
	PG_RETURN_INT64(n);
}

/* (index, blocks): the file zero-filled up to that many blocks, as the writes of the parts that sit at its end do; returns its length */
Datum
sift_test_f2_extend_file(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	Buffer		buf = sift_extend_zeroed_to(rel, (BlockNumber) PG_GETARG_INT64(1));

	UnlockReleaseBuffer(buf);
	index_close(rel, NoLock);
	PG_RETURN_INT64(PG_GETARG_INT64(1));
}

/* (index, blocks): an extent of fresh blocks taken at the end of the file as a bulk write takes one (sift_fsm_alloc_bulk_extent) and given back at once; its first block */
Datum
sift_test_f2_bulk_extent(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	SiftExtent	e;

	sift_fsm_alloc_bulk_extent(rel, (uint32) PG_GETARG_INT32(1), &e, NULL);
	sift_fsm_release(rel, &e, 1, InvalidFullTransactionId);
	index_close(rel, NoLock);
	PG_RETURN_INT64(e.start);
}

/* (index): the free run at the end of the file given back: the blocks cut, whether the index was busy, the high-water mark and the length of the file after it */
Datum
sift_test_f2_tail_shrink(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	SiftTailShrinkResult r = sift_fsm_tail_shrink(rel, false);
	SiftColMetaPageData m = sift_col_meta_read(rel);
	Datum		v[4] = {Int64GetDatum(r.blocks_truncated), BoolGetDatum(r.lock_skipped), Int64GetDatum(m.high_water), Int64GetDatum(RelationGetNumberOfBlocks(rel))};
	bool		n[4] = {0};

	index_close(rel, NoLock);
	return f2t_record_result(fcinfo, v, n);
}

/* (index): the pass that moves what holds the end of the file below the free space under it, alone (a vacuum compacts and refreshes first); the length of the file after it */
Datum
sift_test_f2_tail_relocate(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_col_index(fcinfo, RowExclusiveLock);

	int64		nblocks;

	if (PG_NARGS() == 2 && PG_GETARG_BOOL(1))
		sift_f2_tail_relocate_step(rel, sift_f2_store_open(rel), sift_horizon(rel), sift_f2_hot_cut(sift_f2_rel(rel)));
	else
		sift_f2_tail_relocate(rel, sift_f2_store_open(rel), sift_horizon(rel), sift_f2_hot_cut(sift_f2_rel(rel)));
	nblocks = RelationGetNumberOfBlocks(rel);
	index_close(rel, NoLock);
	PG_RETURN_INT64(nblocks);
}

Datum
sift_test_f2_part_blocks(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	SiftPartitionEntry entry;
	int			n;
	SiftPartDesc *parts = f2t_find_parts(rel, fcinfo, 1, 2, &n, &entry);

	for (int i = 0; i < n; i++)
		f2t_srf_put(rsi, (Datum[]) {Int64GetDatum(parts[i].part_gen), Int64GetDatum(parts[i].header_blk), Int64GetDatum(parts[i].dv_blk)},
					(bool[]) {false, false, parts[i].dv_blk == InvalidBlockNumber});
	index_close(rel, NoLock);
	return (Datum) 0;
}

/* (index): what block 0 keeps inline: its offset and length, the partitions of the summary and whether the index says so; the check of the manifest fails when the summary is not the directory */
Datum
sift_test_f2_meta_inline(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftPartitionEntry *inl;
	int			n;
	SiftColMetaPageData m = sift_col_meta_read_inline(rel, &inl, &n);
	Datum		v[4] = {Int32GetDatum(m.inline_off), Int32GetDatum(m.inline_len), Int32GetDatum(n), BoolGetDatum((m.common.ro_compat_flags & SIFT_ROCOMPAT_META_INLINE) != 0)};
	bool		nl[4] = {0};

	(void) sift_manifest_check(rel);
	index_close(rel, NoLock);
	return f2t_record_result(fcinfo, v, nl);
}

Datum
sift_test_f2_fsm(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftFsmStats st = f2t_fsm_check(rel);
	StringInfoData s;

	initStringInfo(&s);
	for (int c = 0; c < SIFT_FSM_NCLASSES; c++)
		appendStringInfo(&s, "c%d=%u ", c, st.class_extents[c]);
	appendStringInfo(&s, "queue=%u/%llu meta_free=%llu/%llu", st.quarantine_extents, (unsigned long long) st.quarantine_blocks, (unsigned long long) st.meta_free,
					 (unsigned long long) st.meta_total);
	index_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(s.data));
}

static const char *
enc_name(uint16 enc)
{
	static const char *names[] = {"?", "TID_DELTA", "INT_FOR", "INT_DELTA", "INT_CONST", "DICT_CODE", "STR_INLINE", "FLOAT_RAW", "LIST_LEN", "ALL_NULL", "BOOL_BITS", "NUM64", "NUM128",
	"UUID16", "INTERVAL16", "RLE", "ALP", "SCALE", "STR_VIEW", "TID_BLOCK", "FLOAT_BSS", "STR_FSST", "STR_BLOCK", "FIXED16", "KEY_PRESENT", "ALP_RD", "STR_PROMO"};

	enc &= SIFT_ENC_MASK;
	return enc < lengthof(names) ? names[enc] : "?";
}

/* (index, part_id, partition lower key): the encodings the granules of the parts of a partition hold column c in, as "c:ENC*granules" for each column and encoding (the _tid is column -1) */
Datum
sift_test_f2_encs(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftPartitionEntry entry;
	int			n;
	SiftPartDesc *parts = f2t_find_parts(rel, fcinfo, 1, 2, &n, &entry);
	StringInfoData out;
	int			counts[64][32] = {{0}};
	int			nchunks = 0;

	for (int i = 0; i < n; i++)
	{
		SiftPart   *part = sift_part_open(rel, parts[i].header_blk, parts[i].part_gen, (uint32) entry.part_id);

		for (uint32 g = 0; g < part->hdr.ngranules; g++)
		{
			SiftGranuleDesc gd;
			char	   *rec = sift_part_read_granule(rel, part, g, &gd);
			SiftGranuleView v = sift_granule_open_part(rel, part, rec, gd.data_len, &gd);

			nchunks = Min(Max(nchunks, v.hdr->nchunks), 64);
			for (int c = 0; c < Min(v.hdr->nchunks, 64); c++)
				counts[c][v.hdr->chunks[c].enc & SIFT_ENC_MASK & 31]++;
			pfree(rec);
		}
	}
	initStringInfo(&out);
	for (int c = 0; c < nchunks; c++)
		for (int e = 0; e < 32; e++)
			if (counts[c][e] > 0)
				appendStringInfo(&out, "%s%d:%s*%d", out.len ? " " : "", c - 1, enc_name((uint16) e), counts[c][e]);
	index_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(out.data));
}

/* (index, part_id, partition lower key, leaf, op, literal): what the zones of the granules of the parts of a partition say of `leaf = literal` (op 0) or `leaf IN (literal)`: "none/maybe/granules" */
Datum
sift_test_f2_leaf_zones(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftPartitionEntry entry;
	int			n;
	SiftPartDesc *parts = f2t_find_parts(rel, fcinfo, 1, 2, &n, &entry);
	int			leaf = PG_GETARG_INT32(3);
	text	   *lit = PG_GETARG_TEXT_PP(5);
	SiftColValue val = {.v.s = VARDATA_ANY(lit),.len = VARSIZE_ANY_EXHDR(lit)};
	SiftColPred pred = {.col = leaf,.op = PG_GETARG_INT32(4) == 0 ? SIFT_COLOP_EQ : SIFT_COLOP_IN,.nvals = 1,.vals = &val};
	const SiftColDef *d = &sift_col_rel(rel)->schema->cols[leaf];
	int			none = 0,
				maybe = 0,
				total = 0;
	uint32		flags = 0;

	for (int i = 0; i < n; i++)
	{
		SiftPart   *part = sift_part_open(rel, parts[i].header_blk, parts[i].part_gen, (uint32) entry.part_id);
		const SiftSecDirEntry *zs = sift_part_section(part, SEC_ZONES);

		for (uint32 g = 0; zs != NULL && g < part->hdr.ngranules; g++)
		{
			SiftZone	z;

			sift_part_read_section_bytes(rel, part, zs, ((uint64) leaf * part->hdr.ngranules + g) * sizeof(z), sizeof(z), &z);
			flags |= z.flags;
			if (sift_f2_zone_verdict(d, &pred, &z, SIFT_GRANULE_ROWS, false, NULL) == Z_NONE)
				none++;
			else
				maybe++;
			total++;
		}
	}
	index_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(psprintf("%d/%d/%d/%x", none, maybe, total, flags)));
}

/* (index, part_id, partition lower key, generation, base_key, tid_base, mode): regenerates the rows of every granule and compares them */
Datum
sift_test_f2_dump(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftPartitionEntry entry;
	int			n;
	SiftPartDesc *parts = f2t_find_parts(rel, fcinfo, 1, 2, &n, &entry);
	SiftPartDesc *d = f2t_find_gen(parts, n, PG_GETARG_INT64(3));
	int64		base = PG_GETARG_INT64(4),
				tid_base = PG_GETARG_INT64(5);
	int			mode = PG_GETARG_INT32(6);
	SiftPart   *p = sift_part_open(rel, d->header_blk, d->part_gen, (uint32) entry.part_id);
	SiftGranuleDesc *dir = sift_part_granule_dir(rel, p);
	uint64		bad = 0,
				rows = 0;
	StringInfoData encs;

	initStringInfo(&encs);
	for (uint32 g = 0; g < p->hdr.ngranules; g++)
	{
		SiftGranuleDesc gd;
		char	   *rec = sift_part_read_granule(rel, p, g, &gd);
		SiftGranuleView v = sift_granule_open_part(rel, p, rec, gd.data_len, &gd);
		int			nr = gd.nrows;
		uint64	   *tids = sift_part_read_tids(rel, p, dir, g);
		uint64	   *tids2 = palloc(nr * sizeof(uint64));
		int64	   *k = palloc(nr * sizeof(int64)),
				   *m = palloc(nr * sizeof(int64)),
				   *dm = palloc(nr * sizeof(int64));
		bool	   *kn = palloc(nr),
				   *mn = palloc(nr),
				   *dn = palloc(nr);
		SiftStrCell *s = palloc(nr * sizeof(SiftStrCell));

		sift_granule_tids(&v, tids2);
		sift_granule_ints(&v, 0, k, kn);
		sift_granule_strs(&v, 1, s);
		sift_granule_ints(&v, 2, m, mn);
		sift_granule_ints(&v, 3, dm, dn);
		for (int r = 0; r < nr; r++)
		{
			int64		idx = k[r] - base,
						em,
						ed;
			bool		emn,
						edn,
						esn;
			char		es[32];

			f2t_gen_row(mode, k[r], &em, &emn, &ed, &edn, es, &esn);
			bad += (tids[r] != tids2[r]) || (tids[r] != f2t_tid(tid_base, (int) idx)) || kn[r] || idx < 0 || idx >= (int64) d->nrows ||
				(mn[r] != emn) || (!emn && m[r] != em) || (dm[r] != ed) || (s[r].isnull != esn) || (!esn && (s[r].len != strlen(es) || memcmp(s[r].p, es, s[r].len) != 0)) ||
				(g * SIFT_GRANULE_ROWS + r != (uint32) idx);
			rows++;
		}
		if (g == 0)
			for (int c = 0; c < v.hdr->nchunks; c++)
				appendStringInfo(&encs, "%s%s", c ? "," : "", enc_name(v.hdr->chunks[c].enc));
	}
	index_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(psprintf("granules=%u rows=%llu bad=%llu enc0=%s", p->hdr.ngranules, (unsigned long long) rows, (unsigned long long) bad, encs.data)));
}

/* (index, nrows, base_key, tid_base, xmin, step): stages rows in decreasing key order, routed by key */
Datum
sift_test_f2_stage(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	SiftPartSpec spec = f2t_spec(false);
	SiftTxnStage *st = sift_stage_get(rel, &spec);
	int			n = PG_GETARG_INT32(1);
	int64		base = PG_GETARG_INT64(2),
				tid_base = PG_GETARG_INT64(3),
				step = PG_GETARG_INT64(5);
	uint32		xmin = f2t_xmin_of(PG_GETARG_INT64(4));

	st->by_value = true;
	for (int i = n - 1; i >= 0; i--)
	{
		int64		k = base + i * step;
		SiftCell	c[F2_NCOLS] = {{0}};
		char		s[32];
		uint8		key[SIFT_BOUND_BYTES];
		bool		mn,
					dn,
					sn;

		f2t_gen_row(0, k, &c[2].i, &mn, &c[3].i, &dn, s, &sn);
		c[0].i = k;
		c[1] = (SiftCell) {.s = s,.slen = strlen(s)};
		f2t_key(k, key);
		sift_stage_add(rel, st, key, f2t_tid(tid_base, i), sift_stage_by(xmin, 0), c, NULL);
	}
	index_close(rel, NoLock);
	PG_RETURN_VOID();
}

Datum
sift_test_f2_stage_flush(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);

	sift_stage_flush(rel);
	index_close(rel, NoLock);
	PG_RETURN_VOID();
}

Datum
sift_test_f2_stage_rows(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	uint64		n = sift_stage_rows(rel);

	index_close(rel, NoLock);
	PG_RETURN_INT64(n);
}

Datum
sift_test_f2_slab(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	uint8		lo[SIFT_BOUND_BYTES];
	SiftManifestRead mr = sift_manifest_read_range(rel, f2t_arg_bound(fcinfo, 2, lo), NULL);
	SiftPartSpec spec = slab_spec(rel);
	SiftRowBuf *rb = sift_rowbuf_new(&spec);
	BlockNumber *pages;
	int			np = 0;
	char	   *res;

	BlockNumber l0_head;

	if (mr.n == 0 || mr.entries[0].part_id != (uint64) PG_GETARG_INT64(1) ||
		(l0_head = sift_part_l0_head(rel, &mr.entries[0])) == InvalidBlockNumber)
		res = "none";
	else
	{
		sift_l0_slab_read(rel, mr.entries[0].part_id, l0_head, rb, &spec, GetActiveSnapshot(), &pages, &np);
		res = psprintf("pages=%d rows=%d", np, rb->n);
	}
	index_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(res));
}

Datum
sift_test_f2_slab_flush(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	uint8		lo[SIFT_BOUND_BYTES];
	SiftPartSpec spec = slab_spec(rel);
	bool		did = sift_l0_slab_flush(rel, PG_GETARG_INT64(1), f2t_arg_bound(fcinfo, 2, lo), &spec);

	index_close(rel, NoLock);
	PG_RETURN_BOOL(did);
}

/* (index, part_id, partition lower key, tid_base, first, count, step, xmax): deletes rows first, first + step, ... of a generated part */
Datum
sift_test_f2_delete(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	uint8		lo[SIFT_BOUND_BYTES];
	int			count = PG_GETARG_INT32(5),
				step = PG_GETARG_INT32(6);
	int64		xm = PG_GETARG_INT64(7);
	SiftPendDelRec *recs = palloc(Max(count, 1) * sizeof(SiftPendDelRec));
	SiftPartSpec spec = f2t_spec(false);

	for (int i = 0; i < count; i++)
		recs[i] = (SiftPendDelRec) {f2t_tid(PG_GETARG_INT64(3), PG_GETARG_INT32(4) + i * step), xm == 0 ? InvalidTransactionId : f2t_xmin_of(xm), 0};
	sift_del_route(rel, PG_GETARG_INT64(1), f2t_arg_bound(fcinfo, 2, lo), recs, count, &spec);
	index_close(rel, NoLock);
	PG_RETURN_VOID();
}

Datum
sift_test_f2_pending(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	uint8		lo[SIFT_BOUND_BYTES];
	SiftManifestRead mr = sift_manifest_read_range(rel, f2t_arg_bound(fcinfo, 2, lo), NULL);
	int			nrecs = 0,
				npages = 0;

	BlockNumber pd_head;

	if (mr.n > 0 && mr.entries[0].part_id == (uint64) PG_GETARG_INT64(1) &&
		(pd_head = sift_part_pd_head(rel, &mr.entries[0])) != InvalidBlockNumber)
		(void) sift_pend_del_read(rel, mr.entries[0].part_id, pd_head, &nrecs, NULL, &npages);
	index_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(psprintf("recs=%d pages=%d", nrecs, npages)));
}

uint16 *
f2t_dir_rows(Relation rel, const SiftPart *p)
{
	SiftGranuleDesc *dir = sift_part_granule_dir(rel, p);
	uint16	   *rows = palloc(Max(p->hdr.ngranules, 1) * sizeof(uint16));

	for (uint32 g = 0; g < p->hdr.ngranules; g++)
		rows[g] = dir[g].nrows;
	return rows;
}

Datum
sift_test_f2_dv(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	SiftPartitionEntry entry;
	int			n;
	SiftPartDesc *parts = f2t_find_parts(rel, fcinfo, 1, 2, &n, &entry);
	SiftPartDesc *d = f2t_find_gen(parts, n, PG_GETARG_INT64(3));

	if (d->dv_blk != InvalidBlockNumber)
	{
		SiftPart   *p = sift_part_open(rel, d->header_blk, d->part_gen, (uint32) entry.part_id);
		SiftDv	   *dv = sift_dv_read(rel, d, (uint32) entry.part_id, f2t_dir_rows(rel, p));

		for (int i = 0; i < dv->ndirty; i++)
		{
			const SiftDvGran *g = &dv->gran[i];
			Datum		v[4];
			bool		nl[4] = {0};
			bool		unsettled = false;

			for (int r = 0; r < g->ndead; r++)
				unsettled |= TransactionIdIsValid(g->xmax[r].xmax);
			v[0] = Int32GetDatum(g->granule_id);
			v[1] = CStringGetTextDatum(g->ndead == g->granule_rows ? "all_dead" : (g->ndead > SIFT_DV_ARRAY_MAX ? "bitmap" : "array16"));
			v[2] = Int32GetDatum(g->ndead);
			v[3] = BoolGetDatum(unsettled);
			f2t_srf_put(rsi, v, nl);
		}
	}
	index_close(rel, NoLock);
	return (Datum) 0;
}

/* (index, part_id, partition lower key, generation): the rows the current snapshot sees, and how the rules judged the part */
Datum
sift_test_f2_visible(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftPartitionEntry entry;
	int			n;
	SiftPartDesc *parts = f2t_find_parts(rel, fcinfo, 1, 2, &n, &entry);
	SiftPartDesc *d = f2t_find_gen(parts, n, PG_GETARG_INT64(3));
	SiftPendDelRec *pend = NULL;
	int			npend = 0;
	SiftVisStats st = {0};
	uint64		count;
	Datum		v[2];
	bool		nl[2] = {0};

	{
		BlockNumber pd_head = sift_part_pd_head(rel, &entry);

		if (pd_head != InvalidBlockNumber)
			pend = sift_pend_del_read(rel, entry.part_id, pd_head, &npend, NULL, NULL);
	}
	count = sift_part_count_visible(rel, d, (uint32) entry.part_id, pend, npend, GetActiveSnapshot(), &st);
	v[0] = Int64GetDatum(count);
	v[1] = CStringGetTextDatum(psprintf("clean=%u settled_dv=%u granule_settled=%u per_row=%u rows_checked=%llu", st.parts_clean, st.parts_settled_dv,
										st.granules_settled, st.granules_per_row, (unsigned long long) st.rows_checked));
	index_close(rel, NoLock);
	return f2t_record_result(fcinfo, v, nl);
}

/* (index): packs the tiny parts of the index into shared pages; the parts moved */
Datum
sift_test_f2_pack_tails(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	int			n = sift_compact_pack_tails(rel);

	index_close(rel, NoLock);
	PG_RETURN_INT32(n);
}

/* (index, part_id, partition lower key): per part the header block, whether it is a slot of a packed page and which, and whether it is its bytes in the header page alone */
Datum
sift_test_f2_pack_info(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	SiftPartitionEntry entry;
	int			n;
	SiftPartDesc *parts = f2t_find_parts(rel, fcinfo, 1, 2, &n, &entry);

	for (int i = 0; i < n; i++)
	{
		SiftPart   *p = sift_part_open_desc(rel, &parts[i], (uint32) entry.part_id);
		Datum		v[5] = {Int64GetDatum(parts[i].part_gen), Int64GetDatum(parts[i].header_blk), BoolGetDatum(p->is_packed),
							Int32GetDatum(p->is_packed ? p->pack_slot : -1), BoolGetDatum((p->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0)};
		bool		nl[5] = {0};

		f2t_srf_put(rsi, v, nl);
	}
	index_close(rel, NoLock);
	return (Datum) 0;
}

PG_FUNCTION_INFO_V1(sift_test_f2_hold_track_meta);
PG_FUNCTION_INFO_V1(sift_test_f2_track_read);

Datum
sift_test_f2_hold_track_meta(PG_FUNCTION_ARGS)
{
	Relation index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Buffer buf = sift_col_meta_lock(index, BUFFER_LOCK_EXCLUSIVE);

	sift_test_hold(PG_GETARG_INT64(1));
	UnlockReleaseBuffer(buf);
	index_close(index, AccessShareLock);
	PG_RETURN_VOID();
}

static int64
track_read_us(Relation index, Relation heap)
{
	instr_time start, elapsed;

	INSTR_TIME_SET_CURRENT(start);
	bool heard = sift_f2_deletes_heard(index, heap, GetActiveSnapshot());
	INSTR_TIME_SET_CURRENT(elapsed);
	INSTR_TIME_SUBTRACT(elapsed, start);
	return (heard ? 1 : -1) * (1 + (int64) INSTR_TIME_GET_MICROSEC(elapsed));
}

Datum
sift_test_f2_track_read(PG_FUNCTION_ARGS)
{
	Relation index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Relation heap = table_open(index->rd_index->indrelid, AccessShareLock);
	bool sample = PG_GETARG_BOOL(1);
	int64 us = track_read_us(index, heap);

	if (sample && us > 0)
	{
		SiftColMetaPageData m = sift_col_meta_read(index);
		int64 timings[9];

		for (int i = 0; i < lengthof(timings); i++)
		{
			sift_col_meta_set_probed(index, m.track_witness, m.track_xid);
			timings[i] = track_read_us(index, heap);
		}
		qsort(timings, lengthof(timings), sizeof(*timings), sift_cmp_i64);
		us = timings[0] < 0 ? timings[0] : timings[lengthof(timings) / 2];
	}
	table_close(heap, AccessShareLock);
	index_close(index, AccessShareLock);
	PG_RETURN_INT64(us);
}

/* (index): the state flags of the metapage (SIFT_META_FLAG_*) */
Datum
sift_test_f2_state_flags(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	uint32		flags = sift_col_meta_read(rel).state_flags;

	index_close(rel, NoLock);
	PG_RETURN_INT32((int32) flags);
}

Datum
sift_test_f2_pin_scale(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftF2Store *store = sift_f2_store_open(rel);
	const SiftPlanSnapshot *plan = sift_plan_cache_get(rel, CurrentMemoryContext);
	const SiftCardStatsView *card = sift_f2_agg_card_view(RelationGetRelid(rel), false);
	const uint64 first = 0;
	SiftCardPred pred = {.kind = SCP_EQ,.vals = &first,.nvals = 1};
	SiftCardEst est;
	SiftColValue low = {.v.i = PG_INT64_MIN},
				last = {.v.i = PG_GETARG_INT64(1)};
	SiftColPred preds[33];
	SiftPinWin *w = sift_pin_win_new(rel, GetActiveSnapshot(), NULL, 0, 1, NULL, NULL);
	SiftArena  *arena = sift_arena_create(CurrentMemoryContext, 64 * 1024);
	uint32		nparts = 0,
				matches = 0;
	bool		lazy = true;

	sift_card_estimate(card, &(SiftCardQuery) {.preds = &pred,.npreds = 1}, &est);
	if (est.exact_zero || (sift_card_col(card, 0)->flags & (SIFT_CSTAT_HAS_RANGE | SIFT_CSTAT_HAS_HIST)) !=
		(SIFT_CSTAT_HAS_RANGE | SIFT_CSTAT_HAS_HIST))
		elog(ERROR, "the sampled range or histogram is missing or ruled out an unsampled value");
	pred = (SiftCardPred) {.kind = SCP_RANGE,.has_hi = true,.hi = last.v.i / 2};
	sift_card_estimate(card, &(SiftCardQuery) {.preds = &pred,.npreds = 1}, &est);
	if (est.selectivity < 0.35 || est.selectivity > 0.65)
		elog(ERROR, "the sampled range selectivity is %g", est.selectivity);
	for (int k = 0; k < lengthof(preds); k++)
		preds[k] = (SiftColPred) {.op = SIFT_COLOP_GE,.nvals = 1,.vals = k == lengthof(preds) - 1 ? &last : &low};
	sift_pin_win_table_preds(w, store->schema, preds, lengthof(preds));
	for (int i = 0; i < plan->npartitions; i++)
		for (int j = 0; j < plan->partlists[i].nparts; j++)
		{
			SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(rel, store, &plan->partlists[i].parts[j], (uint32) plan->partitions[i].part_id));

			lazy &= pin->tidx == NULL && pin->dv_cx == NULL && pin->part->dicts == NULL;
			(void) sift_pin_win_take_table(w, rel, store->schema, NULL, pin, 0, true, NULL, NULL);
			sift_f2_pin_unhold(pin);
			nparts++;
		}
	if (!lazy || card->total_granules != nparts || sift_pin_win_items(w) != nparts || sift_pin_win_refused(w) != 0)
		elog(ERROR, "expected lazy pins and %u granules, got %u listed with %u refused", nparts, sift_pin_win_items(w), sift_pin_win_refused(w));
	for (uint32 j = 0; j < nparts; j++)
	{
		SiftErr		err = {0};
		uint64		active[SIFT_PIN_ACTIVE_WORDS];
		uint32		nactive;

		sift_arena_reset(arena);
		if (!sift_pin_win_feed(w, 0, j) || !sift_pin_slot_filter_a(sift_pin_win_slot(w, 0), arena, &err, sift_pin_memo_new(arena), active, &nactive))
			elog(ERROR, "could not filter window granule %u", j);
		matches += nactive;
	}
	sift_pin_win_end(w);
	relation_close(rel, AccessShareLock);
	PG_RETURN_INT32(matches);
}

Datum
sift_test_f2_pin_codec(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftF2Store *store = sift_f2_store_open(rel);
	const SiftPlanSnapshot *plan = sift_plan_cache_get(rel, CurrentMemoryContext);
	const SiftDictKind kind = PG_GETARG_INT32(1);
	bool		tested = false;

	for (int i = 0; i < plan->npartitions && !tested; i++)
		for (int j = 0; j < plan->partlists[i].nparts && !tested; j++)
		{
			SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(rel, store, &plan->partlists[i].parts[j], (uint32) plan->partitions[i].part_id));
			SiftF2GranuleBuf *gb = sift_f2_gbuf_hold(sift_f2_gbuf_load(rel, store, pin, 0));
			const SiftGranuleView *v = &gb->view;
			int64		vals[SIFT_GRANULE_ROWS];
			bool		nulls[SIFT_GRANULE_ROWS];

			sift_granule_ints(v, 0, vals, nulls);
			if (pin->part->dicts != NULL || pin->tidx != NULL)
				elog(ERROR, "a numeric granule read loaded dictionary or TID metadata");
			const SiftPartDicts *dicts = sift_part_dicts(rel, pin->part);

			for (int c = 0; dicts != NULL && c < dicts->n; c++)
				if (dicts->d[c].kind == kind)
				{
					const SiftPartDict *d = sift_part_dict_load(rel, pin->part, dicts->d[c].col, kind);
					const SiftTidIndexEntry *tidx = sift_f2_pin_tidx(rel, pin);
					int			loaded = 0;

					for (int k = 0; k < dicts->n; k++)
						loaded += dicts->d[k].n != 0;
					tested = d->n > 0 && loaded == 1 && tidx[0].tid_min == gb->gdesc.tid_min && tidx[0].tid_max == gb->gdesc.tid_max;
					break;
				}
			sift_f2_gbuf_unhold(gb);
			sift_f2_pin_unhold(pin);
		}
	relation_close(rel, AccessShareLock);
	PG_RETURN_BOOL(tested);
}

#endif							/* SIFT_TESTING */

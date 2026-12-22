#include "postgres.h"
#include "core/bounds.h"

#include "col/f2/derived/ledger_dir_int.h"
#include "core/f2/chain_io.h"
#include "core/page_io.h"

#ifdef SIFT_TESTING
#include "access/genam.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/horizon.h"
#include "core/sql/sql.h"
#endif

void
sift_derived_tree_shape_levels(int fan, int max_levels, int leaves,
							   int *count, int *offset, int *levels_out, int *npages_out)
{
	int			levels = 1;
	int			npages = 0;

	count[0] = leaves;
	for (int k = 0; k < max_levels; k++)
	{
		offset[k] = npages;
		npages += count[k];
		if (count[k] == 1)
			break;
		SIFT_INVARIANT(k + 1 < max_levels, "derived directory levels fit the limit");
		count[k + 1] = (count[k] + fan - 1) / fan;
		levels++;
	}
	*levels_out = levels;
	*npages_out = npages;
}

void
sift_derived_flush_pages(Relation index, BlockNumber *pending, int *nwrites,
						 void (*fill) (char *image, int p, const BlockNumber *blocks, int nblocks, void *arg),
						 void *arg)
{
	if (*nwrites == 0)
		return;
	sift_f2_pages_write(index, pending, *nwrites, fill, arg);
	*nwrites = 0;
}

void
sift_derived_v3_apply_root_fields(Relation index, BlockNumber blk, const GranuleDirPage *page,
								  const DerivedRootV3 *root, int nrecords, SiftDerivedLedger *ledger)
{
	if (root->flags & DERIVED_ROOT_V3_HAS_DIAG)
	{
		if ((root->diag_version & UINT32_C(0xFFFF)) != DERIVED_ROOT_V3_DIAG_VERSION)
			SIFT_CORRUPT(index, "Block %u has an invalid derived diagnostic summary.", blk);
		ledger->has_diag = true;
		ledger->total_slack_bytes = root->total_slack_bytes;
		ledger->diag_flags = (uint16) (root->diag_version >> 16);
		ledger->diag_dirty_granules = root->diag_dirty_granules;
	}
	else
	{
		ledger->has_diag = false;
		ledger->total_slack_bytes = 0;
		ledger->diag_flags = 0;
		ledger->diag_dirty_granules = 0;
	}
	ledger->header = page->root;
	ledger->keyed = true;
	ledger->v3 = true;
	ledger->root_blk = blk;
	ledger->has_dv = (root->flags & DERIVED_ROOT_V3_HAS_DV) != 0;
	ledger->next_slice_id = root->next_slice_id;
	ledger->corr_ack_seq = (root->flags & DERIVED_ROOT_V3_HAS_CORR_ACK) != 0 ? root->corr_ack_seq : 0;
	ledger->lookup_certified = (root->flags & DERIVED_ROOT_V3_HAS_LOOKUP_CERT) != 0;
	if (ledger->lookup_certified)
		memcpy(ledger->certified_lookup, root->certified_lookup, LOOKUP_CERT_BYTES);
	if (root->flags & DERIVED_ROOT_V3_HAS_RESUME)
	{
		ledger->resume = root->resume;
		if (!ledger->resume.src_gen)
			SIFT_CORRUPT(index, "Block %u has an invalid derived resume cursor.", blk);
	}
	else
		ledger->resume = (SiftDerivedResumeCursor) {0};
	if (root->flags & DERIVED_ROOT_V3_HAS_VALIDATED)
	{
		const bool	legacy_mismatch = !ledger->resume.src_gen &&
			root->validated.count > (uint32) nrecords &&
			ledger->header.derived_state == SIFT_DERIVED_READY &&
			root->validated.version != 0 &&
			root->validated.version >= ledger->header.synced_base_manifest_version;

		ledger->validated = root->validated;
		if (ledger->validated.count > MaxAllocSize / sizeof(SiftDerivedEpoch) ||
			(!ledger->resume.src_gen && ledger->validated.count > (uint32) nrecords && !legacy_mismatch) ||
			(!ledger->validated.count && BlockNumberIsValid(ledger->validated.head)))
			SIFT_CORRUPT(index, "Block %u has an invalid derived validation watermark.", blk);
	}
	else
		ledger->validated = (SiftDerivedWatermark) {0};
}

void
sift_derived_v3_decode_root(Relation index, BlockNumber blk, const GranuleDirPage *page,
							int nrecords, SiftDerivedLedger *ledger, uint32 *leaves_out)
{
	DerivedRootV3 root;
	const uint8 mode = page->root.link_mode;
	const uint32 leaves = page->ordinal;
	const uint32 max_leaves = (uint32) (2 * Max(1, (nrecords + (int) V3_ROOT_LEAF_CAP - 1) / (int) V3_ROOT_LEAF_CAP));

	if (!leaves || leaves > max_leaves || (uint64) leaves * LEAF_CAP < (uint64) nrecords ||
		mode < SIFT_DERIVED_PART_1TO1 || mode > SIFT_DERIVED_GRANULE_LINKS ||
		page->root.derived_state < SIFT_DERIVED_BUILDING || page->root.derived_state > SIFT_DERIVED_STALE)
		SIFT_CORRUPT(index, "Block %u has an invalid Format 2.3 derived directory root.", blk);
	memcpy(&root, page->entries, sizeof(root));
	if ((root.flags & ~DERIVED_ROOT_V3_KNOWN_FLAGS) != 0)
		SIFT_CORRUPT(index, "Block %u has an invalid Format 2.3 derived root extension.", blk);
	sift_derived_v3_apply_root_fields(index, blk, page, &root, nrecords, ledger);
	*leaves_out = leaves;
}

void
sift_derived_v3_encode_root(const SiftDerivedLedger *ledger, const SiftDerivedWatermark *validated,
							DerivedRootV3 *out)
{
	memset(out, 0, sizeof(*out));
	if (validated->version != 0 || validated->count != 0)
	{
		out->validated = *validated;
		out->flags |= DERIVED_ROOT_V3_HAS_VALIDATED;
	}
	if (ledger->resume.src_gen != 0)
	{
		out->resume = ledger->resume;
		out->flags |= DERIVED_ROOT_V3_HAS_RESUME;
	}
	if (ledger->lookup_certified)
	{
		memcpy(out->certified_lookup, ledger->certified_lookup, LOOKUP_CERT_BYTES);
		out->flags |= DERIVED_ROOT_V3_HAS_LOOKUP_CERT;
	}
	if (ledger->has_dv)
		out->flags |= DERIVED_ROOT_V3_HAS_DV;
	out->next_slice_id = ledger->next_slice_id;
	if (ledger->corr_ack_seq != 0)
	{
		out->corr_ack_seq = ledger->corr_ack_seq;
		out->flags |= DERIVED_ROOT_V3_HAS_CORR_ACK;
	}
	if (ledger->has_diag && sift_f24_ext_write_allowed())
	{
		out->total_slack_bytes = ledger->total_slack_bytes;
		out->diag_version = DERIVED_ROOT_V3_DIAG_VERSION | ((uint32) ledger->diag_flags << 16);
		out->diag_dirty_granules = ledger->diag_dirty_granules;
		out->flags |= DERIVED_ROOT_V3_HAS_DIAG;
	}
}

void
sift_derived_v3_check_branch(Relation index, BlockNumber blk, const DerivedBranchEntry *entries,
							 int n, bool root, int total_records)
{
	uint64		sum = 0;

	sift_phase_visit(sift_resource_id(col_derived_v3, v3_check_branch_visits, count));

	for (int i = 0; i < n; i++)
	{
		const DerivedBranchEntry *e = &entries[i];

		if (!BlockNumberIsValid(e->child_blk) || e->subtree_records == 0)
			SIFT_CORRUPT(index, "Block %u has an invalid Format 2.3 branch entry.", blk);
		if (i > 0)
		{
			const DerivedBranchEntry *prev = &entries[i - 1];

			if (prev->max_src_gen > e->max_src_gen ||
				(prev->max_src_gen == e->max_src_gen && prev->max_subkey >= e->max_subkey))
				SIFT_CORRUPT(index, "Block %u has unordered Format 2.3 branch separators.", blk);
		}
		sum += e->subtree_records;
	}
	if (root && sum != (uint64) total_records)
		SIFT_CORRUPT(index, "Block %u has Format 2.3 branch count mismatch.", blk);
}

void
sift_derived_read_root_branches_raw(Relation index, BlockNumber root_blk, uint64 gen,
									uint32 magic, Size root_ext_sz, DerivedBranchEntry *out, int n)
{
	PGAlignedBlock image;
	Buffer		buf = sift_blk_read(index, root_blk, BUFFER_LOCK_SHARE);
	const GranuleDirPage *page = (const GranuleDirPage *) SiftPageGetData(image.data);
	const Size	bytes = (Size) n * sizeof(DerivedBranchEntry);

	memcpy(image.data, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(index, image.data, root_blk, SIFT_PT_DERIVED_LINK, gen, 0);
	if (!sift_page_sum_ok(image.data) || page->magic != magic ||
		page->n != n || SiftPageGetUsed(image.data) < DIR_HEADER + root_ext_sz + bytes)
		SIFT_CORRUPT(index, "Block %u has an invalid derived root branch.", root_blk);
	memcpy(out, page->entries + root_ext_sz, bytes);
}

void
sift_derived_v3_read_root_branches(Relation index, BlockNumber root_blk, uint64 gen,
								   DerivedBranchEntry *out, int n)
{
	sift_phase_visit(sift_resource_id(col_derived_v3, v3_read_root_branches_visits, count));
	sift_derived_read_root_branches_raw(index, root_blk, gen, DERIVED_DIR_V3_MAGIC, sizeof(DerivedRootV3), out, n);
}

DerivedBranchEntry
sift_derived_v3_branch_summary(const DerivedBranchEntry *children, int n, BlockNumber blk)
{
	uint64		total = 0;

	sift_phase_visit(sift_resource_id(col_derived_v3, v3_branch_summary_visits, count));
	Assert(n > 0);
	for (int i = 0; i < n; i++)
		total += children[i].subtree_records;
	return (DerivedBranchEntry) {
		.max_src_gen = children[n - 1].max_src_gen,
		.max_subkey = children[n - 1].max_subkey,
		.child_blk = blk,
		.subtree_records = (uint32) total
	};
}

bool
sift_derived_v3_branch_reusable(const DirShape *shape, const DirShape *old, const BlockNumber *pages,
								const BlockNumber *old_blocks, int level, int at, int n)
{
	if (!old->v3 || level + 1 >= Min(shape->levels, old->levels) || at >= old->count[level] ||
		old->fan != shape->fan)
		return false;
	const int	old_n = Min(old->fan, old->count[level - 1] - at * old->fan);

	if (n != old_n)
		return false;
	const BlockNumber *cur_children = pages + shape->offset[level - 1] + at * shape->fan;
	const BlockNumber *old_children = old_blocks + old->offset[level - 1] + at * old->fan;

	return memcmp(cur_children, old_children, (Size) n * sizeof(BlockNumber)) == 0;
}

const SiftDerivedRecord *
sift_derived_v3_cursor_find(SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger,
							uint64 gen, uint32 granule, SiftDerivedRecord *result,
							void (*load_child)(SiftDerivedCursor *cursor,
											   const SiftDerivedLedger *ledger,
											   BlockNumber blk, int level, int at))
{
	int			at = 0;

	sift_phase_visit(sift_resource_id(col_derived_v3, v3_cursor_find_visits, count));
	for (int level = cursor->shape.levels - 1; level >= 1; level--)
	{
		const DerivedBranchEntry *entries = cursor->branch.v3[level - 1];
		const int	n = cursor->branch_n[level - 1];
		int			lo = 0;
		int			hi = n;

		while (lo < hi)
		{
			const int	mid = lo + (hi - lo) / 2;
			const DerivedBranchEntry *e = &entries[mid];

			if (e->max_src_gen < gen || (e->max_src_gen == gen && e->max_subkey < (uint64) granule))
				lo = mid + 1;
			else
				hi = mid;
		}
		if (lo == n)
			return NULL;
		at = at * cursor->shape.fan + lo;
		if (cursor->ordinal[level - 1] != at)
			load_child(cursor, ledger, entries[lo].child_blk, level - 1, at);
	}
	return sift_derived_cursor_leaf_bsearch(cursor, ledger, gen, granule, result);
}

#ifdef SIFT_TESTING
void
sift_test_derived_read_state(Oid relid, SiftDerivedLedger *ledger, int *levels_out, int *nleaves_out)
{
	Relation	index = index_open(sift_rel_must_exist(relid), AccessShareLock);
	bool		guarded = sift_horizon_read_guard(index);
	SiftColMetaPageData meta = sift_col_meta_read(index);

	*levels_out = 0;
	*nleaves_out = 0;
	if (sift_derived_meta_has_dir(&meta))
	{
		SiftDerivedCursor *cursor = sift_derived_cursor_open(index, &meta, ledger);

		*levels_out = cursor->shape.levels;
		*nleaves_out = cursor->shape.count[0];
		pfree(cursor);
	}
	else
		sift_derived_ledger_read(index, &meta, ledger, true);
	sift_horizon_read_unguard(index, guarded);
	index_close(index, AccessShareLock);
}

PG_FUNCTION_INFO_V1(sift_test_derived_v3_state);

Datum
sift_test_derived_v3_state(PG_FUNCTION_ARGS)
{
	SiftDerivedLedger ledger = {0};
	int			levels = 0;
	int			nleaves = 0;

	sift_test_derived_read_state(PG_GETARG_OID(0), &ledger, &levels, &nleaves);

	Datum		values[] = {
		BoolGetDatum(ledger.v3),
		Int32GetDatum(levels),
		Int32GetDatum(nleaves),
		Int64GetDatum((int64) ledger.validated.version),
		Int32GetDatum((int32) ledger.validated.count),
		Int64GetDatum((int64) ledger.resume.src_gen),
		Int32GetDatum((int32) ledger.resume.granule)
	};
	bool		nulls[lengthof(values)] = {0};

	return sift_result_row(fcinfo, values, nulls);
}

PG_FUNCTION_INFO_V1(sift_test_derived_baseline);

Datum
sift_test_derived_baseline(PG_FUNCTION_ARGS)
{
	Relation index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	bool guarded = sift_horizon_read_guard(index);
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftDerivedLedger ledger;

	sift_derived_ledger_read(index, &meta, &ledger, false);
	sift_horizon_read_unguard(index, guarded);
	index_close(index, AccessShareLock);
	if (ledger.validated.count != 1 || !ledger.n)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("expected one validated source")));
	const SiftDerivedLinkEntry *link = &ledger.records[ledger.n - 1].link;
	const SiftDerivedEpoch *epoch = ledger.epochs;

	PG_RETURN_BOOL(link->src_gen == epoch->src_gen && link->src_ndead < epoch->ndead &&
				   link->src_dv_gen <= epoch->dv_gen && ledger.validated.version > 0);
}

PG_FUNCTION_INFO_V1(sift_test_derived_format);

Datum
sift_test_derived_format(PG_FUNCTION_ARGS)
{
	const int legacy = PG_GETARG_INT32(1);
	Relation index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), ShareUpdateExclusiveLock);
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftDerivedLedger ledger;

	if (index->rd_rel->relam != sift_catalog()->proj_am && index->rd_rel->relam != sift_catalog()->preagg_am)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("expected a projection or preaggregate")));
	sift_derived_ledger_read(index, &meta, &ledger, false);
	if (legacy)
	{
		SiftDerivedLedger next = ledger;
		SiftUncommittedGuard guard;

		next.legacy = legacy;
		next.validated = (SiftDerivedWatermark) {0};
		sift_uncommitted_guard_init(&guard, index);
		sift_derived_ledger_write(index, &next, &ledger, &guard);
		meta = sift_col_meta_read(index);
		sift_derived_ledger_read(index, &meta, &ledger, false);
	}
	index_close(index, ShareUpdateExclusiveLock);
	PG_RETURN_INT32(ledger.v3 ? 60 : ledger.keyed ? 22 : ledger.directory ? 21 : 20);
}

PG_FUNCTION_INFO_V1(sift_test_derived_scope_key_rows);

/* (scope): its ledger written again linking the keys of its summary, as a library before SIFT_ROCOMPAT_SCOPE_BASE_ROWS wrote it (the bit is the caller's to clear) */
Datum
sift_test_derived_scope_key_rows(PG_FUNCTION_ARGS)
{
	Relation index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), ShareUpdateExclusiveLock);
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftDerivedLedger ledger;
	SiftDerivedLedger next;
	SiftUncommittedGuard guard;

	if (index->rd_rel->relam != sift_catalog()->scope_am)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("expected a scope")));
	sift_derived_ledger_read(index, &meta, &ledger, false);
	next = ledger;
	next.links_base_rows = false;
	next.header.total_linked_rows = 0;
	for (int i = 0; i < ledger.n; i++)
		if (!sift_derived_is_synthetic_gen(ledger.records[i].link.src_gen))
			next.header.total_linked_rows += ledger.records[i].part.nrows;
	sift_uncommitted_guard_init(&guard, index);
	sift_derived_ledger_write(index, &next, &ledger, &guard);
	index_close(index, ShareUpdateExclusiveLock);
	PG_RETURN_INT64((int64) next.header.total_linked_rows);
}
#endif

/*
 * Batch extents without coalescing: part headers, extlist pages, and directory blocks
 * live in metadata slabs while part payloads live in the general FSM, and FSM reclaim
 * classifies each extent by its start block alone.
 */
void
sift_derived_retire_push(Relation index, SiftExtent *batch, int *nbatch, const SiftExtent *ext, int n, FullTransactionId horizon)
{
	for (int i = 0; i < n; i++)
	{
		if (*nbatch == SIFT_FSM_QUEUE_CAP)
		{
			sift_fsm_release(index, batch, *nbatch, horizon);
			*nbatch = 0;
		}
		batch[(*nbatch)++] = ext[i];
	}
}

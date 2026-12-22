#include "postgres.h"
#include "core/bounds.h"

#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#endif

#include "col/f2/derived/ledger_dir_int.h"
#include "core/page_io.h"

#ifdef SIFT_TESTING
#include "access/genam.h"
#include "core/catname.h"
#include "core/horizon.h"
#include "core/sql/sql.h"
#endif

bool
sift_derived_dir_wants_v4(const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous)
{
	if (!sift_f24_ext_write_allowed())
		return false;
	if (previous != NULL && previous->v4)
		return true;
	return ledger->n > 254 || ledger->validated.count > 254;
}

static void
v4_decode_slice(Relation index, BlockNumber blk, const SiftDerivedSliceRecord *s,
				const char *compact_base, uint16 ncompact,
				const char *full_base, uint16 nfull,
				const char *stamps_base, uint16 nstamps,
				SiftDerivedRecord *out)
{
	memset(out, 0, sizeof(*out));
	out->link.src_gen = s->src_gen;
	out->link.derived_gen = s->derived_gen;
	out->link.src_dv_gen = s->src_dv_gen;
	out->link.src_ndead = s->src_ndead;
	out->link.flags = s->flags;
	out->granule = s->granule;
	out->payload_slice = s->payload_slice;

	if (s->part_slot == DERIVED_SLICE_NO_PART)
	{
		if (s->slice_flags & DERIVED_SLICE_FULL_PART)
			SIFT_CORRUPT(index, "Block %u has an invalid Format 2.5 slice part slot.", blk);
	}
	else if (s->slice_flags & DERIVED_SLICE_FULL_PART)
	{
		if (s->part_slot >= nfull)
			SIFT_CORRUPT(index, "Block %u has an out-of-range Format 2.5 full part slot.", blk);
		memcpy(&out->part, full_base + (Size) s->part_slot * sizeof(SiftPartDesc), sizeof(SiftPartDesc));
	}
	else
	{
		DerivedCompactPart cp;

		if (s->part_slot >= ncompact)
			SIFT_CORRUPT(index, "Block %u has an out-of-range Format 2.5 compact part slot.", blk);
		memcpy(&cp, compact_base + (Size) s->part_slot * sizeof(DerivedCompactPart), sizeof(cp));
		out->part.part_gen = s->derived_gen;
		out->part.level = cp.level;
		out->part.ext_flags = cp.ext_flags;
		out->part.flags = cp.flags;
		out->part.header_blk = cp.header_blk;
		out->part.dv_blk = InvalidBlockNumber;
		out->part.col_delta_blk = InvalidBlockNumber;
		out->part.dv_max_xid = InvalidFullTransactionId;
		out->part.tid_min = UINT64_MAX;
		out->part.nrows = (uint64) s->nrows_lo;
		out->part.nbytes = (uint64) cp.nbytes;
		out->part.ngranules = (uint32) cp.ngranules;
		out->part.section_flags = (uint32) cp.section_flags;
		if ((out->part.section_flags & SIFT_PART_DESC_EXACT_MASK) != 0 &&
			(out->part.section_flags & SIFT_PART_DESC_VARIANT_EXC) == 0)
			out->part.variant_exact_mask = UINT64_MAX;
	}

	if (s->slice_flags & DERIVED_SLICE_HAS_STAMPS)
	{
		const uint16 st_idx = (uint16) (s->slice_flags >> 8);

		if (st_idx >= nstamps)
			SIFT_CORRUPT(index, "Block %u has an out-of-range Format 2.5 lookup stamp slot.", blk);
		memcpy(out->lookup_stamp, stamps_base + (Size) st_idx * LOOKUP_CERT_BYTES, LOOKUP_CERT_BYTES);
	}
}

void
sift_derived_v4_leaf_decode(Relation index, BlockNumber blk, const char *payload, Size payload_len,
							int n, SiftDerivedRecord *out, Size *used_out)
{
	DerivedV4LeafHeader hdr;

	if (payload_len < sizeof(hdr) || n < 0 || n > V4_LEAF_LZ4_CAP)
		SIFT_CORRUPT(index, "Block %u has a truncated Format 2.5 derived leaf.", blk);
	memcpy(&hdr, payload, sizeof(hdr));
	if ((hdr.flags & ~V4_LEAF_FLAG_LZ4) != 0)
		SIFT_CORRUPT(index, "Block %u has an invalid Format 2.5 derived leaf header.", blk);

	const bool	is_lz4 = (hdr.flags & V4_LEAF_FLAG_LZ4) != 0;
	const Size	slices_sz = (Size) n * sizeof(SiftDerivedSliceRecord);
	const Size	compact_sz = (Size) hdr.ncompact * sizeof(DerivedCompactPart);
	const Size	full_sz = (Size) hdr.nfull * sizeof(SiftPartDesc);
	const Size	stamps_sz = (Size) hdr.nstamps * LOOKUP_CERT_BYTES;
	const Size	raw_need = slices_sz + compact_sz + full_sz + stamps_sz;
	const char *body = payload + sizeof(hdr);
	char	   *lz4_raw = NULL;

	if (is_lz4)
	{
#ifdef SIFT_HAVE_LZ4
		const Size	clen = payload_len - sizeof(hdr);

		if (raw_need == 0 || clen == 0)
			SIFT_CORRUPT(index, "Block %u has an empty LZ4 Format 2.5 derived leaf.", blk);
		lz4_raw = palloc(raw_need);
		if (LZ4_decompress_safe(body, lz4_raw, (int) clen, (int) raw_need) != (int) raw_need)
			SIFT_CORRUPT(index, "Block %u has a corrupted LZ4 Format 2.5 derived leaf.", blk);
		body = lz4_raw;
		if (used_out != NULL)
			*used_out = payload_len;
#else
		SIFT_CORRUPT(index, "Block %u requires LZ4 support for Format 2.5 derived leaf.", blk);
#endif
	}
	else
	{
		if (n > (int) V4_LEAF_CAP || sizeof(hdr) + raw_need > payload_len)
			SIFT_CORRUPT(index, "Block %u has a Format 2.5 derived leaf payload overflow.", blk);
		if (used_out != NULL)
			*used_out = sizeof(hdr) + raw_need;
	}

	const char *slices_base = body;
	const char *compact_base = slices_base + slices_sz;
	const char *full_base = compact_base + compact_sz;
	const char *stamps_base = full_base + full_sz;

	if (out != NULL)
	{
		for (int i = 0; i < n; i++)
		{
			SiftDerivedSliceRecord s;

			memcpy(&s, slices_base + (Size) i * sizeof(s), sizeof(s));
			v4_decode_slice(index, blk, &s, compact_base, hdr.ncompact,
							full_base, hdr.nfull, stamps_base, hdr.nstamps, &out[i]);
		}
	}
	if (lz4_raw != NULL)
		pfree(lz4_raw);
}

void
sift_derived_v4_leaf_decode_one(Relation index, BlockNumber blk, const char *payload, Size payload_len,
								int n, int idx, SiftDerivedRecord *out)
{
	DerivedV4LeafHeader hdr;

	if (payload_len < sizeof(hdr) || n <= 0 || idx < 0 || idx >= n || n > V4_LEAF_LZ4_CAP)
		SIFT_CORRUPT(index, "Block %u has an invalid Format 2.5 derived leaf index.", blk);
	memcpy(&hdr, payload, sizeof(hdr));
	if ((hdr.flags & ~V4_LEAF_FLAG_LZ4) != 0)
		SIFT_CORRUPT(index, "Block %u has an invalid Format 2.5 derived leaf header.", blk);

	const bool	is_lz4 = (hdr.flags & V4_LEAF_FLAG_LZ4) != 0;
	const Size	slices_sz = (Size) n * sizeof(SiftDerivedSliceRecord);
	const Size	compact_sz = (Size) hdr.ncompact * sizeof(DerivedCompactPart);
	const Size	full_sz = (Size) hdr.nfull * sizeof(SiftPartDesc);
	const Size	stamps_sz = (Size) hdr.nstamps * LOOKUP_CERT_BYTES;
	const Size	raw_need = slices_sz + compact_sz + full_sz + stamps_sz;
	const char *body = payload + sizeof(hdr);
	char	   *lz4_raw = NULL;

	if (is_lz4)
	{
#ifdef SIFT_HAVE_LZ4
		const Size	clen = payload_len - sizeof(hdr);

		if (raw_need == 0 || clen == 0)
			SIFT_CORRUPT(index, "Block %u has an empty LZ4 Format 2.5 derived leaf.", blk);
		lz4_raw = palloc(raw_need);
		if (LZ4_decompress_safe(body, lz4_raw, (int) clen, (int) raw_need) != (int) raw_need)
			SIFT_CORRUPT(index, "Block %u has a corrupted LZ4 Format 2.5 derived leaf.", blk);
		body = lz4_raw;
#else
		SIFT_CORRUPT(index, "Block %u requires LZ4 support for Format 2.5 derived leaf.", blk);
#endif
	}
	else if (n > (int) V4_LEAF_CAP || sizeof(hdr) + raw_need > payload_len)
		SIFT_CORRUPT(index, "Block %u has a Format 2.5 derived leaf payload overflow.", blk);

	const char *slices_base = body;
	const char *compact_base = slices_base + slices_sz;
	const char *full_base = compact_base + compact_sz;
	const char *stamps_base = full_base + full_sz;
	SiftDerivedSliceRecord s;

	memcpy(&s, slices_base + (Size) idx * sizeof(s), sizeof(s));
	v4_decode_slice(index, blk, &s, compact_base, hdr.ncompact,
					full_base, hdr.nfull, stamps_base, hdr.nstamps, out);
	if (lz4_raw != NULL)
		pfree(lz4_raw);
}

void
sift_derived_v4_decode_root(Relation index, BlockNumber blk, const GranuleDirPage *page,
							int nrecords, SiftDerivedLedger *ledger, uint32 *leaves_out)
{
	DerivedRootV4 root4;
	const uint8 mode = page->root.link_mode;
	const uint32 leaves = page->ordinal;
	const uint32 max_leaves = (uint32) Max(2, nrecords + 1);

	if (!leaves || leaves > max_leaves || (nrecords == 0 && leaves != 1) ||
		(uint64) leaves * V4_LEAF_LZ4_CAP < (uint64) nrecords ||
		mode < SIFT_DERIVED_PART_1TO1 || mode > SIFT_DERIVED_GRANULE_LINKS ||
		page->root.derived_state < SIFT_DERIVED_BUILDING || page->root.derived_state > SIFT_DERIVED_STALE)
		SIFT_CORRUPT(index, "Block %u has an invalid Format 2.5 derived directory root.", blk);
	memcpy(&root4, page->entries, sizeof(root4));
	if ((root4.v3.flags & ~DERIVED_ROOT_V3_KNOWN_FLAGS) != 0 || root4.v4_flags != 0)
		SIFT_CORRUPT(index, "Block %u has an invalid Format 2.5 derived root extension.", blk);

	const DerivedRootV3 *root = &root4.v3;

	if (root->flags & DERIVED_ROOT_V3_HAS_DIAG)
	{
		if ((root->diag_version & UINT32_C(0xFFFF)) != DERIVED_ROOT_V3_DIAG_VERSION)
			SIFT_CORRUPT(index, "Block %u has an invalid Format 2.5 derived diagnostic summary.", blk);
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
	ledger->v4 = true;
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
			SIFT_CORRUPT(index, "Block %u has an invalid Format 2.5 derived resume cursor.", blk);
	}
	else
		ledger->resume = (SiftDerivedResumeCursor) {0};
	if (root->flags & DERIVED_ROOT_V3_HAS_VALIDATED)
	{
		const bool legacy_mismatch = !ledger->resume.src_gen &&
			root->validated.count > (uint32) nrecords &&
			ledger->header.derived_state == SIFT_DERIVED_READY &&
			root->validated.version != 0 &&
			root->validated.version >= ledger->header.synced_base_manifest_version;

		ledger->validated = root->validated;
		if (ledger->validated.count > MaxAllocSize / sizeof(SiftDerivedEpoch) ||
			(!ledger->resume.src_gen && ledger->validated.count > (uint32) nrecords && !legacy_mismatch) ||
			(!ledger->validated.count && BlockNumberIsValid(ledger->validated.head)))
			SIFT_CORRUPT(index, "Block %u has an invalid Format 2.5 derived validation watermark.", blk);
	}
	else
		ledger->validated = (SiftDerivedWatermark) {0};

	ledger->epoch_digest = root4.epoch_digest;
	ledger->epoch_levels = root4.epoch_levels;
	ledger->epoch_pages = root4.epoch_pages;
	if (ledger->validated.count > 0 && BlockNumberIsValid(ledger->validated.head))
	{
		if (ledger->epoch_levels == 0 || ledger->epoch_levels > 3 || ledger->epoch_pages == 0)
			SIFT_CORRUPT(index, "Block %u has an invalid Format 2.5 EpochTree header.", blk);
	}
	else if (ledger->epoch_levels != 0 || ledger->epoch_pages != 0)
		SIFT_CORRUPT(index, "Block %u has unexpected Format 2.5 EpochTree metadata.", blk);
	*leaves_out = leaves;
}

void
sift_derived_v4_encode_root(const SiftDerivedLedger *ledger, const SiftDerivedWatermark *validated,
							uint64 epoch_digest, uint16 epoch_levels, uint32 epoch_pages,
							DerivedRootV4 *out)
{
	memset(out, 0, sizeof(*out));
	sift_derived_v3_encode_root(ledger, validated, &out->v3);
	out->epoch_digest = epoch_digest;
	out->epoch_levels = epoch_levels;
	out->v4_flags = 0;
	out->epoch_pages = epoch_pages;
}

void
sift_derived_v4_read_root_branches(Relation index, BlockNumber root_blk, uint64 gen,
								   DerivedBranchEntry *out, int n)
{
	PGAlignedBlock image;
	Buffer		buf = sift_blk_read(index, root_blk, BUFFER_LOCK_SHARE);
	const GranuleDirPage *page = (const GranuleDirPage *) SiftPageGetData(image.data);
	const Size	bytes = (Size) n * sizeof(DerivedBranchEntry);

	memcpy(image.data, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(index, image.data, root_blk, SIFT_PT_DERIVED_LINK, gen, 0);
	if (!sift_page_sum_ok(image.data) || page->magic != DERIVED_DIR_V4_MAGIC ||
		page->n != n || SiftPageGetUsed(image.data) < DIR_HEADER + sizeof(DerivedRootV4) + bytes)
		SIFT_CORRUPT(index, "Block %u has an invalid Format 2.5 root branch.", root_blk);
	memcpy(out, page->entries + sizeof(DerivedRootV4), bytes);
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_derived_v4_state);

Datum
sift_test_derived_v4_state(PG_FUNCTION_ARGS)
{
	Relation	index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	bool		guarded = sift_horizon_read_guard(index);
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftDerivedLedger ledger = {0};
	int			levels = 0;
	int			nleaves = 0;

	if (sift_derived_meta_has_dir(&meta))
	{
		SiftDerivedCursor *cursor = sift_derived_cursor_open(index, &meta, &ledger);

		levels = cursor->shape.levels;
		nleaves = cursor->shape.count[0];
		pfree(cursor);
	}
	else
		sift_derived_ledger_read(index, &meta, &ledger, true);
	sift_horizon_read_unguard(index, guarded);
	index_close(index, AccessShareLock);

	Datum		values[] = {
		BoolGetDatum(ledger.v4),
		Int32GetDatum(levels),
		Int32GetDatum(nleaves),
		Int32GetDatum((int32) ledger.epoch_levels),
		Int32GetDatum((int32) ledger.epoch_pages),
		BoolGetDatum(ledger.epoch_digest != 0),
		Int32GetDatum((int32) ledger.validated.count)
	};
	bool		nulls[lengthof(values)] = {0};

	return sift_result_row(fcinfo, values, nulls);
}
#endif

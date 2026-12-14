/*
 * col/f2/del/delvec_v2.c - DV v2 dirty-granule coverage validation, O(1) coverage reader, and test counters.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/del/delvec_v2.h"
#include "core/hash.h"
#include "core/memtrack.h"

#ifndef SIFT_HREF_STANDALONE
#include "storage/bufmgr.h"
#include "utils/array.h"
#include "col/f2/del/delvec_delta.h"
#include "core/f2/manifest/manifest.h"
#include "core/page_io.h"
#include "core/popcount.h"
#include "table/f2/col_delta/dir_cov.h"
#endif

#ifdef SIFT_TESTING
uint64		sift_test_dv_v2_neg_hits = 0;
uint64		sift_test_dv_full_loads = 0;
#endif

const char *
sift_dv_cov_check_stream(const char *bytes, uint32 base_len, uint32 *entries_off_out)
{
	const SiftDvHeaderData *h = (const SiftDvHeaderData *) bytes;
	SiftDvCoverage cov;
	uint64		expect_nwords;
	uint64		expect_off;
	uint32		crc;

	if (!sift_dv_hdr_is_v2(h))
	{
		*entries_off_out = sizeof(SiftDvHeaderData);
		return NULL;
	}
	if (base_len < sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage))
		return "the v2 deletion vector is too short for its coverage header";
	memcpy(&cov, bytes + sizeof(SiftDvHeaderData), sizeof(cov));
	expect_nwords = ((uint64) h->ngranules + 63) / 64;
	expect_off = sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage) + expect_nwords * sizeof(uint64);
	if (cov.coverage_flags != 0 || cov.nwords != expect_nwords || cov.entries_off != expect_off)
		return "the v2 deletion vector coverage header does not match its granule count";
	if (expect_off > base_len)
		return "the v2 deletion vector coverage bitmap lies outside the base stream";
	crc = cov.nwords > 0
		? sift_crc32c(bytes + sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage),
					  (Size) cov.nwords * sizeof(uint64))
		: 0;
	if (crc != cov.bitmap_crc)
		return "the v2 deletion vector coverage bitmap checksum does not match";
	*entries_off_out = cov.entries_off;
	return NULL;
}

uint32
sift_dvd_base_crc(const char *bytes, uint32 base_len)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, dv_base_crc_visits, count));
	/* check-memory: allow the base vector copy while computing its delta-tail checksum */
	char	   *tmp = MemoryContextAllocHuge(CurrentMemoryContext, base_len);
	uint32		crc;

	memcpy(tmp, bytes, base_len);
	memset(tmp + offsetof(SiftDvHeaderData, xid_min), 0, 2 * sizeof(FullTransactionId));
	memset(tmp + offsetof(SiftDvHeaderData, ndead_total), 0, sizeof(uint64));
	memset(tmp + offsetof(SiftDvHeaderData, stream_len), 0, sizeof(uint32));
	memset(tmp + offsetof(SiftDvHeaderData, pad), 0, sizeof(uint32));
	if (sift_dv_hdr_is_v2((const SiftDvHeaderData *) tmp) && base_len >= sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage))
	{
		SiftDvCoverage cov;

		memcpy(&cov, tmp + sizeof(SiftDvHeaderData), sizeof(cov));
		memset(tmp + sizeof(SiftDvHeaderData) + offsetof(SiftDvCoverage, bitmap_crc), 0, sizeof(uint32));
		if (sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage) + (uint64) cov.nwords * sizeof(uint64) <= base_len)
			memset(tmp + sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage), 0, (Size) cov.nwords * sizeof(uint64));
	}
	crc = sift_crc32c(tmp + 12, base_len - 12);
	pfree(tmp);
	return crc;
}

const char *
sift_dvd_check_stream(const char *bytes, uint32 len, uint64 part_gen, uint64 dv_gen, uint32 *base_len)
{
	const SiftDvHeaderData *h = (const SiftDvHeaderData *) bytes;
	const char *cwhy;
	uint32		ent_off = sizeof(SiftDvHeaderData);
	bool		tail;

	if (len < sizeof(SiftDvHeaderData) || h->magic != SIFT_DV_MAGIC || !sift_dv_hdr_ver_ok(h) || h->stream_len != len)
		return "the deletion vector has the wrong magic or size";
	tail = (h->flags & SIFT_DV_FLAG_DELTA_TAIL) != 0;
	if (tail && (h->pad < sizeof(SiftDvHeaderData) || h->pad > len || (h->pad & 3) != 0))
		return "the delta tail of the deletion vector starts outside it";
	*base_len = tail ? h->pad : len;
	if ((cwhy = sift_dv_cov_check_stream(bytes, *base_len, &ent_off)) != NULL)
		return cwhy;
	if (h->crc32c != (tail ? sift_dvd_base_crc(bytes, *base_len) : sift_crc32c(bytes + 12, len - 12)))
		return "the deletion vector has the wrong checksum";
	if (h->part_gen != part_gen || h->dv_gen != dv_gen || (uint64) ent_off + (uint64) h->ndirty_granules * sizeof(SiftDvGranuleEntry) > *base_len)
		return "the deletion vector belongs to another part or generation";
	return NULL;
}

#ifndef SIFT_HREF_STANDALONE

static void
read_cov_pages(Relation rel, BlockNumber first_blk, uint64 dv_gen, uint32 need_bytes, char *dst)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, dv_read_cov_pages_visits, count));
	uint32		copied = 0;
	uint32		page_no = 0;

	while (copied < need_bytes)
	{
		BlockNumber blk = (BlockNumber) ((uint64) first_blk + page_no);
		Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
		const char *pg = (const char *) BufferGetPage(buf);
		uint32		used;
		uint32		take;

		sift_page_expect(rel, (Page) pg, blk, SIFT_PT_DELVEC, dv_gen, SIFT_PART_ID_ANY);
		used = SiftPageGetUsed(pg);
		take = Min(need_bytes - copied, (uint32) SIFT_PAGE_PAYLOAD);
		if (used < take)
		{
			UnlockReleaseBuffer(buf);
			SIFT_CORRUPT(rel, "Block %u: truncated v2 deletion vector coverage page.", blk);
		}
		memcpy(dst + copied, SiftPageGetData(pg), take);
		UnlockReleaseBuffer(buf);
		copied += take;
		page_no++;
	}
}

bool
sift_dv_read_coverage(Relation rel, const SiftPartDesc *d,
					  uint64 **bits_out, uint32 *nwords_out, uint32 *stream_len_out)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, dv_read_coverage_visits, count));
	Buffer		buf;
	const char *pg;
	const SiftDvHeaderData *h;
	SiftDvHeaderData hcopy;
	BlockNumber data_blk = d->dv_blk;
	SiftDvCoverage cov;
	uint64		expect_nwords;
	uint64		need_bytes;
	uint64	   *bits;
	uint32		crc;

	*bits_out = NULL;
	*nwords_out = 0;
	if (stream_len_out != NULL)
		*stream_len_out = 0;
	if (d->dv_blk == InvalidBlockNumber)
		return false;
	buf = sift_blk_read(rel, d->dv_blk, BUFFER_LOCK_SHARE);
	pg = (const char *) BufferGetPage(buf);
	sift_page_expect(rel, (Page) pg, d->dv_blk, SIFT_PT_DELVEC, d->dv_gen, SIFT_PART_ID_ANY);
	h = (const SiftDvHeaderData *) SiftPageGetData(pg);
	if (h->magic != SIFT_DV_MAGIC || !sift_dv_hdr_ver_ok(h))
	{
		UnlockReleaseBuffer(buf);
		SIFT_CORRUPT(rel, "Block %u: deletion vector has invalid magic or version.", d->dv_blk);
	}
	if (!sift_dv_hdr_is_v2(h))
	{
		UnlockReleaseBuffer(buf);
		return false;
	}
	hcopy = *h;
	if (hcopy.nextents > 1)
	{
		SiftExtent	first_ext;

		if (SiftPageGetUsed(pg) < sizeof(SiftDvHeaderData) + sizeof(SiftExtent))
		{
			UnlockReleaseBuffer(buf);
			SIFT_CORRUPT(rel, "Block %u: multi-extent v2 deletion vector directory is truncated.", d->dv_blk);
		}
		memcpy(&first_ext, SiftPageGetData(pg) + sizeof(SiftDvHeaderData), sizeof(first_ext));
		data_blk = first_ext.start;
		UnlockReleaseBuffer(buf);
		buf = sift_blk_read(rel, data_blk, BUFFER_LOCK_SHARE);
		pg = (const char *) BufferGetPage(buf);
		sift_page_expect(rel, (Page) pg, data_blk, SIFT_PT_DELVEC, d->dv_gen, SIFT_PART_ID_ANY);
	}
	expect_nwords = ((uint64) hcopy.ngranules + 63) / 64;
	need_bytes = sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage) + expect_nwords * sizeof(uint64);
	if (need_bytes <= SIFT_PAGE_PAYLOAD)
	{
		if (SiftPageGetUsed(pg) < need_bytes)
		{
			UnlockReleaseBuffer(buf);
			SIFT_CORRUPT(rel, "Block %u: v2 deletion vector coverage exceeds page used bytes.", data_blk);
		}
		memcpy(&cov, SiftPageGetData(pg) + sizeof(SiftDvHeaderData), sizeof(cov));
		bits = expect_nwords > 0 ? palloc((Size) expect_nwords * sizeof(uint64)) : NULL;
		if (expect_nwords > 0)
			memcpy(bits, SiftPageGetData(pg) + sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage),
				   (Size) expect_nwords * sizeof(uint64));
		UnlockReleaseBuffer(buf);
	}
	else
	{
		char	   *raw;

		UnlockReleaseBuffer(buf);
		/* check-memory: allow v2 deletion vector coverage prefix bounded by ngranules / 8 bytes */
		raw = MemoryContextAllocHuge(CurrentMemoryContext, (Size) need_bytes);
		read_cov_pages(rel, data_blk, d->dv_gen, (uint32) need_bytes, raw);
		memcpy(&cov, raw + sizeof(SiftDvHeaderData), sizeof(cov));
		bits = expect_nwords > 0 ? palloc((Size) expect_nwords * sizeof(uint64)) : NULL;
		if (expect_nwords > 0)
			memcpy(bits, raw + sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage),
				   (Size) expect_nwords * sizeof(uint64));
		pfree(raw);
	}
	if (cov.coverage_flags != 0 || cov.nwords != expect_nwords || cov.entries_off != need_bytes)
	{
		if (bits != NULL)
			pfree(bits);
		SIFT_CORRUPT(rel, "Block %u: v2 deletion vector coverage header mismatch.", data_blk);
	}
	crc = cov.nwords > 0 ? sift_crc32c((const char *) bits, (Size) cov.nwords * sizeof(uint64)) : 0;
	if (crc != cov.bitmap_crc)
	{
		if (bits != NULL)
			pfree(bits);
		SIFT_CORRUPT(rel, "Block %u: v2 deletion vector coverage bitmap checksum mismatch.", data_blk);
	}
	*bits_out = bits;
	*nwords_out = cov.nwords;
	if (stream_len_out != NULL)
		*stream_len_out = hcopy.stream_len;
	return true;
}

bool
sift_dv_v2_dirty_granules(Relation rel, const SiftPartDesc *d,
						  uint32 ngranules, uint64 *dirty_bits, uint32 *ndirty_out)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, dv_v2_dirty_granules_visits, count));
	uint64	   *cov_bits = NULL;
	uint32		cov_nwords = 0;
	uint32		need_w = (uint32) (((uint64) ngranules + 63) / 64);
	uint32		res = 0;

	if (!sift_dv_read_coverage(rel, d, &cov_bits, &cov_nwords, NULL))
		return false;
	if (dirty_bits != NULL && cov_bits != NULL && need_w > 0)
	{
		uint32		cw = Min(need_w, cov_nwords);

		for (uint32 w = 0; w < cw; w++)
			dirty_bits[w] |= cov_bits[w];
		for (uint32 w = 0; w < need_w; w++)
			res += sift_pc64(dirty_bits[w]);
	}
	else if (cov_bits != NULL)
	{
		uint32		cw = Min(need_w, cov_nwords);

		for (uint32 w = 0; w < cw; w++)
			res += sift_pc64(cov_bits[w]);
	}
	if (cov_bits != NULL)
		pfree(cov_bits);
	*ndirty_out = res;
	return true;
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_f2_cddir_dv_v2_counters);
Datum
sift_test_f2_cddir_dv_v2_counters(PG_FUNCTION_ARGS)
{
	Datum		counters[] = {
		Int64GetDatum(sift_test_cddir_v2_neg_hits),
		Int64GetDatum(sift_test_cddir_dsm_hits),
		Int64GetDatum(sift_test_dv_v2_neg_hits),
		Int64GetDatum(sift_test_dv_full_loads),
	};

	sift_test_cddir_v2_neg_hits = 0;
	sift_test_cddir_dsm_hits = 0;
	sift_test_dv_v2_neg_hits = 0;
	sift_test_dv_full_loads = 0;
	PG_RETURN_ARRAYTYPE_P(construct_array_builtin(counters, lengthof(counters), INT8OID));
}
#endif

#endif							/* SIFT_HREF_STANDALONE */

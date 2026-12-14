/*
 * table/f2/col_delta/dir_cov.c - CDDIR v2 sparse coverage records and DSM parallel view helpers.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "storage/bufmgr.h"
#include "core/f2/manifest/tail.h"
#include "core/hash.h"
#include "core/page_io.h"
#include "core/xid_cache.h"
#include "core/xlog.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/dir_cov.h"

#ifdef SIFT_TESTING
uint64		sift_test_cddir_v2_neg_hits = 0;
uint64		sift_test_cddir_dsm_hits = 0;
#endif

static int
cov_cmp(const void *a, const void *b)
{
	const SiftCdCoverage *x = a;
	const SiftCdCoverage *y = b;

	if (x->part_gen != y->part_gen)
		return x->part_gen < y->part_gen ? -1 : 1;
	if (x->word_no != y->word_no)
		return x->word_no < y->word_no ? -1 : 1;
	if (x->page_ordinal != y->page_ordinal)
		return x->page_ordinal < y->page_ordinal ? -1 : 1;
	return 0;
}

uint32
sift_cddir_cov_sort_merge(SiftCdCoverage *cov, uint32 n)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_sort_merge_visits, count));
	uint32		out = 0;

	if (n == 0)
		return 0;
	if (n > 1)
		qsort(cov, n, sizeof(SiftCdCoverage), cov_cmp);
	for (uint32 i = 0; i < n; i++)
	{
		if (cov[i].granules == 0)
			continue;
		if (out > 0 &&
			cov[out - 1].part_gen == cov[i].part_gen &&
			cov[out - 1].word_no == cov[i].word_no &&
			cov[out - 1].page_ordinal == cov[i].page_ordinal)
		{
			cov[out - 1].granules |= cov[i].granules;
			cov[out - 1].flags |= cov[i].flags;
		}
		else
			cov[out++] = cov[i];
	}
	return out;
}

static int
cov_find_exact(const SiftCdCoverage *cov, uint32 n, uint64 part_gen, uint32 word_no, uint16 page_ordinal)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_find_exact_visits, count));
	uint32		lo = 0;
	uint32		hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		const SiftCdCoverage *c = &cov[mid];

		if (c->part_gen < part_gen ||
			(c->part_gen == part_gen && (c->word_no < word_no ||
										 (c->word_no == word_no && c->page_ordinal < page_ordinal))))
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo < n && cov[lo].part_gen == part_gen && cov[lo].word_no == word_no && cov[lo].page_ordinal == page_ordinal)
		return (int) lo;
	return -1;
}

uint32
sift_cddir_cov_extract_records(const uint8 *bytes, uint32 nbytes, uint16 page_ordinal,
							   SiftCdCoverage *out, uint32 cap)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_extract_records_visits, count));
	const uint8 *p = bytes;
	const uint8 *end = bytes + nbytes;
	uint32		n = 0;

	while (p < end)
	{
		SiftColDeltaEntryHdr rh;

		if ((uint32) (end - p) < sizeof(rh))
			break;
		memcpy(&rh, p, sizeof(rh));
		if (rh.rec_bytes < sizeof(rh) || rh.rec_bytes > (uint32) (end - p))
			break;
		if (n == cap)
			n = sift_cddir_cov_sort_merge(out, n);
		SIFT_INVARIANT(n < cap, "CDDIR v2 coverage extraction exceeded capacity %u", cap);
		out[n++] = (SiftCdCoverage) {
			.part_gen = rh.part_gen,
			.word_no = rh.granule_id >> 6,
			.page_ordinal = page_ordinal,
			.flags = 0,
			.granules = UINT64CONST(1) << (rh.granule_id & 63),
		};
		p += rh.rec_bytes;
	}
	return sift_cddir_cov_sort_merge(out, n);
}

uint32
sift_cddir_cov_extract_page(const char *page, uint16 page_ordinal,
							SiftCdCoverage *out, uint32 cap)
{
	const uint8 *first = sift_col_delta_page_first(page);
	const uint8 *end = sift_col_delta_page_end(page);

	if (end <= first)
		return 0;
	return sift_cddir_cov_extract_records(first, (uint32) (end - first), page_ordinal, out, cap);
}

bool
sift_cddir_page_is_v2(const char *page)
{
	const SiftColDeltaDirHdr *h = sift_cddir_page_hdr(page);

	return h->version == SIFT_CDDIR_VER_V2 && (h->flags & SIFT_CDDIR_HAS_COV) != 0;
}

const SiftCdCovHdr *
sift_cddir_cov_page_hdr(const char *page)
{
	const SiftColDeltaDirHdr *h = sift_cddir_page_hdr(page);

	return (const SiftCdCovHdr *) (SiftPageGetData(page) + sizeof(SiftColDeltaDirHdr) +
								   (Size) h->nentries * sizeof(SiftColDeltaDirEntry));
}

const SiftCdCoverage *
sift_cddir_cov_page_items(const char *page)
{
	return (const SiftCdCoverage *) ((const char *) sift_cddir_cov_page_hdr(page) + sizeof(SiftCdCovHdr));
}

const char *
sift_cddir_cov_page_check(const char *page)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_page_check_visits, count));
	const SiftColDeltaDirHdr *h = sift_cddir_page_hdr(page);
	const Size	entries_end = sizeof(SiftColDeltaDirHdr) + (Size) h->nentries * sizeof(SiftColDeltaDirEntry);
	const SiftCdCovHdr *ch;
	const SiftCdCoverage *cov;
	Size		need;
	uint32		crc;
	uint32		lo_ord;

	if (entries_end + sizeof(SiftCdCovHdr) > SiftPageGetUsed(page))
		return "a v2 column delta directory page is too short for its coverage header";
	ch = (const SiftCdCovHdr *) (SiftPageGetData(page) + entries_end);
	if (ch->magic != SIFT_CDCOV_MAGIC || ch->flags != 0)
		return "a v2 column delta directory page has an invalid coverage header";
	need = entries_end + sizeof(SiftCdCovHdr) + (Size) ch->ncov * sizeof(SiftCdCoverage);
	if (need != SiftPageGetUsed(page) || need > SIFT_PAGE_PAYLOAD)
		return "a v2 column delta directory page coverage length does not match page size";
	cov = (const SiftCdCoverage *) ((const char *) ch + sizeof(SiftCdCovHdr));
	crc = ch->ncov > 0 ? sift_crc32c((const char *) cov, (Size) ch->ncov * sizeof(SiftCdCoverage)) : 0;
	if (crc != ch->cov_crc)
		return "a v2 column delta directory page coverage checksum does not match";
	lo_ord = h->total_delta_pages - h->nentries;
	for (uint32 i = 0; i < ch->ncov; i++)
	{
		if (cov[i].flags != 0 || cov[i].granules == 0 ||
			cov[i].page_ordinal < lo_ord || cov[i].page_ordinal >= h->total_delta_pages)
			return "a v2 column delta directory coverage record is out of range";
	}
	return NULL;
}

void
sift_cddir_cov_page_init(Page page, uint64 gen, uint32 part_id,
						 BlockNumber next_dir_blk, uint32 pages_before)
{
	SiftColDeltaDirHdr *h;
	SiftCdCovHdr *ch;

	sift_cddir_page_init(page, gen, part_id, next_dir_blk, pages_before);
	h = (SiftColDeltaDirHdr *) SiftPageGetData(page);
	h->version = SIFT_CDDIR_VER_V2;
	h->flags = SIFT_CDDIR_HAS_COV;
	ch = (SiftCdCovHdr *) (SiftPageGetData(page) + sizeof(*h));
	*ch = (SiftCdCovHdr) {.magic = SIFT_CDCOV_MAGIC,.ncov = 0,.cov_crc = 0,.flags = 0};
	SiftPageSetUsed(page, sizeof(*h) + sizeof(*ch));
	sift_page_seal(page);
}

bool
sift_cddir_cov_page_room(const char *page, int add_entries, uint32 add_cov)
{
	const SiftColDeltaDirHdr *h = sift_cddir_page_hdr(page);
	uint32		cur_ncov = sift_cddir_page_is_v2(page) ? sift_cddir_cov_page_hdr(page)->ncov : 0;
	Size		need;

	if ((uint32) h->nentries + (uint32) add_entries > SIFT_CDDIR_MAX_ENTRIES)
		return false;
	need = sizeof(SiftColDeltaDirHdr) +
		(Size) (h->nentries + (uint32) add_entries) * sizeof(SiftColDeltaDirEntry) +
		sizeof(SiftCdCovHdr) +
		(Size) (cur_ncov + add_cov) * sizeof(SiftCdCoverage);
	return need <= SIFT_PAGE_PAYLOAD;
}

void
sift_cddir_cov_page_append(Page page, const SiftColDeltaDirEntry *ents, int n,
						   const SiftCdCoverage *cov, uint32 ncov,
						   uint32 expect_prev_total,
						   FullTransactionId min_xid, FullTransactionId max_xid)
{
	SiftColDeltaDirHdr *h = (SiftColDeltaDirHdr *) SiftPageGetData(page);
	Size		old_ent_bytes = (Size) h->nentries * sizeof(SiftColDeltaDirEntry);
	Size		new_ent_bytes = (Size) (h->nentries + (uint32) n) * sizeof(SiftColDeltaDirEntry);
	SiftCdCovHdr old_ch = *sift_cddir_cov_page_hdr((const char *) page);
	Size		old_cov_bytes = (Size) old_ch.ncov * sizeof(SiftCdCoverage);
	SiftCdCovHdr *new_ch;
	SiftCdCoverage *dst_cov;
	uint32		total_cov;

	SIFT_INVARIANT(sift_cddir_page_is_v2((const char *) page) &&
				   h->total_delta_pages == expect_prev_total && n > 0 &&
				   sift_cddir_cov_page_room((const char *) page, n, ncov),
				   "CDDIR v2 append (%d entries, %u cov at %u/%u) exceeds page bounds",
				   n, ncov, h->nentries, h->total_delta_pages);
	sift_cddir_upgrade(page);
	h->chain_mask = sift_cddir_widen(h->chain_mask, ents, n);
	/* Shift existing coverage block right to make room for new directory entries */
	memmove(SiftPageGetData(page) + sizeof(*h) + new_ent_bytes,
			SiftPageGetData(page) + sizeof(*h) + old_ent_bytes,
			sizeof(SiftCdCovHdr) + old_cov_bytes);
	memcpy(SiftPageGetData(page) + sizeof(*h) + old_ent_bytes, ents, (Size) n * sizeof(*ents));
	h->nentries += (uint32) n;
	h->total_delta_pages += (uint32) n;
	if (FullTransactionIdIsValid(min_xid))
	{
		if (!FullTransactionIdIsValid(h->min_xid) || FullTransactionIdPrecedes(min_xid, h->min_xid))
			h->min_xid = min_xid;
		h->max_xid = sift_fxid_max(h->max_xid, max_xid);
	}
	new_ch = (SiftCdCovHdr *) (SiftPageGetData(page) + sizeof(*h) + new_ent_bytes);
	dst_cov = (SiftCdCoverage *) ((char *) new_ch + sizeof(SiftCdCovHdr));
	if (ncov > 0)
		memcpy(dst_cov + old_ch.ncov, cov, (Size) ncov * sizeof(SiftCdCoverage));
	total_cov = sift_cddir_cov_sort_merge(dst_cov, old_ch.ncov + ncov);
	new_ch->magic = SIFT_CDCOV_MAGIC;
	new_ch->ncov = total_cov;
	new_ch->flags = 0;
	new_ch->cov_crc = total_cov > 0 ? sift_crc32c((const char *) dst_cov, (Size) total_cov * sizeof(SiftCdCoverage)) : 0;
	SiftPageSetUsed(page, sizeof(*h) + new_ent_bytes + sizeof(SiftCdCovHdr) +
					(Size) total_cov * sizeof(SiftCdCoverage));
	sift_page_seal(page);
}

bool
sift_cddir_cov_can_widen_last(const char *page, const SiftColDeltaBatch *b)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_can_widen_last_visits, count));
	const SiftColDeltaDirHdr *h;
	SiftCdCoverage add[SIFT_CDCOV_PAGE_CAP];
	uint32		nadd;
	const SiftCdCovHdr *ch;
	const SiftCdCoverage *cur;
	uint32		extra = 0;
	uint16		last_ord;

	if (!sift_cddir_page_is_v2(page) || b->nbytes == 0)
		return true;
	h = sift_cddir_page_hdr(page);
	last_ord = (uint16) (h->total_delta_pages - 1);
	nadd = sift_cddir_cov_extract_records(b->bytes, b->nbytes, last_ord, add, SIFT_CDCOV_PAGE_CAP);
	ch = sift_cddir_cov_page_hdr(page);
	cur = sift_cddir_cov_page_items(page);
	for (uint32 i = 0; i < nadd; i++)
		if (cov_find_exact(cur, ch->ncov, add[i].part_gen, add[i].word_no, last_ord) < 0)
			extra++;
	return sift_cddir_cov_page_room(page, 0, extra);
}

void
sift_cddir_cov_page_widen_last(Page page, const SiftColDeltaBatch *b)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_page_widen_last_visits, count));
	SiftColDeltaDirHdr *h = (SiftColDeltaDirHdr *) SiftPageGetData(page);
	SiftCdCoverage add[SIFT_CDCOV_PAGE_CAP];
	uint32		nadd;
	SiftCdCovHdr *ch;
	SiftCdCoverage *cur;
	uint16		last_ord;
	uint32		orig_ncov;
	uint32		total;

	if (!sift_cddir_page_is_v2((const char *) page) || b->nbytes == 0)
		return;
	last_ord = (uint16) (h->total_delta_pages - 1);
	nadd = sift_cddir_cov_extract_records(b->bytes, b->nbytes, last_ord, add, SIFT_CDCOV_PAGE_CAP);
	if (nadd == 0)
		return;
	ch = (SiftCdCovHdr *) (SiftPageGetData(page) + sizeof(*h) +
						   (Size) h->nentries * sizeof(SiftColDeltaDirEntry));
	cur = (SiftCdCoverage *) ((char *) ch + sizeof(SiftCdCovHdr));
	orig_ncov = ch->ncov;
	total = orig_ncov;
	for (uint32 i = 0; i < nadd; i++)
	{
		int			pos = cov_find_exact(cur, orig_ncov, add[i].part_gen, add[i].word_no, last_ord);

		if (pos >= 0)
			cur[pos].granules |= add[i].granules;
		else
		{
			Size		need = sizeof(*h) + (Size) h->nentries * sizeof(SiftColDeltaDirEntry) +
				sizeof(SiftCdCovHdr) + (Size) (total + 1) * sizeof(SiftCdCoverage);

			SIFT_INVARIANT(need <= SIFT_PAGE_PAYLOAD, "CDDIR v2 widen_last overflowed page");
			cur[total++] = add[i];
		}
	}
	total = sift_cddir_cov_sort_merge(cur, total);
	ch->ncov = total;
	ch->cov_crc = total > 0 ? sift_crc32c((const char *) cur, (Size) total * sizeof(SiftCdCoverage)) : 0;
	SiftPageSetUsed(page, sizeof(*h) + (Size) h->nentries * sizeof(SiftColDeltaDirEntry) +
					sizeof(SiftCdCovHdr) + (Size) total * sizeof(SiftCdCoverage));
	sift_page_seal(page);
}

const SiftCdCoverage *
sift_cddir_cov_for_gen(const SiftCdCoverage *cov, uint32 ncov,
					   uint64 part_gen, uint32 *count_out)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_for_gen_visits, count));
	uint32		lo = 0;
	uint32		hi = ncov;
	uint32		start;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (cov[mid].part_gen < part_gen)
			lo = mid + 1;
		else
			hi = mid;
	}
	start = lo;
	while (lo < ncov && cov[lo].part_gen == part_gen)
		lo++;
	*count_out = lo - start;
	return start < lo ? &cov[start] : NULL;
}

bool
sift_cddir_cov_granule_dirty(const SiftCdCoverage *cov, uint32 ncov,
							 uint64 part_gen, uint32 granule_id)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_granule_dirty_visits, count));
	uint32		cnt = 0;
	const SiftCdCoverage *slice = sift_cddir_cov_for_gen(cov, ncov, part_gen, &cnt);
	uint32		word_no = granule_id >> 6;
	uint64		bit = UINT64CONST(1) << (granule_id & 63);
	uint32		lo = 0;
	uint32		hi = cnt;

	if (slice == NULL)
		return false;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (slice[mid].word_no < word_no)
			lo = mid + 1;
		else
			hi = mid;
	}
	for (uint32 i = lo; i < cnt && slice[i].word_no == word_no; i++)
		if ((slice[i].granules & bit) != 0)
			return true;
	return false;
}

int
sift_cddir_cov_mark_pages(const SiftCdCoverage *cov, uint32 ncov,
						  uint64 part_gen, bool by_granule,
						  uint32 granule_lo, uint32 granule_hi,
						  uint8 *page_wanted, int npages)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_mark_pages_visits, count));
	uint32		cnt = 0;
	const SiftCdCoverage *slice;
	int			marked = 0;
	uint32		wlo = 0;
	uint32		whi = UINT32_MAX;
	uint32		lo = 0;

	if (part_gen == 0)
	{
		memset(page_wanted, 1, npages);
		return npages;
	}
	slice = sift_cddir_cov_for_gen(cov, ncov, part_gen, &cnt);
	if (slice == NULL)
		return 0;
	if (by_granule)
	{
		uint32		hi = cnt;

		wlo = granule_lo >> 6;
		whi = granule_hi >> 6;
		while (lo < hi)
		{
			uint32		mid = lo + (hi - lo) / 2;

			if (slice[mid].word_no < wlo)
				lo = mid + 1;
			else
				hi = mid;
		}
	}
	for (uint32 i = lo; i < cnt; i++)
	{
		uint64		mask = slice[i].granules;

		if (by_granule)
		{
			if (slice[i].word_no > whi)
				break;
			if (slice[i].word_no == wlo && (granule_lo & 63) != 0)
				mask &= ~((UINT64CONST(1) << (granule_lo & 63)) - 1);
			if (slice[i].word_no == whi && (granule_hi & 63) != 63)
				mask &= (UINT64CONST(1) << ((granule_hi & 63) + 1)) - 1;
		}
		if (mask != 0 && slice[i].page_ordinal < (uint32) npages && !page_wanted[slice[i].page_ordinal])
		{
			page_wanted[slice[i].page_ordinal] = 1;
			marked++;
		}
	}
	return marked;
}

uint32
sift_par_cdview_append(StringInfo shared, const SiftPartTailView *tv)
{
	SiftParCdViewHdr hdr;
	uint32		off;
	uint32		pad;

	if (tv == NULL || tv->ncd_entries <= 0 || tv->cd_entries == NULL)
		return 0;
	pad = (uint32) (MAXALIGN(shared->len) - shared->len);
	if (pad > 0)
		appendBinaryStringInfo(shared, "\0\0\0\0\0\0\0\0", pad);
	off = (uint32) shared->len;
	hdr = (SiftParCdViewHdr) {
		.magic = SIFT_PAR_CDVIEW_MAGIC,
		.nentries = (uint32) tv->ncd_entries,
		.ncov = tv->ncd_cov,
		.flags = tv->cd_cov_complete ? SIFT_PAR_CDVIEW_COV_COMPLETE : 0,
	};
	appendBinaryStringInfo(shared, (const char *) &hdr, sizeof(hdr));
	appendBinaryStringInfo(shared, (const char *) tv->cd_entries,
						   (Size) tv->ncd_entries * sizeof(SiftColDeltaDirEntry));
	if (tv->ncd_cov > 0 && tv->cd_cov != NULL)
		appendBinaryStringInfo(shared, (const char *) tv->cd_cov,
							   (Size) tv->ncd_cov * sizeof(SiftCdCoverage));
	return off;
}

void
sift_par_cdview_attach(const void *base, uint32 off, SiftPartTailView *tv)
{
	const char *p;
	const SiftParCdViewHdr *hdr;

	if (base == NULL)
		return;
	p = (const char *) base + off;
	hdr = (const SiftParCdViewHdr *) p;
	SIFT_INVARIANT(hdr->magic == SIFT_PAR_CDVIEW_MAGIC,
				   "parallel CDDIR view has invalid magic 0x%08x", hdr->magic);
	tv->cd_entries = (SiftColDeltaDirEntry *) (p + sizeof(SiftParCdViewHdr));
	tv->ncd_entries = (int) hdr->nentries;
	tv->cd_cov_complete = (hdr->flags & SIFT_PAR_CDVIEW_COV_COMPLETE) != 0;
	if (hdr->ncov > 0)
	{
		tv->cd_cov = (SiftCdCoverage *) (p + sizeof(SiftParCdViewHdr) +
										 (Size) hdr->nentries * sizeof(SiftColDeltaDirEntry));
		tv->ncd_cov = hdr->ncov;
	}
	else
	{
		tv->cd_cov = NULL;
		tv->ncd_cov = 0;
	}
#ifdef SIFT_TESTING
	sift_test_cddir_dsm_hits++;
#endif
}

static void
cov_append_buf(SiftCdCoverage **dst, uint32 *total, uint32 *cap, const SiftCdCoverage *src, uint32 k)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_append_buf_visits, count));
	if (k == 0)
		return;
	if (*total + k > *cap)
	{
		while (*total + k > *cap)
			*cap = *cap == 0 ? 32 : *cap * 2;
		/* check-memory: allow coverage records bounded by directory batch/chain */
		*dst = *dst != NULL ? repalloc(*dst, (Size) (*cap) * sizeof(SiftCdCoverage))
			: palloc((Size) (*cap) * sizeof(SiftCdCoverage));
	}
	memcpy(*dst + *total, src, (Size) k * sizeof(SiftCdCoverage));
	*total += k;
}

SiftCdCoverage *
sift_cddir_cov_batches_extract(Relation rel, const BlockNumber *blks,
							   const SiftColDeltaBatch *parts, int n,
							   uint32 first_ord, uint32 *ncov_out)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_batches_extract_visits, count));
	uint32		cap = (uint32) Max(n * 4, 16);
	SiftCdCoverage *out = palloc((Size) cap * sizeof(SiftCdCoverage));
	SiftCdCoverage tmp[SIFT_CDCOV_PAGE_CAP];
	uint32		total = 0;

	for (int i = 0; i < n; i++)
	{
		uint16		ord = (uint16) (first_ord + (uint32) i);
		uint32		k;

		if (parts[i].bytes != NULL)
			k = sift_cddir_cov_extract_records(parts[i].bytes, parts[i].nbytes, ord, tmp, SIFT_CDCOV_PAGE_CAP);
		else
		{
			Buffer		pbuf = sift_blk_read(rel, blks[i], BUFFER_LOCK_SHARE);

			k = sift_cddir_cov_extract_page((const char *) BufferGetPage(pbuf), ord, tmp, SIFT_CDCOV_PAGE_CAP);
			UnlockReleaseBuffer(pbuf);
		}
		cov_append_buf(&out, &total, &cap, tmp, k);
	}
	*ncov_out = sift_cddir_cov_sort_merge(out, total);
	return out;
}

const char *
sift_cddir_cov_promote_entries(BlockNumber head, int n,
							   const SiftColDeltaPageReader *reader,
							   SiftColDeltaDirEntry *entries,
							   SiftCdCoverage **cov_out, uint32 *ncov_out,
							   FullTransactionId *min_xid, FullTransactionId *max_xid)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_promote_entries_visits, count));
	char	   *buf = palloc(BLCKSZ);
	const char *why = NULL;
	BlockNumber blk = head;
	uint32		cap = (uint32) Max(n * 8, 16);
	SiftCdCoverage *cov = palloc((Size) cap * sizeof(SiftCdCoverage));
	SiftCdCoverage tmp[SIFT_CDCOV_PAGE_CAP];
	uint32		total = 0;

	for (int i = n - 1; i >= 0 && why == NULL; i--)
	{
		why = reader->read(reader->ctx, blk, buf);
		if (why == NULL)
			why = sift_col_delta_page_check(buf);
		if (why == NULL)
			why = sift_col_delta_check_link(buf, i + 1, i == 0 ? InvalidBlockNumber : sift_col_delta_page_hdr(buf)->prev_blk);
		if (why == NULL)
		{
			uint32		k = sift_cddir_cov_extract_page(buf, (uint16) i, tmp, SIFT_CDCOV_PAGE_CAP);

			entries[i] = sift_cddir_entry_of_page(blk, buf);
			if (!FullTransactionIdIsValid(*min_xid) || FullTransactionIdPrecedes(sift_col_delta_page_hdr(buf)->min_xid, *min_xid))
				*min_xid = sift_col_delta_page_hdr(buf)->min_xid;
			*max_xid = sift_fxid_max(*max_xid, sift_col_delta_page_hdr(buf)->max_xid);
			cov_append_buf(&cov, &total, &cap, tmp, k);
		}
		blk = sift_col_delta_page_hdr(buf)->prev_blk;
	}
	pfree(buf);
	if (why != NULL)
	{
		pfree(cov);
		*cov_out = NULL;
		*ncov_out = 0;
		return why;
	}
	*ncov_out = sift_cddir_cov_sort_merge(cov, total);
	*cov_out = cov;
	return NULL;
}

void
sift_cddir_cov_format_page_gen(Relation rel, BlockNumber blk, uint64 gen, uint32 part_id,
							   BlockNumber next, uint32 pages_before, uint32 prefix,
							   const SiftColDeltaDirEntry *first, int nfirst,
							   const SiftCdCoverage *cov, uint32 ncov,
							   FullTransactionId min_xid, FullTransactionId max_xid)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_format_page_gen_visits, count));
	SiftXlog	x = sift_xlog_start(rel);
	Page		page = sift_xlog_register(&x, sift_blk_new(rel, blk), GENERIC_XLOG_FULL_IMAGE);

	sift_cddir_cov_page_init(page, gen, part_id, next, pages_before);
	sift_cddir_set_prefix(page, prefix);
	sift_cddir_cov_page_append(page, first, nfirst, cov, ncov, pages_before, min_xid, max_xid);
	sift_xlog_done(&x);
}

int
sift_cddir_cov_chunk_take(Relation rel, const BlockNumber *blks,
						  const SiftColDeltaBatch *parts, int n, uint32 first_ord,
						  SiftCdCoverage **cov_out, uint32 *ncov_out)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cov_chunk_take_visits, count));
	int			take = Min(n, SIFT_CDDIR_MAX_ENTRIES);

	while (take > 1)
	{
		uint32		ncov = 0;
		SiftCdCoverage *cov = sift_cddir_cov_batches_extract(rel, blks, parts, take, first_ord, &ncov);
		Size		need = sizeof(SiftColDeltaDirHdr) + (Size) take * sizeof(SiftColDeltaDirEntry) +
			sizeof(SiftCdCovHdr) + (Size) ncov * sizeof(SiftCdCoverage);

		if (need <= SIFT_PAGE_PAYLOAD)
		{
			*cov_out = cov;
			*ncov_out = ncov;
			return take;
		}
		pfree(cov);
		take = Max(1, take / 2);
	}
	*cov_out = sift_cddir_cov_batches_extract(rel, blks, parts, 1, first_ord, ncov_out);
	return 1;
}

static BlockNumber *
grow_blks(BlockNumber *v, int n)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, grow_blks_visits, count));
	if (v == NULL)
		return palloc(sizeof(BlockNumber) * 4);
	return n >= 4 && (n & (n - 1)) == 0 ? repalloc(v, sizeof(BlockNumber) * 2 * n) : v;
}

static const char *
read_dir_chain(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, int start,
			   BlockNumber **dir_blks, int *ndir, SiftColDeltaDirEntry *entries,
			   SiftCdCoverage **cov_out, uint32 *ncov_out, bool *cov_complete_out)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, read_dir_chain_visits, count));
	char	   *buf = palloc(BLCKSZ);
	BlockNumber blk = anchor->delta_head_blkno;
	SiftCdCoverage *cov = NULL;
	uint32		ncov = 0;
	uint32		cov_cap = 0;
	bool		complete = (cov_out != NULL);
	const char *why = NULL;
	int			filled = anchor->npages;

	*dir_blks = NULL;
	*ndir = 0;
	if (cov_out != NULL)
	{
		*cov_out = NULL;
		*ncov_out = 0;
		*cov_complete_out = false;
	}
	while (filled > start && why == NULL)
	{
		int			lo;
		int			hi;

		CHECK_FOR_INTERRUPTS();
		why = blk == InvalidBlockNumber ? "the directory of a chain is shorter than its anchor says" : reader->read_dir(reader->ctx, blk, buf);
		if (why == NULL)
			why = sift_cddir_page_span(buf, anchor->npages, *ndir == 0, &lo, &hi);
		if (why == NULL && hi != filled)
			why = "a page of the directory does not hold the pages its anchor counts";
		if (why != NULL)
			break;
		*dir_blks = grow_blks(*dir_blks, *ndir);
		(*dir_blks)[(*ndir)++] = blk;
		if (entries != NULL)
			memcpy(entries + lo, sift_cddir_page_entries(buf), (Size) (hi - lo) * sizeof(*entries));
		if (complete && sift_cddir_page_is_v2(buf))
		{
			const SiftCdCovHdr *ch = sift_cddir_cov_page_hdr(buf);
			const SiftCdCoverage *items = sift_cddir_cov_page_items(buf);

			for (uint32 i = 0; i < ch->ncov; i++)
				if (items[i].page_ordinal < (uint32) anchor->npages)
					cov_append_buf(&cov, &ncov, &cov_cap, &items[i], 1);
		}
		else if (cov_out != NULL)
			complete = false;
		filled = lo;
		blk = sift_cddir_page_hdr(buf)->next_dir_blk;
	}
	pfree(buf);
	if (why == NULL && start == 0 && blk != InvalidBlockNumber)
		why = "the directory of a chain is longer than its anchor says";
	if (why != NULL)
	{
		if (cov != NULL)
			pfree(cov);
		if (*dir_blks != NULL)
		{
			pfree(*dir_blks);
			*dir_blks = NULL;
			*ndir = 0;
		}
		return why;
	}
	if (cov_out != NULL)
	{
		if (complete)
		{
			*ncov_out = sift_cddir_cov_sort_merge(cov, ncov);
			*cov_out = cov;
			*cov_complete_out = true;
		}
		else if (cov != NULL)
			pfree(cov);
	}
	return NULL;
}

const char *
sift_cddir_chain_blocks(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, int start, BlockNumber **dir_blks, int *ndir)
{
	return read_dir_chain(anchor, reader, start, dir_blks, ndir, NULL, NULL, NULL, NULL);
}

const char *
sift_cddir_chain_walk(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, int start, const BlockNumber *dir_blks, int ndir, SiftCddirEntryVisit visit, void *arg)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cddir_chain_walk_visits, count));
	char	   *buf = palloc(BLCKSZ);
	const char *why = NULL;
	int			next = start;

	for (int k = ndir - 1; k >= 0 && why == NULL; k--)
	{
		int			lo;
		int			hi;

		CHECK_FOR_INTERRUPTS();
		why = reader->read_dir(reader->ctx, dir_blks[k], buf);
		if (why == NULL)
			why = sift_cddir_page_span(buf, anchor->npages, k == 0, &lo, &hi);
		if (why == NULL && (k == ndir - 1 ? lo > start || hi <= start : lo != next))
			why = "a page of the directory does not hold the pages its anchor counts";
		if (why != NULL)
			break;
		for (int i = Max(lo, start); i < hi && why == NULL; i++)
			why = visit(arg, i, &sift_cddir_page_entries(buf)[i - lo]);
		next = hi;
	}
	pfree(buf);
	return why;
}

const char *
sift_cddir_chain_entries(const SiftColDeltaAnchor *anchor, const SiftColDeltaPageReader *reader, SiftColDeltaDirEntry **entries, BlockNumber **dir_blks, int *ndir)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cddir_chain_entries_visits, count));
	SiftColDeltaDirEntry *ent = palloc(sizeof(*ent) * anchor->npages);
	const char *why = read_dir_chain(anchor, reader, 0, dir_blks, ndir, ent, NULL, NULL, NULL);

	if (why != NULL)
		pfree(ent);
	else
		*entries = ent;
	return why;
}

const char *
sift_cddir_chain_entries_cov(const SiftColDeltaAnchor *anchor,
							 const SiftColDeltaPageReader *reader,
							 SiftColDeltaDirEntry **entries,
							 SiftCdCoverage **cov_out, uint32 *ncov_out,
							 bool *cov_complete_out,
							 BlockNumber **dir_blks, int *ndir)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cddir_chain_entries_cov_visits, count));
	SiftColDeltaDirEntry *ent = palloc(sizeof(*ent) * anchor->npages);
	const char *why = read_dir_chain(anchor, reader, 0, dir_blks, ndir, ent, cov_out, ncov_out, cov_complete_out);

	if (why != NULL)
		pfree(ent);
	else
		*entries = ent;
	return why;
}

const char *
sift_cddir_read_entries_cov(const SiftColDeltaDirEntry *ent, int n,
							const SiftCdCoverage *cov, uint32 ncov,
							const SiftColDeltaPageReader *reader,
							const SiftColDeltaPrune *prune,
							SiftColDeltaChain *out)
{
	sift_phase_visit(sift_resource_id(table_delta_coverage, cddir_read_entries_cov_visits, count));
	const char *why;
	uint8	   *page_wanted;
	int			keep = 0;

	if (prune == NULL || prune->part_gen == 0)
		return sift_cddir_read_entries(ent, n, reader, prune, out);
	page_wanted = palloc0((Size) Max(n, 1));
	(void) sift_cddir_cov_mark_pages(cov, ncov, prune->part_gen, prune->by_granule,
									 prune->granule_lo, prune->granule_hi, page_wanted, n);
	for (int i = 0; i < n; i++)
	{
		if (page_wanted[i] && sift_cddir_entry_wanted(&ent[i], prune))
			keep++;
		else
			page_wanted[i] = 0;
	}
	if (keep == 0)
	{
#ifdef SIFT_TESTING
		sift_test_cddir_v2_neg_hits++;
#endif
		pfree(page_wanted);
		out->arena = NULL;
		out->blks = NULL;
		out->npages = 0;
		out->nchain = n;
		return NULL;
	}
	why = sift_cddir_read_selected(ent, n, page_wanted, keep, reader, out);
	pfree(page_wanted);
	return why;
}

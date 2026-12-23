/*
 * bm25/segment/segment.c - immutable segment reader: open, docmap, doc pages (layout in
 * bm25/segment/segment.h and core/page.h).
 */

#include "bm25/kernels/kernels.h"
#include "core/f1/live/live.h"
#include "core/popcount.h"
#include "bm25/segment/segment.h"

#include "bm25/segment/int.h"
#include "core/cmp.h"
#include "core/span.h"

#if defined(__x86_64__)
#include <immintrin.h>
#elif defined(SIFT_HAVE_NEON)
#include <arm_neon.h>
#endif

static SiftSegment *
seg_open(Relation index, const SiftSegEntry *entry, MemoryContext mcxt, bool once)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftSegment *seg = palloc0(sizeof(SiftSegment));
	SiftSegHeaderData *h;

	seg->index = index;
	seg->entry = *entry;
	seg->mcxt = mcxt;
	seg->fmt = Max(entry->format, SIFT_SEGFMT_RANKBITS);
	if (entry->kind != SIFT_SEG_IMMUTABLE)
		SIFT_SEG_CORRUPT(index, entry->gen, "The segment is not immutable.");
	if (entry->format > SIFT_BM25_SEGFMT_MAX)
		ereport(ERROR,
				(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
				 errmsg("sift index \"%s\" has a segment of format %u, this build reads up to %u",
						RelationGetRelationName(index), entry->format, SIFT_BM25_SEGFMT_MAX),
				 errhint("Install on every node that reads the index the pg_sift release that wrote it, or a later one; REINDEX rewrites it with this build.")));
	seg->hdr = sift_seg_read_header(index, entry);
	seg->uncached = once;
	h = seg->hdr;
	if (h->gen != entry->gen || h->ndocs != entry->ndocs || h->sum_dl != entry->sum_dl ||
		h->ndocs == 0 || h->sb_lo != entry->sb_lo || h->sb_hi != entry->sb_hi || h->sb_lo > h->sb_hi ||
		!(h->avgdl_ref > 0 || (h->avgdl_ref == 0 && h->sum_dl == 0)) || h->live_npages == 0)
		corrupt(seg, "Header (gen %llu, %llu docs, SBs %u-%u, avgdl %g) does not match its directory entry.",
				ULL(h->gen), ULL(h->ndocs), h->sb_lo, h->sb_hi, h->avgdl_ref);
	sift_sr_init(&seg->sr, index, h->extents, h->nextents, entry->gen);
	{
		const SiftSectionRef *s = h->sections;
		uint64		size = SIFT_PAYLOAD_BYTES(seg->sr.npages);

		if (s[SIFT_SEC_DOCMAP].off != 0 || s[SIFT_SEC_DOCMAP].len < sizeof(uint32) ||
			s[SIFT_SEC_POSTINGS].off != s[SIFT_SEC_DOCMAP].len ||
			s[SIFT_SEC_DICT].off != s[SIFT_SEC_POSTINGS].off + s[SIFT_SEC_POSTINGS].len ||
			h->dictroot_off + (uint64) h->dictroot_n * sizeof(uint64) > size)
			corrupt(seg, "Sections do not tile the %llu-byte stream.", ULL(size));
	}
	seg->dict = sift_dict_open_fmt(&seg->sr, h, seg->fmt >= SIFT_SEGFMT_F21, mcxt);
	if (seg->fmt >= SIFT_SEGFMT_FMT11)
		sift_dict_set_fmt11(seg->dict);
	if (seg->fmt >= SIFT_SEGFMT_LIVEROWS && (entry->flags & SIFT_SEG_DIRTY))
		sift_dict_track_slots(seg->dict);
	sift_sr_release(&seg->sr);
	MemoryContextSwitchTo(old);
	return seg;
}

SiftSegment *
sift_seg_open(Relation index, const SiftSegEntry *entry, MemoryContext mcxt)
{
	return seg_open(index, entry, mcxt, false);
}

SiftSegment *
sift_seg_open_once(Relation index, const SiftSegEntry *entry, MemoryContext mcxt)
{
	return seg_open(index, entry, mcxt, true);
}

static void
drop_buffer(void **buf)
{
	if (*buf)
		pfree(*buf);
	*buf = NULL;
}

/*
 * The buffers of the SB read last, as large as the largest SB the pass met: a segment read once gives them back when it is closed, and a
 * merge's input once its docs are read, and once it built the doc cache entry of an SB
 */
void
sift_seg_release_sb(SiftSegment *seg)
{
	DocMap	   *dm = seg->docmap;
	Live2	   *l2 = seg->l2;

	if (dm != NULL)
	{
		drop_buffer((void **) &dm->ix);
		drop_buffer((void **) &dm->rec);
		drop_buffer((void **) &dm->om);
		drop_buffer((void **) &dm->live_om);
		drop_buffer((void **) &dm->xdl);
		drop_buffer((void **) &dm->live_bits);
		drop_buffer((void **) &dm->frec);
		dm->reccap = dm->live_cap = dm->xcap = dm->freccap = 0;
		for (int f = 0; f < SIFT_MAX_FIELDS; f++)
		{
			drop_buffer((void **) &dm->fxdl[f]);
			dm->fxcap[f] = 0;
			dm->fxsb[f] = -1;
		}
		for (int c = 0; c < SIFT_ATTR_MAXCOLS; c++)
		{
			drop_buffer((void **) &dm->arec[c]);
			dm->arecap[c] = 0;
			dm->acur[c] = -1;
		}
		dm->cur = -1;
		dm->indexed = dm->live_ok = dm->live_om_ok = false;
	}
	if (l2 != NULL)
	{
		drop_buffer((void **) &l2->rbuf);
		l2->rcap = 0;
		l2->rok = false;
	}
}

void
sift_seg_close(SiftSegment *seg)
{
	sift_sr_release(&seg->sr);
	if (seg->uncached)
		sift_seg_release_sb(seg);
}

static const void *
seg_read(SiftSegment *seg, uint64 off, size_t len, void *scratch)
{
	const void *p = sift_sr_get(&seg->sr, off, len, scratch);

	if (p != scratch)
		memcpy(scratch, p, len);
	sift_sr_unlock(&seg->sr);
	return scratch;
}

static void
read_docrefs(SiftSegment *seg, DocMap *dm, uint32 start, uint32 n)
{
	Size		bytes = n * sizeof(SiftDocSBRef);

	seg_read(seg, dm->dir_off + (uint64) start * sizeof(SiftDocSBRef), bytes, dm->dir);
#ifdef SIFT_TESTING
	sift_docdir_stats.bytes_read += bytes;
#endif
}

SiftDocSBRef
docref(SiftSegment *seg, DocMap *dm, uint32 i)
{
	if (!seg->uncached)
		return dm->dir[i];
	if (i < dm->dir_first || i - dm->dir_first >= SIFT_DOCDIR_WINDOW)
	{
		dm->dir_first = i / SIFT_DOCDIR_WINDOW * SIFT_DOCDIR_WINDOW;
		read_docrefs(seg, dm, dm->dir_first, Min(SIFT_DOCDIR_WINDOW, dm->nsb - dm->dir_first));
	}
	return dm->dir[i - dm->dir_first];
}

/* Check the entire directory once. An uncached reader keeps only a window and evenly spaced rank checkpoints. */
static void
docmap_read(SiftSegment *seg, DocMap *dm, void *handle)
{
	SiftDocSBRef prev = {0};
	uint64		rank = 0;

	if (!seg->uncached)
		read_docrefs(seg, dm, 0, dm->nsb);
	for (uint32 i = 0; i < dm->nsb; i++)
	{
		SiftDocSBRef r = docref(seg, dm, i);

		if (r.sb < seg->hdr->sb_lo || r.sb > seg->hdr->sb_hi || (i > 0 && r.sb <= prev.sb) ||
			r.off % 4 != 0 || r.off < (i > 0 ? prev.off + 8 : seg->hdr->sections[SIFT_SEC_DOCMAP].off) ||
			dm->recs_end < 8 || r.off > dm->recs_end - 8 || r.ndocs == 0)
			corrupt(seg, "DOCMAP entry %u (SB %u at %llu, %u docs) is out of order.", i, r.sb, ULL(r.off), r.ndocs);
		if (i % dm->rank_step == 0)
			dm->rank_base[i / dm->rank_step] = rank;
		rank += r.ndocs;
		prev = r;
		if (i % SIFT_DOCDIR_WINDOW == 0)
			CHECK_FOR_INTERRUPTS();
	}
	if (rank != seg->hdr->ndocs)
		corrupt(seg, "DOCMAP lists %llu docs, the header %llu.", ULL(rank), ULL(seg->hdr->ndocs));
	sift_docdir_ready(handle);
}

static uint64
docdir_rank(SiftSegment *seg, DocMap *dm, uint32 i)
{
	uint32		base = i / dm->rank_step;
	uint32		at = base * dm->rank_step;
	uint64		rank = dm->rank_base[base];

	if (dm->rank_step == 1)
		return rank;
	if (at < dm->rank_at && dm->rank_at <= i)
		at = dm->rank_at, rank = dm->rank;
	for (; at < i; at++)
		rank += docref(seg, dm, at).ndocs;
	dm->rank_at = i;
	dm->rank = rank;
	return rank;
}

DocMap *
docmap(SiftSegment *seg)
{
	DocMap	   *dm = seg->docmap;
	const SiftSectionRef *s = &seg->hdr->sections[SIFT_SEC_DOCMAP];
	void	   *handle;
	uint32		nsb;
	uint8		tail[16];

	if (dm)
		return dm;
	dm = MemoryContextAllocZero(seg->mcxt, sizeof(DocMap));
	dm->mcxt = seg->mcxt;
	seg_read(seg, s->off + s->len - sizeof(uint32), sizeof(uint32), &nsb);
	if ((uint64) nsb * sizeof(SiftDocSBRef) + sizeof(uint32) > s->len || nsb == 0 ||
		nsb > seg->hdr->sb_hi - seg->hdr->sb_lo + 1)
		corrupt(seg, "DOCMAP of %llu bytes lists %u SBs.", ULL(s->len), nsb);
	dm->nsb = nsb;
	for (int c = 0; c < SIFT_ATTR_MAXCOLS; c++)
		dm->acur[c] = -1;
	for (int f = 0; f < SIFT_MAX_FIELDS; f++)
		dm->fxsb[f] = -1;
	if (seg->fmt >= SIFT_SEGFMT_ATTR)
	{
		uint64		adirlen,
					fdirlen = 0,
					extra = sizeof(tail);
		bool		has_fielddl;

		if (s->len < sizeof(tail))
			corrupt(seg, "DOCMAP of %llu bytes has no INCLUDE trailer.", ULL(s->len));
		seg_read(seg, s->off + s->len - sizeof(tail), sizeof(tail), tail);
		memcpy(&dm->recs_end, tail, sizeof(uint64));
		memcpy(&dm->ncols, tail + 8, sizeof(uint32));
		dm->azones = (dm->ncols & SIFT_ATTR_ZONES) != 0;
		has_fielddl = (seg->fmt >= SIFT_SEGFMT_FIELDDL && seg->fmt < SIFT_SEGFMT_F21) ||
			(seg->fmt >= SIFT_SEGFMT_F21 && (dm->ncols & SIFT_ATTR_HAS_FIELDDL) != 0);
		dm->ncols &= ~(SIFT_ATTR_ZONES | SIFT_ATTR_HAS_FIELDDL);
		if (has_fielddl)
		{
			dm->ft = MemoryContextAlloc(seg->mcxt, sizeof(SiftFieldDlTrailer));
			if (s->len < sizeof(tail) + sizeof(SiftFieldDlTrailer))
				corrupt(seg, "DOCMAP of %llu bytes has no field length trailer.", ULL(s->len));
			seg_read(seg, s->off + s->len - sizeof(tail) - sizeof(SiftFieldDlTrailer), sizeof(SiftFieldDlTrailer), dm->ft);
			if (dm->ft->magic != SIFT_FIELDDL_MAGIC || dm->ft->nfields == 0 || dm->ft->nfields > SIFT_MAX_FIELDS)
				corrupt(seg, "DOCMAP's field length trailer (magic %x, %u fields) is invalid.", dm->ft->magic, dm->ft->nfields);
			fdirlen = (uint64) nsb * dm->ft->nfields * sizeof(SiftFieldDlRef);
			extra += sizeof(SiftFieldDlTrailer) + fdirlen;
		}
		if (dm->ncols > SIFT_ATTR_MAXCOLS || (dm->ncols == 0 && seg->fmt < SIFT_SEGFMT_FIELDDL))
			corrupt(seg, "DOCMAP lists %u INCLUDE columns.", dm->ncols);
		adirlen = (uint64) nsb * dm->ncols * (dm->azones ? sizeof(SiftAttrDirEntry) : sizeof(SiftAttrRef));
		if (adirlen + (uint64) nsb * sizeof(SiftDocSBRef) + extra > s->len)
			corrupt(seg, "DOCMAP of %llu bytes lists %u SBs and their INCLUDE and field records.", ULL(s->len), nsb);
		dm->dir_off = s->off + s->len - extra - adirlen - nsb * sizeof(SiftDocSBRef);
		if (dm->recs_end > dm->dir_off || dm->recs_end % 4 != 0)
			corrupt(seg, "DOCMAP's INCLUDE records end at %llu.", ULL(dm->recs_end));
		if (dm->ft && dm->ft->fdir_off != dm->dir_off + (uint64) nsb * sizeof(SiftDocSBRef) + adirlen)
			corrupt(seg, "DOCMAP's field length directory is at %llu.", ULL(dm->ft->fdir_off));
	}
	else
	{
		dm->dir_off = s->off + s->len - sizeof(uint32) - nsb * sizeof(SiftDocSBRef);
		dm->recs_end = dm->dir_off;
	}
	dm->rank_step = 1;
	if (seg->uncached)
	{
		dm->dir = MemoryContextAlloc(seg->mcxt, SIFT_DOCDIR_WINDOW * sizeof(SiftDocSBRef));
		dm->rank_base = MemoryContextAlloc(seg->mcxt, SIFT_DOCDIR_RANKS * sizeof(uint64));
		dm->dir_first = dm->dirty_first = UINT32_MAX;
		dm->rank_step = (nsb + SIFT_DOCDIR_RANKS - 1) / SIFT_DOCDIR_RANKS;
		docmap_read(seg, dm, NULL);
	}
	else if (!sift_docdir_get(seg, nsb, &dm->dir, &dm->rank_base, &handle))
		docmap_read(seg, dm, handle);
	dm->cur = -1;
	seg->docmap = dm;
	sift_sr_release(&seg->sr);
	return dm;
}

/*
 * The page index of the loaded SB: the docs before each present page, its row of offsets in om, its dl row and the
 * words it needs. Only what reads a page's rows or ranks needs it, not the counts of whole groups.
 */
void
index_sb(SiftSegment *seg, DocMap *dm)
{
	const uint8 *row = dm->row0;
	uint32		sb = dm->current.sb,
				k = 0,
				ndocs = 0,
				nslots = 0;

	if (dm->indexed)
		return;
	if (dm->ix == NULL)
		dm->ix = MemoryContextAlloc(dm->mcxt, sizeof(DocIndex));
	for (int p = 0; p < SIFT_SB_PAGES; p++)
	{
		const uint64 *om = dm->om + k * SIFT_OFFMASK_WORDS;
		int			maxoff = 0,
					wd;

		dm->ix->rows[p] = NULL;
		if (!(dm->pagemask[p / 64] & (1ULL << (p % 64))))
			continue;
		for (wd = dm->nwmax - 1; wd >= 0 && om[wd] == 0; wd--)
			;
		if (wd >= 0)
			maxoff = wd * 64 + 64 - __builtin_clzll(om[wd]);
		if (maxoff == 0 || maxoff > MAXOFF)
			corrupt(seg, "DOCMAP record of SB %u has an empty or oversized page %d.", sb, p);
		dm->ix->before[p] = ndocs;
		dm->ix->maskidx[p] = k++;
		dm->ix->rows[p] = row;
		dm->ix->rowlen[p] = maxoff;
		dm->ix->xoff[p] = nslots;
		nslots += (maxoff + 15) & ~15;
		row += SIFT_DL_ROW_BYTES(dm->dlcode, maxoff);
		for (int j = 0; j <= wd; j++)
			ndocs += sift_pc64(om[j]);
	}
	if (ndocs != dm->current.ndocs)
		corrupt(seg, "DOCMAP record of SB %u has offsets for %u docs, its directory entry %u.", sb, ndocs, dm->current.ndocs);
	if (row > dm->rec + dm->reclen || ALIGN4(row - dm->rec) != dm->reclen)
		corrupt(seg, "DOCMAP record of SB %u spans %llu bytes, its rows %llu.", sb, ULL(dm->reclen), ULL(row - dm->rec));
	dm->xslots = nslots;
	memset(dm->xdone, 0, sizeof(dm->xdone));
	dm->indexed = true;
}

void
load_sb(SiftSegment *seg, DocMap *dm, int64 i)
{
	SiftDocSBRef r;
	uint64		len;
	uint64		all[4] = {~0ULL, ~0ULL, ~0ULL, ~0ULL};
	uint64		pm[4];
	uint32	   *h;
	const char *bad;

	if (dm->cur == i)
		return;
	r = docref(seg, dm, i);
	len = (i + 1 < dm->nsb ? docref(seg, dm, i + 1).off : dm->recs_end) - r.off;
	dm->cur = -1;
	dm->indexed = false;
	/* MEM[MEM-BM25-05]: SiftSegment DocMap (om 16KB + rec HUGE + xdl 149KB + adir per opened segment) */
	if (dm->om == NULL)
		dm->om = MemoryContextAllocAligned(seg->mcxt, SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * sizeof(uint64), SIFT_SIMD_ALIGN, 0);
	if (len > dm->reccap)
	{
		const Size	cap = Max(len, 4096);

		sift_window_grow_safe(seg->mcxt, dm->rec, dm->reccap, cap, 1, 16, SIFT_SIMD_ALIGN);
	}
	seg_read(seg, r.off, len, dm->rec);
	memset(dm->rec + len, 0, 16);
	h = (uint32 *) dm->rec;
	dm->dlcode = h[0] >> SIFT_DL_CODE_SHIFT;
	h[0] &= (1U << SIFT_DL_CODE_SHIFT) - 1;
	if (h[0] != r.ndocs || 8 + (uint64) h[1] > len || h[1] < 4 || sift_chunk_count(dm->rec + 8) != h[0])
		corrupt(seg, "DOCMAP record of SB %u has %u docs and a chunk of %u bytes.", r.sb, h[0], h[1]);
	if (dm->dlcode > 2)
		corrupt(seg, "DOCMAP record of SB %u has dl rows of width code %d.", r.sb, dm->dlcode);
	if ((bad = sift_chunk_check(dm->rec + 8, h[1])) != NULL)
		corrupt(seg, "DOCMAP record of SB %u has a page chunk of %u bytes that is %s.", r.sb, h[1], bad);
	sift_chunk_pagemask(dm->rec + 8, pm);
	memcpy(dm->pagemask, pm, sizeof(dm->pagemask));
	dm->np = 0;
	for (int j = 0; j < SIFT_PAGEMASK_WORDS; j++)
		dm->np += sift_pc64(dm->pagemask[j]);
	if (sift_chunk_offsets(dm->rec + 8, all, dm->om) != dm->np)
		corrupt(seg, "DOCMAP record of SB %u has offsets for another number of pages than the %d it lists.", r.sb, dm->np);
	dm->nwmax = (sift_chunk_width(dm->rec + 8) + 7) / 8;
	dm->row0 = dm->rec + ALIGN4(8 + h[1]);
	dm->reclen = len;
	dm->current = r;
	dm->cur = i;
}

static void
load_live_header(SiftSegment *seg, const SiftLive *l)
{
	if (seg->live)
		return;
	seg->live = MemoryContextAlloc(seg->mcxt, (l->nsb + 7) / 8);
	if (seg->fmt >= SIFT_SEGFMT_LIVEROWS)
		sift_live2_dirty(l, &live2(seg)->h, seg->live);
	else
		sift_live_dirty(l, seg->live);
}

static bool
sb_bit_dirty(SiftSegment *seg, uint32 sb)
{
	SiftLive	l = seg_live(seg);
	uint32		idx = sb - seg->hdr->sb_lo;
	uint32		byte = idx / 8;

	if (!(seg->entry.flags & SIFT_SEG_DIRTY))
		return false;
	if (seg->uncached)
	{
		DocMap	   *dm = docmap(seg);

		if (byte < dm->dirty_first || byte - dm->dirty_first >= SIFT_DIRTY_WINDOW)
		{
			uint64		start = seg->fmt >= SIFT_SEGFMT_LIVEROWS ? sift_live2_dirty_start(&live2(seg)->h) : sizeof(SiftLiveHeaderData);

			dm->dirty_first = byte / SIFT_DIRTY_WINDOW * SIFT_DIRTY_WINDOW;
			sift_live_copy(&l, start + dm->dirty_first, Min(SIFT_DIRTY_WINDOW, (l.nsb + 7) / 8 - dm->dirty_first), dm->dirty);
		}
		return (dm->dirty[byte - dm->dirty_first] >> (idx % 8)) & 1;
	}
	load_live_header(seg, &l);
	return (((uint8 *) seg->live)[byte] >> (idx % 8)) & 1;
}

static void
fill_chunk(SiftSegment *seg, DocMap *dm, int64 i, SiftDocChunk *dc)
{
	load_sb(seg, dm, i);
	dc->sb = dm->current.sb;
	dc->ndocs = dm->current.ndocs;
	memcpy(dc->pagemask, dm->pagemask, sizeof(dc->pagemask));
	dc->rank_base = docdir_rank(seg, dm, i);
	dc->dirty = sb_bit_dirty(seg, dc->sb);
}

static int64
sb_search(SiftSegment *seg, DocMap *dm, uint32 sb)
{
	int64		lo = 0,
				hi = dm->nsb;

	if (seg->uncached && dm->dir_first < dm->nsb)
	{
		uint32		end = Min(dm->dir_first + SIFT_DOCDIR_WINDOW, dm->nsb);

		if (sb > dm->dir[end - dm->dir_first - 1].sb)
			lo = end;
		else
		{
			hi = dm->dir_first;
			if (sb >= dm->dir[0].sb)
				lo = hi, hi = end;
		}
	}
	SIFT_BISECT(int64, mid, lo, hi, docref(seg, dm, mid).sb < sb);
	return lo;
}

bool
sift_seg_docs_next(SiftSegment *seg, uint32 sb, SiftDocChunk *dc)
{
	DocMap	   *dm = docmap(seg);
	int64		i = dm->cur >= 0 && sb == dm->current.sb + 1 ? dm->cur + 1 : sb_search(seg, dm, sb);

	if (i == dm->nsb)
		return false;
	fill_chunk(seg, dm, i, dc);
	return true;
}

bool
sift_seg_docs(SiftSegment *seg, uint32 sb, SiftDocChunk *dc)
{
	return sift_seg_docs_next(seg, sb, dc) && dc->sb == sb;
}

bool
sift_seg_sb_dirty(SiftSegment *seg, uint32 sb)
{
	return sb >= seg->hdr->sb_lo && sb <= seg->hdr->sb_hi && sb_bit_dirty(seg, sb);
}

DocMap *
loaded(SiftSegment *seg, const SiftDocChunk *dc)
{
	DocMap	   *dm = seg->docmap ? seg->docmap : docmap(seg);

	if (dm->cur < 0 || dm->current.sb != dc->sb)
	{
		int64		i = sb_search(seg, dm, dc->sb);

		if (i == dm->nsb || docref(seg, dm, i).sb != dc->sb)
			SIFT_SEG_CORRUPT(seg->index, seg->entry.gen, "Superblock %u has no docs.", dc->sb);
		load_sb(seg, dm, i);
	}
	return dm;
}

DocMap *
indexed(SiftSegment *seg, const SiftDocChunk *dc)
{
	DocMap	   *dm = loaded(seg, dc);

	index_sb(seg, dm);
	return dm;
}

static void
expand_dl_scalar(uint16 *dst, const uint8 *src, int n, int bits)
{
	for (int i = 0; i < n; i++)
		dst[i] = bits == 8 ? src[i] : (src[i / 2] >> ((i % 2) * 4)) & 15;
}

#if defined(__x86_64__)
SIFT_TARGET_AVX2 static void
expand_dl_avx2(uint16 *dst, const uint8 *src, int n, int bits)
{
	int			i = 0;

	if (bits == 8)
	{
		for (; i + 32 <= n; i += 32)
		{
			_mm256_storeu_si256((__m256i *) (dst + i), _mm256_cvtepu8_epi16(_mm_loadu_si128((const __m128i *) (src + i))));
			_mm256_storeu_si256((__m256i *) (dst + i + 16), _mm256_cvtepu8_epi16(_mm_loadu_si128((const __m128i *) (src + i + 16))));
		}
		if (i + 16 <= n)
		{
			_mm256_storeu_si256((__m256i *) (dst + i), _mm256_cvtepu8_epi16(_mm_loadu_si128((const __m128i *) (src + i))));
			i += 16;
		}
	}
	else
	{
		const __m128i nib = _mm_set1_epi8(15);

		for (; i + 32 <= n; i += 32)
		{
			const __m128i b = _mm_loadu_si128((const __m128i *) (src + i / 2));
			const __m128i lo = _mm_and_si128(b, nib),
						hi = _mm_and_si128(_mm_srli_epi16(b, 4), nib);

			_mm256_storeu_si256((__m256i *) (dst + i), _mm256_cvtepu8_epi16(_mm_unpacklo_epi8(lo, hi)));
			_mm256_storeu_si256((__m256i *) (dst + i + 16), _mm256_cvtepu8_epi16(_mm_unpackhi_epi8(lo, hi)));
		}
		if (i + 16 <= n)
		{
			const __m128i b = _mm_loadl_epi64((const __m128i *) (src + i / 2));
			const __m128i p = _mm_unpacklo_epi8(_mm_and_si128(b, nib), _mm_and_si128(_mm_srli_epi16(b, 4), nib));

			_mm256_storeu_si256((__m256i *) (dst + i), _mm256_cvtepu8_epi16(p));
			i += 16;
		}
	}
	for (; i < n; i++)
		dst[i] = bits == 8 ? src[i] : (src[i / 2] >> ((i % 2) * 4)) & 15;
}
#elif defined(SIFT_HAVE_NEON)
static void
expand_dl_neon(uint16 *dst, const uint8 *src, int n, int bits)
{
	int			i = 0;

	if (bits == 8)
		for (; i + 16 <= n; i += 16)
		{
			const uint8x16_t v = vld1q_u8(src + i);

			vst1q_u16(dst + i, vmovl_u8(vget_low_u8(v)));
			vst1q_u16(dst + i + 8, vmovl_high_u8(v));
		}
	else
	{
		const uint8x8_t nib = vdup_n_u8(15);

		for (; i + 16 <= n; i += 16)
		{
			const uint8x8_t b = vld1_u8(src + i / 2);
			const uint8x8x2_t z = vzip_u8(vand_u8(b, nib), vshr_n_u8(b, 4));

			vst1q_u16(dst + i, vmovl_u8(z.val[0]));
			vst1q_u16(dst + i + 8, vmovl_u8(z.val[1]));
		}
	}
	for (; i < n; i++)
		dst[i] = bits == 8 ? src[i] : (src[i / 2] >> ((i % 2) * 4)) & 15;
}
#endif

static void (*expand_dl_fn) (uint16 *dst, const uint8 *src, int n, int bits) = expand_dl_scalar;

static void
seg_rebind(const SiftCpu *cpu)
{
#if defined(__x86_64__)
	expand_dl_fn = cpu->active >= SIFT_SIMD_AVX2 ? expand_dl_avx2 : expand_dl_scalar;
#elif defined(SIFT_HAVE_NEON)
	expand_dl_fn = cpu->active >= SIFT_SIMD_NEON ? expand_dl_neon : expand_dl_scalar;
#else
	(void) cpu;
	expand_dl_fn = expand_dl_scalar;
#endif
}

void
sift_seg_init(void)
{
	sift_cpu_register(seg_rebind);
}

/* Expands the dl row of a present page of the indexed SB (narrow records only); its first row grows the window to the SB */
pg_noinline void
expand_row(DocMap *dm, int page)
{
	if (dm->xslots > dm->xcap)
		sift_window_grow_safe(dm->mcxt, dm->xdl, dm->xcap, Max(dm->xslots, 4096), sizeof(uint16), 0, SIFT_SIMD_ALIGN);
	expand_dl_fn(dm->xdl + dm->ix->xoff[page], dm->ix->rows[page], dm->ix->rowlen[page], SIFT_DL_CODE_BITS(dm->dlcode));
	dm->xdone[page / 64] |= 1ULL << (page % 64);
}

bool
sift_seg_page(SiftSegment *seg, const SiftDocChunk *dc, int page, uint64 *present, const uint16 **dl)
{
	DocMap	   *dm = indexed(seg, dc);

	if (!(dm->pagemask[page / 64] & (1ULL << (page % 64))))
	{
		if (present)
			memset(present, 0, SIFT_OFFMASK_WORDS * sizeof(uint64));
		if (dl)
			*dl = NULL;
		return false;
	}
	if (present)
		memcpy(present, dm->om + dm->ix->maskidx[page] * SIFT_OFFMASK_WORDS, SIFT_OFFMASK_WORDS * sizeof(uint64));
	if (dl)
		*dl = dl_row(dm, page);
	return true;
}

/* The dl rows of the pages of a block (SIFT_BLK_PAGES pages) that are set in want and have docs, NULL for the others */
void
sift_seg_block_dl(SiftSegment *seg, const SiftDocChunk *dc, int block, uint32 want, const uint16 **rows)
{
	DocMap	   *dm = indexed(seg, dc);

	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
	{
		int			page = block * SIFT_BLK_PAGES + pg;

		rows[pg] = (want >> pg & 1) && (dm->pagemask[page / 64] & (1ULL << (page % 64))) ? dl_row(dm, page) : NULL;
	}
}

int
sift_seg_nfields(SiftSegment *seg)
{
	return (seg->fmt >= SIFT_SEGFMT_FIELDDL && docmap(seg)->ft != NULL) ? (int) docmap(seg)->ft->nfields : 0;
}

void
sift_seg_field_sums(SiftSegment *seg, uint64 *sum_dl)
{
	DocMap	   *dm = docmap(seg);

	memcpy(sum_dl, dm->ft->sum_dl, dm->ft->nfields * sizeof(uint64));
}

/* The record of field f in the loaded SB, its rows expanded to 16 bits at the offsets of the dl rows (xoff); zeros for an SB without words in the field */
static const uint16 *
field_rows(SiftSegment *seg, DocMap *dm, int f)
{
	SiftFieldDlRef ref;
	uint64		bytes = 0;

	if (dm->fxsb[f] == dm->cur)
		return dm->fxdl[f];
	if ((Size) dm->xslots + 16 > dm->fxcap[f])
	{
		const Size	cap = Max(dm->xslots + 16, 4096);

		sift_window_grow_safe(seg->mcxt, dm->fxdl[f], dm->fxcap[f], cap, sizeof(uint16), 0, SIFT_SIMD_ALIGN);
	}
	seg_read(seg, dm->ft->fdir_off + ((uint64) dm->cur * dm->ft->nfields + f) * sizeof(ref), sizeof(ref), &ref);
	if (ref.dlcode > 2)
		corrupt(seg, "Field length record of SB %u has rows of width code %d.", dm->current.sb, ref.dlcode);
	if (ref.len != 0 && (ref.off < dm->recs_end || !sift_range_within(ref.off, ref.len, dm->dir_off)))
		corrupt(seg, "Field length record of SB %u (%u bytes at %llu) is outside the records.", dm->current.sb, ref.len, ULL(ref.off));
	for (int p = 0; p < SIFT_SB_PAGES; p++)
		if (dm->ix->rows[p])
			bytes += SIFT_DL_ROW_BYTES(ref.dlcode, dm->ix->rowlen[p]);
	if (ref.len != 0 && ref.len != bytes)
		corrupt(seg, "Field length record of SB %u spans %u bytes, its rows %llu.", dm->current.sb, ref.len, ULL(bytes));
	memset(dm->fxdl[f], 0, (dm->xslots + 16) * sizeof(uint16));
	if (ref.len > 0)
	{
		const uint8 *row;

		if (ref.len + 32 > dm->freccap)
		{
			const Size	cap = Max(ref.len + 32, 4096);

			sift_window_grow_safe(seg->mcxt, dm->frec, dm->freccap, cap, 1, 0, SIFT_SIMD_ALIGN);
		}
		seg_read(seg, ref.off, ref.len, dm->frec);
		memset((uint8 *) dm->frec + ref.len, 0, 32);
		row = dm->frec;
		for (int p = 0; p < SIFT_SB_PAGES; p++)
		{
			if (!dm->ix->rows[p])
				continue;
			if (ref.dlcode == 0)
				memcpy(dm->fxdl[f] + dm->ix->xoff[p], row, dm->ix->rowlen[p] * sizeof(uint16));
			else
				expand_dl_fn(dm->fxdl[f] + dm->ix->xoff[p], row, dm->ix->rowlen[p], SIFT_DL_CODE_BITS(ref.dlcode));
			row += SIFT_DL_ROW_BYTES(ref.dlcode, dm->ix->rowlen[p]);
		}
	}
	dm->fxsb[f] = dm->cur;
	return dm->fxdl[f];
}

void
sift_seg_block_field_dl(SiftSegment *seg, const SiftDocChunk *dc, int block, uint32 want, int f, const uint16 **rows)
{
	DocMap	   *dm = indexed(seg, dc);
	const uint16 *all = field_rows(seg, dm, f);

	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
	{
		int			page = block * SIFT_BLK_PAGES + pg;

		rows[pg] = (want >> pg & 1) && (dm->pagemask[page / 64] & (1ULL << (page % 64))) ? all + dm->ix->xoff[page] : NULL;
	}
}

int
sift_seg_attr_ncols(SiftSegment *seg)
{
	return seg->fmt >= SIFT_SEGFMT_ATTR ? (int) docmap(seg)->ncols : 0;
}

/*
 * The directory of the INCLUDE records is nsb * ncols entries: a query that touches a few superblocks (a selective LIMIT) reads only the entries it
 * uses, and the whole directory is loaded, from the segment cache when an earlier query left it there, once it needs more than ATTR_POINT_READS
 * or once it is no bigger than a page
 */
#define ATTR_POINT_READS	16
#define ATTR_POINT_MIN		8192

static const uint8 *
attr_dir_ref(SiftSegment *seg, DocMap *dm, int64 i, int col)
{
	Size		stride = dm->azones ? sizeof(SiftAttrDirEntry) : sizeof(SiftAttrRef),
				bytes = (Size) dm->nsb * dm->ncols * stride,
				pos = ((Size) i * dm->ncols + col) * stride;
	uint64		off = dm->dir_off + (uint64) dm->nsb * sizeof(SiftDocSBRef);
	void	   *dir,
			   *handle;

	if (dm->adir)
		return dm->adir + pos;
	if (seg->uncached || (bytes > ATTR_POINT_MIN && dm->areads < ATTR_POINT_READS && !sift_segcache_has(&seg->sr, SIFT_SEGCACHE_ATTRDIR, off, bytes)))
	{
		dm->areads++;
		seg_read(seg, off + pos, stride, &dm->atmp);
		return (const uint8 *) &dm->atmp;
	}
	if (!sift_seg_cache_get(seg, SIFT_SEGCACHE_ATTRDIR, off, bytes, &dir, &handle))
	{
		seg_read(seg, off, bytes, dir);
		if (handle)
			sift_segcache_ready(handle);
	}
	dm->adir = dir;
	return dm->adir + pos;
}

/* The directory entry of the INCLUDE column col of the SB at index i of the docmap directory */
static const SiftAttrRef *
attr_ref(SiftSegment *seg, DocMap *dm, int64 i, int col)
{
	const SiftAttrRef *a = (const SiftAttrRef *) attr_dir_ref(seg, dm, i, col);
	if (a->off < dm->recs_end || a->len < sizeof(SiftAttrColHdr) || a->off % 4 != 0 || !sift_range_within(a->off, a->len, dm->dir_off))
		corrupt(seg, "INCLUDE record of SB %u (%u bytes at %llu) is outside the records.", docref(seg, dm, i).sb, a->len, ULL(a->off));
	return a;
}

/* The record of the INCLUDE column col for the loaded and indexed SB, and where the rows of its present pages start: each column is read alone, so a test reads the pages of its column only */
static const SiftAttrColHdr *
attr_load(SiftSegment *seg, DocMap *dm, int col)
{
	int64		i = dm->cur;
	const SiftAttrRef *a;
	SiftAttrColHdr *h = &dm->ahdr[col];
	uint64		off = sizeof(SiftAttrColHdr);

	if (dm->acur[col] == i)
		return h;
	dm->acur[col] = -1;
	a = attr_ref(seg, dm, i, col);
	if (a->len > dm->arecap[col])
	{
		const Size	cap = Max(a->len, 4096);

		sift_window_grow_safe(seg->mcxt, dm->arec[col], dm->arecap[col], cap, 1, SIFT_KERN_PAD, SIFT_SIMD_ALIGN);
	}
	seg_read(seg, a->off, a->len, dm->arec[col]);
	memset((uint8 *) dm->arec[col] + a->len, 0, SIFT_KERN_PAD);
	memcpy(h, dm->arec[col], sizeof(*h));
	if (!(h->flags & SIFT_ATTR_NOROWS))
	{
		if (h->width == 0 || (h->width > SIFT_ATTR_MAXWIDTH && h->width != SIFT_ATTR_RAW))
			corrupt(seg, "INCLUDE record of SB %u has a column of width %u.", docref(seg, dm, i).sb, h->width);
		if (dm->arow[col] == NULL)
			dm->arow[col] = MemoryContextAlloc(seg->mcxt, SIFT_SB_PAGES * sizeof(uint32));
		for (int p = 0; p < SIFT_SB_PAGES; p++)
		{
			dm->arow[col][p] = 0;
			if (dm->ix->rows[p] == NULL)
				continue;
			dm->arow[col][p] = off;
			off += ATTR_ROW_BYTES(dm->ix->rowlen[p], h->width);
		}
		if (off > a->len)
			corrupt(seg, "INCLUDE record of SB %u has rows for %llu bytes, its length %u.", docref(seg, dm, i).sb, ULL(off), a->len);
	}
	dm->acur[col] = i;
	return h;
}

/* Can no doc of values lo .. hi (hi < lo: only NULLs) pass the test */
static bool
zone_fails(const SiftAttrTest *t, int64 lo, int64 hi)
{
	bool		empty = hi < lo;

	switch (t->op)
	{
		case SIFT_AT_EQ:
			return empty || t->v < lo || t->v > hi;
		case SIFT_AT_NE:
			return empty || (lo == hi && t->v == lo);
		case SIFT_AT_LT:
			return empty || lo >= t->v;
		case SIFT_AT_LE:
			return empty || lo > t->v;
		case SIFT_AT_GT:
			return empty || hi <= t->v;
		case SIFT_AT_GE:
			return empty || hi < t->v;
		case SIFT_AT_IN:
			return empty || !sift_set_meets_i64(t->set, t->nset, lo, hi);
		case SIFT_AT_NOT_IN:
			return empty || t->nset == 0 || (lo == hi && sift_set_meets_i64(t->set, t->nset, lo, lo));
		case SIFT_AT_NOTNULL:
			return empty;
		default:				/* SIFT_AT_ISNULL: the headers do not say whether a doc is NULL */
			return false;
	}
}

bool
sift_seg_attr_excludes(SiftSegment *seg, uint32 sb, const SiftAttrTest *tests, int n)
{
	DocMap	   *dm;
	int64		i;

	if (seg->fmt < SIFT_SEGFMT_ATTR)
		return false;
	dm = seg->docmap ? seg->docmap : docmap(seg);
	i = sb_search(seg, dm, sb);
	if (i == dm->nsb || docref(seg, dm, i).sb != sb)
		return false;
	for (int k = 0; k < n; k++)
	{
		SiftAttrColHdr h;

		if (tests[k].col >= dm->ncols)
			continue;
		if (dm->azones)
			memcpy(&h, attr_dir_ref(seg, dm, i, tests[k].col) + offsetof(SiftAttrDirEntry, zone), sizeof(h));
		else
			seg_read(seg, attr_ref(seg, dm, i, tests[k].col)->off, sizeof(h), &h);
		if ((h.flags & (SIFT_ATTR_NOROWS | SIFT_ATTR_NOUNK)) == SIFT_ATTR_NOUNK &&
			zone_fails(&tests[k], h.base, h.width == SIFT_ATTR_RAW ? (int64) h.unk :
					   h.unk < 2 ? -1 : (int64) ((uint64) h.base + h.unk - 2)))
			return true;
	}
	return false;
}

void
sift_seg_block_attr(SiftSegment *seg, const SiftDocChunk *dc, int block, uint32 want, int col, SiftAttrBlock *out)
{
	DocMap	   *dm = indexed(seg, dc);
	const SiftAttrColHdr *h = attr_load(seg, dm, col);

	out->base = h->base;
	out->unk = h->unk;
	out->width = h->width;
	out->norows = (h->flags & SIFT_ATTR_NOROWS) != 0;
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
	{
		int			page = block * SIFT_BLK_PAGES + pg;

		out->row[pg] = !out->norows && (want >> pg & 1) && dm->ix->rows[page] ? dm->arec[col] + dm->arow[col][page] : NULL;
		out->nslots[pg] = dm->ix->rowlen[page];
	}
}

void
sift_seg_attr_page_mask(const SiftAttrBlock *ab, int pg, const SiftAttrTest *test, uint64 *mask, uint64 *unknown)
{
	if (ab == NULL || ab->row[pg] == NULL)
	{
		if (unknown)
			for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
				unknown[k] |= mask[k];
		return;
	}
	for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
		for (uint64 m = mask[k]; m; m &= m - 1)
		{
			int			bit = pg_rightmost_one_pos64(m);
			int			slot = k * 64 + bit;
			int64		v = 0;
			int			st = slot < ab->nslots[pg] ? sift_attr_get(ab, pg, slot, &v) : SIFT_AV_UNKNOWN;

			if (unknown && st == SIFT_AV_UNKNOWN)
				unknown[k] |= UINT64CONST(1) << bit;
			if (!sift_attr_test_pass(test, st, v))
				mask[k] &= ~(UINT64CONST(1) << bit);
		}
}

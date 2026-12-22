/*
 * bm25/wread.c - reads of a write buffer: the docs of its pages, their deletion by VACUUM, the check of their structure and their sums
 */
#include "postgres.h"

#include "common/hashfn.h"
#include "miscadmin.h"
#ifdef SIFT_TESTING
#include "fmgr.h"
#endif
#include "port/atomics.h"
#include "storage/bufmgr.h"
#include "storage/s_lock.h"
#include "utils/rel.h"

#if defined(__x86_64__)
#include <immintrin.h>
#elif defined(SIFT_HAVE_NEON)
#include <arm_neon.h>
#endif

#include "bm25/am.h"
#include "core/alloc_simd.h"
#include "core/cpu.h"
#include "core/f1/lane.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/shm/dsmreg.h"
#include "bm25/wbuf.h"
#include "bm25/wbuf_int.h"

#define corrupt SIFT_CORRUPT

static uint32
sum_u8_scalar(const uint8 *p, uint32 n)
{
	uint32		sum = 0;

	for (uint32 i = 0; i < n; i++)
		sum += p[i];
	return sum;
}

#if defined(__x86_64__)
SIFT_TARGET_AVX2 static uint32
sum_u8_avx2(const uint8 *p, uint32 n)
{
	const __m256i zero = _mm256_setzero_si256();
	__m256i		acc = zero;
	uint32		i = 0,
				sum;
	__m128i		s;

	for (; i + 32 <= n; i += 32)
		acc = _mm256_add_epi64(acc, _mm256_sad_epu8(_mm256_loadu_si256((const __m256i *) (p + i)), zero));
	s = _mm_add_epi64(_mm256_castsi256_si128(acc), _mm256_extracti128_si256(acc, 1));
	if (i + 16 <= n)
	{
		s = _mm_add_epi64(s, _mm_sad_epu8(_mm_loadu_si128((const __m128i *) (p + i)), _mm_setzero_si128()));
		i += 16;
	}
	sum = (uint32) (_mm_cvtsi128_si64(s) + _mm_cvtsi128_si64(_mm_srli_si128(s, 8)));
	for (; i < n; i++)
		sum += p[i];
	return sum;
}
#elif defined(SIFT_HAVE_NEON)
static uint32
sum_u8_neon(const uint8 *p, uint32 n)
{
	uint32x4_t	acc = vdupq_n_u32(0);
	uint32		i = 0,
				sum;

	for (; i + 16 <= n; i += 16)
		acc = vpadalq_u16(acc, vpaddlq_u8(vld1q_u8(p + i)));
	sum = vaddvq_u32(acc);
	for (; i < n; i++)
		sum += p[i];
	return sum;
}
#endif

static uint32 (*sum_u8_fn) (const uint8 *p, uint32 n) = sum_u8_scalar;

static void
wbuf_rebind(const SiftCpu *cpu)
{
#if defined(__x86_64__)
	sum_u8_fn = cpu->active >= SIFT_SIMD_AVX2 ? sum_u8_avx2 : sum_u8_scalar;
#elif defined(SIFT_HAVE_NEON)
	sum_u8_fn = cpu->active >= SIFT_SIMD_NEON ? sum_u8_neon : sum_u8_scalar;
#else
	(void) cpu;
	sum_u8_fn = sum_u8_scalar;
#endif
}

void
sift_wbuf_init(void)
{
	sift_cpu_register(wbuf_rebind);
}

uint32
sift_sum_u8(const uint8 *p, uint32 n)
{
	return sum_u8_fn(p, n);
}

struct SiftWbufReader
{
	Relation	index;
	SiftSegEntry entry;
	Size		hs;				/* the header of its pages */
	bool		force;			/* the page being loaded is read whatever the filter says */
	MemoryContext mcxt;
	SiftWbufPageFilter filter;
	void	   *filter_arg;
	SiftLaneIter it;
	Page		page;			/* copy of the current page */
	Size		pos;			/* record offset in the page */
	Size		used;
	uint16		pflags;
	uint64		ndocs;
	uint64		sum_dl;
	uint64		skipped_fdocs;
	uint64		skipped_fsum[SIFT_MAX_FIELDS];
	uint64		nwalked;		/* the docs of the pages that were loaded, not skipped for their bloom */
	/* terms of a doc assembled from pieces */
	Size		nasm;
	Size		asmcap;
	Size		asmbytes;
	Size		asmbytescap;
	Size		asmpos;
	Size		asmposcap;
	Size		aposlencap;
	uint32	   *ahash;
	uint8	   *atf;
	uint8	   *alen;
	char	   *aterms;
	uint16	   *aposlen;
	uint8	   *apos;
	uint16		afdl[SIFT_MAX_FIELDS];
};

static bool page_ruled_out(void *arg, Page page);

SiftWbufReader *
sift_wbuf_open(Relation index, const SiftSegEntry *entry, MemoryContext mcxt, SiftWbufPageFilter filter,
			  void *filter_arg)
{
	SiftWbufReader *r = MemoryContextAllocZero(mcxt, sizeof(SiftWbufReader));

	r->index = index;
	r->entry = *entry;
	r->hs = hdr_size(entry->format);
	r->mcxt = mcxt;
	r->filter = filter;
	r->filter_arg = filter_arg;
	r->page = MemoryContextAlloc(mcxt, BLCKSZ);
	sift_lane_iter_init(&r->it, index, &r->entry);
	r->it.skip = page_ruled_out;
	r->it.skip_arg = r;
	return r;
}

void
sift_wbuf_close(SiftWbufReader *r)
{
	if (r->ahash)
	{
		pfree(r->ahash);
		pfree(r->atf);
		pfree(r->alen);
	}
	if (r->aposlen)
		pfree(r->aposlen);
	if (r->aterms)
		pfree(r->aterms);
	if (r->apos)
		pfree(r->apos);
	pfree(r->page);
	pfree(r);
}

void
sift_wbuf_note_walked(const SiftWbufReader *r)
{
	if (r->entry.kind == SIFT_SEG_WBUF_OPEN)
		sift_maint_wbuf_walked(r->index, r->entry.gen, r->nwalked, r->ndocs);
}

void
sift_wbuf_totals(const SiftWbufReader *r, uint64 *ndocs, uint64 *sum_dl)
{
	*ndocs = r->ndocs;
	*sum_dl = r->sum_dl;
}

void
sift_wbuf_skipped_fields(const SiftWbufReader *r, uint64 *ndocs, uint64 *sum)
{
	*ndocs += r->skipped_fdocs;
	for (int f = 0; f < SIFT_MAX_FIELDS; f++)
		sum[f] += r->skipped_fsum[f];
}

bool
sift_wbuf_has_field_totals(const SiftSegEntry *entry)
{
	return entry->format >= SIFT_WBUF_FORMAT_FIELDS;
}

/* On the page in the buffer: does the bloom of the page rule its docs out? (a page that may span is never ruled out, and none when the page is forced) */
static bool
page_ruled_out(void *arg, Page page)
{
	SiftWbufReader *r = arg;
	const SiftWbufPageHeaderData *ph = WBUFPAGE(page);

	if (r->force || !r->filter || (ph->flags & (SIFT_WBUFPAGE_SPANS | SIFT_WBUFPAGE_DELETED)))
		return false;
	return !((ph->flags & SIFT_WBUFPAGE_WIDE) ? r->filter(r->filter_arg, ((const SiftWbufWideHeaderData *) ph)->wide, SIFT_WBUF_WIDE_WORDS) :
			 r->filter(r->filter_arg, ph->bloom, 4));
}

/* Loads the next page of the segment; a page that may span is never filtered out unless force is false and the filter says so, and a page the filter rules out is not copied */
static bool
advance_page(SiftWbufReader *r, bool force)
{
	r->force = force;
	for (;;)
	{
		SiftWbufPageHeaderData *ph;

		if (!sift_lane_iter_next(&r->it, r->page, r->hs))
			return false;
		ph = WBUFPAGE(r->page);
		r->pos = 0;
		r->used = SiftPageGetUsed(r->page) - r->hs;
		r->pflags = ph->flags;
		r->ndocs += ph->ndocs;
		r->sum_dl += ph->sum_dl;
		if (!r->it.skipped)
		{
			r->nwalked += ph->ndocs;
			return true;
		}
		if (sift_wbuf_has_field_totals(&r->entry))
		{
			const SiftWbufFieldHeaderData *field = (const SiftWbufFieldHeaderData *) ph;

			r->skipped_fdocs += field->nfdocs;
			for (int f = 0; f < SIFT_MAX_FIELDS; f++)
				r->skipped_fsum[f] += field->sum_fdl[f];
		}
		CHECK_FOR_INTERRUPTS();
	}
}

static void
ensure_poslen(SiftWbufReader *r, Size need)
{
	if (need <= r->aposlencap)
		return;
	const Size cap = Min(Max(2 * r->aposlencap, need), MaxAllocSize / sizeof(uint16));

	/* check-memory: allow bounded to one write-buffer document */
	sift_regrow_safe(r->mcxt, r->aposlen, r->aposlencap, cap, sizeof(uint16));
}

static inline bool
read_varint_bounded(const uint8 **pp, const uint8 *end, uint64 *out)
{
	const uint8 *p = *pp;
	uint64		v = 0;
	int			s = 0;

	while (p < end)
	{
		uint8		b = *p++;

		v |= (uint64) (b & 0x7f) << s;
		if ((b & 0x80) == 0)
		{
			*pp = p;
			*out = v;
			return true;
		}
		s += 7;
		if (s >= 64)
			return false;
	}
	return false;
}

/* Decodes self-delimiting varint position record lengths into out (NULL: validate only) */
static void
decode_pos_lens(Relation index, const SiftWbufDocData *d, uint16 *out)
{
	uint16		hdr = rec_pos_hdr(d);
	bool		has_empty = (hdr & WBUF_POS_HAS_EMPTY) != 0;
	uint32		pb = hdr & WBUF_POS_LEN_MASK;
	const uint8 *bmap = (const uint8 *) (REC_POS_BASE(d) + sizeof(uint16));
	const uint8 *p = bmap + WBUF_POS_BMAP_BYTES(d->nterms, has_empty);
	const uint8 *end = p + pb;

	for (uint32 i = 0; i < d->nterms; i++)
	{
		const uint8 *start;
		uint64		v0;

		if (has_empty && !((bmap[i >> 3] >> (i & 7)) & 1))
		{
			if (out)
				out[i] = 0;
			continue;
		}
		start = p;
		if (!read_varint_bounded(&p, end, &v0))
			corrupt(index, "A write buffer record has a truncated position stream.");
		if (v0 & 1)
		{
			uint64		cnt;

			if (!read_varint_bounded(&p, end, &cnt) || cnt >= (uint64) (end - p))
				corrupt(index, "A write buffer record has a truncated position count.");
			for (uint64 j = 0; j < cnt + 1; j++)
			{
				uint64		delta;

				if (!read_varint_bounded(&p, end, &delta))
					corrupt(index, "A write buffer record has a truncated position delta.");
			}
		}
		if (out)
			out[i] = (uint16) (p - start);
	}
	if (p != end)
		corrupt(index, "A write buffer record lists %u position bytes but its terms consumed %zu.",
				pb, (size_t) (p - (end - pb)));
}

/* The record at r->pos, checked; *size its length */
static const SiftWbufDocData *
rec_at(SiftWbufReader *r, Size *size)
{
	const SiftWbufDocData *d = (const SiftWbufDocData *) (RECS(r->page, r->hs) + r->pos);
	const uint8 *len;
	uint32		sum;

	if (r->pos + sizeof(SiftWbufDocData) > r->used)
		corrupt(r->index, "A record header at byte %zu overruns the %zu used bytes of a write buffer page.", r->pos, r->used);
	if (REC_NFIELDS(d) > SIFT_MAX_FIELDS)
		corrupt(r->index, "A write buffer record has the lengths of %u fields.", REC_NFIELDS(d));
	{
		Size		raw = REC_RAW_SIZE(d->nterms, d->termbytes, REC_NFIELDS(d));
		Size		base = TYPEALIGN(4, raw);

		if (r->pos + (REC_HAS_POS(d) ? raw : base) > r->used)
			corrupt(r->index, "A record of %zu bytes at byte %zu overruns the %zu used bytes of a write buffer page.",
					base, r->pos, r->used);
		if (REC_HAS_POS(d))
		{
			uint16		hdr;
			bool		has_empty;
			uint32		pb;

			if (r->pos + raw + sizeof(uint16) > r->used)
				corrupt(r->index, "A write buffer record position header overruns page.");
			hdr = rec_pos_hdr(d);
			if (hdr & WBUF_POS_RESERVED)
				corrupt(r->index, "A write buffer record has invalid position header flags %x.", hdr);
			has_empty = (hdr & WBUF_POS_HAS_EMPTY) != 0;
			pb = hdr & WBUF_POS_LEN_MASK;
			*size = TYPEALIGN(4, raw + sizeof(uint16) + WBUF_POS_BMAP_BYTES(d->nterms, has_empty) + pb);
			if (r->pos + *size > r->used)
				corrupt(r->index, "A record of %zu bytes at byte %zu overruns the %zu used bytes of a write buffer page.",
						*size, r->pos, r->used);
		}
		else
			*size = base;
	}
	len = (const uint8 *) REC_HASH(d) + d->nterms * 5;
	sum = sift_sum_u8(len, d->nterms);
	if (sum != d->termbytes)
		corrupt(r->index, "A write buffer record lists %u term bytes but its terms add up to %u.", d->termbytes, sum);
	return d;
}

static void
asm_piece(SiftWbufReader *r, const SiftWbufDocData *d, bool *has_pos)
{
	const uint32 *hash = REC_HASH(d);
	const uint8 *tf = (const uint8 *) (hash + d->nterms),
			   *len = tf + d->nterms;

	if (r->nasm + d->nterms > r->asmcap)
	{
		r->asmcap = Max(2 * r->asmcap, r->nasm + d->nterms);
		SIFT_REGROW_HUGE_IN(r->mcxt, r->ahash, r->asmcap * sizeof(uint32));
		SIFT_REGROW_HUGE_IN(r->mcxt, r->atf, r->asmcap);
		SIFT_REGROW_HUGE_IN(r->mcxt, r->alen, r->asmcap);
	}
	if (r->asmbytes + d->termbytes > r->asmbytescap)
	{
		r->asmbytescap = Max(2 * r->asmbytescap, r->asmbytes + d->termbytes);
		SIFT_REGROW_HUGE_IN(r->mcxt, r->aterms, r->asmbytescap);
	}
	memcpy(r->ahash + r->nasm, hash, d->nterms * sizeof(uint32));
	memcpy(r->atf + r->nasm, tf, d->nterms);
	memcpy(r->alen + r->nasm, len, d->nterms);
	memcpy(r->aterms + r->asmbytes, len + d->nterms, d->termbytes);
	if (REC_HAS_POS(d))
	{
		uint32		pb = rec_pos_bytes(d);
		const uint8 *pd = rec_pos_data(d);

		ensure_poslen(r, r->nasm + d->nterms);
		decode_pos_lens(r->index, d, r->aposlen + r->nasm);
		if (r->asmpos + pb > r->asmposcap)
		{
			const Size cap = Min(Max(2 * r->asmposcap, r->asmpos + pb), (Size) MaxAllocSize);

			/* check-memory: allow bounded to one write-buffer document */
			sift_regrow_safe(r->mcxt, r->apos, r->asmposcap, cap, 1);
		}
		if (pb > 0)
			memcpy(r->apos + r->asmpos, pd, pb);
		r->asmpos += pb;
	}
	else if (has_pos)
		*has_pos = false;
	r->nasm += d->nterms;
	r->asmbytes += d->termbytes;
}

bool
sift_wbuf_next(SiftWbufReader *r, SiftWbufDoc *doc)
{
	for (;;)
	{
		const SiftWbufDocData *d;
		Size		size;

		if (r->pos >= r->used)
		{
			if (!advance_page(r, false))
				return false;
			continue;
		}
		d = rec_at(r, &size);
		if (d->flags & SIFT_WBUF_CONT)
			corrupt(r->index, "A continuation record of segment %llu has no first piece.", (unsigned long long) r->entry.gen);
		doc->tid = d->tid;
		doc->dl = d->dl;
		doc->deleted = (d->flags & SIFT_WBUF_DELETED) != 0;
		doc->has_pos = REC_HAS_POS(d);
		r->pos += size;
		doc->field_dl = (d->flags & SIFT_WBUF_FIELDDL) ? (const uint16 *) (d + 1) : NULL;
		doc->nfields = REC_NFIELDS(d);
		if (r->pos < r->used || !(r->pflags & SIFT_WBUFPAGE_SPANS) || !BlockNumberIsValid(r->it.nextblk))
		{
			const uint32 *hash = REC_HASH(d);

			doc->nterms = d->nterms;
			doc->hash = hash;
			doc->tf = (const uint8 *) (hash + d->nterms);
			doc->len = doc->tf + d->nterms;
			doc->terms = (const char *) (doc->len + d->nterms);
			if (doc->has_pos)
			{
				ensure_poslen(r, d->nterms);
				decode_pos_lens(r->index, d, r->aposlen);
				doc->poslen = r->aposlen;
				doc->pos = rec_pos_data(d);
			}
			else
			{
				doc->poslen = NULL;
				doc->pos = NULL;
			}
			return true;
		}
		/* the doc goes on in the next page; the copy of this one is about to be replaced */
		r->nasm = r->asmbytes = r->asmpos = 0;
		if (doc->field_dl)
		{
			memcpy(r->afdl, doc->field_dl, REC_NFIELDS(d) * sizeof(uint16));
			doc->field_dl = r->afdl;
		}
		for (;;)
		{
			asm_piece(r, d, &doc->has_pos);
			if (r->pos < r->used || !(r->pflags & SIFT_WBUFPAGE_SPANS) || !advance_page(r, true) || r->pos >= r->used)
				break;
			d = rec_at(r, &size);
			if (!(d->flags & SIFT_WBUF_CONT))
				break;
			r->pos += size;
		}
		doc->nterms = r->nasm;
		doc->hash = r->ahash;
		doc->tf = r->atf;
		doc->len = r->alen;
		doc->terms = r->aterms;
		doc->poslen = doc->has_pos ? r->aposlen : NULL;
		doc->pos = doc->has_pos ? r->apos : NULL;
		return true;
	}
}

bool
sift_wbuf_has_docs(Relation index, const SiftSegEntry *entry)
{
	SiftWbufReader *r = sift_wbuf_open(index, entry, CurrentMemoryContext, NULL, NULL);
	SiftWbufDoc	doc;
	bool		any = sift_wbuf_next(r, &doc);

	sift_wbuf_close(r);
	return any;
}

static int
collect_docs(void *arg, Page page, Size *offs, ItemPointerData *tids)
{
	SiftWbufReader *r = arg;
	int			n = 0;

	r->pos = 0;
	r->used = SiftPageGetUsed(page) - r->hs;
	while (r->pos < r->used)
	{
		Size		size;
		const SiftWbufDocData *d = rec_at(r, &size);

		if (!(d->flags & (SIFT_WBUF_CONT | SIFT_WBUF_DELETED)))
		{
			offs[n] = r->hs + r->pos;
			tids[n++] = d->tid;
		}
		r->pos += size;
	}
	return n;
}

static void
flag_doc(Page page, Size off)
{
	((SiftWbufDocData *) (SiftPageGetData(page) + off))->flags |= SIFT_WBUF_DELETED;
	WBUFPAGE(page)->flags |= SIFT_WBUFPAGE_DELETED;
}

int64
sift_wbuf_bulkdelete(Relation index, const SiftSegEntry *entry, IndexBulkDeleteCallback cb, void *cbstate,
					IndexBulkDeleteResult *stats)
{
	SiftWbufReader *r = sift_wbuf_open(index, entry, CurrentMemoryContext, NULL, NULL);
	int64		removed = sift_lane_bulkdelete(index, entry, r->hs, sizeof(SiftWbufDocData), r->page,
											   collect_docs, flag_doc, r, cb, cbstate, stats);

	sift_wbuf_close(r);
	return removed;
}

typedef struct VerifyState
{
	SiftWbufReader *r;
	uint64		gen;
	uint64		live;
} VerifyState;

static void
verify_page(void *arg, Page page, BlockNumber blk)
{
	VerifyState *v = arg;
	SiftWbufReader *r = v->r;
	SiftWbufPageHeaderData *ph = WBUFPAGE(page);
	uint32		nfdocs = 0,
				sum_fdl[SIFT_MAX_FIELDS] = {0};
	uint64		ndocs = 0,
				sum_dl = 0,
				bloom[4] = {0},
				wide[SIFT_WBUF_WIDE_WORDS] = {0};

	memcpy(r->page, page, BLCKSZ);
	r->pos = 0;
	r->used = SiftPageGetUsed(page) - r->hs;
	while (r->pos < r->used)
	{
		Size		size;
		const SiftWbufDocData *d = rec_at(r, &size);
		const uint32 *hash = REC_HASH(d);

		if (!ItemPointerIsValid(&d->tid) || (d->flags & ~(SIFT_WBUF_DELETED | SIFT_WBUF_CONT | SIFT_WBUF_FIELDDL | SIFT_WBUF_POS)))
			corrupt(r->index, "A record of write buffer %llu has tid (%u,%u) and flags %x.",
					(unsigned long long) v->gen, ItemPointerGetBlockNumberNoCheck(&d->tid),
					ItemPointerGetOffsetNumberNoCheck(&d->tid), d->flags);
		if (REC_HAS_POS(d))
			decode_pos_lens(r->index, d, NULL);
		for (int i = 0; i < d->nterms; i++)
		{
			bloom_add(bloom, 4, hash[i]);
			bloom_add(wide, SIFT_WBUF_WIDE_WORDS, hash[i]);
		}
		if (!(d->flags & SIFT_WBUF_CONT))
		{
			ndocs++;
			sum_dl += d->dl;
			if (REC_NFIELDS(d))
			{
				const uint16 *fdl = (const uint16 *) (d + 1);

				nfdocs++;
				for (int f = 0; f < REC_NFIELDS(d); f++)
					sum_fdl[f] += fdl[f];
			}
			v->live += !(d->flags & SIFT_WBUF_DELETED);
		}
		r->pos += size;
	}
	if (ndocs != ph->ndocs || sum_dl != ph->sum_dl)
		corrupt(r->index, "Write buffer block %u holds %llu docs and %llu tokens, its header %u and %u.", blk,
				(unsigned long long) ndocs, (unsigned long long) sum_dl, ph->ndocs, ph->sum_dl);
	if (sift_wbuf_has_field_totals(&r->entry))
	{
		const SiftWbufFieldHeaderData *field = (const SiftWbufFieldHeaderData *) ph;

		if (field->nfdocs != nfdocs || memcmp(field->sum_fdl, sum_fdl, sizeof(sum_fdl)) != 0)
			corrupt(r->index, "Write buffer block %u has incorrect field length totals.", blk);
	}
	for (int i = 0; i < 4; i++)
		if (bloom[i] & ~ph->bloom[i])
			corrupt(r->index, "The bloom filter of write buffer block %u misses a term of its records.", blk);
	if (ph->flags & SIFT_WBUFPAGE_WIDE)
		for (int i = 0; i < SIFT_WBUF_WIDE_WORDS; i++)
			if (wide[i] & ~((SiftWbufWideHeaderData *) ph)->wide[i])
				corrupt(r->index, "The wide bloom filter of write buffer block %u misses a term of its records.", blk);
}

uint64
sift_wbuf_verify(Relation index, const SiftSegEntry *entry)
{
	VerifyState v = {sift_wbuf_open(index, entry, CurrentMemoryContext, NULL, NULL), entry->gen, 0};

	sift_lane_verify(index, entry, v.r->hs, verify_page, &v);
	sift_wbuf_close(v.r);
	return v.live;
}

static bool
no_page(void *arg, const uint64 *bloom, int nwords)
{
	return false;
}

#ifdef SIFT_TESTING
static uint64 sift_test_wbuf_walks = 0;
#endif

static void
wbuf_walk_totals(Relation index, const SiftSegEntry *entry, uint64 *ndocs, uint64 *sum_dl)
{
	SiftWbufReader *r = sift_wbuf_open(index, entry, CurrentMemoryContext, no_page, NULL);
	SiftWbufDoc	d;

#ifdef SIFT_TESTING
	sift_test_wbuf_walks++;
#endif
	while (sift_wbuf_next(r, &d))
		;
	sift_wbuf_totals(r, ndocs, sum_dl);
	sift_wbuf_close(r);
}

static bool
wbuf_read_summary_page(Page page, SiftWbufSummaryData *out)
{
	SiftWbufSummaryData sum;

	if (SiftPageGetUsed(page) < SIFT_WBUF_SUMMARY_OFF + sizeof(SiftWbufSummaryData))
		return false;
	memcpy(&sum, SiftPageGetData(page) + SIFT_WBUF_SUMMARY_OFF, sizeof(sum));
	if (sum.magic != SIFT_WBUF_SUMMARY_MAGIC)
		return false;
	*out = sum;
	return true;
}

#define WBUF_OPEN_TABLE_NAME	"sift_bm25_wbuf_open"
#define WBUF_OPEN_SLOTS			256
#define WBUF_OPEN_PROBES		8

typedef struct WbufOpenSlot
{
	pg_atomic_uint64 tag;		/* 0: empty, 1: claiming, even != 0: active hash64(loc, gen) & ~1 */
	pg_atomic_uint64 ndocs;
	pg_atomic_uint64 sum_dl;
	char		pad[PG_CACHE_LINE_SIZE - 3 * sizeof(pg_atomic_uint64)];
} WbufOpenSlot;

typedef struct WbufOpenTable
{
	WbufOpenSlot slot[WBUF_OPEN_SLOTS];
} WbufOpenTable;

static WbufOpenTable *wbuf_open_shm;

static void
wbuf_open_init(SIFT_DSM_INIT_ARGS)
{
	WbufOpenTable *t = (WbufOpenTable *) TYPEALIGN(PG_CACHE_LINE_SIZE, ptr);

	for (int i = 0; i < WBUF_OPEN_SLOTS; i++)
	{
		pg_atomic_init_u64(&t->slot[i].tag, 0);
		pg_atomic_init_u64(&t->slot[i].ndocs, 0);
		pg_atomic_init_u64(&t->slot[i].sum_dl, 0);
	}
}

static WbufOpenTable *
wbuf_open_table(void)
{
	if (wbuf_open_shm == NULL)
		/* MEM[MEM-SHM-23]: DSM lock-free open BM25 wbuf document totals (256 cache lines) */
		wbuf_open_shm = (WbufOpenTable *) TYPEALIGN(PG_CACHE_LINE_SIZE,
													sift_dsm_join(WBUF_OPEN_TABLE_NAME,
																  sizeof(WbufOpenTable) + PG_CACHE_LINE_SIZE,
																  wbuf_open_init));
	return wbuf_open_shm;
}

static uint64
wbuf_open_tag(const RelFileLocator *loc, uint64 gen)
{
	uint64		key[3] = {((uint64) loc->spcOid << 32) | loc->dbOid, (uint64) loc->relNumber, gen};
	uint64		h = hash_any_extended((const unsigned char *) key, sizeof(key), 0x57425546ULL) & ~UINT64CONST(1);

	return h == 0 ? 2 : h;
}

void
sift_wbuf_open_add(const RelFileLocator *loc, uint64 gen, uint64 ndocs, uint64 sum_dl)
{
	WbufOpenTable *t = wbuf_open_table();
	uint64		tag = wbuf_open_tag(loc, gen);
	uint32		base = (uint32) ((tag >> 1) & (WBUF_OPEN_SLOTS - 1));

	if (gen == 0 || (ndocs == 0 && sum_dl == 0))
		return;
	for (uint32 i = 0; i < WBUF_OPEN_PROBES; i++)
	{
		WbufOpenSlot *s = &t->slot[(base + i) & (WBUF_OPEN_SLOTS - 1)];

		if (pg_atomic_read_u64(&s->tag) == tag)
		{
			pg_atomic_fetch_add_u64(&s->ndocs, ndocs);
			pg_atomic_fetch_add_u64(&s->sum_dl, sum_dl);
			return;
		}
	}
	for (int attempt = 0; attempt < 16; attempt++)
	{
		for (uint32 i = 0; i < WBUF_OPEN_PROBES; i++)
		{
			WbufOpenSlot *s = &t->slot[(base + i) & (WBUF_OPEN_SLOTS - 1)];
			uint64		cur = pg_atomic_read_u64(&s->tag);

			if (cur == tag)
			{
				pg_atomic_fetch_add_u64(&s->ndocs, ndocs);
				pg_atomic_fetch_add_u64(&s->sum_dl, sum_dl);
				return;
			}
			if (cur == 0 && pg_atomic_compare_exchange_u64(&s->tag, &cur, 1))
			{
				pg_atomic_write_u64(&s->ndocs, ndocs);
				pg_atomic_write_u64(&s->sum_dl, sum_dl);
				pg_write_barrier();
				pg_atomic_write_u64(&s->tag, tag);
				return;
			}
		}
		{
			WbufOpenSlot *s = &t->slot[base];
			uint64		cur = pg_atomic_read_u64(&s->tag);

			if (cur == tag)
			{
				pg_atomic_fetch_add_u64(&s->ndocs, ndocs);
				pg_atomic_fetch_add_u64(&s->sum_dl, sum_dl);
				return;
			}
			if ((cur & 1) == 0 && pg_atomic_compare_exchange_u64(&s->tag, &cur, 1))
			{
				pg_atomic_write_u64(&s->ndocs, ndocs);
				pg_atomic_write_u64(&s->sum_dl, sum_dl);
				pg_write_barrier();
				pg_atomic_write_u64(&s->tag, tag);
				return;
			}
		}
		pg_spin_delay();
	}
}

void
sift_wbuf_open_clear(const RelFileLocator *loc, uint64 gen)
{
	WbufOpenTable *t = wbuf_open_table();
	uint64		tag = wbuf_open_tag(loc, gen);
	uint32		base = (uint32) ((tag >> 1) & (WBUF_OPEN_SLOTS - 1));

	if (gen == 0)
		return;
	for (uint32 i = 0; i < WBUF_OPEN_PROBES; i++)
	{
		WbufOpenSlot *s = &t->slot[(base + i) & (WBUF_OPEN_SLOTS - 1)];
		uint64		cur = tag;

		if (pg_atomic_compare_exchange_u64(&s->tag, &cur, 0))
			return;
	}
}

bool
sift_wbuf_open_totals(const RelFileLocator *loc, uint64 gen, uint64 *ndocs, uint64 *sum_dl)
{
	WbufOpenTable *t = wbuf_open_table();
	uint64		tag = wbuf_open_tag(loc, gen);
	uint32		base = (uint32) ((tag >> 1) & (WBUF_OPEN_SLOTS - 1));

	if (gen == 0)
		return false;
	for (uint32 i = 0; i < WBUF_OPEN_PROBES; i++)
	{
		WbufOpenSlot *s = &t->slot[(base + i) & (WBUF_OPEN_SLOTS - 1)];

		if (pg_atomic_read_u64(&s->tag) == tag)
		{
			pg_read_barrier();
			*ndocs = pg_atomic_read_u64(&s->ndocs);
			*sum_dl = pg_atomic_read_u64(&s->sum_dl);
			pg_read_barrier();
			if (pg_atomic_read_u64(&s->tag) == tag)
				return true;
		}
	}
	return false;
}

void
sift_wbuf_stamp_summary(Relation index, const SiftSegEntry *entry)
{
	uint64		ndocs = 0,
				sum_dl = 0;
	Buffer		hb;
	Page		hp;
	SiftWbufSummaryData existing;
	bool		already = false;

	hb = sift_lane_read_locked(index, entry->header_blk, BUFFER_LOCK_SHARE);
	hp = BufferGetPage(hb);
	if (sift_page_layout_ok(hp) && SiftPageGetOpaque(hp)->type == SIFT_PT_WBUFHEADER &&
		SiftPageGetOpaque(hp)->gen == entry->gen)
		already = wbuf_read_summary_page(hp, &existing);
	UnlockReleaseBuffer(hb);
	if (already && (existing.flags & SIFT_WBUF_SUMMARY_SEALED))
	{
		sift_wbuf_open_clear(&index->rd_locator, entry->gen);
		return;
	}
	wbuf_walk_totals(index, entry, &ndocs, &sum_dl);
	hb = sift_lane_read_locked(index, entry->header_blk, BUFFER_LOCK_EXCLUSIVE);
	hp = BufferGetPage(hb);
	if (sift_page_layout_ok(hp) && SiftPageGetOpaque(hp)->type == SIFT_PT_WBUFHEADER &&
		SiftPageGetOpaque(hp)->gen == entry->gen)
	{
		SiftWbufSummaryData sum;
		bool		have = wbuf_read_summary_page(hp, &sum);
		bool		update = have && !(sum.flags & SIFT_WBUF_SUMMARY_SEALED);
		bool		append = !have && SiftPageGetUsed(hp) == sizeof(SiftWbufHeaderData);

		if (update || append)
		{
			SiftXlog	state = sift_xlog_start(index);

			sum = (SiftWbufSummaryData) {
				.magic = SIFT_WBUF_SUMMARY_MAGIC,
				.flags = SIFT_WBUF_SUMMARY_SEALED,
				.ndocs = ndocs,
				.sum_dl = sum_dl
			};
			hp = sift_xlog_register(&state, hb, 0);
			memcpy(SiftPageGetData(hp) + SIFT_WBUF_SUMMARY_OFF, &sum, sizeof(sum));
			if (append)
				SiftPageSetUsed(hp, SIFT_WBUF_SUMMARY_OFF + sizeof(sum));
			sift_xlog_finish(&state);
		}
	}
	UnlockReleaseBuffer(hb);
	sift_wbuf_open_clear(&index->rd_locator, entry->gen);
}

void
sift_wbuf_summary(Relation index, const SiftSegEntry *entry, uint64 *ndocs, uint64 *sum_dl, uint64 *npages)
{
	Buffer		buf = sift_lane_read_locked(index, entry->header_blk, BUFFER_LOCK_SHARE);
	Page		page = BufferGetPage(buf);
	SiftWbufHeaderData hdr;
	SiftWbufSummaryData sum;
	bool		have_summary;

	sift_store_check_page(index, buf, SIFT_PT_WBUFHEADER, entry->gen);
	hdr = *SiftLaneHdr(page);
	have_summary = wbuf_read_summary_page(page, &sum);
	UnlockReleaseBuffer(buf);
	*npages = 1 + sift_lane_npages(&hdr);
	if (entry->kind == SIFT_SEG_WBUF_OPEN)
	{
		uint64		open_ndocs = 0,
					open_sum_dl = 0;

		if (sift_wbuf_open_totals(&index->rd_locator, entry->gen, &open_ndocs, &open_sum_dl))
		{
			*ndocs = (have_summary ? sum.ndocs : 0) + open_ndocs;
			*sum_dl = (have_summary ? sum.sum_dl : 0) + open_sum_dl;
			return;
		}
		if (have_summary && (sum.ndocs > 0 || sum.sum_dl > 0))
		{
			*ndocs = sum.ndocs;
			*sum_dl = sum.sum_dl;
			return;
		}
	}
	else if (have_summary && ((sum.flags & SIFT_WBUF_SUMMARY_SEALED) || sum.ndocs > 0 || sum.sum_dl > 0))
	{
		*ndocs = sum.ndocs;
		*sum_dl = sum.sum_dl;
		return;
	}
	wbuf_walk_totals(index, entry, ndocs, sum_dl);
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_wbuf_walk_calls);
Datum
sift_test_wbuf_walk_calls(PG_FUNCTION_ARGS)
{
	uint64		val = sift_test_wbuf_walks;

	if (PG_GETARG_BOOL(0))
		sift_test_wbuf_walks = 0;
	PG_RETURN_INT64((int64) val);
}
#endif

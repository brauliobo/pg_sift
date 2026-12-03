/*
 * bm25/wbuf.h - write buffers: lane appends, sealing, reading and
 * deletion. Records follow SiftWbufDocData in core/page.h.
 */
#ifndef SIFT_WBUF_H
#define SIFT_WBUF_H

#include "core/host.h"

#include "bm25/analyze/analyze.h"
#include "core/f1/store/store.h"

#ifdef __SSE2__
#include <emmintrin.h>
#endif

/* The sum of n bytes (the lengths of the terms of a record, read for every doc of a buffer by every query) */
static inline uint32
sift_sum_u8(const uint8 *p, uint32 n)
{
	uint32		sum = 0;
	uint32		i = 0;

#ifdef __SSE2__
	__m128i		acc = _mm_setzero_si128();

	for (; i + 16 <= n; i += 16)
		acc = _mm_add_epi64(acc, _mm_sad_epu8(_mm_loadu_si128((const __m128i *) (p + i)), _mm_setzero_si128()));
	sum = (uint32) (_mm_cvtsi128_si32(acc) + _mm_cvtsi128_si32(_mm_srli_si128(acc, 8)));
#endif
	for (; i < n; i++)
		sum += p[i];
	return sum;
}

/*
 * Appends one doc to the open write buffer (creating it if none) on
 * lane MyProcNumber % SIFT_LANES, falling back to other lanes when the tail
 * is busy. Returns true when the active segment reached write_buffer_limit
 * (caller asks maint to seal).
 */
extern bool sift_wbuf_append(Relation index, ItemPointer tid, const SiftTermFreq *terms,
							int nterms, uint32 dl, const uint16 *fdl, int nfields);

/* Hooks the statement, commit and subtransaction events that write the docs a statement staged (wbuf.c) */
extern void sift_wbuf_stage_init(void);

/*
 * Seals the active segment (only above write_buffer_limit unless force) and opens
 * a fresh one; returns the sealed gen or 0.
 */
extern uint64 sift_wbuf_seal(Relation index, bool force);
extern uint64 sift_wbuf_rotate(Relation index);

/* Seals the active segment once it holds a quarter of write_buffer_limit (VACUUM); returns the sealed gen or 0 */
extern uint64 sift_wbuf_seal_vacuum(Relation index);

/* Doc view into reader memory, valid until the next sift_wbuf_next */
typedef struct SiftWbufDoc
{
	ItemPointerData tid;
	uint16		dl;
	uint8		nfields;		/* of field_dl */
	const uint16 *field_dl;		/* the lengths of the fields of the doc, NULL for a doc written without (an older build) */
	uint32		nterms;			/* may exceed 64k distinct terms */
	bool		deleted;
	bool		has_pos;		/* true when record carried SIFT_WBUF_POS inline positions */
	const uint32 *hash;
	const uint8 *tf;
	const uint8 *len;
	const char *terms;			/* concatenated, sum(len) bytes */
	const uint16 *poslen;		/* [nterms] byte length of each term's position record (0 for synthetic), NULL when !has_pos */
	const uint8 *pos;			/* concatenated, sum(poslen) bytes, NULL when !has_pos */
} SiftWbufDoc;

typedef struct SiftWbufReader SiftWbufReader;

/* false: the page's docs cannot match (its bloom rules them out) */
typedef bool (*SiftWbufPageFilter) (void *arg, const uint64 *bloom, int nwords);

extern bool sift_wbuf_has_field_totals(const SiftSegEntry *entry);
extern void sift_wbuf_skipped_fields(const SiftWbufReader *r, uint64 *ndocs, uint64 *sum);
extern bool sift_wbuf_bloom_has(const uint64 *bloom, int nwords, uint32 hash);

/* A search read the documents of the pages the reader loaded: what the promotion of an open buffer is weighed against (bm25/maint.c) */
extern void sift_wbuf_note_walked(const SiftWbufReader *r);

extern SiftWbufReader *sift_wbuf_open(Relation index, const SiftSegEntry *entry, MemoryContext mcxt,
									SiftWbufPageFilter filter, void *filter_arg);
extern bool sift_wbuf_next(SiftWbufReader *r, SiftWbufDoc *doc);

/* Docs started and their dl sum over every page seen, deleted included; complete after the scan */
extern void sift_wbuf_totals(const SiftWbufReader *r, uint64 *ndocs, uint64 *sum_dl);
extern void sift_wbuf_close(SiftWbufReader *r);

/*
 * VACUUM: calls cb for every live doc and flags the ones it reports dead;
 * returns the docs removed. Caller holds the maintenance lock.
 */
extern int64 sift_wbuf_bulkdelete(Relation index, const SiftSegEntry *entry,
								 IndexBulkDeleteCallback cb, void *cbstate,
								 IndexBulkDeleteResult *stats);


/* Docs (deleted ones included), tokens and pages of a write buffer; scans every page */
extern void sift_wbuf_summary(Relation index, const SiftSegEntry *entry, uint64 *ndocs, uint64 *sum_dl,
							 uint64 *npages);

/* Structural check of every page and record; ERRCODE_INDEX_CORRUPTED. Returns live docs */
extern uint64 sift_wbuf_verify(Relation index, const SiftSegEntry *entry);

#endif							/* SIFT_WBUF_H */

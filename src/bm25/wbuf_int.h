/*
 * bm25/wbuf_int.h - the layout of the pages and records of a write buffer that its appends (wbuf.c) and its reads (wread.c) share
 */
#ifndef SIFT_WBUF_INT_H
#define SIFT_WBUF_INT_H

#include "core/f1/page.h"

#define WBUFPAGE(page)	((SiftWbufPageHeaderData *) SiftPageGetData(page))
#define RECS(page, hs)	(SiftPageGetData(page) + (hs))
#define ROOM(page)		(SIFT_PAGE_PAYLOAD - SiftPageGetUsed(page))
/* The lengths of the fields of a doc (SIFT_WBUF_FIELDDL) follow its header, nfields of them, so that the hashes stay aligned; nfields is in the record */
#define FDL_BYTES(nfields) TYPEALIGN(4, (Size) (nfields) * sizeof(uint16))
#define WBUF_POS_HAS_EMPTY	0x4000
#define WBUF_POS_RESERVED	0x8000
#define WBUF_POS_LEN_MASK	0x3fff
#define WBUF_POS_BMAP_BYTES(n, has_empty) ((has_empty) ? ((Size) (n) + 7) / 8 : 0)
#define REC_RAW_SIZE(nterms, termbytes, nfields) \
	(sizeof(SiftWbufDocData) + FDL_BYTES(nfields) + (Size) (nterms) * 6 + (termbytes))
#define RECSIZE(nterms, termbytes, nfields) \
	TYPEALIGN(4, REC_RAW_SIZE(nterms, termbytes, nfields))
#define RECSIZE_POS(nterms, termbytes, nfields, posbytes, has_empty) \
	TYPEALIGN(4, REC_RAW_SIZE(nterms, termbytes, nfields) + sizeof(uint16) + \
			  WBUF_POS_BMAP_BYTES(nterms, has_empty) + (posbytes))
#define REC_NFIELDS(d)	(((d)->flags & SIFT_WBUF_FIELDDL) ? (d)->reserved : 0)
#define REC_HASH(d)		((const uint32 *) ((const char *) ((d) + 1) + FDL_BYTES(REC_NFIELDS(d))))
#define REC_HAS_POS(d)	(((d)->flags & SIFT_WBUF_POS) != 0)
#define REC_POS_BASE(d)	((const char *) (d) + REC_RAW_SIZE((d)->nterms, (d)->termbytes, REC_NFIELDS(d)))

static inline uint16
rec_pos_hdr(const SiftWbufDocData *d)
{
	uint16		hdr;

	memcpy(&hdr, REC_POS_BASE(d), sizeof(hdr));
	return hdr;
}

static inline uint32
rec_pos_bytes(const SiftWbufDocData *d)
{
	return rec_pos_hdr(d) & WBUF_POS_LEN_MASK;
}

static inline const uint8 *
rec_pos_data(const SiftWbufDocData *d)
{
	uint16		hdr = rec_pos_hdr(d);

	return (const uint8 *) (REC_POS_BASE(d) + sizeof(uint16) +
							WBUF_POS_BMAP_BYTES(d->nterms, (hdr & WBUF_POS_HAS_EMPTY) != 0));
}

static inline Size
rec_size_of(const SiftWbufDocData *d)
{
	Size		raw = REC_RAW_SIZE(d->nterms, d->termbytes, REC_NFIELDS(d));

	if (!REC_HAS_POS(d))
		return TYPEALIGN(4, raw);
	{
		uint16		hdr = rec_pos_hdr(d);

		return TYPEALIGN(4, raw + sizeof(uint16) +
						 WBUF_POS_BMAP_BYTES(d->nterms, (hdr & WBUF_POS_HAS_EMPTY) != 0) +
						 (hdr & WBUF_POS_LEN_MASK));
	}
}

/* The header of a page of a buffer of this format: the buffers of format 0 have the 256-bit bloom in it, those of SIFT_WBUF_FORMAT_WIDE a bloom of 8,192 bits after it */
static inline Size
hdr_size(uint16 format)
{
	if (format >= SIFT_WBUF_FORMAT_FIELDS)
		return sizeof(SiftWbufFieldHeaderData);
	return format >= SIFT_WBUF_FORMAT_WIDE ? sizeof(SiftWbufWideHeaderData) : sizeof(SiftWbufPageHeaderData);
}

/* Two probes in a bloom of nwords words (a power of two): the low bits of the hash, then the ones above them */
static inline void
bloom_probes(int nwords, uint32 h, uint32 *a, uint32 *b)
{
	uint32		bits = (uint32) nwords * 64;

	*a = h & (bits - 1);
	*b = (h >> pg_leftmost_one_pos32(bits)) & (bits - 1);
}

static inline void
bloom_add(uint64 *bloom, int nwords, uint32 h)
{
	uint32		a,
				b;

	bloom_probes(nwords, h, &a, &b);
	bloom[a >> 6] |= UINT64CONST(1) << (a & 63);
	bloom[b >> 6] |= UINT64CONST(1) << (b & 63);
}

/*
 * Optional summary trailer appended after SiftWbufHeaderData on a sealed BM25
 * write-buffer header page so sift_wbuf_summary() reads O(1) header metadata.
 */
#define SIFT_WBUF_SUMMARY_MAGIC	0x53574253U
#define SIFT_WBUF_SUMMARY_OFF	MAXALIGN(sizeof(SiftWbufHeaderData))

typedef struct SiftWbufSummaryData
{
	uint32		magic;
	uint32		reserved;
	uint64		ndocs;
	uint64		sum_dl;
} SiftWbufSummaryData;

StaticAssertDecl(SIFT_WBUF_SUMMARY_OFF + sizeof(SiftWbufSummaryData) <= SIFT_PAGE_PAYLOAD,
				 "SiftWbufSummaryData must fit on WBUFHEADER page");

extern bool sift_wbuf_has_docs(Relation index, const SiftSegEntry *entry);
extern void sift_wbuf_stamp_summary(Relation index, const SiftSegEntry *entry);

#endif							/* SIFT_WBUF_INT_H */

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

/* The header of a page of a buffer of this format: the buffers of format 0 have the 256-bit bloom in it, those of SIFT_WBUF_FORMAT_WIDE a bloom of 8,192 bits after it */
static inline Size
hdr_size(uint16 format)
{
	if (format >= SIFT_WBUF_FORMAT_FIELDS)
		return sizeof(SiftWbufFieldHeaderData);
	return format >= SIFT_WBUF_FORMAT_WIDE ? sizeof(SiftWbufWideHeaderData) : sizeof(SiftWbufPageHeaderData);
}

extern bool sift_wbuf_has_docs(Relation index, const SiftSegEntry *entry);
extern void sift_wbuf_stamp_summary(Relation index, const SiftSegEntry *entry);
extern void sift_wbuf_open_add(const RelFileLocator *loc, uint64 gen, uint64 ndocs, uint64 sum_dl);
extern void sift_wbuf_open_clear(const RelFileLocator *loc, uint64 gen);
extern bool sift_wbuf_open_totals(const RelFileLocator *loc, uint64 gen, uint64 *ndocs, uint64 *sum_dl);

#endif							/* SIFT_WBUF_INT_H */

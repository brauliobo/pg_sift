/*
 * col/f2/part/agg_totals.h - persistent per-granule and per-part aggregate totals (SEC_AGG_TOTALS, 0x0216).
 */
#ifndef SIFT_PART_AGG_TOTALS_H
#define SIFT_PART_AGG_TOTALS_H

#include "core/host.h"

#include "col/f2/part/format.h"
#include "col/granule/granule.h"

#define SIFT_AGG_TOTALS_MAGIC	0x41475431U	/* "AGT1" */
#define SIFT_AGG_TOTALS_VERSION	1

typedef enum SiftAggTotalsKind
{
	SIFT_AGGTOT_INT = 1,
	SIFT_AGGTOT_NUM64 = 2
} SiftAggTotalsKind;

#define SIFT_AGGTOT_F_HAS_EXC		(UINT8_C(1) << 0)	/* at least one granule had tag != 0; part totals are not exact */
#define SIFT_AGGTOT_F_HAS_MINMAX	(UINT8_C(1) << 1)	/* nn > 0 and min/max are valid */
#define SIFT_AGGTOT_F_OVERFLOW		(UINT8_C(1) << 2)	/* 128-bit sum overflowed */

typedef struct SiftAggTotalsHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncols;
	uint32		ngranules;
	uint32		flags;
} SiftAggTotalsHdr;

StaticAssertDecl(sizeof(SiftAggTotalsHdr) == 16, "SiftAggTotalsHdr must be 16 bytes");

typedef struct SiftAggTotalsCol
{
	uint16		leaf;
	uint8		kind;
	uint8		flags;
	int32		scale;
	uint64		sums_off;
	uint64		nn;
	uint64		sum_lo;
	int64		sum_hi;
	int64		min;
	int64		max;
	uint32		sums_crc;
	uint32		reserved;
} SiftAggTotalsCol;

StaticAssertDecl(sizeof(SiftAggTotalsCol) == 64, "SiftAggTotalsCol must be 64 bytes");

typedef struct SiftGranSum
{
	uint64		lo;
	int64		hi;
} SiftGranSum;

StaticAssertDecl(sizeof(SiftGranSum) == 16, "SiftGranSum must be 16 bytes");

/* Checked signed 128-bit addition: returns false on overflow without modifying *lo or *hi */
static inline bool
sift_agg_totals_i128_add(uint64 *lo, int64 *hi, uint64 blo, int64 bhi)
{
	const uint64 alo = *lo;
	const uint64 ahi = (uint64) *hi;
	const uint64 u_bhi = (uint64) bhi;
	const uint64 nlo = alo + blo;
	const uint64 carry = nlo < alo ? 1 : 0;
	const uint64 nhi = ahi + u_bhi + carry;

	if ((((~(ahi ^ u_bhi)) & (ahi ^ nhi)) >> 63) != 0)
		return false;
	*lo = nlo;
	*hi = (int64) nhi;
	return true;
}

typedef struct SiftAggTotalsBuilder SiftAggTotalsBuilder;

/* Create a builder for eligible integer/scaled-numeric columns; NULL when none qualify */
extern SiftAggTotalsBuilder *sift_part_agg_totals_begin(int nc, const SiftColIn *cols, uint32 ng_hint);
/* Accumulate granule g (rows 0..cnt-1) into the builder */
extern void sift_part_agg_totals_add_granule(SiftAggTotalsBuilder *b, uint32 g, int cnt, int nc, const SiftColIn *gcols);
/* Serialize the SEC_AGG_TOTALS section; returns NULL if empty */
extern void *sift_part_agg_totals_finish(SiftAggTotalsBuilder *b, uint32 ngranules, uint64 *len_out);

/* Validate section layout (header + column descriptors + sum array bounds) */
extern bool sift_agg_totals_validate(const void *sec, uint64 len, uint32 ngranules,
									 const SiftAggTotalsHdr **hdr_out, const SiftAggTotalsCol **cols_out);
/* Full structural and CRC verification for check_aux.c; NULL on success, else error string */
extern const char *sift_agg_totals_check(const void *sec, uint64 len, uint32 ngranules, uint16 part_ncols);
/* Binary search for column descriptor by physical leaf; NULL if absent */
extern const SiftAggTotalsCol *sift_agg_totals_find(const SiftAggTotalsHdr *hdr, const SiftAggTotalsCol *cols, uint16 leaf);
/* Return verified pointer to SiftGranSum[ngranules] for col, or NULL on CRC mismatch */
extern const SiftGranSum *sift_agg_totals_col_sums(const void *sec, uint64 len, const SiftAggTotalsHdr *hdr, const SiftAggTotalsCol *col);

/* Splice SEC_AGG_TOTALS from n joined parts; returns NULL if any input lacks compatible SEC_AGG_TOTALS */
extern void *sift_part_agg_totals_join(Relation rel, SiftPart *const *src, int n, uint32 total_ng, uint64 *len_out);

#endif							/* SIFT_PART_AGG_TOTALS_H */

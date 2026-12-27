#ifndef SIFT_COL_F2_PART_FFI_H
#define SIFT_COL_F2_PART_FFI_H

#include "core/host.h"
#include "col/f2/part/format.h"
#include "col/granule/granule.h"
#include "col/f2/gbuf/gbuf.h"
#include "core/f2/col_delta/col_delta.h"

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

typedef struct SiftAggTotalsBuilder SiftAggTotalsBuilder;

/* Create a builder for eligible integer/scaled-numeric columns; NULL when none qualify */
extern SiftAggTotalsBuilder *sift_part_agg_totals_begin(int nc, const SiftColIn *cols, uint32 ng_hint);
/* Accumulate granule g (rows 0..cnt-1) into the builder */
extern void sift_part_agg_totals_add_granule(SiftAggTotalsBuilder *b, uint32 g, int cnt, int nc, const SiftColIn *gcols);
/* Serialize the SEC_AGG_TOTALS section; returns NULL if empty */
extern void *sift_part_agg_totals_finish(SiftAggTotalsBuilder *b, uint32 ngranules, uint64 *len_out);

/* The part of the descriptor pinned for the scan of the index; give it back with sift_f2_pin_release */
extern SiftF2PartPin *sift_f2_scan_pin(Relation rel, const SiftPartDesc *d, uint32 part_id);

/* The exceptions of the part (SEC_VARIANT_EXC), NULL when it has none */
extern const SiftVariantExcSummary *sift_f2_pin_exc(Relation rel, SiftF2PartPin *pin, int *nexc);

/* Whether the leaf of the granule holds a value the chunk cannot judge (the summaries of SEC_VARIANT_EXC are ordered by granule, then leaf) */
extern bool sift_f2_exc_has(const SiftVariantExcSummary *ex, int nex, uint32 g, int col);

extern const struct SiftRangeZone *sift_f2_pin_range_zone(Relation rel, SiftF2PartPin *pin, uint32 g, int col, Oid type);

/* The zones of every granule of a leaf (SEC_ZONES), NULL when the part has none or does not store the leaf (a scope key past SiftColRel.scope_first) */
extern const SiftZone *sift_f2_pin_zones(Relation rel, SiftF2PartPin *pin, int leaf);

/* The point directory of the part (SEC_POINT), NULL when it has none */
struct SiftPointDir;
extern const struct SiftPointDir *sift_f2_pin_point(Relation rel, SiftF2PartPin *pin);

/* Format 2.1 automatic per-part dynamic JSONB subcolumns (SEC_DYN_JSONB), NULL when absent */
struct SiftDynPart;

/* Format 2.5 per-granule primary time day-presence bitset (SEC_TIME_DAYMASK), NULL when absent */
struct SiftDaymask;
extern const struct SiftDaymask *sift_f2_pin_daymask(Relation rel, SiftF2PartPin *pin);

typedef struct SiftGranuleStateHeader
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		count;
	uint32		col_count;
} SiftGranuleStateHeader;

typedef struct SiftGranuleColDigest
{
	int16		attnum;
	uint16		reserved[3];
	uint64		hash_lo;
	uint64		hash_hi;
} SiftGranuleColDigest;

typedef struct SiftGranuleState
{
	uint32		slot;
	uint32		flags;
	uint64		dv_gen;
	uint64		delta_cut;
	uint64		hash_lo;
	uint64		hash_hi;
	uint32		ndead;
	uint32		dv_slice;
	uint32		col_off;
	uint32		col_count;
} SiftGranuleState;

typedef struct SiftGranuleStateSec
{
	SiftGranuleStateHeader hdr;
	SiftGranuleState entries[FLEXIBLE_ARRAY_MEMBER];
} SiftGranuleStateSec;

StaticAssertDecl(sizeof(SiftGranuleStateHeader) == 16, "SiftGranuleStateHeader must be 16 bytes");
StaticAssertDecl(sizeof(SiftGranuleColDigest) == 24, "SiftGranuleColDigest must be 24 bytes");
StaticAssertDecl(sizeof(SiftGranuleState) == 56, "SiftGranuleState must be 56 bytes");
StaticAssertDecl(offsetof(SiftGranuleStateSec, entries) == 16, "SiftGranuleStateSec entries must follow 16-byte header");

#endif

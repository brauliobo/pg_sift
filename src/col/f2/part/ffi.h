#ifndef SIFT_COL_F2_PART_FFI_H
#define SIFT_COL_F2_PART_FFI_H
#include "core/host.h"
#include "col/f2/part/format.h"
#include "col/granule/granule.h"
#include "col/f2/gbuf/gbuf.h"
#include "core/f2/col_delta/col_delta.h"
#include "utils/snapshot.h"
#include "col/f2/del/delvec_delta.h"
#include "core/runtime.h"
#include "postgres.h"
#include "port/pg_bitutils.h"
#include "core/f2/manifest/manifest.h"
#include "core/hash.h"
#include "core/f2/meta.h"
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
extern SiftAggTotalsBuilder *sift_part_agg_totals_begin(int nc, const SiftColIn *cols, uint32 ng_hint);
extern void sift_part_agg_totals_add_granule(SiftAggTotalsBuilder *b, uint32 g, int cnt, int nc, const SiftColIn *gcols);
extern void *sift_part_agg_totals_finish(SiftAggTotalsBuilder *b, uint32 ngranules, uint64 *len_out);
extern SiftF2PartPin *sift_f2_scan_pin(Relation rel, const SiftPartDesc *d, uint32 part_id);
extern const SiftVariantExcSummary *sift_f2_pin_exc(Relation rel, SiftF2PartPin *pin, int *nexc);
extern bool sift_f2_exc_has(const SiftVariantExcSummary *ex, int nex, uint32 g, int col);
extern const struct SiftRangeZone *sift_f2_pin_range_zone(Relation rel, SiftF2PartPin *pin, uint32 g, int col, Oid type);
extern const SiftZone *sift_f2_pin_zones(Relation rel, SiftF2PartPin *pin, int leaf);
struct SiftPointDir;
extern const struct SiftPointDir *sift_f2_pin_point(Relation rel, SiftF2PartPin *pin);
struct SiftDynPart;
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
typedef enum SiftVisClass
{
	SIFT_VIS_PART_CLEAN = 1,	/* every row visible, none dead: O(1) */
	SIFT_VIS_PART_SETTLED_DV,	/* every row visible, the vector's rows dead outright */
	SIFT_VIS_GRANULE_SETTLED,	/* the same, judged for one granule */
	SIFT_VIS_PER_ROW			/* the inserters and deleters are asked one row at a time */
} SiftVisClass;
extern FullTransactionId sift_vis_snap_xmin(Snapshot snap);
extern SiftVisClass sift_vis_part_class(const SiftPartDesc *d, bool has_pend_del, FullTransactionId snap_xmin);
extern SiftVisClass sift_vis_granule_class(const SiftPartDesc *d, const SiftGranuleDesc *g, FullTransactionId dv_xid_max, bool pend_hit, FullTransactionId snap_xmin);
extern bool sift_vis_part_inserts_settled(const SiftPartDesc *d, FullTransactionId snap_xmin);
extern bool sift_vis_inserted(uint32 xmin, uint32 cmin, Snapshot snap);
extern bool sift_vis_deleted(TransactionId xmax, CommandId cmax, Snapshot snap);
extern bool sift_vis_inserted_cached(SiftXidCache *c, uint32 xmin, uint32 cmin);
extern bool sift_vis_deleted_cached(SiftXidCache *c, TransactionId xmax, CommandId cmax);
extern bool sift_part_inserts_visible(Relation rel, const SiftPart *part, Snapshot snap);
extern bool sift_part_try_seal(Relation rel, uint32 part_id, SiftPartDesc *d, SiftXidHorizonCache *hc);
#define SIFT_PART_IDX_MIN_PARTS	16
typedef struct SiftPartGenIndex
{
	const SiftPartDesc *parts;
	int			nparts;
	uint32	   *slots;			/* the place in parts plus one, 0: empty; NULL for at most SIFT_PART_IDX_MIN_PARTS parts, which are walked */
	uint32		mask;
} SiftPartGenIndex;
static inline void
sift_part_gen_idx_init(SiftPartGenIndex *ix, const SiftPartDesc *parts, int nparts)
{
	*ix = (SiftPartGenIndex) {.parts = parts,.nparts = nparts};
	if (nparts <= SIFT_PART_IDX_MIN_PARTS)
		return;
	ix->mask = pg_nextpower2_32(2 * (uint32) nparts) - 1;
	ix->slots = palloc0((ix->mask + 1) * sizeof(uint32));
	for (int i = 0; i < nparts; i++)
	{
		uint32		h = (uint32) (sift_fmix64(parts[i].part_gen) & ix->mask);
		while (ix->slots[h] != 0)
			h = (h + 1) & ix->mask;
		ix->slots[h] = i + 1;
	}
}
static inline const SiftPartDesc *
sift_part_gen_idx_find(const SiftPartGenIndex *ix, uint64 part_gen)
{
	if (ix->slots == NULL)
	{
		for (int i = 0; i < ix->nparts; i++)
			if (ix->parts[i].part_gen == part_gen)
				return &ix->parts[i];
		return NULL;
	}
	for (uint32 h = (uint32) (sift_fmix64(part_gen) & ix->mask); ix->slots[h] != 0; h = (h + 1) & ix->mask)
		if (ix->parts[ix->slots[h] - 1].part_gen == part_gen)
			return &ix->parts[ix->slots[h] - 1];
	return NULL;
}
static inline void
sift_part_gen_idx_free(SiftPartGenIndex *ix)
{
	if (ix->slots != NULL)
		pfree(ix->slots);
	ix->slots = NULL;
}
typedef struct SiftWideMeta
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		nstreams;				/* nchunks = ncols + 1 */
	uint32		ngranules;
	uint32		block_size;				/* SIFT_WIDE_BLOCK_SIZE (65536) */
	uint32		granule_bytes_target;	/* index_granularity_bytes */
	uint32		n_adaptive_marks;
	uint32		crc32c;
	uint64		idx_phys_off;			/* physical offset of WideIdxHdr in part->extents[] */
	uint64		idx_phys_len;			/* physical byte length of footer index blob */
	uint64		phys_bytes;				/* total physical bytes stored in SIFT_PT_DATA pages */
	uint64		granules_sec_off;		/* virtual offset of SEC_GRANULES in logical stream */
	uint64		granules_sec_len;		/* virtual length of SEC_GRANULES */
	uint64		stream_bytes;			/* total logical stream bytes */
} SiftWideMeta;
StaticAssertDecl(sizeof(SiftWideMeta) == 80, "SiftWideMeta must be 80 bytes");
typedef struct SiftWideStreamLoc
{
	uint64		phys_off;
	uint64		phys_len;
} SiftWideStreamLoc;
StaticAssertDecl(sizeof(SiftWideStreamLoc) == 16, "SiftWideStreamLoc must be 16 bytes");
typedef struct SiftWideStreamHdr
{
	uint32		magic;
	uint16		version;
	uint16		pad;
	uint32		stream_id;
	uint32		block_size;
	uint32		nblocks;
	uint32		crc32c;
	uint64		raw_bytes;
	uint64		disk_bytes;
} SiftWideStreamHdr;
StaticAssertDecl(sizeof(SiftWideStreamHdr) == 40, "SiftWideStreamHdr must be 40 bytes");
/* 64-bit offset descriptor for one 64 KB compressed block inside its stream */
typedef struct SiftWideBlockDesc
{
	uint64		file_off;				/* offset relative to stream start */
	uint32		comp_len;
	uint32		raw_len;
	uint32		crc32c;
	uint16		alg;					/* SIFT_CC_ALG_NONE or SIFT_CC_ALG_LZ4 */
	uint16		flags;
} SiftWideBlockDesc;
StaticAssertDecl(sizeof(SiftWideBlockDesc) == 24, "SiftWideBlockDesc must be 24 bytes");
typedef struct SiftWideNonGranSeg
{
	uint64		virt_off;
	uint64		len;
	uint64		hdr_raw_off;
} SiftWideNonGranSeg;
StaticAssertDecl(sizeof(SiftWideNonGranSeg) == 24, "SiftWideNonGranSeg must be 24 bytes");
typedef struct SiftWideGranIdx
{
	uint64		virt_off;		/* offset within full logical part stream */
	uint64		hdr_raw_off;	/* offset of granule header+chunk table in hdr_stream */
	uint32		data_len;
	uint32		hdr_len;
	uint32		chunk_base;		/* first entry in chunks[] */
	uint32		nchunks_stored;	/* non-empty chunks for this granule */
} SiftWideGranIdx;
StaticAssertDecl(sizeof(SiftWideGranIdx) == 32, "SiftWideGranIdx must be 32 bytes");
typedef struct SiftWideChunkLoc
{
	uint32		virt_off;		/* offset relative to granule start */
	uint32		len;
	uint64		raw_off;		/* 64-bit uncompressed offset inside column stream */
	uint16		stream_id;
	uint16		pad;
	uint32		pad2;
} SiftWideChunkLoc;
StaticAssertDecl(sizeof(SiftWideChunkLoc) == 24, "SiftWideChunkLoc must be 24 bytes");
typedef struct SiftWideAdaptiveMark
{
	uint64		row_start;
	uint64		cum_bytes;
	uint32		first_granule;
	uint32		ngranules;
} SiftWideAdaptiveMark;
StaticAssertDecl(sizeof(SiftWideAdaptiveMark) == 24, "SiftWideAdaptiveMark must be 24 bytes");
typedef struct SiftWidePart SiftWidePart;
extern void sift_wide_read_bytes(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst);
#endif	/* SIFT_COL_F2_PART_FFI_H */

#ifndef SIFT_PART_GRANULE_STATE_H
#define SIFT_PART_GRANULE_STATE_H

#include "col/f2/part/format.h"
#include "core/f2/col_delta/col_delta.h"

#define SIFT_GRANULE_STATE_MAGIC	UINT32_C(0x47535431)	/* "GST1" */
#define SIFT_GRANULE_STATE_VERSION_LEGACY	1
#define SIFT_GRANULE_STATE_VERSION	2

#define SIFT_GSTATE_HDR_FOLDED		(UINT16_C(1) << 0)
#define SIFT_GSTATE_HDR_APPLIED		(UINT16_C(1) << 1)
#define SIFT_GSTATE_HDR_KNOWN		(SIFT_GSTATE_HDR_FOLDED | SIFT_GSTATE_HDR_APPLIED)

#define SIFT_GSTATE_HAS_DV			(UINT32_C(1) << 0)
#define SIFT_GSTATE_HAS_DELTA		(UINT32_C(1) << 1)
#define SIFT_GSTATE_DV_SETTLED		(UINT32_C(1) << 2)
#define SIFT_GSTATE_EXACT_DIGEST	(UINT32_C(1) << 3)
#define SIFT_GSTATE_KNOWN			(SIFT_GSTATE_HAS_DV | SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_DV_SETTLED | SIFT_GSTATE_EXACT_DIGEST)

#define SIFT_GSTATE_NO_DV_SLICE		PG_UINT32_MAX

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

#define SIFT_GSTATE_HASH_SEED0		UINT64CONST(0x9e3779b97f4a7c15)
#define SIFT_GSTATE_HASH_SEED1		UINT64CONST(0xbf58476d1ce4e5b9)

extern void sift_granule_state_digest_patch(uint64 *h0, uint64 *h1, const SiftColDeltaPatch *p);
extern void sift_granule_state_digest_col_patch(SiftGranuleColDigest **cols, uint32 *ncols,
												uint32 *cap, const SiftColDeltaPatch *p);
extern void sift_granule_state_digest_finish(bool any, uint64 *h0, uint64 *h1);
extern bool sift_granule_state_project_digest(const SiftGranuleStateSec *sec, const SiftGranuleState *st,
											  uint64 att_bloom, uint64 *h0_out, uint64 *h1_out);
extern void *sift_granule_state_serialize_cols(const SiftGranuleState *entries, uint32 count,
											   const SiftGranuleColDigest *cols, uint32 col_count,
											   uint16 hdr_flags, uint64 *len_out);
extern void *sift_granule_state_serialize(const SiftGranuleState *entries, uint32 count, uint16 hdr_flags, uint64 *len_out);
extern SiftGranuleStateSec *sift_granule_state_read(Relation rel, const SiftPart *part);
extern const SiftGranuleState *sift_granule_state_find(const SiftGranuleStateSec *sec, uint32 slot);
extern void sift_granule_state_ensure_compat(Relation rel);

#endif

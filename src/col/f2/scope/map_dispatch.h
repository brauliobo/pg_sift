#ifndef SIFT_F2_SCOPE_MAP_DISPATCH_H
#define SIFT_F2_SCOPE_MAP_DISPATCH_H

#include "common/hashfn.h"

#include "col/f2/scope/int.h"

/* Each bucket names measure slots, so one mask selects the requested leaves even when their dictionaries reuse codes. */
typedef struct MapDispatch
{
	SiftMeasMask bucket[2 * SIFT_SCOPE_MEAS_CAP];
} MapDispatch;

static inline uint32
map_bucket(uint32 hash)
{
	return hash % (2 * SIFT_SCOPE_MEAS_CAP);
}

static inline uint32
string_bucket(const char *key, uint32 len)
{
	return map_bucket(hash_bytes((const unsigned char *) key, len));
}

typedef struct SiftMapProjection
{
	const SiftScopeMapMeasure *m;
	int			val;
	int32		code;
	uint32		key_len;
	int64	   *out;
	uint8	   *out_null;
	const int64 *values;
	const bool *nulls;
} SiftMapProjection;

struct SiftPreaggPart;

extern int32 sift_f2s_map_part_code(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m, int key_leaf);
extern const MapDispatch *sift_f2s_map_strings(SiftF2ScopeParts *p);
extern void sift_f2s_map_local_codes(MapDispatch *local, const SiftGranuleDict *d, SiftMapProjection *proj, SiftMeasMask slots);
extern bool sift_f2s_map_accum_cells(Relation rel, const struct SiftPreaggPart *pp, int cube, uint32 dict_n, uint64 *counts, bool *inexact);

#endif

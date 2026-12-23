/*
 * col/f2/agg/scope/lookup.h - runtime hash lookup and mergeable aggregate
 * state combining for deferred unique lookup joins over stored scope summaries.
 */
#ifndef SIFT_COL_F2_AGG_SCOPE_LOOKUP_H
#define SIFT_COL_F2_AGG_SCOPE_LOOKUP_H

#include "col/f2/agg/scope/topn_ext.h"

typedef struct SiftScopeLookupKeyExec
{
	uint8		kind;
	Oid			coll;
	FmgrInfo   *eq;
	FmgrInfo   *hash;
} SiftScopeLookupKeyExec;

typedef struct SiftScopeLookupTable
{
	int			nkeys;
	int			nout;
	SiftScopeLookupKeyExec keys[SCOPE_LOOKUP_MAX_KEYS];
	uint32		mask;
	uint8	   *used;
	int64	   *ikeys;
	Datum	   *tkeys;
	Datum	   *vals;
	bool	   *nulls;
} SiftScopeLookupTable;

typedef struct SiftScopeLookupState
{
	MemoryContext cx;
	SiftScopeLookupTable *tables;
	SiftScopeDimGroupExec *groups;
	Datum	   *map_key_datums;
	Datum	  **map_null_vals;
	bool	  **map_null_nulls;
} SiftScopeLookupState;

struct LookupBucket;

typedef struct SiftScopeLookupAccum
{
	Datum		key;
	ScopeTimeGrain grain;
	int			slot_grp[SIFT_SCOPE_LAYOUT_MEAS];
	int			grp_rep[SIFT_SCOPE_LAYOUT_MEAS];
	uint32		ht_cap;
	uint32		nb;
	uint32	   *ht;
	struct LookupBucket *buckets;
	Size		entry;
	Size		budget;
	Datum	   *dvals;
	bool	   *dnulls;
	Datum	   *lvals;
	bool	   *lnulls;
	SiftMeasMask float_meas;
	bool		has_float_meas;
	bool		has_dist;
	int32		member_seq;
	uint32		map_gen;
} SiftScopeLookupAccum;

extern uint32 sift_f2_scope_lookup_tuple_hash(const SiftScopeLookupTable *tbl, const int64 *ik, const Datum *tk);
extern bool sift_f2_scope_lookup_tuple_eq(const SiftScopeLookupTable *tbl, uint32 slot, const int64 *ik, const Datum *tk);
extern bool sift_f2_scope_lookup_prepare(CustomScanState *css, const ScopeSpec *sp,
										 SiftScopeLookupState **out);
extern void sift_f2_scope_lookup_free(SiftScopeLookupState **ls);
extern bool sift_f2_scope_lookup_accum_init(SiftScopeLookupAccum *acc, const ScopeSpec *sp,
											const SiftScopeDimExt *ext, Datum key,
											ScopeTimeGrain grain, bool *inexact);
extern void sift_f2_scope_lookup_accum_add(SiftScopeLookupAccum *acc, const ScopeSpec *sp,
										   SiftF2Scope *sc, const SiftScopeDimExec *dx,
										   const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
										   int64 member_id, int32 bucket, bool is_member, bool *inexact);
extern void sift_f2_scope_lookup_accum_emit(const SiftScopeLookupAccum *acc, const ScopeSpec *sp,
											const SiftScopeDimExt *ext, SiftScopeEmitRow emit, void *arg);
extern bool sift_f2_scope_lookup_read_member(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeDimExec *dx,
											 const SiftScopeDimExt *ext, ScopeTimeGrain grain,
											 const SiftScopeMonthWindow *w, int64 key, Datum kdatum, uint32 nkeys,
											 SiftScopeEmitRow emit, void *emit_arg, uint64 *keys_read,
											 bool *inexact, const char **fallback);
extern void sift_f2_scope_lookup_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
									  const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
									  Datum key, int32 bucket, ScopeTimeGrain grain,
									  SiftScopeEmitRow emit, void *arg, bool *inexact);

#endif							/* SIFT_COL_F2_AGG_SCOPE_LOOKUP_H */

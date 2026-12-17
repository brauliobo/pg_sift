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
} SiftScopeLookupState;

extern bool sift_f2_scope_lookup_prepare(CustomScanState *css, const ScopeSpec *sp,
										 const SiftF2Scope *sc, SiftScopeDimExt *ext);
extern void sift_f2_scope_lookup_free(SiftScopeDimExt *ext);
extern void sift_f2_scope_lookup_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
									  const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
									  Datum key, int32 bucket, ScopeTimeGrain grain,
									  SiftScopeEmitRow emit, void *arg, bool *inexact);

#endif							/* SIFT_COL_F2_AGG_SCOPE_LOOKUP_H */

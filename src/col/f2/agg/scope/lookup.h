/*
 * col/f2/agg/scope/lookup.h - deferred unique lookup joins over stored scope summaries
 * (state & hash tables owned by Rust in `r3_f2su_ffi::scope_lookup`).
 */
#ifndef SIFT_COL_F2_AGG_SCOPE_LOOKUP_H
#define SIFT_COL_F2_AGG_SCOPE_LOOKUP_H

#include "col/f2/agg/scope/topn_ext.h"

typedef struct SiftScopeLookupState SiftScopeLookupState;

extern bool sift_f2_scope_lookup_prepare(CustomScanState *css, const ScopeSpec *sp,
										 SiftScopeLookupState **out);
extern void sift_f2_scope_lookup_free(SiftScopeLookupState **ls);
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

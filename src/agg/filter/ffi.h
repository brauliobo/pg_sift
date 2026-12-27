#ifndef SIFT_AGG_FILTER_FFI_H
#define SIFT_AGG_FILTER_FFI_H

#include "postgres.h"
#include "core/host.h"
#include "agg/vec.h"
#include "agg/batch.h"
#include "nodes/execnodes.h"
#include "nodes/params.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"
#include "agg/engine.h"
#include "agg/bytes.h"
#include "agg/filter/eval.h"

#define SIFT_PIVOT_MAX_FILTERS	64

/*
 * SiftFilterMasks keeps the rows of each clause AND the active rows of the batch; sift_fmasks_rows is the transposed form, bit f of rows[r] set when row r passes clause f,
 * valid until the clauses are evaluated again.
 */
typedef struct SiftFilterMasks SiftFilterMasks;

extern const uint64 *sift_fmasks_bits(const SiftFilterMasks *m, int f);

/* the same for the quals of a statement whose node binds the values of its $n as constants before it binds the clause (sift_agg_bind_params): $n stands for a constant of its type */
extern bool sift_agg_clause_make_params(MemoryContext cx, const List *quals, SiftAggSpec *spec, SiftClause *out, SiftBytes *canon);
/* the digits after the point of a numeric(p, s) of the type modifier (s of numeric(p, s), negative too) */
extern int	sift_agg_numeric_typmod_scale(int32 typmod);
extern bool sift_agg_clause_bind(MemoryContext cx, const List *quals, const SiftAggSpec *spec, SiftClause *out);

#endif

/*
 * col/f2/agg/unnest/par_int.h - private types shared between par.c and par_gen.c.
 */
#ifndef SIFT_COL_F2_AGG_UNNEST_PAR_INT_H
#define SIFT_COL_F2_AGG_UNNEST_PAR_INT_H

#include "postgres.h"

#include "agg/par/gsink.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/agg/unnest/par.h"

#define SIGN_FLIP		(UINT64CONST(1) << 63)
#define NULL_WORD		UINT64_MAX

typedef enum UnParSrcKind
{
	UPS_NONE = 0,
	UPS_ATTR,
	UPS_ELEM,
	UPS_DERIVE,
	UPS_DIM,
	UPS_DIM_KEXPR
} UnParSrcKind;

typedef struct UnParSrc
{
	UnParSrcKind kind;
	int			slot;
	int			pay;
	Oid			typid;
} UnParSrc;

typedef struct UnParAgg
{
	SiftAggKind kind;
	UnParSrc	src;
	int8		n_slot;
	int8		v_slot;
	bool		is_float;
	bool		is_wide;
} UnParAgg;

typedef struct UnParPlan
{
	bool		active;
	UnParSrc	key[SIFT_PAR_GROUP_MAX_KEYS];
	UnParAgg	agg[SIFT_PAR_WORD_AGGS];
	int			ndims;
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS];
	SiftAggJoinMode dmode[SIFT_STAR_MAX_DIMS];
	int			dnkeys[SIFT_STAR_MAX_DIMS];
	UnParSrc	dkey[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];
	uint32		dict_dim_mask;	/* bit d set: dictionary of the granule answers dimension d */
	uint32		parent_dim_mask;	/* bit d set: dimension d is keyed only by parent attributes (UPS_ATTR) */
} UnParPlan;

typedef struct UnParWorker
{
	uint32		pidx[SIFT_VEC_LEN];
	uint32		eidx[SIFT_VEC_LEN];
	uint32		match[SIFT_STAR_MAX_DIMS][SIFT_VEC_LEN];
	uint32		pmatch[SIFT_STAR_MAX_DIMS][SIFT_VEC_LEN];
	uint64		active[SIFT_VEC_WORDS];
	uint64	   *key[SIFT_PAR_GROUP_MAX_KEYS];
	SiftStrRef *str[SIFT_PAR_GROUP_MAX_KEYS];
	uint64	   *arg[SIFT_PAR_GROUP_MAX_SUM];
	int64		dkey_i[SIFT_STAR_MAX_KEYS][SIFT_VEC_LEN] pg_attribute_aligned(SIFT_VEC_ALIGN);
	uint64		dkey_valid[SIFT_STAR_MAX_KEYS][SIFT_VEC_WORDS];
	SiftStrView dkey_s[SIFT_STAR_MAX_KEYS][SIFT_VEC_LEN] pg_attribute_aligned(SIFT_VEC_ALIGN);
	SiftVec		dkey_v[SIFT_STAR_MAX_KEYS];
} UnParWorker;

extern bool sift_f2_unnest_par_build_plan(const UnRun *u, SiftParWordShape *sh, UnParPlan *plan);
extern UnParWorker *sift_f2_unnest_par_worker_new(MemoryContext cx, const SiftParWordShape *sh);
extern bool sift_f2_unnest_par_gen_fill(const SiftAggSpec *spec, const SiftParWordShape *sh, const UnParPlan *plan,
										bool left, UnParWorker *w, const UnParSlot *sl, SiftParGroupBatch *out, SiftErr *err);
extern void sift_f2_unnest_par_gen_fold(SiftAggGroup *g, const SiftAggSpec *spec, const SiftParWordShape *sh,
										const UnParPlan *plan, const SiftParGroupRow *row);

#endif							/* SIFT_COL_F2_AGG_UNNEST_PAR_INT_H */

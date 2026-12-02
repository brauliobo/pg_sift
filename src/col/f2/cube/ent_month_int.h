/*
 * col/f2/cube/ent_month_int.h - private types and streaming output helpers
 * shared by ent_month.c (accumulator/spill) and ent_month_read.c (lookup/merge).
 */
#ifndef SIFT_COL_SCOPE_ENT_MONTH_INT_H
#define SIFT_COL_SCOPE_ENT_MONTH_INT_H

#include "col/f2/cube/int.h"

typedef struct EmKey
{
	int64		entity_id;
	int32		month_id;
	uint8		is_excl;
} EmKey;

static inline int
em_key_cmp(const EmKey *x, const EmKey *y)
{
	if (x->entity_id != y->entity_id)
		return x->entity_id < y->entity_id ? -1 : 1;
	if (x->month_id != y->month_id)
		return x->month_id < y->month_id ? -1 : 1;
	return (x->is_excl > y->is_excl) - (x->is_excl < y->is_excl);
}

/* Streaming output builder for SEC_SCOPE_ENTITY_MONTH: cubes, fences, entries, footer */
typedef struct EmOut
{
	SiftScopeWrite *out;
	uint64		base;
	SiftScopeEntityMonthEntry *entries;
	uint32		n;
	uint32		cap;
	int64	   *fences;
	uint32		nfences;
	uint32		cap_fences;
	StringInfoData scratch;
} EmOut;

extern void sift_em_out_init(EmOut *eo, SiftScopeWrite *out);
extern void sift_em_out_free(EmOut *eo);
extern void sift_em_out_push(EmOut *eo, const EmKey *k, uint64 cube_off, uint32 cube_len);
extern void sift_em_out_emit_cube(EmOut *eo, const EmKey *k, const SiftScopeCubeAcc *cube);
extern void sift_em_out_finish(EmOut *eo);

#endif							/* SIFT_COL_SCOPE_ENT_MONTH_INT_H */

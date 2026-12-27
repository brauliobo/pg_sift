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
	uint64		part_id;
	int32		month_id;
	uint8		is_excl;
} EmKey;

typedef struct EmSlotHdr
{
	EmKey		k;
	uint64		row_count;
	int64		time_min, time_max;
	uint32		time_nn, time_min_cnt, time_max_cnt;
	SiftMeasMask skip_mask;
	SiftMeasMask bin_mask;
	uint32		day_mask;
	uint32		dim_slot : 30;
	uint32		has_time : 1;
	uint32		day_unknown : 1;
	uint32		pad_dm;
} EmSlotHdr;

StaticAssertDecl(sizeof(EmSlotHdr) % 8 == 0, "EmSlotHdr 8-byte aligned");

static inline void
sift_em_test_note_slot_cache_hit(void)
{
#ifdef SIFT_TESTING
	sift_f2_scope_proj_em_stats.em_slot_cache_hits++;
#endif
}

#endif							/* SIFT_COL_SCOPE_ENT_MONTH_INT_H */

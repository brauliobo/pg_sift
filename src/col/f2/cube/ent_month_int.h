/*
 * col/f2/cube/ent_month_int.h - private types and streaming output helpers
 * shared by ent_month.c (accumulator/spill) and ent_month_read.c (lookup/merge).
 */
#ifndef SIFT_COL_SCOPE_ENT_MONTH_INT_H
#define SIFT_COL_SCOPE_ENT_MONTH_INT_H

#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"
#include "core/hash.h"

typedef struct EmKey
{
	int64		entity_id;
	uint64		part_id;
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
	if (x->is_excl != y->is_excl)
		return (x->is_excl > y->is_excl) - (x->is_excl < y->is_excl);
	return x->part_id < y->part_id ? -1 : (x->part_id > y->part_id);
}

#define EM_CHECK_STRIDE	256
#define EM_FAN_IN		32
#define EM_MAX_RUNS		((EM_FAN_IN - 1) * 16)
#define EM_PARTS_MAX	8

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

typedef struct SiftEmDayMasks
{
	bool		valid;
	uint32		day_mask;
	SiftMeasMask skip_mask;
	uint32		meas_day_mask[SIFT_SCOPE_MEAS_CAP];
} SiftEmDayMasks;

#define SIFT_EM_DM_WIDE_LEN		255U
#define SIFT_EM_DM_WIRE_BYTES	(2U + 4U + 2U + 3U * SIFT_SCOPE_MEAS_WORDS * sizeof(uint64) + SIFT_SCOPE_MEAS_CAP * sizeof(uint32))

StaticAssertDecl(sizeof(EmSlotHdr) % 8 == 0, "EmSlotHdr 8-byte aligned");

typedef struct EmLeaf
{
	uint64		nnull;
	int64		min, max;
	uint32		min_cnt, max_cnt;
	union
	{
		SiftCI128_a8 sum;
		double		sum_f;
	};
} EmLeaf;

typedef struct EmSpillRun
{
	BufFile    *f;
	uint64		n;
} EmSpillRun;

/* A partition holds the buffer of its file and the frame it fills */
#define EM_PART_MEM		(2 * BLCKSZ)

typedef struct EmPartFile
{
	EmSpillRun	run;
	StringInfoData frame;
	uint32		used;			/* the hash bits the partitions above it took */
} EmPartFile;

/* The frame of a spill file being read */
typedef struct EmFrameIn
{
	char	   *buf;
	uint32		pos;
	uint32		len;
	uint32		cap;
} EmFrameIn;

struct SiftEntityMonthAcc
{
	MemoryContext mcxt;
	SiftScopeShape shape;
	bool		has_cut;		/* bin_cut holds the cuts of shape.bin_meas: else no bin is known */
	double		bin_cut[SIFT_SCOPE_MEAS_CAP][2];
	Size		budget;
	uint32		fan_in;			/* max spill runs merged at once, bounded so fan_in frames fit in half the budget */
	uint32		frame_blk;		/* the raw bytes of a spill frame: fan_in of them fit in half the budget */
	Size		slot_size;
	int8		bin_slot[SIFT_SCOPE_MEAS_CAP];
	uint8		nbins;
	uint32		max_entries;
	bool		sparse;
	volatile uint32 *abort_flag;
	uint32		shard_id;
	uint32		shard_n;
	uint32		calls;
	uint32		hll_adds;
	uint8		hll[EM_HLL_M];
	uint8		global_hll[EM_HLL_M];
	uint8      *shared_hll;
	char	   *slots;
	SiftScopeDim *slot_dims;
	uint32		ndim_all;
	Size		dim_bytes;
	uint32		n;
	uint32		cap;
	uint32	   *ht;
	uint32		ht_cap;
	EmSpillRun runs[EM_MAX_RUNS];
	uint32		nruns;
	uint64		spills;
	uint32		nparts;			/* 0, or the partitions the rows of keys a full table has no slot for go to */
	uint32		part_bits;
	uint32		part_used;		/* the hash bits the levels above the slots took */
	bool		parted;
	EmPartFile	parts[EM_PARTS_MAX];
	EmPartFile *pend;			/* the partitions still to fold, the deepest last */
	uint32		npend;
	uint32		pend_cap;
	uint64		cur_part_id;
	uint32		nparts_seen;
	bool		drop_part_id;
	EmKey		last_key;
	uint32		last_idx;
	bool		last_valid;
};

static inline void
sift_em_test_note_slot_cache_hit(void)
{
#ifdef SIFT_TESTING
	sift_f2_scope_proj_em_stats.em_slot_cache_hits++;
#endif
}

extern char *sift_em_get(SiftEntityMonthAcc *a, EmKey k, bool part_ok);
extern void sift_em_spill(SiftEntityMonthAcc *a);

/* Streaming output builder for SEC_SCOPE_ENTITY_MONTH: cubes, pooled fences/entries, footer */
typedef struct EmOut
{
	SiftScopeWrite *out;
	uint64		base;
	SiftScopePool entries_pool;
	uint32		n;
	SiftScopePool fences_pool;
	uint32		nfences;
	bool		pools_open;
	StringInfoData scratch;
	uint64	   *part_ids;
	uint32		npart_ids;
	uint32		cap_part_ids;
} EmOut;

extern uint32 sift_em_split(const SiftScopeMergeJob *job, int64 *cuts, uint32 np);
extern void sift_em_stitch(EmOut *eo, const SiftScopeSection *sec);

#endif							/* SIFT_COL_SCOPE_ENT_MONTH_INT_H */

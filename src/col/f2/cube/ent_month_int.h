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

static inline uint64 sift_em_hash64(const EmKey *k) { return sift_fmix64((uint64) k->entity_id) ^ sift_fmix64(((uint64) (uint32) k->month_id << 1) | k->is_excl) ^ sift_fmix64(k->part_id); }
static inline Size sift_em_slot_width(const SiftEntityMonthAcc *a) { return a->slot_size + (Size) a->ndim_all * sizeof(SiftScopeDim); }

static inline void
sift_em_cache_clear(SiftEntityMonthAcc *a)
{
	a->last_valid = false;
}

static inline char *
sift_em_cache_hit(const SiftEntityMonthAcc *a, const EmKey *k)
{
	if (a->last_valid && a->last_idx < a->n &&
		a->last_key.entity_id == k->entity_id &&
		a->last_key.month_id == k->month_id &&
		a->last_key.is_excl == k->is_excl &&
		a->last_key.part_id == k->part_id)
		return a->slots + (Size) a->last_idx * a->slot_size;
	return NULL;
}

static inline void
sift_em_cache_set(SiftEntityMonthAcc *a, const EmKey *k, uint32 idx)
{
	a->last_key = *k;
	a->last_idx = idx;
	a->last_valid = true;
}

static inline void
sift_em_test_note_slot_cache_hit(void)
{
#ifdef SIFT_TESTING
	sift_f2_scope_proj_em_stats.em_slot_cache_hits++;
#endif
}

static inline Size
sift_em_mem_used(const SiftEntityMonthAcc *a)
{
	return (Size) a->cap * sift_em_slot_width(a) +
		(Size) a->ht_cap * sizeof(uint32) + a->dim_bytes + (Size) a->nparts * EM_PART_MEM;
}

extern char *sift_em_get(SiftEntityMonthAcc *a, EmKey k, bool part_ok);
extern void sift_em_rehash(SiftEntityMonthAcc *a, uint32 cap);
extern void sift_em_merge_slot(SiftEntityMonthAcc *a, char *dst_slot, char *src_slot);
extern double sift_em_hll_estimate(const uint8 hll[EM_HLL_M]);
extern bool sift_em_part_local_sparse(const SiftEntityMonthAcc *a);
extern bool sift_em_collapse_parts(SiftEntityMonthAcc *a);
extern void sift_em_add_row_key(SiftEntityMonthAcc *a, const EmKey *k, const SiftScopeRows *r, uint32 row, const SiftScopeDictMap *map);
extern void sift_em_slot_add_row(SiftEntityMonthAcc *a, char *slot, const SiftScopeRows *r, uint32 row, const SiftScopeDictMap *map);
extern void sift_em_spill(SiftEntityMonthAcc *a);
extern bool sift_em_aborted(SiftEntityMonthAcc *a);
extern bool sift_em_part_open(SiftEntityMonthAcc *a);
extern void sift_em_close_parts(SiftEntityMonthAcc *a, void (*close_file) (BufFile *volatile *));
extern void sift_em_drain_parts(SiftEntityMonthAcc *a);
extern void sift_em_flush_frame(BufFile *f, StringInfo frame);
extern void sift_em_frame_next(BufFile *f, EmFrameIn *in);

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
extern void sift_em_merge_range(const SiftScopeSection *secs, uint32 nsecs, const int64 *lo, const int64 *hi, SiftScopeWrite *out);
extern void sift_em_merge_range_budget(const SiftScopeSection *secs, uint32 nsecs, const int64 *lo, const int64 *hi,
									   SiftScopeWrite *out, uint64 pool_limit, SiftScopePoolBudget *budget);
extern void sift_em_stitch(EmOut *eo, const SiftScopeSection *sec);

extern void sift_em_out_init(EmOut *eo, SiftScopeWrite *out);
extern void sift_em_out_init_budget(EmOut *eo, SiftScopeWrite *out, uint64 pool_limit, SiftScopePoolBudget *budget);
extern void sift_em_out_free(EmOut *eo);
extern void sift_em_out_push(EmOut *eo, const EmKey *k, uint64 cube_off, uint32 cube_len, uint8 day_mask_len);
extern void sift_em_out_emit_cube(EmOut *eo, const EmKey *k, const SiftScopeCubeAcc *cube, const SiftEmDayMasks *dm);
extern void sift_em_out_finish(EmOut *eo);
extern bool sift_em_open_sec_hdr(const SiftScopeSection *sec, SiftScopeEntityMonthHeader *hdr);
extern uint32 sift_em_find_entity(const SiftScopeSection *sec, const SiftScopeEntityMonthHeader *hdr, int64 entity_id);
extern uint8 sift_em_dm_encode(const SiftEmDayMasks *dm, uint32 nmeas, StringInfo out);
extern bool sift_em_dm_decode(const char *bytes, uint32 len, bool wide, SiftEmDayMasks *out);
extern bool sift_em_dm_wire_len(const SiftScopeSection *sec, uint64 off, uint8 entry_dmlen, uint32 *len_out);
extern void sift_em_dm_merge(SiftEmDayMasks *dst, const SiftEmDayMasks *src);
extern void sift_em_dm_add_row(EmSlotHdr *h, uint32 *dm, const SiftScopeShape *sh, const bool *valid, int64 ts);
extern void sift_em_dm_add_cube(EmSlotHdr *h, uint32 *dm, const SiftScopeShape *sh, const SiftScopeCubeAcc *src);
extern void sift_em_dm_merge_slot(EmSlotHdr *dh, uint32 *ddm, const EmSlotHdr *sh, const uint32 *sdm, uint32 nmeas);
extern void sift_em_dm_from_slot(const EmSlotHdr *h, const uint32 *dm, uint32 nmeas, SiftEmDayMasks *out);

static inline uint32 sift_em_u32_cnt(uint64 v) { return v <= UINT32_MAX ? (uint32) v : 0; }
static inline void
sift_em_time_add(EmSlotHdr *h, int64 lo, int64 hi, uint64 nn, uint64 lo_c, uint64 hi_c)
{
	bool		ht = h->has_time != 0;
	uint64		tnn = h->time_nn, tlo = h->time_min_cnt, thi = h->time_max_cnt;

	sift_time_merge(&ht, &h->time_min, &h->time_max, &tnn, &tlo, &thi, true, lo, hi, nn, lo_c, hi_c);
	h->has_time = ht ? 1 : 0;
	h->time_nn = sift_em_u32_cnt(tnn);
	h->time_min_cnt = sift_em_u32_cnt(tlo);
	h->time_max_cnt = sift_em_u32_cnt(thi);
}
static inline void
sift_em_leaf_add_one(const SiftScopeShape *sh, uint32 m, bool first, int64 v, EmLeaf *el)
{
	uint64		mc = el->min_cnt, xc = el->max_cnt;

	sift_ext_add_one(sh, m, first, v, &el->min, &el->max, &mc, &xc);
	el->min_cnt = sift_em_u32_cnt(mc);
	el->max_cnt = sift_em_u32_cnt(xc);
}
static inline void
sift_em_leaf_merge(const SiftScopeShape *sh, uint32 m, bool dst_has, bool src_has, EmLeaf *el, const SiftScopeLeafAgg *o)
{
	uint64		mc = el->min_cnt, xc = el->max_cnt;

	sift_ext_merge(sh, m, dst_has, src_has, &el->min, &el->max, &mc, &xc, o->min, o->max, o->min_cnt, o->max_cnt);
	el->min_cnt = sift_em_u32_cnt(mc);
	el->max_cnt = sift_em_u32_cnt(xc);
}

static inline void
sift_em_rec_put(StringInfo out, uint64 member_delta, int32 month, uint64 part_id, uint8 is_excl, uint32 clen, uint16 dm_bytes, bool dm_wide)
{
	wire_put_var(out, member_delta);
	wire_put_var(out, wire_zig((int64) month));
	wire_put_var(out, ((uint64) clen << 4) | (dm_wide ? 8U : 0U) | (dm_bytes != 0 ? 4U : 0U) | (part_id != 0 ? 2U : 0U) | (is_excl & 1U));
	if (part_id != 0)
		wire_put_var(out, part_id);
	if (dm_bytes != 0)
		wire_put_var(out, dm_bytes);
}

static inline uint32
sift_em_rec_get(EmFrameIn *in, EmKey *k, uint16 *dm_bytes_out, bool *dm_wide_out)
{
	WireCur		c;
	uint64		delta,
				meta;

	wire_cur(&c, in->buf + in->pos, in->len - in->pos);
	delta = wire_get_var(&c);
	k->entity_id = (int64) ((uint64) k->entity_id + delta);
	k->month_id = (int32) wire_unzig(wire_get_var(&c));
	meta = wire_get_var(&c);
	k->is_excl = (uint8) (meta & 1U);
	k->part_id = (meta & 2U) != 0 ? wire_get_var(&c) : 0;
	*dm_bytes_out = (meta & 4U) != 0 ? (uint16) wire_get_var(&c) : 0;
	*dm_wide_out = (meta & 8U) != 0;
	SIFT_INVARIANT(!c.bad, "entity_month: truncated spill record");
	in->pos = (uint32) (c.p - in->buf);
	return (uint32) (meta >> 4);
}

extern void sift_em_read_cube_presence(const SiftScopeMeta *m, const SiftScopeEntityMonthHeader *hdr,
									   const SiftScopeEntityMonthEntry *e, SiftMeasMask meas_mask,
									   bool require_rows, bool *any_io, SiftMeasMask *present_io, SiftMeasMask *skip_io);
extern bool sift_em_presence_done(SiftMeasMask present, SiftMeasMask meas_mask, const SiftMeasMask *grp_masks, int ngrps);

#endif							/* SIFT_COL_SCOPE_ENT_MONTH_INT_H */

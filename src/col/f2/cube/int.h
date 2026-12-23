/*
 * col/f2/cube/int.h - what the files of col/f2/cube/ share: the ring and month-map accumulators of a build, and the final writer of the object.
 * Private to col/f2/cube/. Portable.
 */
#ifndef SIFT_COL_SCOPE_INT_H
#define SIFT_COL_SCOPE_INT_H
#include "col/f2/scope/spill.h"
#include <math.h>
#include "storage/buffile.h"
#include "core/cmp.h"
#include "col/f2/cube/meta.h"
#include "col/f2/cube/extrema.h"
#include "col/f2/cube/leaf_f8.h"
extern bool sift_scube_read_needs(const SiftScopeSection *s, uint64 off, uint32 len, bool distinct, bool dim_bins, SiftScopeCubeAcc *out);
static inline int64
sift_scube_dim_key(const SiftScopeDictMap *map, uint32 d, int64 v)
{
	if (map == NULL || map->map[d] == NULL || v < 0)
		return v;
	SIFT_INVARIANT(v >= 0 && (uint64) v < map->nmap[d], "scope cube: dictionary code %lld outside its part dictionary", (long long) v);
	return map->map[d][v];
}
static inline int
sift_scube_bin_idx(const SiftScopeShape *sh, const double (*bin_cut)[2], uint32 m, int64 v)
{
	const double *cut = bin_cut[m];
	if (sift_mm_test(sh->float_meas, m))
	{
		double		d;
		memcpy(&d, &v, sizeof(d));
		return isnan(d) || d > cut[1] ? 4 : d == cut[1] ? 3 : d > cut[0] ? 2 : d == cut[0] ? 1 : 0;
	}
	else
	{
		const int64 c0 = (int64) cut[0],
					c1 = (int64) cut[1];
		return v > c1 ? 4 : v == c1 ? 3 : v > c0 ? 2 : v == c0 ? 1 : 0;
	}
}
static inline void
sift_scube_shape_bin_add(const SiftScopeShape *sh, const double (*bin_cut)[2], SiftScopeLeafAgg *l, uint32 m, int64 v)
{
	if (!sift_mm_test(sh->bin_meas, m))
		return;
	if (bin_cut == NULL)
	{
		l->zflags &= ~SIFT_SLA_BINS;
		return;
	}
	l->zflags |= SIFT_SLA_BINS;
	l->bin_n[sift_scube_bin_idx(sh, bin_cut, m, v)]++;
}
static inline void
sift_scube_leaf_bin_merge(SiftScopeLeafAgg *l, const SiftScopeLeafAgg *o)
{
	if (!(l->zflags & SIFT_SLA_BINS) || !(o->zflags & SIFT_SLA_BINS))
	{
		l->zflags &= ~SIFT_SLA_BINS;
		return;
	}
	for (int b = 0; b < 5; b++)
		l->bin_n[b] += o->bin_n[b];
}
extern void sift_scube_init_group(SiftScopeCubeAcc *a, SiftScopeShape shape);
extern void sift_scube_fold_leaves(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src);
static inline uint16
sift_scube_leaf_flags(const SiftScopeShape *s, uint32 m)
{
	return (sift_mm_test(s->float_meas, m) ? SIFT_SLA_FLOAT : 0) | (sift_mm_test(s->bin_meas, m) ? SIFT_SLA_BINS : 0);
}

static inline uint32
sift_scube_leaf_slot(const SiftScopeCubeAcc *a, uint32 m)
{
	return m - sift_mm_popcount_below(a->null_leaves, m);
}

static inline const SiftScopeLeafAgg *
sift_scube_leaf_at(const SiftScopeCubeAcc *a, uint32 m, SiftScopeLeafAgg *empty)
{
	if (!sift_mm_any(a->null_leaves))
		return &a->leaf[m];
	if (!sift_mm_test(a->null_leaves, m))
		return &a->leaf[sift_scube_leaf_slot(a, m)];
	*empty = (SiftScopeLeafAgg) {.zflags = sift_scube_leaf_flags(&a->shape, m), .nnull = a->row_count};
	return empty;
}

static inline void
sift_scube_leaf_add_val(const SiftScopeShape *sh, const double (*bin_cut)[2], SiftScopeLeafAgg *l, uint32 m, bool first, int64 v)
{
	if (sift_mm_test(sh->float_meas, m))
	{
		double		d;

		memcpy(&d, &v, sizeof(d));
		sift_scube_leaf_add_f(l, d);
	}
	else
	{
		SiftCI128	sq = (SiftCI128) v * v;

		l->sum += v;
		if (__builtin_add_overflow(l->sumsq, sq, &l->sumsq))
			l->zflags |= SIFT_SLA_SUMSQ_OVF;
	}
	sift_ext_add_one2(sh, m, first, v, &l->min, &l->max, &l->min_cnt, &l->max_cnt,
					  &l->min2_pack, &l->max2_pack);
	sift_scube_shape_bin_add(sh, bin_cut, l, m, v);
}

static inline void
sift_scube_leaf_merge(const SiftScopeShape *s, uint32 m, SiftScopeLeafAgg *l, uint64 dst_rows, const SiftScopeLeafAgg *o, uint64 src_rows)
{
	const bool	dst_has = dst_rows > l->nnull,
				src_has = src_rows > o->nnull;
	if (o->zflags & SIFT_SLA_SKIP)
	{
		l->zflags |= SIFT_SLA_SKIP;
		if (sift_mm_test(s->float_meas, m))
			l->sum_f += o->sum_f;
		return;
	}
	sift_ext_merge2(s, m, dst_has, src_has, &l->min, &l->max, &l->min_cnt, &l->max_cnt,
					&l->min2_pack, &l->max2_pack,
					o->min, o->max, o->min_cnt, o->max_cnt,
					o->min2_pack, o->max2_pack);
	l->nnull += o->nnull;
	l->sum += o->sum;
	sift_scube_leaf_add_f(l, o->sum_f);
	l->zflags |= o->zflags & SIFT_SLA_SUMSQ_OVF;
	if (__builtin_add_overflow(l->sumsq, o->sumsq, &l->sumsq))
		l->zflags |= SIFT_SLA_SUMSQ_OVF;
	sift_scube_leaf_bin_merge(l, o);
}

/* Merges the per-measure leaves of src (over src_rows rows) into those of dst (over dst_rows rows), both of shape s */
static inline void
sift_scube_leaves_merge(const SiftScopeShape *s, SiftScopeLeafAgg *dst, uint64 dst_rows, const SiftScopeLeafAgg *src, uint64 src_rows)
{
	for (uint32 m = 0; m < s->nmeas; m++)
		sift_scube_leaf_merge(s, m, &dst[m], dst_rows, &src[m], src_rows);
}

static inline void
sift_scube_leaf_bin_sub(SiftScopeLeafAgg *l, const SiftScopeLeafAgg *o)
{
	if (!(l->zflags & SIFT_SLA_BINS) || !(o->zflags & SIFT_SLA_BINS))
	{
		l->zflags &= ~SIFT_SLA_BINS;
		return;
	}
	for (int b = 0; b < 5; b++)
		l->bin_n[b] -= o->bin_n[b];
}

static inline char *
sift_dim_rec(const SiftScopeShape *s, const SiftScopeDim *d, uint32 i)
{
	return d->groups + (Size) i * sift_rec_size(s, d->nk);
}

static inline int64 *
sift_rec_key(char *rec)
{
	return (int64 *) rec;
}

static inline uint64 *
sift_rec_cnt(char *rec, uint32 nk)
{
	return (uint64 *) (rec + (Size) nk * sizeof(int64));
}

static inline SiftScopeGroupM *
sift_rec_m(char *rec, uint32 nk)
{
	return (SiftScopeGroupM *) (rec + (Size) (nk + 1) * sizeof(int64));
}

static inline SiftScopeGroupExt *
sift_rec_ext(const SiftScopeShape *s, char *rec, uint32 nk)
{
	return (SiftScopeGroupExt *) (rec + (Size) (nk + 1) * sizeof(int64) + (Size) s->nmeas * sizeof(SiftScopeGroupM));
}

/* The cube's groups need the same shape as the cube it is merged or compared with */
extern bool sift_scope_shape_equal(const SiftScopeShape *a, const SiftScopeShape *b);
extern bool sift_scope_shape_compatible(const SiftScopeShape *a, const SiftScopeShape *b);
extern void sift_dset_filter_cube_row(SiftScopeCubeAcc *a, const SiftScopeRows *r, uint32 row);
/* The dim or rollup a group record belongs to: where its bytes begin, how many it holds at most */
extern uint32 sift_dim_limit(const SiftScopeDim *d);
extern void sift_dim_size(SiftScopeCubeAcc *a, SiftScopeDim *d, uint32 ngroups);

/* dim.c: the group tables of a cube; every reader in key order calls sift_sdim_sort first */
typedef void (*SiftGroupFn) (const SiftScopeCubeAcc *a, char *drec, const char *srec, uint32 nk);
typedef struct SiftScopeSubLoss
{
	SiftMeasMask leaves;
	SiftMeasMask groups;
	uint32		dsets;
	SiftMeasMask float_leaves;
	SiftMeasMask float_groups;
	bool		time_lost;
} SiftScopeSubLoss;

static inline bool
sift_sub_loss_any_leaf(const SiftScopeSubLoss *l)
{
	return sift_mm_any(sift_mm_or(l->leaves, l->float_leaves));
}

static inline bool
sift_sub_loss_any_group(const SiftScopeSubLoss *l)
{
	return sift_mm_any(sift_mm_or(l->groups, l->float_groups)) || l->dsets != 0;
}

static inline bool
sift_sub_loss_any(const SiftScopeSubLoss *l)
{
	return sift_sub_loss_any_leaf(l) || sift_sub_loss_any_group(l);
}

extern uint32 sift_scube_sub_tracked(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, SiftScopeNeedMask need, SiftScopeSubLoss *loss);
extern int sift_scube_measure_cmp(const SiftScopeCubeAcc *a, uint32 m, int64 x, int64 y);
typedef void (*SiftGroupSubFn) (const SiftScopeCubeAcc *a, char *drec, const char *srec, uint32 nk, SiftMeasMask *ext_loss, SiftMeasMask *flt_loss);
extern void sift_scube_shape_dim_note(const SiftScopeShape *s, char *rec, uint32 nk, const SiftScopeRows *r, uint32 row, const bool *valid, const double (*bin_cut)[2]);
extern void sift_scube_dim_add_row(const SiftScopeShape *s, SiftScopeDim *dims, const SiftScopeRows *r, uint32 row,
									const bool *valid, const SiftScopeDictMap *map, const double (*bin_cut)[2], Size *bytes_io);
extern void sift_scube_dim_merge_dims(const SiftScopeShape *s, SiftScopeDim *dst_dims, const SiftScopeCubeAcc *src,
									  const SiftScopeDictMap *map, Size *bytes_io);
extern void sift_scube_drop_dim_bins(SiftScopeCubeAcc *a);
extern void sift_scube_widen(SiftScopeCubeAcc *a, const SiftScopeShape *to);
extern void sift_scube_dim_init_arr(const SiftScopeShape *s, SiftScopeDim *dims);
extern uint32 sift_sdim_search(const SiftScopeShape *s, const SiftScopeDim *d, const int64 *key, bool *found);
extern char *sift_sdim_group_for(const SiftScopeShape *s, SiftScopeDim *d, const int64 *key);
extern void sift_sdim_sort(const SiftScopeShape *s, SiftScopeDim *d);
extern void sift_sdim_release(SiftScopeDim *d);
extern void sift_sdim_overflow(SiftScopeDim *d);
extern void sift_scube_group_merge(const SiftScopeCubeAcc *a, char *drec, const char *srec, uint32 nk);
extern void sift_sdim_merge(const SiftScopeCubeAcc *a, SiftScopeDim *dd, SiftScopeDim *sd, SiftGroupFn fn);
extern void sift_sdim_sub(const SiftScopeCubeAcc *a, SiftScopeDim *dd, SiftScopeDim *sd, SiftGroupSubFn fn, SiftMeasMask *ext_loss, SiftMeasMask *flt_loss);
/* An index of the entries of an array that start with an int32 id: slot + 1 in an open-addressed table of power-of-two cap */
extern void sift_idix_rebuild(uint32 **ht, uint32 *cap, const void *base, Size stride, uint32 n);
extern void sift_idix_note(uint32 *ht, uint32 cap, const void *base, Size stride, uint32 slot);
extern int32 sift_idix_find(const uint32 *ht, uint32 cap, const void *base, Size stride, int32 id);
/* The slot of id among n such entries in ascending order (found), else the slot it goes in */
extern uint32 sift_idix_search(const void *base, Size stride, uint32 n, int32 id, bool *found);

/* The order of the object a builder's parts end up in, where its rings break ties of time: by the rank of the part of a granule, then by granule */
typedef struct SiftTopKOrder
{
	uint32	   *base;			/* the first granule of each part, ascending */
	uint32	   *rank;			/* of each part */
	uint32		nparts;
	uint32		cap;
} SiftTopKOrder;

/* Appends the part whose first granule is base (above those before it), allocating in cx */
extern void sift_topk_order_add(SiftTopKOrder *o, MemoryContext cx, uint32 base, uint32 rank);

/* the ring of a key under construction: a min-heap of the newest depth rows (0: SIFT_SCOPE_TOPK_CAP), its array grown 4, 16, depth as the key gets rows */
typedef struct SiftTopKHeap
{
	uint32		n;
	uint32		cap;
	uint32		depth;
	bool		dropped;		/* a row went by that the heap did not keep */
	bool		invalid;		/* ring was bypassed (e.g. sibling preagg part rollup): empty and partial */
	uint64		excl_bits;
	SiftScopeNewest *e;
	const SiftTopKOrder *order; /* NULL: ties of time by granule */
} SiftTopKHeap;

typedef struct SiftMonthMapEntry
{
	int32		month_id;
	uint32		n;
	uint32		cap;
	uint32	   *ord;
} SiftMonthMapEntry;

typedef struct SiftMonthMapAcc
{
	uint32		n;
	uint32		cap;
	uint32		last;			/* the entry the last add hit */
	bool		unsorted;		/* e is append-only and indexed by ht until sift_mmap_write */
	uint32	   *ht;
	uint32		ht_cap;
	SiftMonthMapEntry *e;		/* ascending month_id unless unsorted */
} SiftMonthMapAcc;

/* newest-first order: by time, then granule, then row */
extern int sift_newest_cmp(const SiftScopeNewest *a, const SiftScopeNewest *b);

/* Whether a row of time is kept; a row that is not marks the heap as having dropped one */
extern bool sift_topk_wants(SiftTopKHeap *h, int64 time);
extern void sift_topk_invalidate(SiftTopKHeap *h);
extern void sift_topk_offer(SiftTopKHeap *h, int64 time, uint32 gidx, uint32 row_ord);
extern void sift_topk_offer_excl(SiftTopKHeap *h, int64 time, uint32 gidx, uint32 row_ord, bool excl);
extern uint64 sift_topk_excl_mask(const SiftTopKHeap *h);
extern void sift_topk_release(SiftTopKHeap *h);
/* A ring that kept fewer than SIFT_SCOPE_TOPK_CAP rows and dropped one: the read must say it is partial, for a reader takes a full ring only at the cap */
extern bool sift_topk_truncated(const SiftTopKHeap *h);
extern void sift_topk_read(const char *slot, uint32 n, bool wide, SiftScopeNewest *out);
/* The set entries of the ring, compact or wide, newest first, and no more bytes; returns the entries */
extern uint32 sift_topk_write(const SiftTopKHeap *h, bool wide, StringInfo out);
/* The rings of b break ties of time in order, which its caller owns and extends as it adds parts */
extern void sift_scope_build_ring_order(SiftScopeBuild *b, const SiftTopKOrder *order);

/* The rings of an object: the count its header says (1 for a header without a description) */
extern uint32 sift_hdr_rings(const SiftScopeMetaHeader *hdr);

static inline SiftScopeL2ExtraTopK
sift_root_extra(const SiftScopeL2Root *r)
{
	SiftScopeL2ExtraTopK x;
	memcpy(&x, &r->reserved1[0], sizeof(x));
	return x;
}

/* The rings of one key as one block, ring 0 first and each ring its set entries; sets topk_count, the extra counts and the flags of root. partial: bit r for ring r */
extern void sift_rings_write(const SiftTopKHeap *rings, uint32 nrings, uint32 partial, bool wide, StringInfo out, SiftScopeL2Root *root);
extern void sift_rings_excl_masks(const SiftTopKHeap *rings, uint32 nrings, uint64 *masks);
/* The entries set in ring of a root */
extern uint32 sift_ring_count(const SiftScopeL2Root *r, uint32 ring);
/* Where ring starts in the block of its key, and how long the block of nrings rings is: the sums of the counts of the rings before it */
extern uint32 sift_ring_start(const SiftScopeL2Root *r, uint32 ring, bool wide);
extern uint32 sift_rings_bytes(const SiftScopeL2Root *r, uint32 nrings, bool wide);

extern void sift_mmap_add(SiftMonthMapAcc *a, int32 month_id, uint32 ordinal);
extern void sift_mmap_free(SiftMonthMapAcc *a);
/* remap: the final ordinal of each arrival ordinal (NULL: the same) */
typedef struct SiftArrivalRange
{
	uint32		first;
	uint32		final;
} SiftArrivalRange;

extern void sift_mmap_write(SiftMonthMapAcc *a, uint32 ngranules, const SiftScopeSection *remap, StringInfo out);

/* A key stores its month map for several granules, or for one whose months its level-2 cells miss (rows an excl leaf takes out) */
static inline bool
sift_mmap_stored(const SiftMonthMapAcc *a, uint32 ngranules, uint32 nl2_months)
{
	return a->n > 0 && (ngranules > 1 || a->n > nl2_months);
}

/* the bytes of one key, as the final writer takes them: the root, its level-1 nodes with their pool blocks, the rings, the month map, the level-2 block */
typedef struct SiftKeyNodeRec
{
	SiftScopeL1Node node;
	const char *block;			/* ref_off .. the end of the month directory, one run of the source pool */
	uint32		block_len;
	uint64		block_off;		/* offset in the source pool or section */
	const SiftScopeMeta *from;
	uint32		from_ord;	/* the object the block is in, when it came from one (a refresh): its refs are read there */
	const SiftScopeSection *sec;	/* non-NULL when block bytes are read from a spilled pool section */
} SiftKeyNodeRec;

typedef struct SiftKeyExcl
{
	SiftScopeCubeAcc all;
	SiftScopeYearTable years;
	SiftScopeMonthTable months;
	SiftScopeDayTable days;
	uint64		ring_excl_mask[SIFT_SCOPE_TOPK_RINGS_CAP];
} SiftKeyExcl;

static inline void
sift_key_excl_free(SiftKeyExcl **e)
{
	if (*e == NULL)
		return;
	sift_scube_free(&(*e)->all);
	sift_syear_free(&(*e)->years);
	sift_smonth_free(&(*e)->months);
	sift_sday_free(&(*e)->days);
	pfree(*e);
	*e = NULL;
}

typedef struct SiftKeyRec
{
	SiftScopeL2Root root;
	SiftKeyNodeRec *nodes;
	uint32		nnodes;
	const char *topk;
	bool		topk_wide;		/* the entries at topk are of the wide ring */
	const char *monthmap;
	const SiftScopeMeta *from;
	uint32		from_ord;
	SiftScopeSection l2section;
	const char *l2block;		/* the level-2 cubes of the key, one run of the source pool (SIFT_L2_SINGLE_L1: none) */
	uint32		l2block_len;
	uint32		l2block_off;
	SiftScopeYearTable *l2_years;
	SiftScopeDayTable *l2_days;
	SiftKeyExcl *excl;			/* lazily heap-allocated only when excluded rows exist */
} SiftKeyRec;

#define SIFT_SCOPE_POOL_INLINE	(16 * 1024 * 1024)
typedef struct SiftScopePoolRef
{
	uint64		off;
	uint64		len;
	uint64		owned_off;
	SiftScopeSection source;
} SiftScopePoolRef;

typedef struct SiftScopePool
{
	MemoryContext mcxt;
	StringInfoData bytes;
	uint64		len;
	uint64		limit;
	uint64		owned_len;
	SiftScopePoolBudget *shared;
	uint64		shared_held;
	const void *borrow_source;
	SiftScopePoolRef *refs;
	uint32		nrefs;
	uint32		cap_refs;
	SiftScopeSpill spill;
} SiftScopePool;

typedef struct SiftScopeSort
{
	SiftScopePool pool[2];
	MemoryContext cx;
	SiftScopePoolBudget *budget;
	int			(*cmp) (const void *, const void *);
	char	   *items;
	uint32		size;
	uint32		cap;
	uint32		max_cap;
	uint32		n;
	uint32		runs;
	uint32		active;
	bool		unique;
} SiftScopeSort;

extern void sift_scsort_init(SiftScopeSort *s, MemoryContext cx, SiftScopePoolBudget *budget, uint32 size,
							 int (*cmp) (const void *, const void *), bool unique);
extern void sift_scsort_put(SiftScopeSort *s, const void *record);
extern SiftScopeSection sift_scsort_finish(SiftScopeSort *s);
extern void sift_scsort_close(SiftScopeSort *s);

/* A pool is read at random, a record at a time: each read decompresses a block */
#define SIFT_SCOPE_POOL_BLK	(8 * 1024)

extern void sift_scpool_init_entries(SiftScopePool *p, MemoryContext parent);
/* The blocks of blk bytes a spill of a pool of limit bytes reads back at once beside its write buffer and its file's buffer */
extern uint32 sift_scpool_read_slots(uint64 limit, uint32 blk);
extern void sift_scpool_init(SiftScopePool *p, MemoryContext mcxt, uint64 limit);
/* A pool whose spill has blocks of blk bytes, nslots of them kept decompressed (sift_scope_spill_init_blk; sift_scpool_init takes the defaults) */
extern void sift_scpool_init_blk(SiftScopePool *p, MemoryContext mcxt, uint64 limit, uint32 blk, uint32 nslots);
extern void sift_scpool_attach_budget(SiftScopePool *p, SiftScopePoolBudget *budget);
extern void sift_scpool_append(SiftScopePool *p, const void *data, uint64 len);
extern bool sift_scpool_copy_blocks(SiftScopePool *p, SiftScopeSpill *src, uint64 off, uint64 len);
extern void sift_scpool_write_cb(void *arg, const void *bytes, uint64 len);
extern bool sift_scpool_borrow(void *arg, const SiftScopeSection *s, uint64 off, uint64 len);
extern bool sift_scpool_find_source(const SiftScopeSection *s, uint64 off, uint64 len, const void *source, uint64 *source_off);
extern bool sift_scpool_same_source(const SiftScopeSection *s, uint64 off, uint64 len, const void *source, uint64 source_off);
extern void sift_scpool_append_section(SiftScopePool *p, const SiftScopeSection *s, uint64 off, uint64 len);
extern void sift_scpool_read(void *arg, uint64 off, uint64 len, void *dst);
extern SiftScopeSection sift_scpool_section(const SiftScopePool *p);
/* A spilled pool that takes no more bytes writes its last block and keeps no write buffer: it is only read from now on */
extern void sift_scpool_seal(SiftScopePool *p);
extern void sift_scpool_close(SiftScopePool *p);
/* sift_scpool_close in a PG_CATCH after sift_error_take (core/tempfile.h) */
extern void sift_scpool_close_unwind(SiftScopePool *p);
typedef struct SiftScopePartSource
{
	uint32		nparts;
	uint32		granules;
	uint64		max_gen;
	uint64		active_gen;
	uint64		active_part_id;
	bool		multi_part_ids;
	void	   *arg;
	void		(*write) (void *arg, SiftScopeWrite *out);
	void		(*write_owners) (void *arg, SiftScopeWrite *out);
} SiftScopePartSource;

/* The two sections hold the same bytes */
extern bool sift_scope_sections_equal(const SiftScopeSection *a, const SiftScopeSection *b);

typedef struct SiftScopeDict SiftScopeDict;

typedef struct SiftEntRoutePartRec
{
	int64		entity_id;
	int64		home;
	uint64		part_gen;
} SiftEntRoutePartRec;

static inline Size
sift_scope_l0_entry_bytes(bool untimed)
{
	return untimed ? offsetof(SiftScopeL0SliceEntry, time_min) : sizeof(SiftScopeL0SliceEntry);
}

typedef struct SiftEmit
{
	SiftScopeMetaHeader hdr;
	const SiftScopeMapMeasures *map_meas;
	const SiftScopeBaseBins *base_bins;
	const SiftScopeListMeasures *list_meas;
	const struct SiftScopeAbsorbed *absorbed;
	const SiftScopeDimDesc *dim_desc;
	uint16		ndims_meta;
	const SiftScopeRollupDef *rollup_def;
	uint8		nrollups_meta;
	const SiftScopePartMapEntry *parts;
	SiftScopeSection l0;		/* the level-0 blob pool and the entries, as the builder or the old object hold them */
	const SiftScopeL0SliceEntry *l0_entries;
	SiftScopeSection l0_entries_sec;
	bool		l0_entries_untimed;
	bool		legacy_f2;
	bool		opt_stream_v2;
	bool		no_opt_streams;
	uint32		l0_nentries;
	SiftScopeSection dict;
	const SiftScopeDict *dict_src;
	const char *route;			/* SEC_SCOPE_ENT_ROUTE body: none when route_len is 0 */
	uint64		route_len;
	SiftScopeSection route_parts;
	bool		route_merge;
	SiftScopeSection route_a;
	SiftScopeSection route_b;
	const SiftScopeSection *route_union;	/* the routes of objects of disjoint granules, written as one */
	uint32		route_nunion;
	uint64		route_max_gen;
	const uint64 *retired_gens;
	uint32		nretired_gens;
	const SiftScopePairMap *pairs;
	SiftScopeSection pair_ckpt_v2;
	SiftScopeSection member_postings;
	SiftScopeSection entity_month;
	const uint64 *part_owners;
	const uint32 *part_phys_first;
	SiftScopeSection part_contrib;
	SiftScopeSection list_cube;
	const SiftScopePartSource *source;
} SiftEmit;

extern void sift_emit_parts(SiftEmit *em, const SiftScopePartSource *source, const SiftScopePartMapEntry *parts, uint32 n);

static inline uint32
sift_scope_merge_granules(const SiftScopeMergeJob *job)
{
	if (job->spec->source != NULL)
		return job->spec->source->granules;
	if (job->nparts == 0)
		return 0;
	const SiftScopePartMapEntry *last = &job->parts[job->nparts - 1];
	return last->base_granule_idx + last->ngranules;
}

/* What a build of a clustered scope keeps of the entity runs: those of the granule in hand, and (clustered by primary key) the homes of every entity so far */
typedef struct SiftHomeSet
{
	SiftEntHome *runs;
	uint32		nruns;
	SiftScopeSort parts;
} SiftHomeSet;

extern void sift_homes_init(SiftHomeSet *s, MemoryContext mcxt, SiftScopePoolBudget *budget);
/* Reads the runs of granule gidx (a granule of one entity and one key is its own run, read from its zones; else the source is called in the context caller) */
extern void sift_homes_runs(SiftHomeSet *s, const SiftScopeGranSource *src, uint32 gidx, const SiftScopeGranHead *h, MemoryContext caller);
/* Notes the homes of the runs in hand for the route */
/*
 * How the entities of the runs in hand fit the key ord of the pair map, the one their rows are stored under (UINT32_MAX: that key is not in the
 * pair map). A mapping edit moves an entity without moving its rows, so the stored key does not say who owns a granule any more:
 * SIFT_HOMES_OTHER: an entity has a key besides ord (the granule is cut for that key); SIFT_HOMES_LACK: an entity does not have ord (the granule
 * is not whole for ord and every key is cut from its rows).
 */
#define SIFT_HOMES_OTHER	1
#define SIFT_HOMES_LACK		2
extern uint32 sift_homes_fit(const SiftHomeSet *s, SiftScopePairMap *pm, uint32 ord);

/* The entity route: the homes of every entity, as the section body; the pairs are sorted in place and repeated pairs count once */
extern void sift_ent_route_write(StringInfo out, SiftEntHome *homes, uint64 n, uint64 max_part_gen);
extern void sift_ent_route_write_stream(SiftScopeWrite *out, SiftEntHome *homes, uint64 n, uint64 max_part_gen);
/* The section is what its header says it is (sizes, fences); false for anything else */
extern uint32 sift_ent_route_lookup(const SiftScopeSection *section, int64 entity, int64 *homes, uint32 cap);
extern bool sift_ent_route_check(const SiftScopeSection *s);
/* The route of an object of earlier parts and the route of the parts added since: the homes of both for every entity, up to max_part_gen */
extern void sift_ent_route_merge(const SiftScopeSection *a, const SiftScopeSection *b, uint64 max_part_gen, StringInfo out);

/* The refs of a level-1 node as bytes: the granule index (delta, zigzag) and the slice number + 1, varints */
extern void sift_put_refs(StringInfo out, const SiftScopeGranRef *refs, uint32 n);

/*
 * A refresh: the keys of plans get the nodes that hold a changed member (or a retired granule) built again, the others are copied.
 * What is known of a key before the rebuild: which of its old nodes go, the granules those nodes held (ring entries on them go), the level-0
 * slices they named (dead now), and the granules the rebuild takes.
 */
typedef struct SiftPatchedPartContrib { uint64 part_id; char *bytes; uint32 len; } SiftPatchedPartContrib;

typedef struct SiftKeyPlan
{
	int64		key;
	const SiftScopeL2Root *old;
	SiftScopeL2Root old_root;	/* NULL: the key is new */
	uint32		old_ord;
	bool		from_overlay;	/* true: old / old_ord live in old->delta_overlay */
	bool	   *dirty_node;		/* for each node of old: it goes */
	uint64	   *dirty_refs;		/* for each node of old: bit q set if ref q goes */
	SiftKeyNodeRec *patched_nodes;
	uint32	   *drop;			/* ascending: the granules of the nodes that go */
	uint32	   *dead_slices;
	uint32	   *mask;			/* ascending: the granules of the rebuild (the drop list, and the granules that hold a member that came in) */
	uint32		ndrop, ndead, nmask, kept_len;
	uint64	   *taken;			/* ascending: the rows (granule << 16 | row) the kept nodes no longer count, whose ring entries go */
	struct SiftSliceSwap *slices;	/* the slices of the granules of those rows, written again */
	uint32		ntaken, nslices;
	SiftScopeCubeAcc *kept_cube;
	SiftScopeMonthTable *kept_months;
	SiftScopeDayTable *kept_days;
	SiftKeyExcl *kept_excl;
	uint64		kept_off;		/* the kept tables in the kept pool of the job, until the key loop reads them back */
	uint64	   *rebuilt_parts;	/* sorted unique base partition ids dropped/rebuilt for this key */
	uint32		nrebuilt_parts, npatched_pcontrib;
	SiftPatchedPartContrib *patched_pcontrib;
} SiftKeyPlan;

static inline const SiftScopeMeta *
sift_plan_resolve_old(const SiftScopeMeta *old, int64 key, SiftScopeL2Root *buf, uint32 *ord, bool *from_ov)
{
	const SiftScopeL2Root *r;

	if (old->delta_overlay != NULL && (r = sift_scope_l2_find_ord(old->delta_overlay, key, buf, ord)) != NULL)
		return (*buf = *r, *from_ov = true, old->delta_overlay);
	*from_ov = false;
	if ((r = sift_scope_l2_find_ord(old, key, buf, ord)) != NULL)
		return (*buf = *r, old);
	return NULL;
}

typedef struct SiftRefreshJob
{
	const SiftScopeMeta *old;
	SiftScopeBuildSpec spec;
	SiftScopePairMap *sub;		/* the pairs of the keys of plans that have any */
	const SiftScopePairMap *pairs;
	SiftKeyPlan *plans;			/* ascending by key */
	uint32		nplans;
	SiftScopePartMapEntry *parts;	/* the part map of the result: retired parts have part_gen 0, new parts follow */
	uint64	   *part_ids;		/* base partition id per part when old is partition-aligned (NULL on legacy) */
	uint32	   *part_phys_first;	/* physical_first per part when old is v3 (NULL when all 0) */
	uint32	   *base_order;		/* the indexes of parts ascending by base granule (set by sift_refresh_run) */
	uint32		nparts;
	uint32		total_granules;
	uint64		max_part_gen;
	uint32		all_lo;			/* the granules every key of plans takes in the rebuild, besides its own mask: [all_lo, all_hi) */
	uint32		all_hi;
	const uint32 *pass;			/* ascending: the granules the rebuild passes over */
	uint32		npass;
	const uint64 *retired_gens;
	uint32		nretired_gens;
	int64	   *changed;		/* ascending: the members whose pairs the refresh changes */
	uint32		nchanged;
	uint64	   *dirty_part_ids;	/* sorted unique base partition ids being rebuilt (NULL on legacy) */
	uint32		ndirty_part_ids;
	uint64		sub_granules;
	uint32		new_l0_slices;	/* new L0 slices allocated by in-place membership patches, starting at old->hdr.nl0_slices */
	SiftScopePool kept;			/* the kept tables of plans, charged to the pool budget of spec and spilled past it */
#ifdef SIFT_TESTING
	uint64		exact_posting_hit_granules, granules_after_part_expand, granules_after_key_expand, em_repair_rows;
#endif
} SiftRefreshJob;

extern void sift_refresh_job_changed(SiftRefreshJob *job, const SiftScopeDirty *dirty, uint32 ndirty);

/* join.c: one key of a new object from the nodes of the key in several objects */
extern uint64 sift_scope_ring_excl_mask_ord(const SiftScopeMeta *m, uint32 ord, uint32 ring);
typedef struct SiftJoinSrc
{
	const SiftScopeMeta *meta;
	const SiftScopeL2Root *root;	/* the key in meta, NULL: the key is not there */
	uint32		root_ord;		/* ordinal of root in meta, or UINT32_MAX to resolve via sift_scope_root_ordinal */
	const bool *dirty_node;		/* for each node of root: it goes (NULL: none goes) */
	const uint64 *dirty_refs;
	const SiftKeyNodeRec *patched_nodes;
	const SiftScopeCubeAcc *kept_cube;
	const SiftScopeMonthTable *kept_months;
	const SiftScopeDayTable *kept_days;
	const SiftKeyExcl *kept_excl;
	const uint32 *drop;			/* ascending: the granules whose ring entries go */
	const uint64 *taken;		/* ascending: the rows (granule << 16 | row) whose ring entries go */
	uint32		ndrop, ntaken;
	uint32		gidx_shift;		/* the granules of meta are this much further in the result */
	const SiftPartGidxMap *part_gidx_map;	/* optional per-part non-contiguous remap (NULL: use gidx_shift) */
	uint32		npart_gidx_map;
	uint32		slice_base;		/* and its level-0 slices */
} SiftJoinSrc;

static inline uint32
sift_src_map_gidx(const SiftPartGidxMap *map, uint32 nmap, uint32 shift, uint32 gidx)
{
	uint32		lo = 0,
				hi = nmap;

	if (map == NULL)
		return gidx + shift;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (map[mid].local_base + map[mid].ngranules <= gidx)
			lo = mid + 1;
		else
			hi = mid;
	}
	SIFT_INVARIANT(lo < nmap && gidx >= map[lo].local_base && gidx < map[lo].local_base + map[lo].ngranules,
				   "scope merge: local granule %u not in part_gidx_map (%u parts)", gidx, nmap);
	return map[lo].global_base + (gidx - map[lo].local_base);
}

typedef SiftScopeGranRef (*SiftJoinRefFn) (void *arg, SiftScopeGranRef ref);

/* The refs of a node written again by fn, the offsets of the block following */
extern void sift_join_node_refs(SiftKeyNodeRec *nr, SiftJoinRefFn fn, void *arg);
/* The block of a level-1 node from ref_off 0: its refs, its members (ascending, distinct; NULL: not listed), its cubes (excl_all NULL: no excluded rows); sets the counts and offsets of d */
extern void sift_l1_encode(StringInfo blk, SiftScopeL1Node *d, const SiftScopeGranRef *refs, uint32 nrefs, const int64 *members, uint32 nmembers, const SiftScopeCubeAcc *all,
						   const SiftScopeMonthTable *months, const SiftScopeDayTable *days, const SiftScopeCubeAcc *excl_all, const SiftScopeMonthTable *excl_months,
						   const SiftScopeDayTable *excl_days);

/* Decodes the nodes that go of a plan: fills drop and dead_slices */
typedef struct SiftScopeGranRange { uint32 lo, hi; } SiftScopeGranRange;

typedef struct SiftKeySubState
{
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	SiftScopeDayTable days;
	SiftKeyExcl *excl;
	bool		has_time;
	bool		dual_excl;
	bool		null_filt;
	SiftScopeShape shape;
	SiftScopeShape l1_sh;
} SiftKeySubState;

extern void sift_scope_sub_state_init(SiftKeySubState *st, SiftScopeShape shape, bool has_time, bool dual_excl, bool null_filt);
extern void sift_scope_sub_state_free(SiftKeySubState *st);
extern void sift_scope_sub_state_ensure_excl(SiftKeySubState *st);
extern void sift_scope_fold_repair(SiftScopeCubeAcc *repair, SiftScopeCubeAcc *src, SiftScopeCubeAcc *all,
								   const SiftScopeSubLoss *loss, SiftMeasMask *seen);
extern void sift_scope_apply_repair(SiftScopeCubeAcc *all, SiftScopeCubeAcc *repair, const SiftScopeSubLoss *loss, SiftMeasMask seen);
extern bool sift_scope_load_l1_node_state(const SiftScopeMeta *old, const SiftScopeL1Node *nd, SiftScopeShape l1_sh, bool dual_excl,
										  SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days, SiftKeySubState *excl);
extern bool sift_scope_repair_l2_from_l1(const SiftScopeMeta *old, const SiftKeyPlan *p, const SiftKeyNodeRec *patched,
										 SiftKeySubState *l2, const SiftScopeSubLoss *loss_all, bool time_all,
										 const SiftScopeSubLoss *loss_mo, bool time_mo,
										 const SiftScopeSubLoss *loss_day, bool time_day,
										 const SiftScopeSubLoss *loss_ex, bool time_ex);
extern bool sift_scope_subtract_key(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
									const SiftScopePairMap *pm, const SiftScopeDirty *dirty,
									const SiftScopeGranSource *src, const SiftScopeGranRange *retired, uint32 nretired,
									SiftKeyPlan *plan, uint64 *sub_granules);
extern void sift_plan_drops_ex(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
							   const SiftScopePairMap *pm, const SiftScopeDirty *dirty,
							   const SiftScopeGranSource *src, const SiftScopeGranRange *retired, uint32 nretired,
							   SiftKeyPlan *p, uint64 *sub_granules, SiftRefreshJob *job);
extern void sift_refresh_run(SiftRefreshJob *job, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats);
struct SiftEmitStream;
extern bool sift_refresh_join_key_stream(struct SiftEmitStream *st, const SiftRefreshJob *job, const SiftScopeMeta *fresh,
										 const SiftKeyPlan *plan, uint32 o_ord, const SiftScopeL2Root *froot,
										 bool wide, SiftJoinRefFn ref_fn, void *ref_arg);
extern bool sift_refresh_try_patch(SiftRefreshJob *job, const SiftScopeMeta *old, const SiftScopeMeta *fresh,
								   SiftEmit *em, bool renumber, bool track_pcontrib, bool wide, uint64 pool_inline);
extern bool sift_refresh_part_local_em(const SiftRefreshJob *job, const SiftScopeMeta *fresh, const SiftScopeGranSource *src, uint64 added_grans, uint64 pool_inline, SiftScopePool *out_pool, bool repair_all);
extern bool sift_refresh_partial_em(const SiftRefreshJob *job, const SiftScopeMeta *fresh, const SiftScopeGranSource *src, uint64 live_old_grans, uint64 added_grans, uint64 pool_inline, SiftScopePool *out_pool);

/* A max-heap over key ordinals 0..nkeys by size[ordinal] (the owner updates size, then calls set); top is UINT32_MAX when it is empty */
typedef struct SiftMaxHeap
{
	uint32		n;
	uint32		cap;
	uint32	   *ord;
	uint32	   *pos;
	const Size *size;
	uint64		cmps;			/* comparisons so far: the cost of the moves, to show they are logarithmic */
} SiftMaxHeap;

extern void sift_mheap_init(SiftMaxHeap *h, uint32 cap, const Size *size);
/* Room for indexes below cap, ordered by size (which the owner moved when it grew it) */
extern void sift_mheap_grow(SiftMaxHeap *h, uint32 cap, const Size *size);
extern void sift_mheap_free(SiftMaxHeap *h);
extern void sift_mheap_set(SiftMaxHeap *h, uint32 k);
extern void sift_mheap_remove(SiftMaxHeap *h, uint32 k);
extern uint32 sift_mheap_top(const SiftMaxHeap *h);

/* a split-block Bloom filter: blocks of 32 bytes, 10 bits a member */
extern uint32 sift_bloom_blocks(uint32 members);
extern void sift_bloom_add(char *bits, uint32 nblocks, int64 member);

/* Writes a level-2 block into blk (the cubes of the key, then the month directory) and sets the offsets of root; the block is its own run of bytes, offsets from its start */
extern uint32 sift_scope_topk_write(SiftScopeWrite *out, SiftKeyRec *recs, uint32 nrecs, uint32 nrings, bool wide);
extern bool sift_scope_topk_open_blocks(SiftScopeMeta *m, bool wide);
extern void sift_scope_topk_read_blocks(void *arg, uint64 off, uint64 len, void *dst);
extern bool sift_scope_topk_can_append(const SiftScopeMeta *old, uint64 add_len);
extern void sift_scope_topk_append_blocks(const SiftScopeMeta *old, const SiftScopeSection *pat_topk,
										  SiftScopeWrite *out, uint16 *flags_out, uint64 *delta_out);
extern bool sift_scope_months_cover(const SiftScopeMonthTable *months, uint64 rows);
struct SiftOptWriters;
extern uint32 sift_scope_write_months_ex(StringInfo blk, const SiftScopeMonthTable *months, uint32 all_off, uint32 all_len, struct SiftOptWriters *opt, uint32 top2_min_rows);
extern void sift_l2_block(StringInfo blk, SiftScopeL2Root *root, const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months);
extern void sift_scope_write_flat(void *arg, const void *bytes, uint64 n);
extern void sift_scope_stream_range(SiftScopeWrite *out, const SiftScopeSection *section, uint64 off, uint64 len);
extern void sift_emit_object(StringInfo flat, SiftScopeWrite *stream, SiftEmit *em, SiftKeyRec *recs, uint32 nrecs);
extern uint64 sift_block_end(const SiftScopeL1Node *n);
extern uint32 sift_scope_shift_u32(uint32 off, int64 delta, const char *what);

/* The canonical dictionary of a build: text -> code, in the order of first use */
struct SiftScopeDict
{
	uint32		n;
	uint32		cap;
	char	  **str;
	uint32	   *len;
	uint32	   *slot;			/* open addressing: code + 1, 0 empty */
	uint32		nslot;
	MemoryContext mcxt;
};

extern void sift_sdict_init(SiftScopeDict *d, MemoryContext mcxt);
extern uint32 sift_sdict_intern(SiftScopeDict *d, const char *s, uint32 len);
extern void sift_sdict_write(const SiftScopeDict *d, StringInfo out);
extern void sift_sdict_write_stream(SiftScopeWrite *out, const SiftScopeDict *d, bool *wide);

/* cubewire.c */
extern bool sift_scube_read_header(const SiftScopeSection *s, uint64 off, uint32 len, SiftScopeCubeHeader *h, uint32 *hdr_len);

/* dayblock.c */
extern bool sift_test_scope_force_dense;
extern void sift_dayblock_pack_month(uint32 key_ord, int32 month_id, const SiftScopeDayTable *dt, uint32 start, uint32 nentries,
									 SiftScopeWrite *out, uint64 base, SiftScopeDayBlockEntry *entry);
extern bool sift_dayblock_pack_key(uint32 key_ord, const SiftScopeDayTable *dt, StringInfo out_buf, SiftScopeDayBlockEntry *entry);
extern void sift_smonth_from_days(SiftScopeMonthTable *months, SiftScopeShape shape, const SiftScopeDayTable *days);
extern bool sift_day_time_ok(int64 ts);
extern bool sift_dayblock_unpack_mask(const char *bytes, const SiftScopeDayBlockEntry *entry, uint32 want_mask,
									  SiftScopeCubeAcc *out, bool *any);
/* Each day d of want_mask the block holds into day[shift + d] (merged into it when has[shift + d]), the block decompressed once */
extern bool sift_dayblock_unpack_days(const char *bytes, const SiftScopeDayBlockEntry *entry, uint32 want_mask, int32 shift,
									  SiftScopeCubeAcc *day, bool *has);
extern bool sift_dayblock_unpack_key_range(const char *bytes, const SiftScopeDayBlockEntry *entry, int32 lo_day, int32 hi_day,
										   SiftScopeCubeAcc *out, bool *any, bool per_day);
extern bool sift_dayblock_unpack_to_table(const char *bytes, const SiftScopeDayBlockEntry *entry, SiftScopeDayTable *dst);
extern void sift_l1_days_write(const SiftScopeDayTable *days, StringInfo out);
extern bool sift_l1_days_read(const char *bytes, uint32 len, SiftScopeDayTable *dst);
extern void sift_l1_excl_write(const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months, const SiftScopeDayTable *days, StringInfo out);
extern bool sift_l1_excl_fold(const char *bytes, uint32 len, SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days);
extern bool sift_l1_excl_read(const char *bytes, uint32 len, SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days);
extern void sift_emit_years(SiftScopeWrite *out, SiftKeyRec *recs, uint32 nrecs);
extern void sift_emit_dayblocks(SiftScopeWrite *out, SiftKeyRec *recs, uint32 nrecs);
extern void sift_emit_excl(SiftScopeWrite *out, SiftKeyRec *recs, uint32 nrecs);
extern void sift_scope_dayblocks_unpack_key(const SiftScopeMeta *m, uint32 key_ord, SiftScopeDayTable *dst);
extern void sift_scope_excl_merge_key(const SiftScopeMeta *m, uint32 key_ord, SiftScopeShape shape, SiftKeyExcl **dstp);
extern void sift_join_merge_l2_sources(const SiftScopeBuildSpec *spec, const SiftJoinSrc *src, uint32 nsrc,
									   SiftScopeCubeAcc *all, SiftScopeMonthTable *months,
									   SiftScopeDayTable *days, SiftKeyExcl **excl);

/* ent_month.c */
typedef struct SiftEntityMonthAcc SiftEntityMonthAcc;
extern bool sift_em_live(const SiftEntityMonthAcc *a);
extern bool sift_scope_build_em_live(const SiftScopeBuild *b);
#ifdef SIFT_TESTING
typedef struct SiftScopeProjEmTestStats
{
	int64		non_member_payload_decodes;
	int64		member_first_skips;
	int64		em_post_sparse_cube_reads;
	int64		em_sparse_drops;
	int64		em_slot_cache_hits;
} SiftScopeProjEmTestStats;

extern SiftScopeProjEmTestStats sift_f2_scope_proj_em_stats;
#endif
#define SIFT_EM_MIN_BUDGET ((Size) (64 * 1024))
/* nrows: the rows of a full build, whose summary keeps at most nrows / SIFT_ENT_MONTH_MIN_ROWS entries; 0: a delta, kept whole */
extern SiftEntityMonthAcc *sift_em_begin(MemoryContext mcxt, SiftScopeShape shape, const double (*bin_cut)[2], Size budget, uint64 nrows);
extern void sift_em_share(SiftEntityMonthAcc *a, volatile uint32 *flag, uint8 *hll);
extern void sift_em_set_shard(SiftEntityMonthAcc *a, uint32 shard_id, uint32 shard_n);
extern void sift_em_add_cube_map(SiftEntityMonthAcc *a, int64 entity_id, int32 month_id, uint8 is_excl,
								 const SiftScopeCubeAcc *src, const SiftScopeDictMap *map);
extern void sift_em_add_row_map(SiftEntityMonthAcc *a, int64 entity_id, const SiftScopeRows *r, uint32 row,
								const SiftScopeDictMap *map, uint8 is_excl);
extern void sift_em_add_cube(SiftEntityMonthAcc *a, int64 entity_id, int32 month_id, uint8 is_excl, const SiftScopeCubeAcc *src);
extern void sift_em_add_row(SiftEntityMonthAcc *a, int64 entity_id, const SiftScopeRows *r, uint32 row, uint8 is_excl);
/*
 * A granule all of one entity (h->member.min): by month from its cube (gc, or read from src when NULL), or row by row when its cube cannot hold apart the
 * rows of NULL time or holds no month of rows that all have one. True when it read the rows. The one fold of a build and of a refresh, so that both summarize such a granule alike
 */
extern bool sift_em_fold_granule(SiftEntityMonthAcc *a, const SiftScopeGranSource *src, uint32 gidx, const SiftScopeGranHead *h, const SiftScopeGranCube *gc,
								 bool by_month, uint8 is_excl);
/* The rows of a multi-entity granule (or one not read via its cube): skips excluded rows unless dual; drops the accumulator if src->rows is NULL */
extern bool sift_em_fold_rows(SiftEntityMonthAcc *a, const SiftScopeGranSource *src, uint32 gidx, bool want_filter, bool dual);
extern void sift_em_drop(SiftEntityMonthAcc *a);
/* sift_em_drop in a PG_CATCH after sift_error_take (core/tempfile.h) */
extern void sift_em_drop_unwind(SiftEntityMonthAcc *a);
/* In a PG_CATCH after sift_error_take (core/tempfile.h): the files of b closed quietly, so that deleting its context closes none */
extern void sift_scope_build_abort(SiftScopeBuild *b);
/* Streams the summary into out; false and nothing when it has more entries than the rows of its build are worth */
extern bool sift_em_finish(SiftEntityMonthAcc *a, SiftScopeWrite *out);
extern void sift_em_merge_sections(const SiftScopeSection *secs, uint32 nsecs, SiftScopeWrite *out);
extern void sift_em_merge_filtered(const SiftScopeSection *old_sec, const int64 *drop_ents, uint32 ndrop,
								   const SiftScopeSection *extras, uint32 nextras, SiftScopeWrite *out);
extern uint32 sift_em_nentries(const SiftScopeSection *sec);

/* route.c & route_parts.c delta provenance */
typedef struct SiftRouteView
{
	SiftEntRouteHeader h;
	const SiftScopeSection *s;
	uint64		keys;
	uint64		fences;
	uint64		ids;
	uint64		refs;
	uint64		over;
} SiftRouteView;

extern uint64 sift_ent_route_base_len(const SiftEntRouteHeader *h);
extern bool sift_ent_route_view_open(const SiftScopeSection *s, SiftRouteView *v);
extern uint32 sift_ent_route_view_homes(const SiftRouteView *v, uint32 at, int64 *homes, uint32 max);
extern int	sift_ent_route_part_rec_cmp(const void *a, const void *b);
extern void sift_homes_keep_part(SiftHomeSet *s, uint64 part_gen);
extern void sift_ent_route_write_parts(SiftScopeWrite *out, const SiftScopeSection *parts, uint64 max_part_gen);
/* The routes of objects of disjoint granules as one: the homes and the parts of every entity in all of them */
extern void sift_ent_route_union(SiftScopeWrite *out, const SiftScopeSection *secs, uint32 nsecs, uint64 max_part_gen);
extern void sift_ent_route_delta_merge(SiftScopeWrite *out, const SiftScopeSection *old_sec,
									   const SiftScopeSection *new_sec,
									   const uint64 *retired_gens, uint32 nretired,
									   uint64 max_part_gen);

#include "col/f2/cube/dset.h"

#ifdef SIFT_TESTING
static inline void
sift_scope_internal_rebuild(SiftScopeBuildStats *stats, const char *reason)
{
	if (stats)
	{
		stats->internal_full_rebuilds++;
		stats->internal_rebuild_reason = reason;
	}
}
#define SIFT_SCOPE_INTERNAL_REBUILD(stats, reason) sift_scope_internal_rebuild(stats, reason)
#else
#define SIFT_SCOPE_INTERNAL_REBUILD(stats, reason) ((void) (reason))
#endif

extern void sift_em_set_part(SiftEntityMonthAcc *a, uint64 part_id);
extern bool sift_em_has_parts(const SiftScopeSection *sec);
extern bool sift_em_has_unowned(const SiftScopeSection *sec);
extern void sift_em_merge_filtered_parts(const SiftScopeSection *old_sec, const int64 *drop_ents, uint32 ndrop,
										 const uint64 *drop_parts, uint32 ndrop_parts,
										 const SiftScopeSection *extras, uint32 nextras, SiftScopeWrite *out);
#endif							/* SIFT_COL_SCOPE_INT_H */

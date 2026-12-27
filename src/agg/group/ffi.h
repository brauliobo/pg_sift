#ifndef SIFT_AGG_GROUP_FFI_H
#define SIFT_AGG_GROUP_FFI_H
#include "postgres.h"
#include "agg/ht/ffi.h"
#include "agg/kern/kern.h"
#include "agg/vec.h"
#include "core/scan_types.h"
#include "commands/explain.h"
#include "executor/tuptable.h"
#include "agg/engine.h"
#include "utils/sortsupport.h"
#include "core/host.h"
#include <math.h>
#include <string.h>
#include "executor/executor.h"
#include "utils/tuplestore.h"
#include "agg/ffi.h"
#include "agg/planning.h"
#include "agg/accumulator.h"
#include "agg/distinct/ffi.h"
#include "agg/ext.h"
#include "core/cachebudget.h"
#include "core/popcount.h"
#include "port/pg_bitutils.h"
#include "core/par/portable.h"
typedef struct SiftKeyDict
{
	SiftGranuleDict d;
	uint64		gen;
} SiftKeyDict;
#define SIFT_PACK_MAX_KEYS		12
typedef struct SiftPackSpec
{
	int			nk;
	uint8		width[SIFT_PACK_MAX_KEYS];
	bool		sign[SIFT_PACK_MAX_KEYS];
	uint8		shift[SIFT_PACK_MAX_KEYS];
} SiftPackSpec;
typedef struct SiftWideDictCache SiftWideDictCache;
typedef struct SiftWideBatch
{
	uint8	   *buf;
	size_t		cap;
	uint32	   *off;
	uint32	   *len;
	uint64	   *nulls;
	uint64	   *hash;
	uint16		cap_rows;
	SiftWideDictCache *dcache;
} SiftWideBatch;
#define SIFT_LOCK_SET_MAX	255
typedef struct SiftLockSet
{
	bool		built;
	bool		usable;			/* the first key of the K groups is a non-NULL integer in at most SIFT_LOCK_SET_MAX values */
	uint8		n;
	int64		v[SIFT_LOCK_SET_MAX];
} SiftLockSet;
typedef struct SiftAggOrder SiftAggOrder;
typedef bool (*SiftAggGroupNext) (void *arg, TupleTableSlot *slot);
struct SiftAggSweep;
struct SiftAggScanSrc;
extern SiftAggOrder *sift_agg_order_run(MemoryContext cx, const SiftAggSpec *spec, TupleTableSlot *slot, struct SiftAggSweep *sweep, SiftAggGroupNext next, void *arg);
extern struct SiftAggSweep *sift_agg_order_sweep(const SiftAggSpec *spec, const struct SiftAggScanSrc *src, int nsources, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc);
extern bool sift_agg_order_next(SiftAggOrder *o, TupleTableSlot *slot);
extern void sift_agg_order_end(SiftAggOrder *o);
extern void sift_agg_explain_groups(const SiftAggSpec *spec, const SiftAggOrder *o, uint64 spills, ExplainState *es);
#define SIFT_TOPK_MAX_K		65536
typedef Datum (*SiftTopKValue) (void *ctx, int item, bool *isnull);
typedef int (*SiftTopKCompare) (void *ctx, int item, Datum worst, bool isnull, SortSupport order);
typedef struct SiftGTopK SiftGTopK;
extern SiftGTopK *sift_gtopk_new(MemoryContext cx, uint32 k, TupleDesc desc, int nitems, const SiftAggTopKItem *items, bool ties);
extern void sift_gtopk_put(SiftGTopK *t, const Datum *values, const bool *isnull);
extern void sift_gtopk_finish(SiftGTopK *t);
extern uint32 sift_gtopk_count(const SiftGTopK *t);
extern bool sift_gtopk_next(SiftGTopK *t, const Datum **values, const bool **isnull);
typedef struct SiftMom
{
	int64		n;
	double		sx;
	double		sxx;
	int64		flags;
} SiftMom;
_Static_assert(sizeof(SiftMom) == 32, "a state of moments is the 32 bytes of an accumulator");
#define SIFT_MOM_OVERFLOW	1
typedef enum SiftMomFinal
{
	SMF_VAR_POP,
	SMF_VAR_SAMP,
	SMF_STDDEV_POP,
	SMF_STDDEV_SAMP
} SiftMomFinal;
typedef struct SiftTextSlot
{
	int64		n;				/* the non-NULL values folded */
	uint64		v0;				/* the offset in the arena, or the bytes themselves when inline */
	int64		v1;				/* the length */
	int64		pad;			/* bit 0: inline; from bit 8: the allocated bytes of the value */
} SiftTextSlot;
_Static_assert(sizeof(SiftTextSlot) == 32, "a text state is the 32 bytes of an accumulator");
#define SIFT_TSLOT_INLINE	1
#define SIFT_TSLOT_INLINE_MAX	8
typedef struct SiftTextArena
{
	MemoryContext cx;
	MemoryContext chunks;
	uint64		cap;
} SiftTextArena;
extern void *sift_tarena_resize(SiftTextArena *ar, void *p, Size room, Size need);
typedef int (*SiftTextCmpFn) (void *arg, const char *a, uint32 alen, const char *b, uint32 blen);
typedef struct AggDictSlot
{
	struct SiftAggGroup *g;
	struct AggSet *set;
	uint32		slot;
	SiftDictSeen *seen;
	bool		mixed;			/* some of its strings went to the set of the group, not to seen: the count is that of the two together */
	bool		direct;			/* what seen holds is all the strings, and direct_n their number */
	uint64		direct_n;
} AggDictSlot;
typedef struct AggCodeSlot
{
	SiftAggSlot64 *slot;
	uint64		hash;
} AggCodeSlot;
typedef enum AggDistTier
{
	DIST_TIER_IDLE,
	DIST_TIER_ACTIVE,
	DIST_TIER_MOVED
} AggDistTier;
typedef enum AggDistPhase
{
	DIST_PHASE_FAST,
	DIST_PHASE_SPILLED,
	DIST_PHASE_FINISHED
} AggDistPhase;
typedef struct AggDistState
{
	AggDistPhase phase;
	SiftDistinct *dist;			/* one slot for each such aggregate */
	AggDictSlot *dict;			/* a set of no keys: the strings of the dictionaries of each slot, made when a batch brings codes */
	SiftDistinctU64 **flat;		/* a set with no keys: the flat set of each integer COUNT(DISTINCT), NULL once its values moved to dist */
	bool	   *flat_moved;
	SiftDu64G **gflat;			/* a set of keys: the grouped flat set of each integer COUNT(DISTINCT), NULL once its pairs moved to dist */
	AggDistTier *tier;			/* a set of keys: where the pairs of each distinct slot are */
	struct AggDictPairs **dpairs;	/* a set of keys: the (group, code) pairs of each distinct slot seen in the part dictionary of its epoch (dist_dict.c) */
	SiftTieredSet **tiered;		/* a set of keys: Tier 1/2 slab/bitset pool per distinct slot (NULL while Tier 0 suffices) */
	SiftFusedDistinct **fused;	/* fused distinct tables per fused group (0..nfused-1) */
	struct SiftFusedSpill **fused_spill;	/* partitioned incremental spill per fused group */
	bool	   *fused_moved;
} AggDistState;
typedef struct AggSet
{
	struct SiftAggGroup *owner;
	uint32		mask;
	int			nk;
	int			kidx[SIFT_AGG_MAX_KEYS];
	bool		wide;
	bool		packed;			/* the keys are fixed-width integers that fit one inline key (agg/group/ffi.h) */
	SiftPackSpec pack;
	SiftSaltedHT ht;
	SiftTwoLevelHT *tlht;		/* two-level 256-bucket hash table for high-cardinality spillable sets */
	uint32		tlht_bucket;	/* current bucket during unspilled tlht emit */
	AggAcc	   *plain;
	bool		plain_row;		/* the set of no keys has a row to emit: a state of one partition of a parallel run has it only when records of the set were merged into it */
	uint64		emit_at;
	bool		emitted;
	SiftRadixShape shape;
	SiftGroupSpill *spill;
	AggDistState dstate;
	SiftGroupSpillIter *it;		/* the partitions of its spill read back, one at a time (group_spill_next): out is the table of the one it returns the groups of */
	const SiftSaltedHT *out;
	struct SiftCompact *cmp;	/* the compact group table the set has until something it cannot hold comes (agg/group/ffi.h) */
	bool		cmp_off;		/* it has none, and will not have */
	SiftLockSet lock;			/* a set of keys of a statement with spec->lock_k: the first keys of the locked group table (agg/group/ffi.h) */
	bool		frozen;			/* the table has the groups it will have: the rows of the others go to g->rows (agg/group/rows.h) */
	uint16		last_ng;		/* distinct groups in the previous batch folded via gid_map_ptrs */
	uint16		last_n;			/* rows in that batch */
	uint8		gid_skip;		/* batches skipped since the last gid_map_ptrs check */
} AggSet;
static inline uint64
agg_mask_word(const uint64 *mk, uint32 w, uint32 n)
{
	const uint32 rest = n - (w << 6);
	return rest >= 64 ? mk[w] : mk[w] & ((UINT64CONST(1) << rest) - 1);
}
#define AGG_FOR_EACH_ROW(mk, n, r) \
	for (uint32 w_ = 0; w_ < (((n) + 63) >> 6); w_++) \
		for (uint64 bits_ = agg_mask_word(mk, w_, n); bits_ != 0; bits_ &= bits_ - 1) \
			if (((r) = (w_ << 6) + (uint32) __builtin_ctzll(bits_)), true)
typedef struct AggDistBatch
{
	uint32		gid[SIFT_VEC_LEN];
	uint64		val[SIFT_VEC_LEN];
	uint16		row[SIFT_VEC_LEN];
} AggDistBatch;
typedef struct AggFusedGroup
{
	int			narms;
	int			aggs[SIFT_FUSED_MAX_ARMS];
	uint32		dslots[SIFT_FUSED_MAX_ARMS];
	uint64		unfiltered_mask;
	uint64		fclause_mask;
	uint64		clause_arms[SIFT_AGG_MAX_FILTERS];
	bool		multi_vec;
} AggFusedGroup;
struct SiftAggGroup
{
	const SiftAggSpec *spec;
	struct SiftAggGenKeys *gkeys;/* the keys the table does not group by their bytes: the spec above is then the copy in which they are int8 codes (agg/ffi.h) */
	bool		codes_in_flight;	/* a batch whose keys are codes of gkeys is being folded: a spill in its middle keeps the values the codes stand for */
	bool		merge_cells;		/* the input includes partial states, so spill states instead of raw rows */
	MemoryContext cx;
	int			nsets;
	AggSet	   *set;
	int			fold;			/* the set the others are summed from (sift_agg_spec_fold_set), -1 for none: the rows of a batch go to it alone */
	bool		fold_off;		/* a frozen state, or one that merged the records of other participants, updates every set until it is recycled (group_sets_unfold) */
	bool		fold_owed;		/* rows went to the set fold alone since the others were last summed from it (group_sets_settle) */
	int			cur;
	uint32		stride;
	uint32	   *off;
	uint32		dist_off;
	int			ndist;			/* COUNT(DISTINCT), SUM(DISTINCT) and AVG(DISTINCT) aggregates */
	int		   *dagg;			/* the aggregate of each of them */
	uint64	   *dvalued;		/* bit k: the slot k is a DISTINCT sum or average, whose values the set hands to the group's state */
	uint32		dvalued_words;
	bool		dist_only;		/* the one aggregate is a COUNT(DISTINCT) of integers: a group has no state until the set of pairs is finished, and the set is where its existence is kept (slot ndist) */
	uint64		dist_count_pieces;	/* exact counts from disjoint inputs sharing the group with distinct values */
	bool		dist_done;		/* the sets of pairs are finished and have handed their counts to the groups */
	int		   *dslot;			/* the slot of each aggregate in a distinct set (-1 for the others) */
	int			nfused;			/* fused COUNT(DISTINCT) groups sharing a target column */
	AggFusedGroup *fused_plan;
	int		   *dfused;			/* per distinct slot k: fused group index, or -1 */
	int		   *dfused_arm;		/* per distinct slot k: arm index within fused group */
	uint64		dist_budget;	/* of budget: what the distinct sets of all the sets of keys may hold; the groups have the rest */
	uint64		dist_peak_bytes;	/* peak distinct state bytes held across live and freed distinct structures */
	uint64		dist_spill_puts;	/* the records and bytes the distinct sets wrote to temporary files, kept when the sets are freed */
	uint64		dist_spill_bytes;
	uint64		dist_spill_parts;
	uint64		peak_bytes;		/* peak group table memory observed before spills / teardown */
	uint64		budget;
	SiftAggBudget local_budget;
	SiftAggBudget *exec_budget;
	uint64		tracked_group;
	uint64		tracked_dist;
	SiftMemTracker mt;			/* the memory of cx, held to the budget the groups spill against (group_mem_begin) */
	TupleDesc	desc;
	bool		spilled;
	bool		may_overflow;	/* an aggregate keeps a float sum or the moments of a variance, which PostgreSQL raises the overflow of as it folds the rows */
	bool		spill_overflow;	/* a state that went to the spill may overflow (group_acc_may_overflow): its partitions are read for it before the first group */
	bool		merge_raises;	/* an aggregate's states may raise as they merge (sift_agg_merge_may_raise) */
	bool		used_twolevel;
	bool		own_recs;		/* the groups go to the spill as records of their values: they point to codes and an arena that the spill gives back (agg/group/spill.c) */
	SiftHugeBytes kbuf;
	SiftWideBatch wb;
	SiftDistinctKey dkey;
	SiftAggDistPut dist_put;		/* a participant of a parallel run: the rows of a COUNT(DISTINCT) go to the owner of their group instead of the set of this state */
	void	   *dist_arg;
	void		(*dist_fused_put) (void *arg, uint32 set_idx, uint32 fidx, const SiftAggSlot64 *s, uint64 val, uint64 mask);
	SiftDistinctKey pkey;		/* the bytes of the group of a row: its nulls and its key */
	int			nfilters;		/* FILTER (WHERE ..): the distinct clauses of the aggregates (group_filter.c) */
	SiftClause *clause;
	SiftFilterMasks *fmasks;	/* their bitmaps for the batch */
	bool		filter_cached;	/* true when fmasks holds pre-evaluated bitmaps for filter_mask */
	bool		filter_sliced;	/* true once fmasks->bits has been projected onto a sub-slice */
	uint16		filter_n_raw;
	uint64		filter_mask[SIFT_VEC_WORDS];
	uint64		filter_all_true;	/* bit f: FILTER clause f is proven TRUE for every active row of the current batch */
	bool		filters_active;	/* true when g->fmasks holds active clause bitmaps for the batch */
	uint64		dclause[SIFT_AGG_MAX_DERIVE];	/* the clauses whose rows the derived column is computed for; 0: every active row (group_derive.c) */
	uint16		sel[SIFT_VEC_LEN + SIFT_SEL_SLACK];
	uint64		hash[SIFT_VEC_LEN];
	SiftInlineKey16 ikey[SIFT_VEC_LEN];
	SiftAggSlot64 *slots[SIFT_VEC_LEN];
	AggDistBatch *dbatch;
	AggCodeSlot *code_slots;	/* the group of each code of the dictionary of a batch (code_slot), valid when its code_epoch is code_epoch_cur */
	uint32	   *code_epoch;
	uint32		code_cap;
	uint32		code_epoch_cur;
	SiftTextArena tx;			/* the winners of MIN and MAX of text (group_ext.h) */
	struct AggGen *gen;			/* the generic and ordered-set aggregates (agg/gen/gen.h) */
	struct AggBulk *bulk;		/* the groups of a record stream that no two share a key, kept as they came until they are read (group_rec.c) */
	bool		frozen;			/* the tables of keys take no new group (agg/group/rows.h) */
	struct AggRows *rows;		/* the rows of the groups the frozen tables had no room for */
	SiftAggRowPrepareFn row_prepare; /* called once before the first diverted row of a slice (rows.c) */
	void	   *row_prepare_arg;
};
extern Datum group_int_datum(Oid typid, int64 x);
typedef bool (*GroupAccFn) (const SiftAggGroup *g, uint32 mask, const AggAcc *acc);
extern bool group_acc_may_overflow(const SiftAggGroup *g, uint32 mask, const AggAcc *acc);
extern bool group_raise_overflow(const SiftAggGroup *g, uint32 mask, const AggAcc *acc);
extern bool group_ht_any(const SiftAggGroup *g, uint32 mask, const SiftSaltedHT *ht, GroupAccFn fn);
extern bool group_bulk_any(const SiftAggGroup *g, GroupAccFn fn);
extern bool group_tables_next(SiftAggGroup *g, Datum *values, bool *isnull);
extern void sift_rs_rows_text_at(const SiftVec *v, uint16 row, const uint8 **ptr_out, uint32 *len_out);
static inline bool
is_valid(const SiftVec *v, uint16 r)
{
	return v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1);
}
static inline bool
group_is_text_mm(const SiftAggCall *a)
{
	return (a->kind == SAGG_MIN || a->kind == SAGG_MAX) && sift_agg_class(a->arg.typid) == SAGG_C_TEXT;
}
extern PGDLLIMPORT bool sift_agg_exact_float;
static inline void
group_sum_f64(AggAcc *acc, double x, SiftNanOp op)
{
	if (sift_agg_exact_float)
		acc_set_f64(acc, sift_f8_add(op, acc_f64_row(acc), x));
	else
		fsum_add(acc, x, op);
}
static inline bool
group_sum_wide(const SiftAggCall *a)
{
	return (a->kind == SAGG_SUM || a->kind == SAGG_AVG) && a->arg.derive > 0 && a->arg.typid == NUMERICOID;
}
static inline AggAccOp
group_acc_op(const SiftAggCall *a)
{
	const bool	f64 = sift_agg_class(a->arg.typid) == SAGG_C_F64;
	const AggAccOp sum = !f64 ? AGGA_SUM_INT : sift_agg_exact_float ? AGGA_SUM_F64_ROW : AGGA_SUM_F64;
	switch (a->kind)
	{
		case SAGG_COUNT_STAR:
		case SAGG_COUNT:
			return AGGA_COUNT;
		case SAGG_COUNT_DISTINCT:
			return AGGA_COUNT_PIECE;
		case SAGG_SUM:
		case SAGG_AVG:
			return group_sum_wide(a) ? AGGA_SUM_WIDE : sum;
		case SAGG_SUM_DISTINCT:
		case SAGG_AVG_DISTINCT:
			return sum;
		case SAGG_MIN:
			return f64 ? AGGA_MIN_F64 : AGGA_MIN_INT;
		case SAGG_MAX:
			return f64 ? AGGA_MAX_F64 : AGGA_MAX_INT;
		case SAGG_ARG_MAX:
			return AGGA_ARG_MAX;
		case SAGG_ARG_MIN:
			return AGGA_ARG_MIN;
		case SAGG_GROUPING:
		case SAGG_STDDEV_POP:
		case SAGG_STDDEV_SAMP:
		case SAGG_VAR_POP:
		case SAGG_VAR_SAMP:
		case SAGG_BOOL_OR:
		case SAGG_BOOL_AND:
		case SAGG_STRING_AGG:
		case SAGG_GEN_PG:
		case SAGG_OSA:
		case SAGG_COUNT_ROWS:
			break;
	}
	return AGGA_NONE;
}
extern void group_filter_use(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *argvec);
extern void group_filter_use_mask(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *argvec, uint64 fclause_mask);
extern bool sift_agg_group_takes_cells(const SiftAggGroup *g);
extern void sift_agg_group_merge_cells(SiftAggGroup *g, SiftVec *const *keyvec, const AggAcc *acc, uint16 n);
extern void sift_agg_group_update_cells(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, const AggAcc *acc);
extern void sift_agg_group_update_cells_prov(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, const AggAcc *acc, uint64 eval_fclause_mask, const uint8 *agg_mode);
extern void sift_agg_group_merge_dist(SiftAggGroup *g, int agg, SiftVec *const *keyvec, SiftVec *arg, uint16 n);
extern void sift_agg_group_update_dist_cells(SiftAggGroup *g, int agg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, bool filters);
extern void sift_agg_group_update_dist_cells_prov(SiftAggGroup *g, int agg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, uint64 eval_fclause_mask);
extern void sift_agg_group_update_dist_batch(SiftAggGroup *g, const int *aggs, int naggs, const SiftBatchSel *bs,
											 SiftVec *const *keyvec, SiftVec *const *argvec, bool filters);
extern bool group_compact_any(const SiftAggGroup *g, const AggSet *set, GroupAccFn fn);
static inline bool
acc_nan_row(const SiftVec *v, uint16 r)
{
	return sift_vec_nan_at(v, r);
}
#define CMP_MAX_WORDS	32
typedef struct IStr
{
	uint64		hash;
	uint32		off;
	uint32		len;
} IStr;
typedef struct Intern
{
	uint32	   *ht;				/* the number of a string + 1, 0 for an empty entry; a power of 2 of them */
	uint32		cap;
	uint32		n;
	uint32		str_cap;
	IStr	   *str;
	char	   *arena;
	Size		used;
	Size		arena_cap;
} Intern;
typedef struct SiftCompact
{
	SiftArena  *arena;			/* where the table lives, or NULL: cx */
	MemoryContext cx;
	int			kw;				/* words of the key: 1 for one integer, 2 for a packed key */
	int			sw;				/* words of a slot */
	int			nsum;
	bool		sum32;
	int			sum0;			/* the word of the first sum */
	bool		cnt_hi;			/* the count is the upper half of word 1 (the key of word 1 is its lower half) */
	int			cw;				/* the word of the count, and the bit of it where the count starts, and what a row adds */
	int			cshift;
	uint64		cinc;
	uint64		last_mask;		/* the bits of the last key word that are the key: all, or the lower half when the count has the upper */
	bool		strm;			/* one text key held by the table itself: a slot is its hash, its place in the arena and its length, and its count */
	int8	   *word;			/* the first word of each aggregate state, or -1 */
	SiftPackSpec pack;			/* a set of fixed-width keys: the key columns in the two words of its packed key */
	int			strk;			/* the text key's place among the keys of the set, or -1: its word has the number of the string, and the null flags of every key column from bit 32 */
	uint64	   *rowk;			/* a text among other keys: the key words of the rows of a batch, kw each */
	Intern		in;
	uint32	   *code_id;		/* the number of the string of each code of the dictionary of the part named by map_gen (CMP_NO_ID: not seen) */
	uint64	   *code_ent;		/* strm: of each code, the hash of its string, and from bit 32 its place in the arena + 1 once it has a group (0: not seen) */
	uint32		code_cap;
	uint32		map_n;
	uint32		map_filled;
	uint64		map_gen;
	uint64	   *tab;
	uint64		cap;
	uint64		mask;
	uint64		count;
	uint64		rows;
	AggAcc	   *emit_acc;
	uint64		null_group[CMP_MAX_WORDS];	/* kw 1: the group of the rows whose key is NULL */
} SiftCompact;
#endif	/* SIFT_AGG_GROUP_FFI_H */

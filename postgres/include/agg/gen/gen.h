#ifndef SIFT_AGG_GEN_GEN_H
#define SIFT_AGG_GEN_GEN_H
extern void (*const sift_vtbl_agg_exec_host_pg[])(void);
extern void (*const sift_vtbl_agg_plan_host[])(void);
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
#include "postgres.h"
#include "agg/planning.h"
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
#include "agg/accumulator.h"
#include "agg/ext.h"
#include "core/cachebudget.h"
#include "core/cpu.h"
#include "port/pg_bitutils.h"
#include "core/sift.h"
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
#define sift_gtopk_new ((SiftGTopK *(*)(MemoryContext cx, uint32 k, TupleDesc desc, int nitems, const SiftAggTopKItem *items, bool ties)) sift_vtbl_agg_exec_host_pg[115])
#define sift_gtopk_put ((void (*)(SiftGTopK *t, const Datum *values, const bool *isnull)) sift_vtbl_agg_exec_host_pg[117])
#define sift_gtopk_finish ((void (*)(SiftGTopK *t)) sift_vtbl_agg_exec_host_pg[114])
#define sift_gtopk_count ((uint32 (*)(const SiftGTopK *t)) sift_vtbl_agg_exec_host_pg[113])
#define sift_gtopk_next ((bool (*)(SiftGTopK *t, const Datum **values, const bool **isnull)) sift_vtbl_agg_exec_host_pg[116])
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
#define sift_tarena_resize ((void * (*)(SiftTextArena *ar, void *p, Size room, Size need)) sift_vtbl_agg_exec_host_pg[181])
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
#define group_int_datum ((Datum (*)(Oid typid, int64 x)) sift_vtbl_agg_exec_host_pg[10])
typedef bool (*GroupAccFn) (const SiftAggGroup *g, uint32 mask, const AggAcc *acc);
#define group_acc_may_overflow ((bool (*)(const SiftAggGroup *g, uint32 mask, const AggAcc *acc)) sift_vtbl_agg_exec_host_pg[4])
#define group_raise_overflow ((bool (*)(const SiftAggGroup *g, uint32 mask, const AggAcc *acc)) sift_vtbl_agg_exec_host_pg[11])
extern bool group_ht_any(const SiftAggGroup *g, uint32 mask, const SiftSaltedHT *ht, GroupAccFn fn);
extern bool group_bulk_any(const SiftAggGroup *g, GroupAccFn fn);
#define group_tables_next ((bool (*)(SiftAggGroup *g, Datum *values, bool *isnull)) sift_vtbl_agg_plan_host_pg[14])
#define sift_rs_rows_text_at ((void (*)(const SiftVec *v, uint16 row, const uint8 **ptr_out, uint32 *len_out)) sift_vtbl_agg_exec_host_pg[168])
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
extern void sift_agg_group_update_dist_batch(SiftAggGroup *g, const int *aggs, int naggs, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, bool filters);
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
#include "executor/nodeAgg.h"
#include "nodes/execnodes.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"
#define AGGGEN_INIT		1		/* the group's state is made */
#define AGGGEN_NULL		2		/* transValueIsNull */
#define AGGGEN_MAX_COLS	(SIFT_AGG_MAX_DCOLS + 1)
typedef struct AggGenCol
{
	int			att;
	int			vec;
	Oid			typid;
	int			scale;
} AggGenCol;
typedef struct AggGenArg
{
	bool		varies;
	int			col;
	ExprState  *expr;
	int			nvars;
	int		   *var;
	Oid			typid;
	bool		knull;
	Datum		k;
} AggGenArg;
struct AggGenSort;
struct AggMode;
struct AggOsaHeld;
typedef void (*AggPairFn) (void *arg, uint32 sid, Datum value, int64 count);
typedef struct AggGenAgg
{
	int			j;				/* the aggregate of the spec */
	const SiftAggCall *spec;
	Aggref	   *ref;
	int			nargs;			/* the Aggref's args, the sort-only (resjunk) ones included */
	int			ntrans;			/* ... the ones the transition function takes: the first ntrans */
	AggGenArg   *arg;
	int			ncols;
	AggGenCol	col[AGGGEN_MAX_COLS];
	bool		ordered;		/* WITHIN GROUP */
	bool		hyp;			/* hypothetical-set: the arguments are the sort columns and every row counts, NULLs included */
	bool		distinct;
	bool		sorted;			/* the inputs of a group go through the tuplesort first: DISTINCT, ORDER BY, WITHIN GROUP */
	bool		hll_vec;		/* vectorized sift.approx_count_distinct fast path (agg/approx.c) */
	ExprContext *cx;			/* the states live in its per-tuple memory */
	AggStatePerTransData pertrans;
	AggStatePerAggData peragg;
	FmgrInfo	transfn;
	FmgrInfo	finalfn;
	FmgrInfo	combinefn;
	FunctionCallInfo tfc;
	FunctionCallInfo ffc;
	FunctionCallInfo cfc;
	FmgrInfo	serialfn;		/* a partial state of a parallel participant: carried by the serial function, or as a datum when the state is no internal one */
	FmgrInfo	deserialfn;
	FunctionCallInfo sfc;
	FunctionCallInfo dfc;
	bool		strict;
	bool		has_final;
	bool		has_combine;
	int			nfinal;
	int			ndirect;
	Oid			transtype;
	int16		tlen;
	bool		tbyval;
	int16		rlen;
	bool		rbyval;
	Datum		initval;
	bool		initnull;
	Datum	   *dir;			/* the direct arguments, evaluated once */
	bool	   *dirnull;
	struct AggGenSort *sort;
	struct AggMode *mode;		/* mode() that counts its values instead of sorting them (agg/osa/mode.h); NULL once they went to the sort */
	uint32		nsid;			/* the groups numbered in the sort, as their first input arrives */
	struct AggOsaHeld *held;		/* a participant of a parallel run: the inputs of its groups, between their hold and their records (agg/gen/gen.h) */
} AggGenAgg;
typedef struct AggGen
{
	const SiftAggSpec *spec;
	MemoryContext cx;
	AggState   *as;				/* the AggState the functions are called with */
	TupleTableSlot *slot;		/* the row the expressions of the arguments read: the attributes of the table by number, the columns they use set */
	int			natts;
	ExprContext *tmp;			/* the argument values of a batch, the transition functions' temporary memory */
	MemoryContext res;			/* the results of the sorted aggregates, until the scan's end */
	struct BufFile *results;	/* the results that came when res held the bytes of limit */
	AggGenAgg  **agg;			/* per aggregate of the spec: NULL for the ones the kernels run */
	uint64		limit;			/* the bytes the states may hold */
	bool		sorted;
	uint64		nested_bytes;
	uint64		last_direct;
	uint32		mem_checks;
} AggGen;
extern void agg_gen_fold(AggGen *gen, int j, AggAcc *acc, SiftVec *const *argvec, uint16 r);
#define agg_gen_datum ((Datum (*)(AggGen *gen, int j, AggAcc *acc, bool *isnull)) sift_vtbl_agg_exec_host_pg[1])
extern void agg_gen_keep_result(AggGen *gen, AggGenAgg *ga, AggAcc *acc, Datum value, bool isnull);
typedef struct AggGenSort AggGenSort;
extern void agg_gen_sort_put_weighted(AggGenSort *s, uint32 sid, const Datum *args, const bool *nulls, int64 count);
extern void agg_gen_sort_each(AggGenSort *s, AggPairFn fn, void *arg);
typedef struct SiftTDigestCentroid
{
	double		mean;
	double		weight;
} SiftTDigestCentroid;
typedef struct SiftTDigest
{
	MemoryContext cxt;
	double		compression;
	double		total_weight;		/* finite centroid weight + buffered finite count */
	double		min_val;
	double		max_val;
	uint64		neg_inf_count;
	uint64		pos_inf_count;
	uint64		nan_count;
	uint32		ncents;
	uint32		cap_cents;
	SiftTDigestCentroid *cents;
	uint32		nbuf;
	uint32		cap_buf;
	double	   *buf;
} SiftTDigest;
#define sift_tdigest_init ((void (*)(SiftTDigest *td, MemoryContext cxt, double compression)) sift_vtbl_agg_plan_host[8])
#define sift_tdigest_free ((void (*)(SiftTDigest *td)) sift_vtbl_agg_plan_host[7])
#define sift_tdigest_add ((void (*)(SiftTDigest *td, double x)) sift_vtbl_agg_plan_host[0])
#define sift_tdigest_add_batch_f64 ((void (*)(SiftTDigest *td, const double *vals, const uint64 *valid, uint16 n)) sift_vtbl_agg_plan_host[1])
#define sift_tdigest_merge ((void (*)(SiftTDigest *dst, const SiftTDigest *src)) sift_vtbl_agg_plan_host[9])
#define sift_tdigest_count ((uint64 (*)(const SiftTDigest *td)) sift_vtbl_agg_plan_host[2])
#define sift_tdigest_quantile ((double (*)(SiftTDigest *td, double q)) sift_vtbl_agg_plan_host[10])
#define sift_tdigest_disc ((double (*)(SiftTDigest *td, double q)) sift_vtbl_agg_plan_host[4])
#define sift_tdigest_encoded_size ((size_t (*)(SiftTDigest *td)) sift_vtbl_agg_plan_host[6])
#define sift_tdigest_encode ((size_t (*)(SiftTDigest *td, uint8 *dst, size_t cap)) sift_vtbl_agg_plan_host[5])
#define sift_tdigest_decode ((bool (*)(SiftTDigest *td, const uint8 *src, size_t len)) sift_vtbl_agg_plan_host[3])
#define sift_agg_osa_eligible ((bool (*)(const Aggref *a)) sift_vtbl_agg_exec_host_pg[36])
#define agg_osa_hold ((void (*)(AggGen *gen, AggGenAgg *ga)) sift_vtbl_agg_plan_host_pg[7])
#define agg_osa_release ((void (*)(AggGenAgg *ga)) sift_vtbl_agg_plan_host_pg[8])
#include "access/parallel.h"
#include "core/scan_types.h"
#include "port/atomics.h"
#include "storage/barrier.h"
#include "storage/buffile.h"
#include "storage/dsm.h"
#include "storage/shm_mq.h"
#include "storage/shm_toc.h"
#include "storage/sharedfileset.h"
#include "storage/spin.h"
#include "storage/ipc.h"
#include "utils/wait_event.h"
#include "col/col.h"
#define SIFT_MAX_RADIX_PARTS	256
#define SIFT_RADIX_MAX_WORKERS	256
#define SIFT_RADIX_CHUNK_SIZE	(64 * 1024)
#define SIFT_RADIX_DSM_POOL_MAX_BYTES	((Size) 64 << 20)
#define SIFT_RADIX_DSM_POOL_MAX_CHUNKS	((uint32) (SIFT_RADIX_DSM_POOL_MAX_BYTES / SIFT_RADIX_CHUNK_SIZE))
#define SIFT_RADIX_STAGE		8192
#define SIFT_RADIX_STAGE_MIN	512
typedef struct SiftRadixPart
{
	pg_atomic_uint64 head;
	slock_t		rollover;
	pg_atomic_uint64 est_rows;	/* the records pushed, added once by each participant when its scan is done: an upper bound of the groups */
	pg_atomic_uint32 spilled;	/* a participant wrote a block of this partition to its file */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRadixPart;
typedef struct SiftRadixChunk
{
	uint32		next_chunk;		/* the head this chunk replaced */
	pg_atomic_uint32 committed;	/* payload bytes committed */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRadixChunk;
StaticAssertDecl(sizeof(SiftRadixPart) == PG_CACHE_LINE_SIZE, "a radix partition is one cache line");
StaticAssertDecl(sizeof(SiftRadixChunk) == PG_CACHE_LINE_SIZE, "the header of a radix chunk is one cache line");
typedef struct SiftRadixSpillDir
{
	int32		fn;				/* -1 when this participant wrote no spill file */
	uint32		pad;
	int64		off;
} SiftRadixSpillDir;
typedef struct SiftParCoord
{
	uint32		n_parts;
	uint8		radix_bits;
	uint32		max_chunks;
	uint32		local_cap;
	uint32		rescan_gen;		/* the generation of the spill files: a rescan of the node never meets the files of the scan before it */
	uint32		n_participants;
	uint32		stage_cap;
	Size		mq_size;		/* the bytes of the queue of a worker */
	Size		chunk_pool_off;
	Size		mq_off;
	Size		morsel_off;
	pg_atomic_uint32 next_part pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 next_free_chunk pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	Barrier		phase_barrier pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint64 total_rows_scanned pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint64 total_groups_out pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	SharedFileSet spill_files pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	SiftRadixPart parts[SIFT_MAX_RADIX_PARTS];
	SiftRadixSpillDir spill_dir[SIFT_RADIX_MAX_WORKERS];
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftParCoord;
StaticAssertDecl(offsetof(SiftParCoord, next_free_chunk) - offsetof(SiftParCoord, next_part) >= PG_CACHE_LINE_SIZE &&
				 offsetof(SiftParCoord, phase_barrier) - offsetof(SiftParCoord, next_free_chunk) >= PG_CACHE_LINE_SIZE &&
				 offsetof(SiftParCoord, total_rows_scanned) - offsetof(SiftParCoord, phase_barrier) >= PG_CACHE_LINE_SIZE &&
				 offsetof(SiftParCoord, total_groups_out) - offsetof(SiftParCoord, total_rows_scanned) >= PG_CACHE_LINE_SIZE &&
				 offsetof(SiftParCoord, parts) % PG_CACHE_LINE_SIZE == 0,
				 "the hot words of the coordinator are on lines of their own");
#define sift_par_coord_init ((SiftParCoord * (*)(void *raw, dsm_segment *seg, uint32 max_chunks, int n_workers, uint32 total_granules, uint32 local_cap)) sift_vtbl_agg_exec_host_pg[135])
#define sift_par_coord_init_custom ((SiftParCoord * (*)(void *raw, dsm_segment *seg, uint32 n_parts_radix, uint32 max_chunks, int n_workers, uint32 local_cap)) sift_vtbl_agg_exec_host_pg[136])
#define sift_par_coord_reset ((void (*)(SiftParCoord *c)) sift_vtbl_agg_exec_host_pg[137])
#define sift_par_worker_attach ((shm_mq_handle * (*)(SiftParCoord *c, dsm_segment *seg)) sift_vtbl_agg_exec_host_pg[155])
#define sift_par_leader_queues ((shm_mq_handle ** (*)(SiftParCoord *c, dsm_segment *seg, ParallelContext *pcxt)) sift_vtbl_agg_exec_host_pg[142])
typedef struct SiftRadixLocal SiftRadixLocal;
typedef struct SiftRadixSpillReader SiftRadixSpillReader;
typedef void (*SiftRadixConsume) (void *arg, const void *rec, uint32 len);
typedef struct SiftRadixSink SiftRadixSink;
#define sift_radix_sink_new ((SiftRadixSink *(*)(shm_mq_handle *mqh, SiftRadixConsume consume, void *arg)) sift_vtbl_agg_exec_host_pg[161])
#define sift_radix_sink_put ((void (*)(SiftRadixSink *s, const void *rec, uint32 len)) sift_vtbl_agg_exec_host_pg[162])
#define sift_radix_sink_finish ((void (*)(SiftRadixSink *s)) sift_vtbl_agg_exec_host_pg[160])
#define sift_radix_drain ((void (*)(shm_mq_handle **mqh, int n, SiftRadixConsume consume, void *arg)) sift_vtbl_agg_exec_host_pg[159])
#define SIFT_AGG_PAR_DSM_MAGIC		0x53365041U
#define SIFT_PAR_LOCAL_GROUPS		65536U			/* the slots the coordinator of the partitions is told for a local table (agg/par/par.h): a participant of this node makes its own */
#define SIFT_PAR_MIN_SHARE_BYTES	SIFT_PAR_BUDGET_MIN_SLICE
#define SIFT_PAR_MAX_DIST			PG_UINT16_MAX
typedef enum SiftAggParStrategy
{
	SAGG_P_SERIAL = 0,
	SAGG_P_TWO_STAGE = 1,
	SAGG_P_RADIX_GROUPED = 2,
	SAGG_P_RADIX_UNGROUPED_DIST = 3,
	SAGG_P_ROWS = 4
} SiftAggParStrategy;
typedef struct SiftAggRecHdr
{
	uint32		len;
	uint16		set_idx;
	uint16		flags;
	uint64		hash64;
	SiftInlineKey16 key;
} SiftAggRecHdr;
StaticAssertDecl(offsetof(SiftAggRecHdr, hash64) == 8 && sizeof(SiftAggRecHdr) == 32, "the hash is where the partitions read it");
typedef struct SiftAggDistRec
{
	uint32		len;
	uint16		plen;
	uint16		flags;
	uint64		hash64;
	int64		value;
	uint16		slot;
	uint16		pad;
} SiftAggDistRec;
StaticAssertDecl(sizeof(SiftAggDistRec) % 8 == 0 && offsetof(SiftAggDistRec, hash64) == offsetof(SiftAggRecHdr, hash64) && offsetof(SiftAggDistRec, flags) == offsetof(SiftAggRecHdr, flags), "a record of a value has the head of every record");
typedef void (*SiftAggRecPut) (void *arg, const uint8 *rec, uint32 len);
typedef uint8 *(*SiftAggRecRoom) (void *arg, uint64 hash, uint32 len);
typedef struct SiftAggRecSink
{
	SiftAggRecPut put;
	SiftAggRecRoom room;				/* NULL: every record is put */
	void	   *arg;
} SiftAggRecSink;
typedef struct SiftAggParWorkerStats
{
	uint64		morsels_stolen;
	uint64		parts_scanned;
	uint64		grans_scanned;
	uint64		grans_pruned_zone;
	uint64		grans_pruned_bloom;
	uint64		grans_pruned_skip;
	uint64		grans_pruned_search;
	uint64		grans_pruned_tid;
	uint64		grans_pruned_router;
	uint64		l0_slabs_read;
	uint64		bytes_compressed;
	uint64		bytes_decoded;
	uint64		cache_hits[SIFT_CACHE_CLS_COUNT];
	uint64		cache_misses[SIFT_CACHE_CLS_COUNT];
	uint64		coverage_direct;
	uint64		coverage_parts;
	uint64		coverage_granules;
	uint64		coverage_residual;
	uint64		grans_preagg;
	uint64		grans_preagg_delta;
	uint64		grans_preagg_super;
	uint64		grans_preagg_net;
	uint64		grans_except_read;
	uint64		point_rows;
	uint64		grans_pruned_dict;
	uint64		cfilt_grans_total;
	uint64		cfilt_grans_hit;
	uint64		rows_scanned;
	uint64		heap_reread_rows;
	uint64		heap_vet_rows;
	uint64		log_vet_rows;
	uint64		heap_rows_dead;
	uint64		heap_vet_blocks;
	uint64		heap_vet_why[SIFT_VET_NWHY];
	uint64		aio_batches;
	uint64		aio_blocks;
	uint64		groups_emitted;
	uint64		radix_parts_claimed;
	uint64		radix_parts_spilled;
	uint64		spill_bytes;
	uint64		peak_mem_bytes;
	uint64		topk_dropped;	/* the groups the heap of an ORDER BY .. LIMIT of the participant left out */
	uint64		workers;		/* 1 for a parallel worker, 0 for the leader: summed, the workers that ran */
	uint64		dirty_rows;
#ifdef SIFT_TESTING
	uint64		dict_code_u32_decodes;
	uint64		dict_code_i64_temps;
	uint64		dict_str_view_allocs;
	uint64		dict_group_batches;
	uint64		dict_dist_batches;
	uint64		dict_shared_batches;
	uint64		pad[3];
#else
	uint64		pad[9];
#endif
} SiftAggParWorkerStats;
StaticAssertDecl(sizeof(SiftAggParWorkerStats) % PG_CACHE_LINE_SIZE == 0, "a participant's counters do not share a cache line with another's");
typedef struct SiftAggTopKRun SiftAggTopKRun;
typedef struct SiftAggParEngine
{
	void	   *env;
	void	   *(*local_new) (void *env, bool whole);
	void	   *(*scan_new) (void *env);
	void		(*local_free) (void *local);
	void		(*scan_hook) (void *env, void (*fn) (void *arg), SiftAggRecPut put, void *arg);
	void		(*scan_morsel) (void *local, const SiftMorsel *m, SiftAggParWorkerStats *stats);
	void		(*scan_unmatched) (void *local);
	uint64		(*local_load) (const void *local);
	uint64		(*local_groups) (const void *local);
	void		(*local_export) (void *local, const SiftAggRecSink *sink);
	void		(*local_merge) (void *local, const uint8 *rec);
	void		(*local_merge_block) (void *local, const uint8 *block, uint32 len);
	void		(*local_bound) (void *local);
	void		(*local_presize) (void *local, uint64 n);
	void		(*local_finish) (void *local);
	bool		(*local_next) (void *local, Datum *values, bool *isnull);
	void		(*local_offer) (void *local, SiftAggTopKRun *topk);
	uint64		(*local_dist_count) (const void *local, uint32 slot);
	void		(*local_set_dist) (void *local, uint32 slot, uint64 total);
	void		(*local_take_sums) (void *into, const void *from);
	bool		(*local_reset) (void *local);
} SiftAggParEngine;
typedef struct SiftParPartialRing
{
	pg_atomic_uint64 total_recs;
	pg_atomic_uint64 total_bytes;
	uint32		max_chunks;
	uint32		pad;
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftParPartialRing;
typedef struct SiftAggParDsmHdr
{
	uint32		magic;
	uint16		strategy;
	uint16		nworkers_planned;
	uint32		n_parts;			/* the parts the morsels are over */
	uint32		n_staged_dead;
	uint32		n_aggs;
	uint32		n_dist;
	uint32		radix_nparts;
	uint32		radix_max_chunks;
	uint32		rescan_gen;
	dsm_handle	seg_handle;			/* the workers find their segment by it: InitializeWorkerCustomScan has the table of contents, not the segment */
	uint32		plain_slot_bytes;	/* of the record each participant leaves for the final state (the distinct strategy) */
	uint32		n_children;			/* the relations the parts are of (the partitions of a table, else one) */
	bool		streamed;
	bool		alone;				/* the leader runs the scan by itself (its lookup tables need passes of the scan, or join no row): the workers return nothing */
	Size		part_ref_bytes;
	Size		parts_off;
	Size		staged_dead_off;
	Size		morsel_off;
	Size		coord_off;
	Size		plain_off;
	Size		dist_off;
	Size		stats_off;
	Size		lookup_off;			/* the lookup tables of the joins, which the leader read (agg/star/ffi.h: sift_agg_star_flat_write) */
	Size		lookup_bytes;
	Size		total_bytes;
	Barrier		phase_barrier pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 next_pid pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 keeper pg_attribute_aligned(PG_CACHE_LINE_SIZE);		/* the participant that keeps its table (two-stage) */
	pg_atomic_uint32 final_emitter pg_attribute_aligned(PG_CACHE_LINE_SIZE);	/* the one that emits the single row (distinct) */
	pg_atomic_uint32 escalated pg_attribute_aligned(PG_CACHE_LINE_SIZE);	/* the two-stage run turned into a radix one */
	pg_atomic_uint32 overflow_risk pg_attribute_aligned(PG_CACHE_LINE_SIZE);	/* a state handed to the partitions may overflow: checked once cooperatively before emission */
	pg_atomic_uint32 overflow_next_part pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 aborted pg_attribute_aligned(PG_CACHE_LINE_SIZE);		/* a participant aborted: no survivor emits partial rows */
	SiftParPartialRing ring;
	SiftParMemBudget mem_budget;		/* fixed slots, including late arrivals */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftAggParDsmHdr;
typedef struct SiftAggParShape
{
	SiftAggParStrategy strategy;
	int			nworkers;
	uint32		n_parts;
	Size		part_ref_bytes;
	uint32		n_children;
	uint32		n_staged_dead;
	uint32		n_aggs;
	uint32		n_dist;
	uint32		granules_total;
	uint32		max_chunks;
	uint32		radix_nparts;
	uint32		plain_slot_bytes;
	Size		lookup_bytes;
	uint64		mem_budget;
	Size		prefix_bytes;
	Size		leader_bytes;
	Size		shared_bytes;
	uint32		consumers;
} SiftAggParShape;
extern SiftAggParDsmHdr *sift_agg_par_dsm_init(void *raw, dsm_segment *seg, const SiftAggParShape *sh, const uint32 *granules);
#define sift_agg_par_dsm_block ((SiftAggParDsmHdr *(*)(void *chunk)) sift_vtbl_agg_exec_host_pg[38])
extern void sift_agg_par_dsm_reinit(SiftAggParDsmHdr *hdr, const uint32 *granules);
typedef union SiftAggParDistTotal
{
	pg_atomic_uint64 v;
	char		pad[PG_CACHE_LINE_SIZE];
} SiftAggParDistTotal;
StaticAssertDecl(sizeof(SiftAggParDistTotal) == PG_CACHE_LINE_SIZE, "a distinct total owns its cache line");
typedef enum SiftAggParStage
{
	SAGG_S_NEW,
	SAGG_S_LOCAL,					/* emitting the table this participant kept */
	SAGG_S_PARTS,					/* claiming and emitting partitions */
	SAGG_S_DONE
} SiftAggParStage;
typedef struct SiftAggParRun
{
	SiftAggParDsmHdr *hdr;
	SiftParCoord *coord;
	const SiftAggParEngine *eng;
	SiftAggTopKRun *topk;			/* the heap the groups of the participant go to instead of the Gather */
	int			pid;
	bool		attached;
	bool		admitted;
	uint32		generation;
	SiftAggParStage stage;
	void	   *local;				/* the state the scan folds into; the kept table, or the one of the final row */
	void	   *plocal;				/* the state of the partitions: holds the one being emitted while emitting, else it is empty */
	bool		emitting;
	SiftRadixLocal *rl;
	SiftRadixSpillReader *spill_reader;
	uint32		parts_seen;
	SiftAggParWorkerStats stats;
	uint64		ring_recs;
	uint64		ring_bytes;
	uint64		export_cap;			/* the bytes a table holds before it is handed to the partitions: sift_agg_par_share */
	uint32		tick;				/* tuples since the last interrupt check */
#ifdef SIFT_TESTING
	SiftExecDictStats dict_stats0;
#endif
} SiftAggParRun;
#define sift_agg_par_worker_budget ((uint64 (*)(const SiftAggParDsmHdr *hdr)) sift_vtbl_agg_exec_host_pg[51])
#define sift_agg_par_share ((uint64 (*)(const SiftAggParDsmHdr *hdr)) sift_vtbl_agg_exec_host_pg[49])
#define sift_agg_par_next ((bool (*)(SiftAggParRun *r, Datum *values, bool *isnull)) sift_vtbl_agg_exec_host_pg[41])
#ifdef SIFT_TESTING
extern void sift_agg_test_checkpoint(const SiftAggParRun *r, bool handoff);
#endif
#endif /* SIFT_AGG_GEN_GEN_H */

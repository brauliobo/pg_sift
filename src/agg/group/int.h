/*
 * agg/group/int.h - the state of the groups of Sift Aggregate that group.c shares with the files of its operators (group_dist.c: the exact COUNT(DISTINCT), group_filter.c: FILTER (WHERE ..)).
 */
#ifndef SIFT_AGG_GROUP_INT_H
#define SIFT_AGG_GROUP_INT_H

#include "postgres.h"

#include "executor/executor.h"
#include "utils/tuplestore.h"

#include "agg/budget.h"
#include "agg/bytes.h"
#include "agg/ht/ht.h"
#include "agg/ht/spill.h"
#include "agg/ht/state.h"
#include "agg/ht/twolevel.h"
#include "agg/group/ext.h"
#include "agg/engine.h"
#include "agg/acc.h"
#include "agg/dictseen.h"
#include "agg/distinct/distinct.h"
#include "agg/distinct/fused.h"
#include "agg/distinct/fused_spill.h"
#include "agg/distinct/tiered.h"
#include "agg/distinct/u64.h"
#include "agg/filter/eval.h"
#include "agg/filter/pivot.h"
#include "agg/group/fast.h"
#include "agg/group/lock.h"
#include "core/memtrack.h"

/* The strings of one COUNT(DISTINCT) aggregate of a set of no keys that the rows named by the codes of their part's dictionary (group_dist.c) */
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

/* where the pairs of a distinct slot of a set of keys are: in its grouped flat set, in the tiered pool of its groups (agg/group/dist_tiered.c), or moved to the exact set for good */
typedef enum AggDistTier
{
	DIST_TIER_IDLE,
	DIST_TIER_ACTIVE,
	DIST_TIER_MOVED
} AggDistTier;

/*
 * What the pairs of the distinct aggregates of a set may be held by. FAST: the stores that name a group by its number in the table (the flat, tiered and fused sets); SPILLED: the table went to the
 * spill, its numbers name other groups now, and every pair is in dist under the bytes of its group, so that a pair is counted in one place; FINISHED: the counts reached the groups
 */
typedef enum AggDistPhase
{
	DIST_PHASE_FAST,
	DIST_PHASE_SPILLED,
	DIST_PHASE_FINISHED
} AggDistPhase;

/* The COUNT(DISTINCT) state of a set (group_dist.c, dist_tiered.c, dist_dict.c): emptied as one (group_dist_reset_set) */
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
	SiftFusedSpill **fused_spill;	/* partitioned incremental spill per fused group */
	bool	   *fused_moved;
} AggDistState;

typedef struct AggSet
{
	struct SiftAggGroup *owner;
	uint32		mask;
	int			nk;
	int			kidx[SIFT_AGG_MAX_KEYS];
	bool		wide;
	bool		packed;			/* the keys are fixed-width integers that fit one inline key (agg/group/fast.h) */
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
	struct SiftCompact *cmp;	/* the compact group table the set has until something it cannot hold comes (agg/group/compact.h) */
	bool		cmp_off;		/* it has none, and will not have */
	SiftLockSet lock;			/* a set of keys of a statement with spec->lock_k: the first keys of the locked group table (agg/group/lock.h) */
	bool		frozen;			/* the table has the groups it will have: the rows of the others go to g->rows (agg/group/rows.h) */
	uint16		last_ng;		/* distinct groups in the previous batch folded via gid_map_ptrs */
	uint16		last_n;			/* rows in that batch */
	uint8		gid_skip;		/* batches skipped since the last gid_map_ptrs check */
} AggSet;

/* The rows r < n of the bitmap mk that are set, in order, a word at a time: r is declared by the caller */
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

/* The pairs of a batch of one COUNT(DISTINCT), for the grouped flat set (group_dist.c): the group number, the value and the position in the batch of each */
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
	struct SiftAggGenKeys *gkeys;/* the keys the table does not group by their bytes: the spec above is then the copy in which they are int8 codes (agg/datum.h) */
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

/* the Datums of the keys of a slot of a set of keys (only: just key number only, -1: all), and of an aggregate of its state */
/* The key columns of a slot into values and isnull, those whose bit of want is set (AGG_KEYS_ALL: all of them); a wide key is read from its start each time */
#define AGG_KEYS_ALL		UINT32_MAX
extern void group_key_datums(const SiftAggGroup *g, const AggSet *set, const SiftSaltedHT *ht, const SiftAggSlot64 *s, Datum *values, bool *isnull, uint32 want);
/* The Datum of an integer key or value of a column of type typid */
extern Datum group_int_datum(Oid typid, int64 x);
extern Datum group_agg_datum(const SiftAggGroup *g, const SiftAggCall *a, const AggAcc *acc, uint32 mask, bool *isnull);
/*
 * PostgreSQL raises the overflow of a float sum or of a variance while it folds the rows, before its first group. group_acc_may_overflow: a state of the group may hold one (agg/fsum.h, agg/group/ext.h);
 * group_raise_overflow computes those states as the row of the group would, which raises it. The walks call fn on the states of each group (of a set of keys: mask) until it returns true.
 */
typedef bool (*GroupAccFn) (const SiftAggGroup *g, uint32 mask, const AggAcc *acc);
extern bool group_call_may_overflow(const SiftAggCall *a);
extern bool group_acc_may_overflow(const SiftAggGroup *g, uint32 mask, const AggAcc *acc);
extern bool group_raise_overflow(const SiftAggGroup *g, uint32 mask, const AggAcc *acc);
extern bool group_ht_any(const SiftAggGroup *g, uint32 mask, const SiftSaltedHT *ht, GroupAccFn fn);
extern bool group_bulk_any(const SiftAggGroup *g, GroupAccFn fn);
/* A group may raise before the first leaves: a state may overflow, or two may raise as they merge (the spill, the rows of a frozen table) */
static inline bool
group_may_raise(const SiftAggGroup *g)
{
	return g->may_overflow || g->merge_raises;
}
/* The next group of the tables, then of the partitions of their spill or of their rows (sift_agg_group_next, but for the groups of a bulk table or held ones) */
extern bool group_tables_next(SiftAggGroup *g, Datum *values, bool *isnull);

static inline bool
is_valid(const SiftVec *v, uint16 r)
{
	return v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1);
}

/* group_ext.c: stddev, variance, bool_or, bool_and, and min, max of text */
extern bool group_sum_f64_batch(AggAcc *acc, const double *v, const uint64 *mask, uint16 n);
extern void fold_row(SiftAggGroup *g, const SiftAggCall *a, AggAcc *acc, const SiftVec *v, const SiftVec *v2, uint16 r);
extern void group_ext_fold_row(SiftAggGroup *g, const SiftAggCall *a, AggAcc *acc, const SiftVec *v, uint16 r);
extern void group_ext_plain(SiftAggGroup *g, const SiftAggCall *a, AggAcc *acc, const SiftVec *v, const uint64 *take, uint16 n_raw);
extern void group_ext_merge_text(SiftAggGroup *g, const SiftAggCall *a, AggAcc *d, const AggAcc *s, const char *bytes);
extern void group_ext_merge(SiftAggGroup *g, const SiftAggCall *a, AggAcc *d, const AggAcc *s);
extern Datum group_ext_datum(const SiftAggGroup *g, const SiftAggCall *a, const AggAcc *acc, bool *isnull);

static inline bool
group_is_text_mm(const SiftAggCall *a)
{
	return (a->kind == SAGG_MIN || a->kind == SAGG_MAX) && sift_agg_class(a->arg.typid) == SAGG_C_TEXT;
}

static inline bool
group_is_text_slot(const SiftAggCall *a)
{
	return a->kind == SAGG_STRING_AGG || group_is_text_mm(a);
}

static inline bool
group_is_ext(const SiftAggCall *a)
{
	return (a->kind >= SAGG_STDDEV_POP && a->kind <= SAGG_BOOL_AND) || a->kind == SAGG_COUNT_ROWS || group_is_text_slot(a);
}

/* the state of the aggregate does not fit an AggAcc: a record of it carries a tail (a generic or ordered-set state, or text values) */
static inline bool
sift_agg_has_record_tail(const SiftAggCall *a)
{
	return group_is_gen(a) || group_is_text_slot(a);
}

extern PGDLLIMPORT bool sift_agg_exact_float;

/* a float into the sum of a group, a NaN after another by op: in the order of the rows under sift.agg_exact_float, else into the bins of agg/fsum.h (the caller counts the row after it) */
static inline void
group_sum_f64(AggAcc *acc, double x, SiftNanOp op)
{
	if (sift_agg_exact_float)
		acc_set_f64(acc, sift_f8_add(op, acc_f64_row(acc), x));
	else
		fsum_add(acc, x, op);
}

/* the sum of n numbers a cube of the index kept as hi + lo, as the state group_sum_f64 keeps it */
static inline AggAcc
group_acc_of_f64_sum(double hi, double lo, int64 n)
{
	AggAcc		acc = {.n = n};

	if (sift_agg_exact_float)
		acc_set_f64(&acc, hi + lo);
	else
	{
		fsum_put(&acc, hi);
		if (!fsum_has_nan(&acc))
			fsum_put(&acc, lo);
	}
	return acc;
}

/* SUM or AVG of a numeric the scan derives (a product of columns): its rows can pass the 128 bits of the sums of the other arguments, so its state is the 192-bit sum of agg/acc_wide.h */
static inline bool
group_sum_wide(const SiftAggCall *a)
{
	return (a->kind == SAGG_SUM || a->kind == SAGG_AVG) && a->arg.derive > 0 && a->arg.typid == NUMERICOID;
}

/* The rows of a sum in 128 bits are integers of 64 bits at most: a numeric of 128 bits or more is a derived one, whose sum is wide (group_sum_wide) */
static inline const SiftVec *
group_sum_narrow(const SiftVec *v)
{
	SIFT_INVARIANT(v->type != SVEC_NUM128 && v->type != SVEC_NUM256, "a numeric of 128 bits summed in 128 bits");
	return v;
}

/* How the states of aggregate a combine: the one operation of agg/acc.h for the merge of the spill of a serial run and the partitions of a parallel one */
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

/* The slot of each of the n rows sel[0 .. n-1] of a set of keys in set->ht (g->slots), and for COUNT(DISTINCT) the bytes of its group (g->rkey) */
extern const uint64 *group_grouped_slots(SiftAggGroup *g, AggSet *set, uint16 n, SiftVec *const *keyvec);
/* The partial state s of aggregate a folded into the state d of a group */
extern void group_merge_acc(SiftAggGroup *g, const SiftAggCall *a, AggAcc *d, const AggAcc *s);

static inline uint8 *
agg_set_ext(const AggSet *set, const SiftAggSlot64 *slot)
{
	return set->tlht != NULL ? sift_tlht_ext(set->tlht, slot) : sift_ht_ext(&set->ht, slot);
}

static inline uint64
agg_set_count(const AggSet *set)
{
	return set->tlht != NULL ? set->tlht->count : set->ht.count;
}

static inline uint64
agg_set_bytes(const AggSet *set)
{
	return set->tlht != NULL ? sift_tlht_bytes(set->tlht) : sift_ht_bytes(&set->ht);
}

/* the budget the tables of the groups may take: what the distinct sets do not */
extern void group_note_peak(SiftAggGroup *g);
extern uint16 group_batch_chunk_cap(const SiftAggGroup *g);
static inline bool
group_set_locked(const AggSet *set)
{
	return set->ht.lock_at != 0 && !set->frozen && set->ht.count >= set->ht.lock_at;
}

static inline bool
group_set_needs_check(const SiftAggGroup *g, const AggSet *set, uint64 ht_bytes, bool was_near, uint16 chunk_cap)
{
	const bool	near = !set->frozen && !group_set_locked(set) && set->ht.count + chunk_cap > set->ht.grow_at;

	return agg_set_bytes(set) != ht_bytes || (!was_near && near) || (g->spilled && near);
}
extern void group_spill_if_over(SiftAggGroup *g);
extern void group_rows_if_over(SiftAggGroup *g, uint64 arena_cap);
extern uint64 group_wide_row_bytes(const SiftAggGroup *g, const AggSet *set, SiftVec *const *keyvec, SiftVec *const *argvec, uint16 r);
/* Every group table of the state to its spill, now, and the values its groups pointed to given back (no batch is in hand) */
extern void group_spill_all(SiftAggGroup *g);
/* The same with those values kept, for the batch in hand that still holds their codes */
extern void group_spill_set(SiftAggGroup *g, AggSet *set);
extern void group_spill_sets(SiftAggGroup *g);
/* The bytes the groups hold now, as the allocator has them: the tables whole, the text arena, the code slots, the values of the keys, the key bytes of the batch, and the table a batch would grow: old and new at once */
extern uint64 group_group_bytes(const SiftAggGroup *g);

/*
 * What group_reset_state gives back with the groups: SPILL, the values the spilled groups pointed to (the plain states of the sets of no keys keep their text); EXPORT, those of the groups a participant
 * handed over as records, its tables kept at the size a spill leaves them; RECYCLE, every group, pair and value, for the records of the next partition. The codes of the generic keys stay while a batch
 * that holds them is folded (a spill in its middle)
 */
typedef enum AggResetMode
{
	AGG_RESET_SPILL,
	AGG_RESET_EXPORT,
	AGG_RESET_RECYCLE
} AggResetMode;

extern void group_reset_state(SiftAggGroup *g, AggResetMode mode);

/* agg/group/spill.c: a state whose groups point to codes or to the text arena spills records of their values; the groups of a spill are read back a partition at a time */
extern void group_spill_own(SiftAggGroup *g);
/* The states of the groups leave with them for the spill: every group is in a table that spills, and every generic aggregate combines */
extern bool group_states_spill(const SiftAggGroup *g);
/* The tracker of the memory of the groups: agg_group when they can leave for the spill, agg_group_nospill when they are held to the end */
extern void group_mem_begin(SiftAggGroup *g);
extern void group_mem_check(SiftAggGroup *g, bool exact);
/* Rows of the batch to the groups of one set (-1: of every set), as sift_agg_group_update takes them */
extern void group_update_set(SiftAggGroup *g, int set, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
/* The group tables are given back and each set that spilled starts reading its partitions */
extern void group_spill_open(SiftAggGroup *g);
/* The table of the next partition of the set (its groups are final), NULL after the last */
extern const SiftSaltedHT *group_spill_next(AggSet *set);
/* Next occupied group from an unspilled two-level hash table, NULL at end */
extern const AggAcc *group_tlht_next(const SiftAggGroup *g, AggSet *set, Datum *values, bool *isnull);
struct SiftAggStrIn;
/* The keys of a slot of the set as group_slot_of takes them: the integer or code of each key of the spec it has, the strings of the text ones, bit i of nulls the i-th key of the set */
extern void group_slot_keys(const SiftAggGroup *g, const AggSet *set, const SiftSaltedHT *ht, const SiftAggSlot64 *s, int64 *key, struct SiftAggStrIn *str, uint64 *nulls);
/* sets.c: the groups of the other sets summed from the rows the set g->fold took alone since the last time */
extern void group_sets_settle(SiftAggGroup *g);
/* sets.c: the state takes the groups of every set from elsewhere: its owed sums are made, and its rows update every set until it is recycled */
extern void group_sets_unfold(SiftAggGroup *g);
/* The slot in ht of the group of these keys (the integer or code of each, the strings of the text ones, bit i of nulls the i-th key of the set): what sift_agg_group_fold_rec folds a record into */
extern uint64 group_keys_put(const SiftAggGroup *g, const AggSet *set, const int64 *key, const struct SiftAggStrIn *str, uint64 nulls, SiftHugeBytes *out);
extern SiftAggSlot64 *group_keys_take(SiftAggGroup *g, AggSet *set, SiftSaltedHT *ht, uint64 nulls, const char **p);
extern SiftAggSlot64 *group_slot_of(SiftAggGroup *g, AggSet *set, SiftSaltedHT *ht, const int64 *key, const struct SiftAggStrIn *str, uint64 nulls);

/* group_filter.c */
extern void group_derive_init(SiftAggGroup *g);
extern void group_filter_init(SiftAggGroup *g);
/* The rows of the batch that pass each clause; the vectors of the clauses' columns are in argvec */
extern void group_filter_use(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *argvec);
extern void group_filter_use_mask(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *argvec, uint64 fclause_mask);
extern void group_filter_eval(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *argvec);
extern void group_filter_cache(SiftAggGroup *g, const SiftBatchSel *bs);
extern void group_filter_invalidate(SiftAggGroup *g);
/* The rows aggregate a takes of the batch: its clause's rows, or the active rows; their number into *n */
extern const uint64 *group_filter_take(const SiftAggGroup *g, const SiftAggCall *a, const SiftBatchSel *bs, uint16 *n);
extern void group_filter_free(SiftAggGroup *g);

/* does row r of a batch of a set of keys take part in aggregate a (native clause bitmap) */
static inline bool
group_row_takes(const SiftAggGroup *g, const SiftAggCall *a, uint16 r)
{
	return a->fclause == 0 || !g->filters_active ||
		((sift_fmasks_bits(g->fmasks, a->fclause - 1)[r >> 6] >> (r & 63)) & 1) != 0;
}

/* The hash a group of a set of keys has in the table of the set (the one its records are partitioned by) */
extern uint64 group_group_hash(const AggSet *set, const void *key, uint32 klen, uint64 nulls);

/* group_dist.c */
static inline bool
group_dist_valued(const SiftAggGroup *g, uint32 slot)
{
	return (slot >> 6) < g->dvalued_words && ((g->dvalued[slot >> 6] >> (slot & 63)) & 1) != 0;
}

/* Rows may go to the tiered and fused stores while the scan or parallel participant owns local distinct reduction (groups that already hold final counts take values as pairs) */
static inline bool
group_dist_tiers(const SiftAggGroup *g)
{
	return !g->dist_done && g->dist_count_pieces == 0;
}

/* the distinct path of a set of keys folds the NaN rows of the aggregate itself (agg/group/dist_tiered.c: a tiered state keeps them in its tag, a fused one in aux), so no other fold may */
static inline bool
group_dist_folds_nan(const SiftAggGroup *g, const SiftAggCall *a)
{
	return group_dist_tiers(g) && sift_agg_distinct_fusable(a);
}

extern void group_dist_init(SiftAggGroup *g);
/* The rows of take (a bitmap of n_raw rows) of the batch for the COUNT(DISTINCT) aggregate j of a set of no keys */
extern void group_dist_plain(SiftAggGroup *g, AggSet *set, int j, uint16 n_raw, const uint64 *take, SiftVec *const *argvec);
/* The rows of a batch of a set of keys, whose groups are g->slots */
extern void group_dist_group_rows(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n);
/* The pairs the grouped flat sets hold by group number go to the generic set, and every slot takes its pairs there from now on */
extern void group_dist_gflat_flush(SiftAggGroup *g, AggSet *set);
/* The table of the set goes to the spill and its numbers will mean other groups: every pair held by group number goes to the generic set, and the pairs to come go there too (DIST_PHASE_SPILLED) */
extern void group_dist_enter_spill(SiftAggGroup *g, AggSet *set);
extern bool group_dist_groups_in_pairs(const SiftAggGroup *g, const AggSet *set);
extern void group_dist_note_group(SiftAggGroup *g, AggSet *set, const SiftAggSlot64 *s);

/* the pairs of distinct slot k of a set of keys may go to a store that names their group by its number */
static inline bool
group_dist_fast(const AggSet *set, uint32 k)
{
	return set->dstate.phase == DIST_PHASE_FAST && (set->dstate.tier == NULL || set->dstate.tier[k] != DIST_TIER_MOVED);
}
/* A key of COUNT(DISTINCT) aggregate slot that a participant of a parallel run sent here: the bytes group_dist_group_row or group_dist_plain built */
extern void group_dist_add(SiftAggGroup *g, AggSet *set, uint32 slot, const void *key, uint32 len);
/* A key a row of the state builds, hashed as the set hashes every key it holds: the pairs that moved from the grouped flat sets are the same pairs */
extern void group_dist_add_dkey(SiftAggGroup *g, AggSet *set, uint32 slot, const SiftDistinctKey *k);
/* The distinct sets of the state are emptied for the records of another partition */
extern void group_dist_recycle(SiftAggGroup *g);
/* The number of distinct values of aggregate slot k in the set of no keys, final (the partitions that went to files are read back); the set is kept to be recycled */
extern void group_dist_fold_value(SiftAggGroup *g, uint32 slot, const int64 *key, const struct SiftAggStrIn *str,
								  uint64 nulls, uint64 value, const uint8 *text, uint32 len, bool is_text);
extern uint64 group_dist_key_hash(const uint8 *key);
extern bool group_dist_key_equal(void *arg, const uint8 *a, uint32 alen, const uint8 *b, uint32 blen);
extern void group_dist_put_slot_prefix(SiftAggGroup *g, AggSet *set, SiftDistinctKey *k, const SiftAggSlot64 *slot);
extern void group_dist_emit_mask(SiftAggGroup *g, AggSet *set, const AggFusedGroup *fg, const uint8 *prefix, uint32 plen, uint64 mask);
extern uint64 group_dist_count(SiftAggGroup *g, uint32 k);
/* Every string the dictionary path holds, as the key bytes of a row of its set (the key is valid for the call), each once; the path is empty afterwards */
typedef void (*AggDistKeyFn) (void *arg, uint32 set_idx, uint32 slot, const void *key, uint32 len);
extern void group_dist_dict_drain(SiftAggGroup *g, AggDistKeyFn fn, void *arg);
/* The strings the dictionary path holds, at most: what a participant of a parallel run counts as its load */
extern uint64 group_dist_dict_load(const SiftAggGroup *g);
/* A statement that is nothing but COUNT(DISTINCT) of columns of text: a part with no predicate has all the strings of its dictionaries, whichever its rows (scan.c) */
extern bool group_dist_dict_only(const SiftAggGroup *g);
extern bool group_dist_dict_fits(const SiftDictSrc *src);
extern void group_dist_dict_part(SiftAggGroup *g, int attno, const SiftDictSrc *src);
/* The sets resolve their partitions: the counts of the groups reach their accumulators */
extern void group_dist_finish(SiftAggGroup *g);
extern uint64 group_dist_live_bytes(const SiftAggGroup *g);
extern uint64 group_dist_bytes(const SiftAggGroup *g);
extern void group_dist_note_peak(SiftAggGroup *g);
extern void group_dist_free(SiftAggGroup *g);

/* dist.c helpers shared with dist_tiered.c */
extern SiftDistinct *group_dist_dist_of(SiftAggGroup *g, AggSet *set);
extern void group_dist_add_pair(SiftAggGroup *g, AggSet *set, uint32 slot, SiftDistinctKey *k, const SiftAggSlot64 *s, int64 value);
extern void group_dist_row_to_dist(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 r, const SiftAggSlot64 *s);
extern const SiftAggSlot64 **group_dist_slots_by_gid(const SiftSaltedHT *ht);

/* dist_tiered.c */
extern void group_dist_fused_init(SiftAggGroup *g);
extern void group_dist_tiered_rows(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n);
extern void group_dist_fused_group(SiftAggGroup *g, AggSet *set, int f, SiftVec *const *argvec, uint16 n);
extern void group_dist_fused_plain(SiftAggGroup *g, AggSet *set, int f, const SiftBatchSel *bs, SiftVec *const *argvec);
extern void group_dist_fused_group_arms(SiftAggGroup *g, AggSet *set, int f, const SiftVec *v, uint64 arms, uint16 n);
extern void group_dist_fused_plain_arms(SiftAggGroup *g, AggSet *set, int f, const SiftVec *v, uint64 arms,
									   const SiftBatchSel *bs, const uint64 *frows);
extern void group_dist_fused_single(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n);
extern void group_dist_fused_merge_batch(SiftAggGroup *g, AggSet *set, int f, const uint32 *gids, const uint64 *vals, const uint64 *masks,
										 const uint8 *prefix_buf, const uint32 *offs, const uint32 *plens, uint32 n);
extern void group_dist_flush_set(SiftAggGroup *g, AggSet *set);
extern void group_dist_tiered_finish(SiftAggGroup *g, AggSet *set);
/* The counts of the grouped flat set of slot k to the groups of the table, and the set given back; *by_gid is made by the first call that needs it */
extern void group_dist_gflat_emit(SiftAggGroup *g, AggSet *set, int k, const SiftAggSlot64 ***by_gid);
extern void group_dist_tiered_free_set(AggSet *set);
/* the grouped flat sets of a set of keys and the tier of each distinct slot, allocated together (gflat_of, ensure_tiered_arrays) */
extern void group_dist_gflat_free(AggSet *set);
/* The rows of a batch of codes of a part dictionary for distinct aggregate j of a set of keys */
extern void group_dist_dict_rows(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n);
extern void group_dist_dict_pairs_free(SiftAggGroup *g, AggSet *set);
extern uint64 group_dist_tiered_live_bytes(const SiftAggGroup *g, const AggSet *set);

/* group_rec.c: the bulk records of sift_agg_group_bulk_begin. settle: when the group table holds groups too (or K best are asked), the records go to the table; else they are the groups */
extern void group_bulk_settle(SiftAggGroup *g);
extern bool group_bulk_next(SiftAggGroup *g, Datum *values, bool *isnull);
extern uint64 group_bulk_bytes(const SiftAggGroup *g);
extern void group_bulk_free(SiftAggGroup *g);
extern void group_append_key_str(SiftAggGroup *g, const char *p, uint32 len);

extern void group_presize_set(SiftAggGroup *g, AggSet *set);
extern uint64 group_presize_room(const SiftAggGroup *g, const AggSet *set, uint64 max_presize);
extern void group_table_only(SiftAggGroup *g, AggSet *set);

typedef enum SiftCellAggMode
{
	SIFT_CELL_AGG_FILTER = 0,	/* evaluate the aggregate's FILTER clause on cell keys */
	SIFT_CELL_AGG_DIRECT = 1,	/* unfiltered or already filtered by stored conditional stream */
	SIFT_CELL_AGG_SKIP = 2		/* residual FILTER proven empty on this granule */
} SiftCellAggMode;

/* group_cells.c: n cells of a granule (keyvec[i] is key i, one row for each; acc[c * naggs + j] the partial state of aggregate j of cell c) folded into the groups */
extern bool sift_agg_group_takes_cells(const SiftAggGroup *g);
extern void sift_agg_group_merge_cells(SiftAggGroup *g, SiftVec *const *keyvec, const AggAcc *acc, uint16 n);
/* The cells bs keeps, each a row of the batch: keyvec its keys, argvec the columns of the FILTER clauses, which the group evaluates on the cells as on the rows of a batch, and the sets of keys */
extern void sift_agg_group_update_cells(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, const AggAcc *acc);
extern void sift_agg_group_update_cells_prov(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, const AggAcc *acc, uint64 eval_fclause_mask, const uint8 *agg_mode);
/* n rows of the keys with a value of the COUNT(DISTINCT) aggregate agg each */
extern void sift_agg_group_merge_dist(SiftAggGroup *g, int agg, SiftVec *const *keyvec, SiftVec *arg, uint16 n);
/* The distinct values bs keeps for COUNT(DISTINCT) aggregate agg, optionally evaluating FILTER clauses from argvec across every grouping set */
extern void sift_agg_group_update_dist_cells(SiftAggGroup *g, int agg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, bool filters);
extern void sift_agg_group_update_dist_cells_prov(SiftAggGroup *g, int agg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, uint64 eval_fclause_mask);
/* The listed aggregates read the same distinct values, with each aggregate applying its own FILTER. */
extern void sift_agg_group_update_dist_batch(SiftAggGroup *g, const int *aggs, int naggs, const SiftBatchSel *bs,
											 SiftVec *const *keyvec, SiftVec *const *argvec, bool filters);

static inline bool
sift_fsum_fast_bin_ok(uint64 bits, int *bin)
{
	const int	exp = (bits >> 52) & 0x7FF;
	int			top,
				shift;

	if (exp == 0 || exp == 0x7FF)
		return false;
	top = (exp - 1 + 52) / SIFT_AGG_FSUM_BITS;
	shift = top * SIFT_AGG_FSUM_BITS - (exp - 1);
	if ((*bin >= 0 && top != *bin) || (bits & ((UINT64CONST(1) << shift) - 1)) != 0)
		return false;
	*bin = top;
	return true;
}

#endif							/* SIFT_AGG_GROUP_INT_H */

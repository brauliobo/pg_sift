#ifndef SIFT_F2_DERIVED_H
#define SIFT_F2_DERIVED_H

#include "access/amapi.h"
#include "access/reloptions.h"
#include "access/transam.h"
#include "nodes/execnodes.h"

#include "col/col.h"
#include "col/f2/meta.h"
#include "col/f2/cache.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/store/store.h"
#include "core/maint/options.h"
#include "core/f2/fsm/release_guard.h"
#include "core/derived.h"
#include "core/maint/sched.h"
#include "core/subxact.h"

#ifdef SIFT_TESTING
extern uint64 sift_derived_request_keys;
extern uint64 sift_merge_width, sift_link_reused, sift_link_streamed, sift_retired_peak;
extern uint64 sift_test_dirty_plan_builds, sift_test_full_ledger_walks, sift_test_epoch_pages_read;
#endif

typedef enum SiftDerivedRefresh
{
	SIFT_DERIVED_ASYNC = 1,
	SIFT_DERIVED_VACUUM,
	SIFT_DERIVED_MANUAL
} SiftDerivedRefresh;

typedef struct SiftDerivedOptions
{
	SiftMaintOptions maintenance;
	int         delay;
	int         threshold;
	double      scale;
	int         base;
	int         populate;
	int         refresh;
} SiftDerivedOptions;

typedef struct SiftDerivedBase
{
	Relation    rel;
	SiftF2Store *store;
	int16      *leaf;
	Bitmapset  *required;
} SiftDerivedBase;

typedef struct SiftDerivedRecord
{
	SiftDerivedLinkEntry link;
	SiftPartDesc part;
	uint32      granule;
	uint32      payload_slice;	/* SIFT_DERIVED_PAYLOAD_SLICE: low 16 = slot_off, high 16 = span */
	SiftConnStamp lookup_stamp[2];
} SiftDerivedRecord;

static inline bool
sift_derived_is_slice(const SiftDerivedRecord *record)
{
	return (record->link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0;
}

static inline uint32
sift_derived_slice_offset(const SiftDerivedRecord *record)
{
	return sift_derived_is_slice(record) ? (record->payload_slice & UINT32_C(0xFFFF)) : 0;
}

static inline uint32
sift_derived_granule_span(const SiftDerivedRecord *record)
{
	if (record->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD)
		return 1;
	if (sift_derived_is_slice(record))
		return record->payload_slice >> 16;
	return record->part.ngranules;
}

static inline double
sift_derived_part_share(const SiftDerivedRecord *record)
{
	return (double) sift_derived_granule_span(record) / (double) Max(record->part.ngranules, 1);
}

static inline uint32
sift_derived_payload_slot(const SiftDerivedRecord *record, uint32 g)
{
	return sift_derived_slice_offset(record) + (g - record->granule);
}

static inline uint32
sift_derived_payload_base_granule(const SiftDerivedRecord *record)
{
	return record->granule - sift_derived_slice_offset(record);
}

static inline void
sift_derived_set_slice(SiftDerivedRecord *record, uint32 slot_off, uint32 span)
{
	Assert(slot_off <= UINT16_MAX && span >= 1 && span <= UINT16_MAX);
	Assert(slot_off + span <= record->part.ngranules);
	record->link.flags |= SIFT_DERIVED_PAYLOAD_SLICE;
	record->payload_slice = (span << 16) | (slot_off & UINT32_C(0xFFFF));
}

static inline bool
sift_derived_same_payload(const SiftDerivedRecord *a, const SiftDerivedRecord *b)
{
	return a != NULL && b != NULL && a->link.derived_gen != 0 &&
		a->link.derived_gen == b->link.derived_gen &&
		a->part.header_blk == b->part.header_blk;
}

typedef struct SiftDerivedPayloadRange
{
	uint64		source_gen;
	uint64		payload_id;
	uint32		logical_start;
	uint32		physical_start;
	uint32		len;
} SiftDerivedPayloadRange;

static inline SiftDerivedPayloadRange
sift_derived_payload_range(const SiftDerivedRecord *record)
{
	return (SiftDerivedPayloadRange) {
		.source_gen = record->link.src_gen,
		.payload_id = record->link.derived_gen,
		.logical_start = record->granule,
		.physical_start = sift_derived_slice_offset(record),
		.len = sift_derived_granule_span(record)
	};
}

static inline uint32
sift_derived_range_end(SiftDerivedPayloadRange r)
{
	return r.logical_start + r.len;
}

static inline bool
sift_derived_range_contains(SiftDerivedPayloadRange r, uint32 g)
{
	return g >= r.logical_start && g < r.logical_start + r.len;
}

static inline uint32
sift_derived_range_slot(SiftDerivedPayloadRange r, uint32 g)
{
	Assert(sift_derived_range_contains(r, g));
	return r.physical_start + (g - r.logical_start);
}

static inline bool
sift_derived_range_slice(SiftDerivedRecord *record, uint32 sub_start, uint32 sub_len, bool prorate_rows)
{
	const SiftDerivedPayloadRange r = sift_derived_payload_range(record);
	const uint32 new_phys = r.physical_start + (sub_start - r.logical_start);

	if (sub_len == 0 || sub_start < r.logical_start ||
		(uint64) sub_start + sub_len > (uint64) r.logical_start + r.len)
		return false;
	if (sub_start == r.logical_start && sub_len == r.len)
		return true;
	if ((record->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) ||
		r.payload_id == 0 || new_phys > UINT16_MAX || sub_len > UINT16_MAX ||
		(uint64) new_phys + sub_len > record->part.ngranules)
		return false;
	if (prorate_rows)
		record->part.nrows = (record->part.nrows * sub_len) / r.len;
	record->part.ndead = 0;
	record->granule = sub_start;
	sift_derived_set_slice(record, new_phys, sub_len);
	return true;
}

typedef struct SiftDerivedEpoch
{
	uint64		src_gen;
	uint64		dv_gen;
	uint64		ndead;
	uint32		part_id;
	uint32		settled;
} SiftDerivedEpoch;

typedef struct SiftDerivedWatermark
{
	uint64		version;
	BlockNumber head;
	uint32		count;
} SiftDerivedWatermark;

typedef struct SiftDerivedResumeCursor
{
	uint64		src_gen;
	uint32		granule;
	uint32		flags;
} SiftDerivedResumeCursor;

#define SIFT_DERIVED_RESUME_HAS_TARGET  (UINT32_C(1) << 31)
#define SIFT_DERIVED_RESUME_TARGET_MASK UINT32_C(0x7FFFFFFF)

static inline uint64
sift_derived_cursor_target(const SiftDerivedResumeCursor *cursor)
{
	if (cursor->src_gen == 0 || (cursor->flags & SIFT_DERIVED_RESUME_HAS_TARGET) == 0)
		return 0;
	return cursor->src_gen + (uint64) (cursor->flags & SIFT_DERIVED_RESUME_TARGET_MASK);
}

static inline SiftDerivedResumeCursor
sift_derived_cursor_with_target(uint64 src_gen, uint32 granule, uint64 target_gen)
{
	SiftDerivedResumeCursor c = {.src_gen = src_gen, .granule = granule, .flags = 0};

	if (src_gen != 0 && target_gen >= src_gen && target_gen - src_gen <= SIFT_DERIVED_RESUME_TARGET_MASK)
		c.flags = SIFT_DERIVED_RESUME_HAS_TARGET | (uint32) (target_gen - src_gen);
	return c;
}

static inline bool
sift_derived_cursor_after_target(uint64 target_gen, uint64 src_gen)
{
	return target_gen != 0 && src_gen > target_gen;
}

StaticAssertDecl(sizeof(SiftDerivedEpoch) == 32, "SiftDerivedEpoch must be 32 bytes");
StaticAssertDecl(offsetof(SiftDerivedEpoch, src_gen) == 0, "SiftDerivedEpoch.src_gen at offset 0");
StaticAssertDecl(offsetof(SiftDerivedEpoch, dv_gen) == 8, "SiftDerivedEpoch.dv_gen at offset 8");
StaticAssertDecl(offsetof(SiftDerivedEpoch, ndead) == 16, "SiftDerivedEpoch.ndead at offset 16");
StaticAssertDecl(sizeof(SiftDerivedWatermark) == 16, "SiftDerivedWatermark must be 16 bytes");
StaticAssertDecl(offsetof(SiftDerivedWatermark, head) == 8, "SiftDerivedWatermark.head at offset 8");
StaticAssertDecl(sizeof(SiftDerivedResumeCursor) == 16, "SiftDerivedResumeCursor must be 16 bytes");
StaticAssertDecl(offsetof(SiftDerivedResumeCursor, granule) == 8, "SiftDerivedResumeCursor.granule at offset 8");
StaticAssertDecl(offsetof(SiftDerivedRecord, link) == 0, "SiftDerivedRecord.link at offset 0");
StaticAssertDecl(offsetof(SiftDerivedRecord, part) == 32, "SiftDerivedRecord.part at offset 32");
StaticAssertDecl(offsetof(SiftDerivedRecord, granule) == 344, "SiftDerivedRecord.granule at offset 344");

#define SIFT_DERIVED_DIAG_HAS_DIRTY (UINT16_C(1) << 0)

typedef struct SiftDerivedLedger
{
	SiftDerivedLinkHeader header;
	SiftDerivedRecord *records;
	struct SiftDerivedOutput *output;
	struct SiftSpool *input;
#ifdef SIFT_TESTING
	int			legacy;
#endif
	bool directory;
	bool keyed;
	bool v3;
	bool v4;
	bool has_dv;
	bool has_batch_cd;
	bool lookup_certified;
	bool has_diag;
	bool gens_valid;
	bool links_base_rows;
	bool scope_absorbed;		/* the summary of the scope leaves out deleted rows and may count column delta cells (SIFT_F24_SCOPE_ABSORBED) */
	bool epochs_rev;			/* epoch chain uses EPOCH_REV_MAGIC (tail-to-head order) */
	uint16 diag_flags;
	uint16 epoch_levels;		/* V4 CoW B-tree EpochTree height (0 if inline or empty) */
	uint32 diag_dirty_granules;
	uint32 epoch_pages;			/* V4 EpochTree total pages (leaves + internal branches) */
	uint64 epoch_digest;		/* V4 rolling 64-bit hash over validated epochs for O(1) unchanged check */
	uint64 total_slack_bytes;
	BlockNumber root_blk;
	SiftConnStamp certified_lookup[2];
	SiftDerivedWatermark validated;
	SiftDerivedResumeCursor resume;
	uint64      corr_ack_seq;
	uint32      next_slice_id;
	SiftDerivedEpoch *epochs;
	int			epoch_nleaves;
	int		   *epoch_leaf_end;
	struct SiftJournalVerdict *verdict;
	int			nleaves;
	int		   *leaf_end;
	BlockNumber *blocks;
	int         n;
	int         gens;
	int         nblocks;
	int         hint_pos;
	uint64      hint_gen;
	bool        hint_valid;
} SiftDerivedLedger;

typedef struct SiftDerivedBuild
{
	SiftDerivedLedger ledger;
	const SiftDerivedLedger *previous;
	const SiftPlanSnapshot *plan;
	struct SiftDerivedListBuildView *lookup_view;
	void	   *am_state;
	int         capacity;
	uint64      budget;
	struct SiftMemTracker *mem;	/* the share of a participant of a parallel build: measured as each record is appended */
	uint64      publication_cost;
	bool        publication_admitted;
	bool        cow_clean;
	uint64      base_rows_rescanned;
	uint64      copied_rows;
	uint64      carried_rows;
	uint64      reused_batches;
	uint64      rebuilt_batches;
	uint64      written_bytes;
	uint64      source_written_bytes;
	struct SiftU64Set *seen_payloads;
	const struct SiftU64Set *unchanged;	/* the generations of the sources whose epoch did not change since the last complete refresh */
	SiftDerivedTrigger trigger;
	uint64      granules_read;
	uint64      scan_cap;
	uint64      scanned_bytes;
	uint64      progress_rows;
	const uint64 *plan_dirty_bits;
	SiftDerivedEpoch *settled;
	uint32      nsettled;
	uint32      resume_granule;
	uint32      yield_granule;
	bool        yielded;
	bool        no_yield;
	bool        report_progress;
	bool        partial_step;
	bool        global_member_invalidated;
	bool        checked_missing_prev;
	bool        has_missing_prev;
	int         repacked_global_delta;
	SiftUncommittedGuard guard;
} SiftDerivedBuild;

typedef struct SiftDerivedSourcePart
{
	SiftPartDesc part;
	uint32      part_id;
	bool        patched;
	bool        reuse;
	bool        unchanged;	/* its epoch is the one the last complete refresh validated */
} SiftDerivedSourcePart;

extern bool sift_derived_schedule(Relation heap, Relation index, const SiftDerivedBase *base,
								  const IndexInfo *info, SiftDerivedBuild *build);
extern int	sift_derived_refresh_max_workers(Relation heap, Relation index);
extern bool sift_derived_parallel_build(Relation heap, Relation index, const SiftDerivedBase *base, const IndexInfo *info,
										const SiftDerivedSourcePart *parts, int n, const void *spec, SiftDerivedBuild *build);
struct SiftDerivedDirtyPlan;
extern bool sift_derived_parallel_refresh(Relation heap, Relation index, const SiftDerivedBase *base,
										  const SiftDerivedLedger *previous, const void *spec,
										  const struct SiftDerivedDirtyPlan *dplan, uint64 cap, bool building, SiftMaintPhase phase,
										  SiftDerivedBuild *build, bool *more,
										  SiftDerivedResumeCursor *next_cursor, bool *did_work,
										  uint16 *defer_reasons);
#define SIFT_DERIVED_PART_ID 1
#define SIFT_DERIVED_CONTRIB_GEN_BASE (UINT64_C(1) << 62)
#define SIFT_DERIVED_GLOBAL_GEN UINT64_MAX
#define SIFT_SCOPE_STAGING_SRC_GEN (SIFT_DERIVED_GLOBAL_GEN - 1)
#define SIFT_LOOKUP_ROUTE_SRC_GEN (SIFT_DERIVED_GLOBAL_GEN - 2)
#define SIFT_LOOKUP_ROUTE_MAX_LEAVES 64
#define SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN (SIFT_LOOKUP_ROUTE_SRC_GEN - SIFT_LOOKUP_ROUTE_MAX_LEAVES + 1)

static inline bool
sift_lookup_route_gen(uint64 gen)
{
	return gen >= SIFT_LOOKUP_ROUTE_FIRST_SRC_GEN && gen <= SIFT_LOOKUP_ROUTE_SRC_GEN;
}

static inline bool
sift_derived_is_synthetic_gen(uint64 gen)
{
	return gen >= SIFT_DERIVED_CONTRIB_GEN_BASE;
}

static inline bool
sift_derived_is_contrib_node(const SiftDerivedRecord *r)
{
	return r != NULL && (r->link.flags & SIFT_DERIVED_CONTRIB_NODE) != 0;
}

typedef struct SiftDerivedOps
{
	SiftAmKind	kind;
	amoptions_function options;
	bool        ordered;
	bool        include;
	bool        parallel;
	const char *(*base_error)(Relation heap, Relation index, const SiftDerivedBase *base);
	bool		(*allow_parallel)(const void *spec);
	bool        (*covers)(Relation index, const SiftDerivedBase *base);
	bool        (*validate)(Relation index, const SiftDerivedBase *base, bool creating);
	void        (*prepare_build)(Relation heap, Relation index, const IndexInfo *info);
	void        (*prepare_concurrent_scan)(Relation heap, Relation index);
	void	   *(*prepare)(Relation heap, Relation index, const SiftDerivedBase *base, bool creating);
	void		(*build_part)(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec,
							  const SiftDerivedSourcePart *source, SiftDerivedBuild *build);
	bool		(*reuse_part)(Relation index, const SiftDerivedSourcePart *source, const SiftDerivedRecord *old);
	bool		(*check_source)(Relation index, const SiftDerivedBase *base, const SiftDerivedRecord *old, struct SiftJournalVerdict *verdict);
	bool		(*merge_part)(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec, const SiftDerivedSourcePart *part,
							  const SiftDerivedLedger *previous, SiftDerivedBuild *build);
	void		(*finish)(Relation index, const void *spec, const SiftDerivedLedger *previous, SiftDerivedBuild *build);
	bool        (*refresh_needed)(Relation base, Relation index, const SiftDerivedLedger *previous, bool for_refresh);
	SiftMaintStep (*build)(Relation heap, Relation index, const SiftDerivedBase *base, const SiftDerivedLedger *previous,
						 const SiftPlanSnapshot *plan, SiftDerivedBuild *build, const IndexInfo *info, uint64 cap);
	void		(*hash_options)(Relation index, StringInfo spec);
	uint64		(*col_delta_bloom)(const void *spec);
	bool		(*relocate_tail)(Relation index, const SiftDerivedLedger *previous, struct SiftUncommittedGuard *guard, uint64 skip_gen_from);
} SiftDerivedOps;

#define SIFT_DERIVED_RELOPTS(type, member) \
	SIFT_MAINT_RELOPTS, \
	{"refresh_delay", RELOPT_TYPE_INT, offsetof(type, member.delay)}, \
	{"refresh_threshold", RELOPT_TYPE_INT, offsetof(type, member.threshold)}, \
	{"refresh_scale_factor", RELOPT_TYPE_REAL, offsetof(type, member.scale)}, \
	{"base", RELOPT_TYPE_STRING, offsetof(type, member.base)}, \
	{"populate", RELOPT_TYPE_ENUM, offsetof(type, member.populate)}, \
	{"refresh", RELOPT_TYPE_ENUM, offsetof(type, member.refresh)}

extern const SiftDerivedOps sift_proj_derived_ops;
extern const SiftDerivedOps sift_scope_derived_ops;
extern bool sift_scope_am_delta_only(Relation base, Relation index, const SiftDerivedLedger *ledger, const SiftPlanSnapshot *plan);
extern bool sift_scope_am_pairs_changed_nowait(Relation index, const SiftDerivedLedger *ledger);
extern bool sift_scope_am_replay_lineage(Relation heap, Relation index, const SiftDerivedBase *base,
										 SiftDerivedBuild *build, SiftPartDesc *superseded);
extern void sift_scope_am_release_superseded(Relation index, const SiftPartDesc *old_root, const SiftPartDesc *new_root);
extern const SiftDerivedOps *sift_derived_ops(Relation index);
extern bytea *sift_derived_parse_options(Datum opts, bool validate, relopt_kind kind, int size, const relopt_parse_elt *tab, int n);
extern SiftRefreshPolicy sift_derived_policy(Relation index, uint64 live, uint64 dirty);
extern relopt_kind sift_derived_register_options(void);
extern uint32 sift_derived_part_id(Relation index);
typedef struct SiftDerivedPredicate
{
	EState     *estate;
	ExprContext *context;
	ExprState  *qual;
	TupleTableSlot *slot;
	Bitmapset  *attrs;
} SiftDerivedPredicate;

extern Datum sift_derived_scalar_datum(const SiftF2Store *store, Form_pg_attribute att, int leaf, SiftCell cell, MemoryContext cx);
extern SiftDerivedPredicate sift_derived_predicate_begin(Relation heap, List *quals);
extern bool sift_derived_predicate_pass(const SiftDerivedPredicate *p, const SiftDerivedBase *base, const SiftRowBuf *rows, int r, bool *unknown);
extern void sift_derived_predicate_end(SiftDerivedPredicate *p);
extern void sift_derived_append(SiftDerivedBuild *build, const SiftDerivedRecord *record);
extern void sift_derived_append_carried(SiftDerivedBuild *build, const SiftDerivedRecord *record);
extern bool sift_derived_track_payload_gen(SiftDerivedBuild *build, uint64 gen);
extern void sift_derived_retain_superseded(Relation base_rel, const SiftDerivedLedger *previous, SiftDerivedBuild *build,
										   struct SiftSpool *pending);
extern SiftAmKind sift_derived_kind(Oid am);
extern IndexAmRoutine *sift_derived_routine(const SiftDerivedOps *ops);
extern List *sift_derived_base_names(const char *name);
extern const char *sift_derived_base_name(Relation index);
extern bool sift_derived_async_build(Relation index);
extern SiftDerivedRefresh sift_derived_refresh_mode(Relation index);

extern SiftDerivedBase sift_derived_base_of(Relation heap, Relation index, Relation rel, SiftF2Store *store);
extern void sift_derived_note_unusable(Relation index, const SiftDerivedBase *base,
									  const SiftDerivedLinkHeader *header, const char *arm);
extern SiftDerivedBase sift_derived_bind(Relation heap, Relation index);
extern bool sift_derived_base_quarantined(Relation heap, Relation index);
extern SiftDerivedBase sift_derived_bound(Relation heap, Relation index, Relation rel);
extern Oid sift_derived_named_base(Relation heap, const char *name);
extern Oid sift_derived_partition_base(Oid base, Relation heap);
extern SiftDerivedBase sift_derived_choose_base(Relation heap, Relation index, List *exclude, bool required, bool building);
extern void sift_derived_depend(Relation index, Oid old, Relation base);
extern void sift_derived_base_close(SiftDerivedBase *base, Relation heap);
extern SiftDerivedLinkHeader sift_derived_identity(const SiftDerivedBase *base, Relation index);
extern bool sift_derived_same_base(const SiftDerivedLinkHeader *a, const SiftDerivedLinkHeader *b);
extern bool sift_derived_ledger_first(Relation index, const SiftColMetaPageData *meta, SiftDerivedLinkHeader *header,
									  SiftDerivedRecord *first);
extern bool sift_derived_scope_root(Relation index, const SiftColMetaPageData *meta, SiftDerivedLinkHeader *header, SiftDerivedRecord *root);
extern void sift_derived_ledger_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only);
extern uint64 sift_derived_ledger_write_cost(Relation index, const SiftDerivedLedger *previous);
extern void sift_derived_ledger_write(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, SiftUncommittedGuard *parts);
extern void sift_derived_ledger_write_below(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, SiftUncommittedGuard *parts, BlockNumber below);
extern void sift_derived_retire_push(Relation index, SiftExtent *batch, int *nbatch, const SiftExtent *ext, int n, FullTransactionId horizon);
extern BlockNumber sift_derived_part_hi_block(const SiftPart *p);
extern bool sift_derived_part_touches_tail(const SiftPart *p, BlockNumber cut, uint64 *pwant);
extern SiftExtent *sift_derived_tail_take_extents(const SiftExtent *to, int nto, int *to_at, uint32 *to_used, uint64 pwant, int *pnto);
extern bool sift_derived_tail_cut(Relation index, const SiftDerivedLedger *previous, BlockNumber hw, BlockNumber *cut_out);
extern bool sift_derived_move_idle_tail(Relation index, const SiftDerivedLedger *previous, SiftUncommittedGuard *guard, uint64 skip_gen_from);
#define SIFT_DERIVED_PRE_BLOAT_PCT	25

typedef struct SiftDerivedPreReclaim
{
	bool		clean;
	bool		bloated;
	bool		quarantined_bloat;
} SiftDerivedPreReclaim;

extern bool sift_derived_reclaim_due(Relation index);
extern SiftDerivedPreReclaim sift_derived_reclaim_pre(Relation index, BlockNumber blocks, bool is_preagg);
extern bool sift_derived_fresh_tail(Relation index, BlockNumber blocks_before, SiftColMetaPageData *meta_out);
extern void sift_derived_ledger_account_part(SiftDerivedLedger *ledger, const SiftDerivedRecord *r, bool add);
extern bool sift_derived_cert_changed(const SiftDerivedLedger *next, const SiftDerivedLedger *prev);
extern bool sift_derived_next_record(const SiftDerivedLedger *ledger, uint64 gen, int *pos, SiftDerivedRecord *record);
extern const SiftDerivedRecord *sift_derived_record(const SiftDerivedLedger *ledger, uint64 src_gen);
extern const SiftDerivedRecord *sift_derived_granule_record(const SiftDerivedLedger *ledger, uint64 src_gen, uint32 g);
extern SiftDerivedRecord *sift_derived_get(const SiftDerivedLedger *ledger, int i, SiftDerivedRecord *r);
extern int sift_derived_lower(const SiftDerivedLedger *ledger, uint64 gen);
extern int sift_derived_record_cmp(const SiftDerivedLedger *ledger, const SiftDerivedRecord *a, const SiftDerivedRecord *b);

typedef struct SiftDerivedRangeIter
{
	const SiftDerivedLedger *ledger;
	uint64		source_gen;
	int			pos;
	SiftDerivedRecord record;
	SiftDerivedPayloadRange range;
} SiftDerivedRangeIter;

static inline void
sift_derived_range_iter_init(SiftDerivedRangeIter *it, const SiftDerivedLedger *ledger, uint64 source_gen)
{
	it->ledger = ledger;
	it->source_gen = source_gen;
	it->pos = ledger != NULL ? sift_derived_lower(ledger, source_gen) : 0;
}

static inline bool
sift_derived_range_iter_next(SiftDerivedRangeIter *it)
{
	if (it->ledger == NULL || !sift_derived_next_record(it->ledger, it->source_gen, &it->pos, &it->record))
		return false;
	it->range = sift_derived_payload_range(&it->record);
	return true;
}

/* Distinct payload ids tracked before forcing a repack. */
#define SIFT_DERIVED_MAX_PAYLOAD_LEVELS 64

typedef struct SiftDerivedRepackSet
{
	uint64		pids[SIFT_DERIVED_MAX_PAYLOAD_LEVELS];
	int			n;
	bool		all;
} SiftDerivedRepackSet;

static inline bool
sift_derived_repack_contains(const SiftDerivedRepackSet *set, uint64 pid)
{
	if (set->all)
		return true;
	for (int i = 0; i < set->n; i++)
		if (set->pids[i] == pid)
			return true;
	return false;
}

/* Repack once shadowed payload reaches SIFT_PREAGG_DEAD_PCT (15%) of backing payload. */
static inline bool
sift_derived_part_repack_payloads(const SiftDerivedLedger *previous, uint64 part_gen, SiftDerivedRepackSet *out)
{
	SiftDerivedRangeIter it;
	struct
	{
		uint64		pid;
		uint64		total;
		uint64		live;
	} seen[SIFT_DERIVED_MAX_PAYLOAD_LEVELS];
	int			nseen = 0;
	int			nrecs = 0;
	uint64		total = 0;
	uint64		live = 0;

	if (out != NULL)
	{
		out->n = 0;
		out->all = false;
	}
	if (previous == NULL)
		return false;
	sift_derived_range_iter_init(&it, previous, part_gen);
	while (sift_derived_range_iter_next(&it))
	{
		const uint64 pid = it.range.payload_id;
		const uint64 rec_total = (uint64) it.record.part.ngranules;
		const uint64 rec_live = (uint64) it.range.len;
		int			i;

		if (pid == 0 || rec_total == 0)
			continue;
		nrecs++;
		for (i = 0; i < nseen; i++)
		{
			if (seen[i].pid == pid)
			{
				seen[i].live += rec_live;
				break;
			}
		}
		if (i == nseen)
		{
			if (nseen == (int) lengthof(seen))
			{
				if (out != NULL)
					out->all = true;
				return true;
			}
			seen[nseen].pid = pid;
			seen[nseen].total = rec_total;
			seen[nseen].live = rec_live;
			nseen++;
		}
	}
	for (int i = 0; i < nseen; i++)
	{
		total += seen[i].total;
		live += seen[i].live < seen[i].total ? seen[i].live : seen[i].total;
		if (out != NULL && seen[i].live < seen[i].total && out->n < (int) lengthof(out->pids))
			out->pids[out->n++] = seen[i].pid;
	}
	if (live == 0 || (total - live) * 100 < live * SIFT_PREAGG_DEAD_PCT)
	{
		if (out != NULL)
			out->n = 0;
		return false;
	}
	/*
	 * Consolidate unshadowed slices too once a repacking payload has been split
	 * into non-contiguous slices across other payloads (nrecs > nseen), or slice
	 * count exceeds half the dead-pct bound or half the live granules.
	 */
	if (out != NULL &&
		(nrecs > nseen ||
		 nrecs * 2 > (100 + SIFT_PREAGG_DEAD_PCT - 1) / SIFT_PREAGG_DEAD_PCT + 1 ||
		 (uint64) nrecs * 2 >= live))
		out->all = true;
	return true;
}

static inline bool
sift_derived_part_needs_repack(const SiftDerivedLedger *previous, uint64 part_gen)
{
	return sift_derived_part_repack_payloads(previous, part_gen, NULL);
}

extern bool sift_derived_wants_restart(Relation index);
extern bool sift_derived_needs_refresh(Relation heap, Relation index);
extern bool sift_derived_has_preagg(Relation base);
struct SiftTblVis;
extern bool sift_derived_same_records(const SiftDerivedLedger *a, const SiftDerivedLedger *b);
extern uint64 sift_derived_step_cap(uint64 budget, bool building, bool has_build, bool budgeted, bool is_global);
extern bool sift_derived_budget_hit(const SiftDerivedBuild *build);
extern bool sift_derived_budget_yield(SiftDerivedBuild *build, uint32 next_granule);
extern void sift_derived_progress_rows(SiftDerivedBuild *build, uint64 rows);
extern void sift_derived_progress_copied(SiftDerivedBuild *build, uint64 rows);
extern void sift_derived_progress_carried(SiftDerivedBuild *build, uint64 rows);
extern bool sift_derived_cursor_before(const SiftDerivedResumeCursor *cursor, uint64 src_gen);
extern void sift_derived_carry_records(const SiftDerivedLedger *previous, const SiftDerivedSourcePart *s,
									   int *pos, SiftDerivedBuild *build);
extern bool sift_derived_copy_granule_prefix(Relation index, const SiftDerivedOps *ops, const SiftDerivedSourcePart *s,
											 const SiftDerivedLedger *previous, uint32 limit, SiftDerivedBuild *build, bool *stale);
extern void sift_derived_copy_granule_suffix(const SiftDerivedLedger *previous, uint64 src_gen, uint32 from, SiftDerivedBuild *build);
extern void sift_derived_finish_source(const SiftDerivedOps *ops, const SiftDerivedSourcePart *s,
									   const SiftDerivedLedger *previous, const SiftDerivedRecord *old,
									   SiftDerivedBuild *build, uint64 before_bytes, uint64 before_scanned,
									   bool merged, SiftDerivedResumeCursor *next_cursor, bool *yielded, bool *more);
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_derived_change_audit;
#endif
extern struct SiftBlockSort *sift_derived_sources(Relation base, const SiftPlanSnapshot *plan, uint64 att_bloom, uint64 budget,
												   const struct SiftU64Set *unchanged);
extern int sift_derived_ledger_gens(const SiftDerivedLedger *ledger);
extern void sift_derived_epoch_add(SiftDerivedLedger *ledger, uint32 part_id, const SiftPartDesc *part);
extern int sift_derived_epoch_cmp(const void *a, const void *b);
extern int	sift_derived_epoch_pages(uint32 n);
extern void sift_derived_preserve_validated(SiftDerivedLedger *next, const SiftDerivedLedger *previous, bool same,
											 SiftDerivedEpoch *settled, uint32 nsettled);
extern SiftDerivedEpoch sift_derived_epoch_of(uint32 part_id, const SiftPartDesc *part);

static inline bool
sift_derived_meta_has_dir(const SiftColMetaPageData *meta)
{
	return (meta->common.compat_flags & (SIFT_F21_PREAGG_GRANULE_DIR | SIFT_F23_DERIVED_DIR_V3 | SIFT_F25_DERIVED_EPOCH_TREE)) != 0;
}
extern bool sift_derived_epochs_sufficient(Relation index, const SiftDerivedOps *ops,
										   const SiftColMetaPageData *meta, const SiftDerivedLedger *ledger);
extern bool sift_derived_source_current(Relation index, const SiftDerivedBase *base, const SiftDerivedOps *ops, const SiftDerivedLedger *ledger,
										const SiftDerivedSourcePart *source, const SiftDerivedRecord *old,
										const SiftDerivedBase *cd_base, const SiftPlanSnapshot *plan, const void *spec);
extern bool sift_derived_source_checked(Relation index, const SiftDerivedBase *base, const SiftDerivedOps *ops, const SiftDerivedLedger *ledger,
										const SiftDerivedSourcePart *source, const SiftDerivedRecord *old,
										const SiftDerivedBase *cd_base, const SiftPlanSnapshot *plan, const void *spec);
extern SiftDerivedSourcePart sift_derived_source_part(Relation base, const struct SiftPlanSnapshot *plan, int i,
													  const SiftPartDesc *part, uint64 att_bloom, struct SiftTblVis *vis);
extern bool sift_derived_track_col_delta(const SiftDerivedOps *ops);
static inline uint64
sift_derived_col_delta_bloom(const SiftDerivedOps *ops, const void *spec)
{
	return ops->col_delta_bloom != NULL && spec != NULL ? ops->col_delta_bloom(spec) : 0;
}
extern bool sift_derived_refresh(Relation heap, Relation index, const SiftDerivedBase *base, bool populate, const IndexInfo *info, SiftMaintStep *step);
extern bool sift_derived_quarantine_guard(Relation index, SiftSubxactFn fn, void *arg,
										  MemoryContext run_cx, const char *what);

#define SIFT_DERIVED_LOOKUP_STAMPS (UINT32_C(1) << 9)

static inline void
sift_derived_certify_lookup(SiftDerivedRecord *record, const SiftConnStamp stamps[2])
{
	record->link.flags |= SIFT_DERIVED_LOOKUP_STAMPS;
	memcpy(record->lookup_stamp, stamps, sizeof(record->lookup_stamp));
}

static inline void
sift_conn_stamp_apply_cert(const SiftConnStamp *cert, SiftConnStamp *cur, bool replace)
{
	if (replace || (cur->lineage == cert->lineage && TransactionIdPrecedes(cur->xmin, cert->xmin)))
		*cur = *cert;
}

static inline void
sift_derived_apply_lookup_cert(const SiftDerivedLedger *ledger, const SiftDerivedRecord *record,
							   SiftConnStamp *entity_stamp, SiftConnStamp *lookup_stamp)
{
	if (ledger != NULL && ledger->lookup_certified)
	{
		const bool	full = ledger->header.synced_base_manifest_version != 0;

		sift_conn_stamp_apply_cert(&ledger->certified_lookup[0], entity_stamp, full);
		sift_conn_stamp_apply_cert(&ledger->certified_lookup[1], lookup_stamp, full);
	}
	if (record != NULL && (record->link.flags & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_LOOKUP_STAMPS)))
	{
		const bool	full = ledger == NULL || !ledger->lookup_certified;

		sift_conn_stamp_apply_cert(&record->lookup_stamp[0], entity_stamp, full);
		sift_conn_stamp_apply_cert(&record->lookup_stamp[1], lookup_stamp, full);
	}
}

/*
 * Effective dirty-row count for a dirty unit (part or scope impact):
 * dead-row delta alone misses col_delta updates, lookup churn, and pairs
 * churn, so non-dead dirtiness contributes its affected/candidate rows.
 */
static inline uint64
sift_derived_dirty_rows(uint64 dead_rows, uint64 affected_rows, bool has_non_dead_dirty)
{
	return has_non_dead_dirty ? Max(dead_rows, affected_rows) : dead_rows;
}

#endif

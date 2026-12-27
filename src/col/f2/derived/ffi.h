#ifndef SIFT_COL_F2_DERIVED_FFI_H
#define SIFT_COL_F2_DERIVED_FFI_H
#include "col/f2/ffi.h"
#include "table/f2/ffi.h"
#include "access/amapi.h"
#include "access/reloptions.h"
#include "access/transam.h"
#include "nodes/execnodes.h"
#include "col/col.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/store/store.h"
#include "core/maint/ffi.h"
#include "core/f2/fsm/ffi.h"
#include "core/scan_types.h"
#include "core/maint/sched.h"
#include "core/sift_rs_ffi.h"
#include "core/ffi.h"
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
typedef struct SiftDerivedLedger
{
	SiftDerivedLinkHeader header;
	SiftDerivedRecord *records;
	struct SiftDerivedOutput *output;
	struct SiftSpool *input;
	int			legacy;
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
extern bytea *sift_derived_parse_options(Datum opts, bool validate, relopt_kind kind, int size, const relopt_parse_elt *tab, int n);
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
extern SiftAmKind sift_derived_kind(Oid am);
extern IndexAmRoutine *sift_derived_routine(const SiftDerivedOps *ops);
extern SiftDerivedBase sift_derived_base_of(Relation heap, Relation index, Relation rel, SiftF2Store *store);
extern void sift_derived_note_unusable(Relation index, const SiftDerivedBase *base,
									  const SiftDerivedLinkHeader *header, const char *arm);
extern SiftDerivedBase sift_derived_bind(Relation heap, Relation index);
extern SiftDerivedBase sift_derived_bound(Relation heap, Relation index, Relation rel);
extern void sift_derived_base_close(SiftDerivedBase *base, Relation heap);
extern SiftDerivedLinkHeader sift_derived_identity(const SiftDerivedBase *base, Relation index);
extern bool sift_derived_same_base(const SiftDerivedLinkHeader *a, const SiftDerivedLinkHeader *b);
extern void sift_derived_ledger_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only);
extern void sift_derived_ledger_write(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, SiftUncommittedGuard *parts);
extern bool sift_derived_move_idle_tail(Relation index, const SiftDerivedLedger *previous, SiftUncommittedGuard *guard, uint64 skip_gen_from);
extern bool sift_derived_next_record(const SiftDerivedLedger *ledger, uint64 gen, int *pos, SiftDerivedRecord *record);
extern const SiftDerivedRecord *sift_derived_record(const SiftDerivedLedger *ledger, uint64 src_gen);
extern SiftDerivedRecord *sift_derived_get(const SiftDerivedLedger *ledger, int i, SiftDerivedRecord *r);
extern int sift_derived_lower(const SiftDerivedLedger *ledger, uint64 gen);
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
#define SIFT_DERIVED_MAX_PAYLOAD_LEVELS 64
typedef struct SiftDerivedRepackSet
{
	uint64		pids[SIFT_DERIVED_MAX_PAYLOAD_LEVELS];
	int			n;
	bool		all;
} SiftDerivedRepackSet;
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_derived_change_audit;
#endif
extern bool sift_derived_quarantine_guard(Relation index, SiftSubxactFn fn, void *arg,
										  MemoryContext run_cx, const char *what);
#include "core/host.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/f2/manifest/manifest.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/part/ffi.h"
#include "col/f2/del/pend.h"
#include "col/f2/vacuum/ffi.h"
#define SIFT_PROJ_MAX_COLS		32
#define SIFT_PROJ_NAME_LEN		NAMEDATALEN
#define SIFT_PROJ_PART_ID		1
typedef struct SiftProjLink
{
	uint64		src_gen;
	uint64		proj_gen;
	uint64		src_dv_gen;
	uint32		src_ndead;
	uint32		flags;
} SiftProjLink;
typedef struct SiftProjParts
{
	SiftPartDesc *parts;
	int			nparts;
	SiftProjLink *links;
	int			nlinks;
} SiftProjParts;
typedef struct SiftProjColumn
{
	const char *name;
	SiftCellKind kind;
	uint8		scale;
	bool		numeric;
	bool		boolean;
	bool		usable;
} SiftProjColumn;
typedef struct SiftProjColumns
{
	int			n;
	const SiftProjColumn *col;
} SiftProjColumns;
typedef struct SiftProjKey
{
	int16		leaf;
	bool		desc;
	bool		nulls_first;
	bool		notnull;
} SiftProjKey;
typedef struct SiftProjSpec
{
	int			nkeys;
	SiftProjKey key[SIFT_PROJ_MAX_COLS];
	bool		all_columns;
	int			ninclude;
	int16		include[SIFT_PROJ_MAX_COLS];
} SiftProjSpec;
typedef struct SiftProjLayoutCol
{
	uint8		role;
	SiftCellKind kind;
	int16		leaf;
} SiftProjLayoutCol;
#define SIFT_PROJ_LAYOUT_MAX	(4 * SIFT_PROJ_MAX_COLS + 2)
typedef enum SiftProjServe
{
	SPS_BASE = 0,
	SPS_EXACT,
	SPS_OVERLAY
} SiftProjServe;
typedef enum SiftProjWhy
{
	SPW_SERVED = 0,
	SPW_NO_LINK,
	SPW_NOT_SETTLED,
	SPW_DV_CHANGED,
	SPW_COL_DELTA,
	SPW_WHERE_EXC
} SiftProjWhy;
typedef enum SiftProjHostVis
{
	SPV_UNSETTLED = 0,
	SPV_CLEAN,
	SPV_SETTLED_DV,
	SPV_LIVE_DV,
	SPV_SORT_INS_SETTLED
} SiftProjHostVis;
typedef struct SiftProjServeIn
{
	const SiftPartDesc *base;
	const SiftProjLink *link;
	SiftProjHostVis vis;
	bool		part_has_pend;
	uint64		col_delta_bloom;
	uint64		proj_att_bloom;
	uint64		proj_key_bloom;	/* sort keys only: a patch of one of them sends the part to the base */
} SiftProjServeIn;
typedef struct SiftProjPartServe
{
	uint8		serve;
	uint8		why;
	uint64		proj_gen;
} SiftProjPartServe;
extern SiftProjPartServe sift_proj_serve_part(const SiftProjServeIn *in);
struct SiftF2Store;
extern SiftProjColumns sift_proj_columns_of_store(Relation rel, const struct SiftF2Store *store);
typedef struct SiftProjPartSpec
{
	SiftPartSpec spec;
	int			nlay;
	SiftProjLayoutCol lay[SIFT_PROJ_LAYOUT_MAX];
	SiftCellKind kinds[SIFT_PROJ_LAYOUT_MAX];
	uint8		hints[SIFT_PROJ_LAYOUT_MAX];
	uint8		scales[SIFT_PROJ_LAYOUT_MAX];
	uint16		sort[SIFT_KEY_ORDER_MAX];
} SiftProjPartSpec;
extern void sift_proj_part_spec(const struct SiftF2Store *store, const SiftProjSpec *s, const SiftProjColumns *cols, SiftProjPartSpec *out);
typedef struct SiftProjCursor SiftProjCursor;
typedef struct SiftProjRead SiftProjRead;
extern SiftProjRead *sift_proj_read_open(Relation rel, const SiftPartDesc *d, uint32 part_id);
extern SiftProjCursor *sift_proj_cursor_on(SiftProjRead *read, const SiftPartSpec *spec, bool dead_only);
extern bool sift_proj_cursor_next(SiftProjCursor *c, const SiftRowBuf **rows, int *r);
extern void sift_proj_cursor_close(SiftProjCursor *c);
struct SiftKeySpec;
struct SiftKeyPlan;
extern bool sift_proj_cursor_seek(SiftProjCursor *c, const struct SiftKeySpec *ks, const struct SiftKeyPlan *plan);
extern void sift_proj_cursor_progressive(SiftProjCursor *c);
/* What the host knows of a part's visibility before it asks the rules: the inserters, the deletion vector, and for a sift_col the heap blocks of the part that are not all-visible */
typedef struct SiftProjVisIn
{
	bool		inserts_settled;	/* every inserter committed and older than the snapshot (sift_vis_part_inserts_settled) */
	bool		has_dv;
	bool		dv_settled;			/* every deleter of the vector committed and older than the snapshot */
	bool		heap_host;			/* a sift_col: the heap decides the rows the part cannot */
	bool		sort_kind;
	bool		has_envelope;		/* the part has an address range (tid_max != 0) */
	bool		dirty_vm;		/* heap_host and AGG: the address range includes a heap block that is not all-visible */
} SiftProjVisIn;
extern SiftProjHostVis sift_proj_vis_class(const SiftProjVisIn *in);
extern SiftColValue sift_derived_cell_value(const SiftCell *cell, int kind);
typedef struct SiftDerivedOutput
{
	struct SiftSpool *records;
	struct SiftBlockSort *sort;
	struct SiftSpool *pending;
	int			written;
	uint64 last_gen;
	bool lookup_refs;
	bool has_slices;
	bool has_contrib_nodes;
} SiftDerivedOutput;
typedef struct SiftDerivedCursor SiftDerivedCursor;
extern SiftDerivedCursor *sift_derived_cursor_open(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger);
extern const SiftDerivedRecord *sift_derived_cursor_find(SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger,
														uint64 gen, uint32 granule, bool baseline);
extern void sift_derived_dir_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only,
								  SiftDerivedRecord *first);
struct SiftU64Set;
extern bool sift_derived_proj_spec(Relation index, const SiftDerivedBase *base, const SiftProjColumns *cols, SiftProjSpec *spec, bool creating);
#define KEYED_LINK_MODE			0x80
#define HAS_DV_LINK_MODE		0x40
#define RESUME_LINK_MODE		0x20
#define HAS_LOOKUP_CERT_MODE	0x10
StaticAssertDecl((HAS_LOOKUP_CERT_MODE & (KEYED_LINK_MODE | HAS_DV_LINK_MODE | RESUME_LINK_MODE)) == 0,
				 "lookup certification requires a distinct directory flag");
#define LOOKUP_CERT_BYTES		(2 * sizeof(SiftConnStamp))
typedef struct GranuleDirPage
{
	uint32		magic;
	uint16		level;
	uint16		n;
	uint32		crc32c;
	uint32		ordinal;
	SiftDerivedLinkHeader root;
	char		entries[FLEXIBLE_ARRAY_MEMBER];
} GranuleDirPage;
typedef struct DerivedBranchEntry
{
	uint64		max_src_gen;
	uint64		max_subkey;
	BlockNumber child_blk;
	uint32		subtree_records;
} DerivedBranchEntry;
typedef struct DerivedRootV3
{
	SiftDerivedWatermark	validated;
	SiftDerivedResumeCursor resume;
	SiftConnStamp			certified_lookup[2];
	uint32					flags;
	uint32					next_slice_id;
	uint64					corr_ack_seq;
	uint64					total_slack_bytes;
	uint32					diag_version;
	uint32					diag_dirty_granules;
} DerivedRootV3;
typedef struct DerivedRootV4
{
	DerivedRootV3			v3;
	uint64					epoch_digest;
	uint16					epoch_levels;
	uint16					v4_flags;
	uint32					epoch_pages;
} DerivedRootV4;
typedef struct DerivedV4LeafHeader
{
	uint16					ncompact;
	uint16					nfull;
	uint16					nstamps;
	uint16					flags;
} DerivedV4LeafHeader;
typedef struct SiftDerivedSliceRecord
{
	uint64					src_gen;
	uint64					derived_gen;
	uint64					src_dv_gen;
	uint32					src_ndead;
	uint32					flags;
	uint32					granule;
	uint32					payload_slice;
	uint32					nrows_lo;
	uint16					part_slot;
	uint16					slice_flags;
} SiftDerivedSliceRecord;
typedef struct DerivedCompactPart
{
	BlockNumber				header_blk;
	uint32					nbytes;
	uint16					ngranules;
	uint16					section_flags;
	uint16					flags;
	uint8					level;
	uint8					ext_flags;
} DerivedCompactPart;
StaticAssertDecl(sizeof(SiftDerivedRecord) == 384, "granule directory record must be 384 bytes");
StaticAssertDecl(sizeof(DerivedBranchEntry) == 24, "DerivedBranchEntry must be 24 bytes");
StaticAssertDecl(sizeof(DerivedRootV3) == 96, "DerivedRootV3 must be 96 bytes");
StaticAssertDecl(sizeof(DerivedRootV4) == 112, "DerivedRootV4 must be 112 bytes");
StaticAssertDecl(sizeof(DerivedV4LeafHeader) == 8, "DerivedV4LeafHeader must be 8 bytes");
StaticAssertDecl(sizeof(SiftDerivedSliceRecord) == 48, "SiftDerivedSliceRecord must be 48 bytes");
StaticAssertDecl(sizeof(DerivedCompactPart) == 16, "DerivedCompactPart must be 16 bytes");
StaticAssertDecl(offsetof(GranuleDirPage, crc32c) == SIFT_PAGE_CRC_OFF, "granule directory CRC offset");
#define DIR_HEADER			offsetof(GranuleDirPage, entries)
#define LEAF_CAP			((SIFT_PAGE_PAYLOAD - DIR_HEADER) / sizeof(SiftDerivedRecord))
#define V4_LEAF_PAYLOAD		(SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedV4LeafHeader))
#define V4_LEAF_CAP			(V4_LEAF_PAYLOAD / sizeof(SiftDerivedSliceRecord))
#define CERT_ROOT_LEAF_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark) - LOOKUP_CERT_BYTES) / sizeof(SiftDerivedRecord))
#define V3_ROOT_LEAF_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV3)) / sizeof(SiftDerivedRecord))
#define V3_BRANCH_CAP		((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV3)) / sizeof(DerivedBranchEntry))
#define V4_BRANCH_CAP		((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV4)) / sizeof(DerivedBranchEntry))
StaticAssertDecl(V4_LEAF_CAP >= 168, "V4 leaf capacity must be at least 168 48-byte slice records");
StaticAssertDecl(V4_BRANCH_CAP <= V3_BRANCH_CAP, "V4 branch fanout fits V3 cursor branch array");
StaticAssertDecl(DIR_HEADER + LEAF_CAP * sizeof(SiftDerivedRecord) + sizeof(SiftDerivedWatermark) <= SIFT_PAGE_PAYLOAD,
				 "the validation watermark fits the directory root");
StaticAssertDecl(sizeof(SiftDerivedResumeCursor) == sizeof(SiftDerivedWatermark),
				 "the resume cursor fits the validation watermark slot");
StaticAssertDecl(DIR_HEADER + CERT_ROOT_LEAF_CAP * sizeof(SiftDerivedRecord) + sizeof(SiftDerivedWatermark) + LOOKUP_CERT_BYTES <= SIFT_PAGE_PAYLOAD,
				 "the validation watermark and lookup certification fit a certified directory root");
StaticAssertDecl(DIR_HEADER + sizeof(DerivedRootV3) + V3_ROOT_LEAF_CAP * sizeof(SiftDerivedRecord) <= SIFT_PAGE_PAYLOAD,
				 "DerivedRootV3 fits a single-page root leaf");
StaticAssertDecl(DIR_HEADER + sizeof(DerivedRootV3) + V3_BRANCH_CAP * sizeof(DerivedBranchEntry) <= SIFT_PAGE_PAYLOAD,
				 "DerivedRootV3 fits a V3 branch root");
typedef SiftStatus (*SiftPageReadTryFn) (void *ctx, BlockNumber blk, uint8 *out, SiftErrBuf *err);
typedef SiftStatus (*SiftMetaAllocTryFn) (void *ctx, BlockNumber *out, SiftErrBuf *err);
typedef SiftStatus (*SiftPagesWriteTryFn) (void *ctx, const BlockNumber *blks, const uint8 *imgs, int n, SiftErrBuf *err);
typedef struct SiftDerivedIoHostC
{
	void	   *ctx;
	SiftPageReadTryFn read_page;
	SiftMetaAllocTryFn alloc_meta;
	SiftPagesWriteTryFn write_pages;
} SiftDerivedIoHostC;
typedef struct SiftDerivedPgIoCtx
{
	Relation	index;
	SiftUncommittedGuard *guard;
} SiftDerivedPgIoCtx;
extern SiftDerivedIoHostC sift_derived_io_host_make(SiftDerivedPgIoCtx *ctx, Relation index, SiftUncommittedGuard *guard);
#endif	/* SIFT_COL_F2_DERIVED_FFI_H */

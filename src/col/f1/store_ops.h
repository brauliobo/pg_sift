#ifndef SIFT_COL_F1_STORE_OPS_H
#define SIFT_COL_F1_STORE_OPS_H
#include "postgres.h"
#include "utils/snapshot.h"
#include "nodes/execnodes.h"
#include "nodes/pg_list.h"
#include "utils/jsonb.h"
#include "agg/planning.h"
#include "agg/ext.h"
#include "agg/vexpr/vexpr.h"
#include "col/f1/ffi.h"
#include "core/sift.h"
#include "core/store/ops.h"
#include "access/tableam.h"
#include "executor/tuptable.h"
#include "core/tidbridge.h"
#include "core/f1/tomb/tomb.h"
#include "table/ffi.h"
#include "table/f1/ffi.h"
struct SiftF1ReaderOps;
extern const struct SiftF1ReaderOps *sift_f1_reader_of(bool is_table);
extern const SiftZoneOps sift_f1_zone_ops;
extern const SiftDictOps sift_f1_dict_ops;
extern const SiftStoreParOps sift_f1_par_ops;
extern const SiftConnOps sift_f1_conn_ops;
extern const SiftSrcLeaf *sift_f1_found_leaf(Relation index, const SiftSrcLayout *lay, int attno);
extern Jsonb *sift_f1_json_member(Datum doc, const char *key);
extern const SiftOrderOps f1_order_ops;
extern const SiftPreaggOps f1_preagg_ops;
extern const SiftJsonbOps f1_jsonb_ops;
/* the same in the participants of a parallel run, by the superblocks each claims (col/f1_engine/store_ops_unnest_par.c) */
extern const SiftStoreParOps sift_f1_unnest_par_ops;
extern void sift_f1_unnest_run(const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap,
							   const struct SiftScopeRouter *router, struct SiftAggScanStats *stats, struct SiftAggStarRun *star);
struct SiftAggFuseCohort;
struct SiftAggScanArm;
extern void sift_f1_unnest_run_arms(struct SiftAggFuseCohort *cohort, const struct SiftAggScanArm *arms, Relation heap, Relation index, Snapshot snap, bool *alone);
extern const SiftHybridOps f1_hybrid_ops;
extern const SiftScopeOps sift_f1_scope_ops;
struct SiftStoreQuals
{
	List	   *clauses;
	EState	   *estate;
};
struct SiftCardStatsView;
extern const struct SiftCardStatsView *sift_f1_card_view(Oid relid, bool is_table);
extern int sift_f1_card_leaf(Oid relid, int col);
extern const SiftSrcLeaf *sift_f1_att_leaf(const SiftSrcLayout *lay, int att);
/* The superblocks [sb_lo, sb_hi) of the directory view the leader of a parallel scan exported (the view_export of the reader); NULL: the whole relation as it is now */
typedef struct SiftF1Range
{
	const void *view;
	uint32		sb_lo;
	uint32		sb_hi;
} SiftF1Range;
/* The units of a parallel scan of the index or the sift_table: one run of its superblocks, and the directory view the participants read them by, as the staged words of the plan */
extern void sift_f1_par_plan(Relation heap, Relation index, Snapshot snap, MemoryContext cx, SiftParPlan *out);
typedef struct SiftF1TypeTest
{
	int			leaf;
	uint32		types;
	bool		key;
	bool		rootless;
} SiftF1TypeTest;
#define SIFT_F1_MAX_TYPE_TESTS	8
typedef struct SiftF1UnitSink
{
	bool		(*offer) (void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit);
	void	   *arg;
} SiftF1UnitSink;
#define SIFT_F1_MAX_ELEM_COLS	16	/* the columns of the elements of a shredded array a source reads (SIFT_AGG_XELEM_COLS of the engine) */
#define SIFT_F1_MAX_ELEM_ARRAYS	4	/* the shredded arrays of a row a source reads (SIFT_AGG_XSTREAMS of the engine) */
StaticAssertDecl(SIFT_F1_MAX_ELEM_COLS == SIFT_AGG_XELEM_COLS, "the element columns of a source are those of the unnest");
StaticAssertDecl(SIFT_F1_MAX_ELEM_ARRAYS == SIFT_AGG_XSTREAMS, "the arrays of a source are the streams of the unnest");
typedef struct SiftF1ElemSpec
{
	bool		objects;		/* the elements are the objects of a jsonb array: one with a value in none of the columns may be no object */
	SiftArrKind image;			/* the group leaf is the image of an array of elements of this kind (SiftAggXElem.image), its one child the same leaf: the elements are walked from the images; 0: none */
	bool		null_arrays;	/* the column is of an array type, which has no JSON null: a NULL lengths value is a NULL array, which the leaves hold */
	bool		none_is_null;	/* the array of a row whose path has no value is NULL (`doc -> 'key'`; a lax jsonpath finds the key in the elements of a document that is an array) */
	int			group_leaf;
	int			nchild;
	int			child_leaf[SIFT_F1_MAX_ELEM_COLS];
	SiftVecType child_type[SIFT_F1_MAX_ELEM_COLS];
	bool		child_kind[SIFT_F1_MAX_ELEM_COLS];	/* the column is the kind of the member (SIFT_ELEM_KIND_VALUE) the leaf holds, not its value: a row that has an element without one cannot tell a missing member from a JSON null */
	bool		child_null_raises[SIFT_F1_MAX_ELEM_COLS];
	uint8		child_int_bits[SIFT_F1_MAX_ELEM_COLS];	/* a float8 column read as the integers of this many bits its jsonb cast gives: a row with an element the cast of the leaf cannot give (sift_unnest_float_int) is not held; 0: as it is */
} SiftF1ElemSpec;
typedef struct SiftF1ElemBatch
{
	SiftArrayLayout layout;
	const uint64 *poison;
	const uint64 *doc_valid;
	const void *child_data[SIFT_F1_MAX_ELEM_COLS];
	const uint64 *child_valid[SIFT_F1_MAX_ELEM_COLS];
} SiftF1ElemBatch;
/*
 * What narrows a source besides the quals: the superblocks it reads, the units that hold a row of keep, the rows a text bridge holds (the score column of the input, SIFT_AGG_SCORE_ATTNO, is theirs),
 * the JSON types of leaves, the ctid range of the statement (SiftAggSpec.tid_range)
 */
typedef struct SiftF1Scan
{
	const SiftF1Range *range;
	const SiftFilter *keep;
	const SiftF1ElemSpec *elem;	/* the arrays whose elements the source reads, nelem of them (NULL: none) */
	int			nelem;
	const struct SiftTidBridge *bridge;
	int			ntypes;
	SiftF1TypeTest types[SIFT_F1_MAX_TYPE_TESTS];
	int			nprunes;
	SiftSrcPrune *prunes;		/* what the scan keys and the quals of an index say of its units: text equalities and IN lists (SiftSrcPrune.strs), the lanes of containment tests (col/shape.c) */
	const SiftF1UnitSink *cube;	/* answers the units whose pre-aggregates stand for their rows (NULL: every unit is read) */
	const struct SiftAggBq *texts;	/* the batch quals of the fold: a unit no string of whose dictionary passes one of their text quals is not read (NULL: none) */
	bool		tid_range;
	uint64		tid_lo;
	uint64		tid_hi;
	const SiftF2Bound *bound;	/* a row Top-N by the leaf of index attribute bound_att: the units that cannot beat it are not read (sift_col_set_bound); NULL: none */
	int			bound_att;
	const SiftColPrune *elems;	/* of an index: a unit it rules out holds no row the elements of whose list the statement keeps (col/f1_engine/store_ops_unnest.c); NULL: none. It outlives the source */
} SiftF1Scan;
struct SiftAggSpec;
extern SiftF1Scan sift_f1_spec_scan(const SiftF1Scan *scan, const struct SiftAggSpec *spec);
struct SiftSrcFoldArgs;
extern SiftF1UnitSink *sift_f1_cube_begin(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx);
extern void sift_f1_cube_set_group(SiftF1UnitSink *sink, struct SiftAggGroup *g);
extern SiftF1UnitSink *sift_f1_ktab_begin(const struct SiftSrcFoldArgs *a, MemoryContext cx, SiftF1UnitSink *cube);
extern SiftF1UnitSink *sift_f1_dict_count_begin(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, SiftF1UnitSink *next);
extern SiftF1UnitSink *sift_f1_range_count_begin(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, SiftF1UnitSink *next);
extern void sift_f1_source_range(SiftAggSource *src, const SiftF1Range *range, const SiftF1UnitSink *cube);
extern SiftAggSource *sift_f1_source_open(MemoryContext parent, Snapshot snap, const SiftAggInput *in, const SiftAggVexpr *quals, const SiftF1Scan *scan);
extern const SiftF1ElemBatch *const *sift_f1_source_elems(SiftAggSource *src);
typedef struct SiftF1Member SiftF1Member;
typedef struct SiftF1Elems SiftF1Elems;
typedef struct SiftF1TextTest
{
	int			leaf;
	const struct SiftTextQual *q;
	const void *dict;
	bool	   *pass;
} SiftF1TextTest;
#define SIFT_F1_MAX_TEXT_TESTS	8
typedef struct SiftF1SrcElems
{
	SiftF1Elems *elems;
	int			group;
	int			nchild;
	int			child[SIFT_F1_MAX_ELEM_COLS];
} SiftF1SrcElems;
typedef struct SiftF1Src
{
	SiftAggSource base;
	MemoryContext cx;
	MemoryContext unit_cx;		/* what one unit needs: the bits of its rows, reset when the next one starts */
	MemoryContext batch_cx;		/* the bytes of the long strings and the datums of one batch, reset when the next one starts */
	SiftF1Rel	rels;
	Snapshot	snap;
	SiftDeltaReader delta;
	const SiftF1ReaderOps *rd;
	void	   *src;
	uint64		units_read;		/* the units whose leaves the source decoded */
	uint64		units_search;	/* the units skipped unread: the bridge holds no TID of their rows */
	uint64		rows_bridge;	/* the rows of the units read that the bridge keeps */
	uint64		rows_read;		/* ... and their rows */
	uint64		rows_reread;	/* ... and the rows of the batches whose value of a JSON key or member the leaves could not hold, read again from the heap row */
	uint64		reread[SIFT_VEC_WORDS];	/* those rows of the batch in hand */
	SiftAggInput in;
	const SiftSrcLayout *lay;
	const SiftSrcLeaf *col_leaf[SIFT_AGG_MAX_COLS];
	int			col_read[SIFT_AGG_MAX_COLS];		/* of each column and boolean of the input, the entry of read_vec that holds its leaf */
	SiftF1Member *col_mem[SIFT_AGG_MAX_COLS];	/* of each column of the input that is the float8 of a member of a map of a document, its reader: the heap row gives the rows the leaves cannot hold */
	AttrNumber	mem_att[SIFT_AGG_MAX_COLS];
	uint8		jkind[SIFT_AGG_MAX_COLS];	/* of a column that is the leaf of a key of a document: SIFT_F1_JSON_VALUE, whose rows the leaf cannot hold are read from the heap row if the batch keeps them, SIFT_F1_JSON_TYPE, its JSON type, SIFT_F1_JSON_PRESENT, doc ? 'k', or SIFT_F1_JSON_HELD, the value the leaf holds (NULL where it could not) */
	const SiftSrcLeaf *jleaf[SIFT_AGG_MAX_COLS];
	uint64	   *unheld[SIFT_AGG_MAX_COLS];	/* the rows of the batch whose leaf could not hold the value */
	bool		has_unheld[SIFT_AGG_MAX_COLS];
	uint64	   *raises[SIFT_AGG_MAX_COLS];	/* of a JSON value column, the rows of the batch whose value the cast raises for (SiftAggBatch.raises) */
	bool		has_raises;
	uint8	   *jtag[SIFT_AGG_MAX_COLS];	/* the JSON type of each row of the unit (the index of json_types), or of a presence column 1 where the document has the key */
	bool		jrootless[SIFT_AGG_MAX_COLS];	/* SiftF1TypeTest.rootless of a presence column */
	int			ndocs;			/* the columns of the input that are a jsonb document, read from the heap row of each row the batch keeps */
	int			doc_col[SIFT_AGG_MAX_COLS];
	AttrNumber	doc_att[SIFT_AGG_MAX_COLS];
	const SiftSrcLeaf *mask_leaf[SIFT_AGG_MAX_MASKS];
	int			mask_read[SIFT_AGG_MAX_MASKS];
	int			nread;
	int			read_leaf[SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + SIFT_F1_MAX_ELEM_ARRAYS * (SIFT_F1_MAX_ELEM_COLS + 1)];	/* the distinct leaves of a unit that are read: one read of a leaf is valid until the next of the same leaf */
	SiftSrcVec	read_vec[SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + SIFT_F1_MAX_ELEM_ARRAYS * (SIFT_F1_MAX_ELEM_COLS + 1)];
	int			nelem;			/* the shredded arrays of the scan */
	SiftF1SrcElems elem[SIFT_F1_MAX_ELEM_ARRAYS];
	const SiftF1ElemBatch *elem_batch[SIFT_F1_MAX_ELEM_ARRAYS];
	SiftSrcUnit unit;
	bool		in_unit;
	bool		vet_unit;		/* the unit has rows on a heap page that is not all-visible: its rows end the batch, which checks the ones its quals keep (sift_f1_src_vet) */
	int			vet_from;		/* the first row of the batch that is of a unit to vet, the last unit of the batch; -1 when the batch has none */
	uint64	   *bits;			/* the rows of the unit the tombstones leave and nothing has been taken of */
	int			pos;
	SiftAggVexpr *quals;
	const SiftSrcPrune *prune;	/* what the quals and the scan say of the units, for every range the source begins */
	int			nprune;
	const void *view;			/* the directory view the reader was opened on (SiftF1Range.view) */
	const SiftTidBridge *bridge;
	const SiftTombLog *hot;		/* a sift_table with HOT chains: the bridge holds a row by the TID of its chain's root */
	const SiftF1UnitSink *cube;
	bool		tid_range;		/* SiftF1Scan.tid_range */
	uint64		tid_lo;
	uint64		tid_hi;
	int			ntypes;
	SiftF1TypeTest types[SIFT_F1_MAX_TYPE_TESTS];
	int			ntexts;
	SiftF1TextTest texts[SIFT_F1_MAX_TEXT_TESTS];
	int			score_col;		/* the column of the input that holds the scores of the bridge, -1 for none */
	uint64		kept[SIFT_VEC_WORDS];
	float4		score[SIFT_VEC_LEN];
	SiftVexprCtx *vctx;
	TupleTableSlot *fslot;
	EState	   *doc_estate;
	ExprState **doc_expr;
	IndexFetchTableData *index_fetch;	/* an index entry names the root of a chain of versions of the heap row; a sift_table row is its own */
	SiftVec		vec[SIFT_AGG_MAX_COLS];
	void	   *data[SIFT_AGG_MAX_COLS];
	uint64	   *valid[SIFT_AGG_MAX_COLS];
	uint64	   *nan[SIFT_AGG_MAX_COLS];
	bool		has_nan[SIFT_AGG_MAX_COLS];
	int16		typlen[SIFT_AGG_MAX_COLS];
	bool		typbyval[SIFT_AGG_MAX_COLS];
	SiftVexprMaskIn masks[SIFT_AGG_MAX_MASKS];
	uint64	   *mbits[SIFT_AGG_MAX_MASKS];
	uint64	   *mvalid[SIFT_AGG_MAX_MASKS];
	uint64		mask[SIFT_VEC_WORDS];
	uint64		tag[SIFT_VEC_LEN];
	uint32		ords[SIFT_VEC_LEN];
	ItemPointerData tids[SIFT_VEC_LEN];
} SiftF1Src;
extern const SiftDeltaOps sift_f1_delta_ops;
extern void *sift_f1_open_reader(SiftF1Src *s, const SiftF1Range *range);
extern bool sift_f1_src_fetch(SiftAggSource *base, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull);
extern bool sift_f1_src_fetch_row(SiftF1Src *s, uint64 tag);
extern void sift_f1_src_bridge_begin(SiftF1Src *s, const SiftTidBridge *bridge);
extern bool sift_f1_src_bridge_unit(SiftF1Src *s);
extern bool sift_f1_src_tid_narrow(SiftF1Src *s, SiftAggBatch *b);
/* The pages of the blocks of the ctid range (of the heap, or of the addresses of a table), every offset of each, in the source's context: the units with no row on them are not read */
extern const SiftFilter *sift_f1_src_tid_pages(SiftF1Src *s);
extern void sift_f1_src_fill_docs(SiftF1Src *s, const SiftAggBatch *b);
extern void sift_f1_src_put_f8_int(SiftF1Src *s, int i, int n, double f);
extern void sift_f1_src_raise(SiftAggSource *base, int col, uint64 tag);
extern void sift_f1_src_bind_tests(SiftF1Src *s, const SiftF1Scan *scan);
extern bool sift_f1_src_text_pass(SiftF1Src *s);
extern bool sift_f1_src_filter_types(SiftF1Src *s, const SiftSrcLeaf *l, uint32 types, uint64 *bits);
extern bool sift_f1_src_filter_key(SiftF1Src *s, const SiftF1TypeTest *t, uint64 *bits);
extern void sift_f1_src_read_types(SiftF1Src *s, int i);
extern void sift_f1_src_put_num_match(SiftF1Src *s, int i, uint32 r, int n);
extern void sift_f1_src_read_presence(SiftF1Src *s, int i);
#include "col/f1/conn/conn.h"
#include "col/scope/ffi.h"
#include "core/maint/maint.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
/*
 * col/f1/maint/maint.c - promotion, merge, VACUUM, the maintenance worker and the SQL functions of sift_col indexes.
 * The lock, the directory switch, the room, back-pressure, VACUUM and SQL control flow and the sweep are those of bm25/maint.c
 * (sift_mops_*); what this file supplies in col_ops is a column segment: how a sealed one is promoted and how segments are merged.
 *
 * Intentional differences from the BM25 maintenance (bm25/maint.c), kept so the behaviour of sift_col stays what it was:
 * - a step holds the maintenance lock exclusively, not in RowExclusiveLock with claims on its segments: one step of the index at a time;
 * - a step is not run in a subtransaction: an ERROR goes on to the caller (a worker records it, sift_maint_worker_failed, for the backoff of the shared
 *   flow and sift.workers; the other callers see it) and there is no segment another step could have claimed (busy stays 0);
 * - the policy has no goals: background, VACUUM and explicit merges pick alike; VACUUM merges until the policy asks for none or the rewrite limit is reached;
 * - the worker runs in one transaction until nothing is left to do; VACUUM merges to a fixed point only up to sift.vacuum_rewrite_limit;
 * - nothing starts a rewrite of the index (maint_rewrite_due, maint_pick_rewrite): sift.col_maintain and the merge after a parallel build are the explicit calls, and REINDEX the user's choice.
 */
#define MERGE_MAX_FANIN			64
extern int maint_merge_workers;
extern bool maint_after_build;
extern const SiftMaintOps maint_col_ops;
struct SiftScopeFill;
extern void	maint_vacuum_log(IndexVacuumInfo *info);
typedef struct DvSettle DvSettle;
extern DvSettle *sift_col_dv_settle_begin(Relation index);
extern bool sift_col_dv_settled(DvSettle *st, const SiftTomb *slots, uint32 n);
extern uint32 sift_col_dv_record_keys(DvSettle *st, const SiftTomb *slots, uint32 n, SiftKey **keys);
extern void sift_col_dv_settle_end(DvSettle *st);
/* Clears the rows of the records that are, and returns how many it cleared; the maintenance lock is held, and a standby has been told of the newest transaction */
extern uint64 sift_col_dv_fold(Relation index, SiftTombLog *log, TransactionId horizon);
extern void	maint_bulkdelete_tomb(Relation index, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats);
#endif	/* SIFT_COL_F1_STORE_OPS_H */

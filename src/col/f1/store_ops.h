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
#include "core/filter.h"
#include "core/store/ops.h"
#include "access/tableam.h"
#include "executor/tuptable.h"
#include "core/tidbridge.h"
#include "core/f1/tomb/tomb.h"
#include "table/f1/ffi.h"

struct SiftF1ReaderOps;

/* The unit reader of a sift_table (is_table) or of a sift_col index */
extern const struct SiftF1ReaderOps *sift_f1_reader_of(bool is_table);

/* The zone-pruned aggregate scan, the dictionary answer and the parallel scan of Format 1 (f1_store_ops_zone.c, f1_store_ops_par.c) */
extern const SiftZoneOps sift_f1_zone_ops;
extern const SiftDictOps sift_f1_dict_ops;
extern const SiftStoreParOps sift_f1_par_ops;

/* The found flags of a connected index (col/f1/conn/found.c), and the leaf of the flag a scan reads as the column SIFT_AGG_FOUND_ATTNO(c) */
extern const SiftConnOps sift_f1_conn_ops;
extern const SiftSrcLeaf *sift_f1_found_leaf(Relation index, const SiftSrcLayout *lay, int attno);

/* The keys of a document of the unified scan (col/f1_engine/store_ops_json.c): the JSON types the reader tests one at a time, in the order of the index a row's type is, and the value of a key from a document (NULL: none) */
extern Jsonb *sift_f1_json_member(Datum doc, const char *key);

/* The optional sub-vtables of the Format 1 store (col/f1_engine/store_ops_ext.c, f1_store_ops_jsonb.c) */
extern const SiftOrderOps f1_order_ops;
extern const SiftPreaggOps f1_preagg_ops;
extern const SiftJsonbOps f1_jsonb_ops;
/* the same in the participants of a parallel run, by the superblocks each claims (col/f1_engine/store_ops_unnest_par.c) */
extern const SiftStoreParOps sift_f1_unnest_par_ops;
extern void sift_f1_unnest_run(const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap,
							   const struct SiftScopeRouter *router, struct SiftAggScanStats *stats, struct SiftAggStarRun *star);
/* SiftJsonbOps.unnest_arms over Format 1 (col/f1_engine/store_ops_unnest_arms.c) */
struct SiftAggFuseCohort;
struct SiftAggScanArm;
extern void sift_f1_unnest_run_arms(struct SiftAggFuseCohort *cohort, const struct SiftAggScanArm *arms, Relation heap, Relation index, Snapshot snap, bool *alone);
extern const SiftHybridOps f1_hybrid_ops;
extern const SiftScopeOps sift_f1_scope_ops;

/* The predicates of a scan of a sift_table: the clauses of the statement's index quals over its attributes, and the executor whose parameters they read */
struct SiftStoreQuals
{
	List	   *clauses;
	EState	   *estate;
};

/* The statistics of the leaves of an index as the planner reads them (col/f1_engine/store_card.c), and the first leaf of its column col (0-based) */
struct SiftCardStatsView;
extern const struct SiftCardStatsView *sift_f1_card_view(Oid relid, bool is_table);
extern int sift_f1_card_leaf(Oid relid, int col);

/* The leaf that holds attribute att alone (NULL: it has several, or is a document, a declared path or a list), and the type of the attribute */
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

/*
 * Rows of the leaf of the document path that have none of these JSON types (SIFT_SRC_JT_*) are not given. key: the test is doc ? 'k' of the key of the leaf, which a document that is no object
 * answers of itself: the rows the leaf has no value of are read again from the heap where the leaf cannot tell such a document from a missing key (rootless: an index with segments that do not flag
 * the string roots, all of them; else those that overflowed)
 */
typedef struct SiftF1TypeTest
{
	int			leaf;
	uint32		types;
	bool		key;
	bool		rootless;
} SiftF1TypeTest;

#define SIFT_F1_MAX_TYPE_TESTS	8

/* A consumer that answers a unit from what the unit stores: offer is true when it did, its rows are then not read; rd and src are the reader and its state, at the unit */
typedef struct SiftF1UnitSink
{
	bool		(*offer) (void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit);
	void	   *arg;
} SiftF1UnitSink;

#define SIFT_F1_MAX_ELEM_COLS	16	/* the columns of the elements of a shredded array a source reads (SIFT_AGG_XELEM_COLS of the engine) */
#define SIFT_F1_MAX_ELEM_ARRAYS	4	/* the shredded arrays of a row a source reads (SIFT_AGG_XSTREAMS of the engine) */

StaticAssertDecl(SIFT_F1_MAX_ELEM_COLS == SIFT_AGG_XELEM_COLS, "the element columns of a source are those of the unnest");
StaticAssertDecl(SIFT_F1_MAX_ELEM_ARRAYS == SIFT_AGG_XSTREAMS, "the arrays of a source are the streams of the unnest");

/* The shredded array of a scan (an SCL_ARRAY leaf of the lengths with the child leaves of the columns of its elements) that the source reads of each unit besides the columns of its input; the child types are those of the vectors it gives */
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

/*
 * The elements of the rows of the last batch of a source opened with SiftF1Scan.elem; a batch is the rows of one unit. layout has the rows of the batch as its parents and the elements of the rows
 * the batch keeps (its mask) as its elements, child_data[c] and child_valid[c] the values of column c of the spec for them. poison: the rows whose array the leaves cannot hold (no array, an array
 * that was cut, an element that the child leaves cannot hold): their array is read from the heap row. doc_valid: the rows whose array is not NULL; a NULL array has no elements.
 */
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

/* scan (NULL: none) bounded by the ctid range of spec */
struct SiftAggSpec;
extern SiftF1Scan sift_f1_spec_scan(const SiftF1Scan *scan, const struct SiftAggSpec *spec);

/* The cube reader of an aggregate scan (col/f1_engine/store_ops_preagg.c): NULL when the statement is not one the stored cubes answer or the scan reads fewer rows than a unit's; it lives in cx.
 * It folds the units it answers into a->group, or, for a participant of a parallel scan, into the group sift_f1_cube_set_group gives it before each morsel */
struct SiftSrcFoldArgs;
extern SiftF1UnitSink *sift_f1_cube_begin(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx);
extern void sift_f1_cube_set_group(SiftF1UnitSink *sink, struct SiftAggGroup *g);
/* The segments of an index or a sift_table whose key table of that leaf answers them whole, at the first unit of each the source offers, next (the cube) the units of the others. Not for a participant
 * of a parallel scan, whose morsels split the units of a segment */
extern SiftF1UnitSink *sift_f1_ktab_begin(const struct SiftSrcFoldArgs *a, MemoryContext cx, SiftF1UnitSink *cube);
/* count(*) of one test of a string leaf answered from the row counts of the dictionaries of the segments (col/f1_engine/store_ops_dict_count.c), next the sink of the units it does not
 * answer (NULL: they are read); next when the statement is no such count. Not for a participant of a parallel scan, whose morsels split the units of a segment */
extern SiftF1UnitSink *sift_f1_dict_count_begin(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, SiftF1UnitSink *next);
/* count(*) of a range of one integer, date, timestamp or text leaf answered from the global orders of the segments (col/f1_engine/store_ops_range_count.c), next as above */
extern SiftF1UnitSink *sift_f1_range_count_begin(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, SiftF1UnitSink *next);

/* The batches of the columns of in over the snapshot, only the rows that pass quals (NULL: all) and scan (NULL: no more); the source and what it holds open live in parent */
/* Begins the open source again over another range of the view and the unit sink it was opened with, its last range read to the end (col/f1/store_prune.c): a parallel participant reopens nothing between morsels */
extern void sift_f1_source_range(SiftAggSource *src, const SiftF1Range *range, const SiftF1UnitSink *cube);
extern SiftAggSource *sift_f1_source_open(MemoryContext parent, Snapshot snap, const SiftAggInput *in, const SiftAggVexpr *quals, const SiftF1Scan *scan);

/* The elements of the rows of the last batch of a source opened with a SiftF1Scan.elem: one batch for each array of the scan, in its order */
extern const SiftF1ElemBatch *const *sift_f1_source_elems(SiftAggSource *src);

/*
 * The float8 or the text of a member of a map of a document (f1_store_ops_member.c) as a column of a source: the leaf of the values of the map named by the keys of path (a document attribute att; -1: the index holds
 * no such map), and its reader, which gives the member of each row of a unit, or marks the row poison (its value is read from the heap row with sift_f1_member_doc).
 */
typedef struct SiftF1Member SiftF1Member;

/* The elements reader of a source (f1_store_ops_elem.c), which reads the leaves of spec of each unit through the slots of the source's own reads */
typedef struct SiftF1Elems SiftF1Elems;

/* A text qual of the fold over a dictionary leaf: pass holds, for the strings of dictionary dict, whether each passes it */
typedef struct SiftF1TextTest
{
	int			leaf;
	const struct SiftTextQual *q;
	const void *dict;
	bool	   *pass;
} SiftF1TextTest;

#define SIFT_F1_MAX_TEXT_TESTS	8

/* A shredded array of the scan: its reader, the slots of read_vec of its lengths leaf and of its element columns */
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

/* The heap row of a tag the source gave: false when the snapshot does not see it */
extern bool sift_f1_src_fetch(SiftAggSource *base, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull);

/* The heap row of tag into fslot: the version the snapshot sees of the chain an index entry names, or the row of a sift_table; false when it sees none */
extern bool sift_f1_src_fetch_row(SiftF1Src *s, uint64 tag);

/* The text bridge of the scan, which names a row of a sift_table by the root of its HOT chain (col/f1_engine/store_ops_bridge.c) */
extern void sift_f1_src_bridge_begin(SiftF1Src *s, const SiftTidBridge *bridge);
/* The unit in hand may hold a row of the bridge (always without one); false counts it in units_search */
extern bool sift_f1_src_bridge_unit(SiftF1Src *s);

/* Narrows the mask of b to the rows whose heap row's ctid is in the range of the scan; false when none is left */
extern bool sift_f1_src_tid_narrow(SiftF1Src *s, SiftAggBatch *b);
/* The pages of the blocks of the ctid range (of the heap, or of the addresses of a table), every offset of each, in the source's context: the units with no row on them are not read */
extern const SiftFilter *sift_f1_src_tid_pages(SiftF1Src *s);

/* The jsonb documents of the rows the batch keeps, read from the heap row of each (col/f1_engine/store_ops_heap.c) */
extern void sift_f1_src_fill_docs(SiftF1Src *s, const SiftAggBatch *b);
/* Convert a float8 leaf value into an integer cast column (or mark it unheld/raising for heap resolution). */
extern void sift_f1_src_put_f8_int(SiftF1Src *s, int i, int n, double f);
/* SiftAggSource.raise: PostgreSQL's error for the cast of column col at the row of the tag, one of the raises of a batch */
extern void sift_f1_src_raise(SiftAggSource *base, int col, uint64 tag);

/* The type tests of scan and the text quals of its fold that a dictionary leaf decides (col/f1_engine/store_ops_text.c) */
extern void sift_f1_src_bind_tests(SiftF1Src *s, const SiftF1Scan *scan);

/* Leaves out of s->bits the rows of the unit whose string passes no text qual, testing each string of a dictionary once; false when none is left */
extern bool sift_f1_src_text_pass(SiftF1Src *s);

/* The rows of bits of the unit whose key of leaf l has one of the JSON types (SIFT_SRC_JT_*); false when none is left */
extern bool sift_f1_src_filter_types(SiftF1Src *s, const SiftSrcLeaf *l, uint32 types, uint64 *bits);

/* The rows of bits of the unit whose document holds the key of the test t (doc ? 'k', col/f1_engine/store_ops_jsonb.c); false when none is left */
extern bool sift_f1_src_filter_key(SiftF1Src *s, const SiftF1TypeTest *t, uint64 *bits);

/* The JSON type of each row of the unit the column i reads, and of the row r in slot n of the batch */
extern void sift_f1_src_read_types(SiftF1Src *s, int i);
extern void sift_f1_src_put_num_match(SiftF1Src *s, int i, uint32 r, int n);

/* doc ? 'k' of each row of the unit the presence column i reads (col/f1_engine/store_ops_jsonb.c), and of the row r in slot n of the batch */
extern void sift_f1_src_read_presence(SiftF1Src *s, int i);

#endif	/* SIFT_COL_F1_STORE_OPS_H */

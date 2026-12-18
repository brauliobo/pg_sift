/*
 * col/f1/store_ops.h - Format 1 behind the storage seam of the unified engine (core/store/ops.h): a sift_col index or a sift_table of Format 1 is read, never written, through it.
 */
#ifndef SIFT_COL_F1_STORE_OPS_H
#define SIFT_COL_F1_STORE_OPS_H

#include "postgres.h"

#include "utils/snapshot.h"

#include "nodes/execnodes.h"
#include "nodes/pg_list.h"
#include "utils/jsonb.h"

#include "agg/batch_source.h"
#include "agg/vexpr/str.h"
#include "col/f1/reader.h"
#include "core/filter.h"
#include "core/store/ops.h"

struct SiftF1ReaderOps;

/* The unit reader of a sift_table (is_table) or of a sift_col index */
extern const struct SiftF1ReaderOps *sift_f1_reader_of(bool is_table);

/* Registers Format 1 with the storage seam (from the load of the library) */
extern void sift_f1_store_ops_init(void);

/* The zone-pruned aggregate scan, the dictionary answer and the parallel scan of Format 1 (f1_store_ops_zone.c, f1_store_ops_par.c) */
extern const SiftZoneOps sift_f1_zone_ops;
extern const SiftDictOps sift_f1_dict_ops;
extern const SiftStoreParOps sift_f1_par_ops;

/* The found flags of a connected index (col/f1/conn/found.c), and the leaf of the flag a scan reads as the column SIFT_AGG_FOUND_ATTNO(c) */
extern const SiftConnOps sift_f1_conn_ops;
extern const SiftSrcLeaf *sift_f1_found_leaf(Relation index, const SiftSrcLayout *lay, int attno);

/* The keys of a document of the unified scan (col/f1_engine/store_ops_json.c): the JSON types the reader tests one at a time, in the order of the index a row's type is, and the value of a key from a document (NULL: none) */
#define SIFT_F1_NJSON_TYPES 7
typedef struct SiftF1JsonType
{
	uint32		test;			/* SIFT_SRC_JT_* */
	const char *name;			/* what jsonb_typeof gives; NULL for a missing key, whose jsonb_typeof is NULL */
} SiftF1JsonType;
extern const SiftF1JsonType sift_f1_json_types[SIFT_F1_NJSON_TYPES];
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
extern Expr *sift_f1_att_expr(const SiftSrcLayout *lay, int att);
extern Oid	sift_f1_att_typid(const SiftSrcLayout *lay, int att);
/* the column of the heap row attribute att of the layout is; 0: an expression */
extern AttrNumber sift_f1_att_heap_column(const SiftSrcLayout *lay, int att);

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
struct SiftSrcPreagg;
extern double sift_f1_rollup_coverage(const SiftF1UnitSink *sink, const struct SiftSrcPreagg *pa, Relation index);
/* For the key tables of whole segments (col/f1_engine/store_ops_ktab.c): the leaf whose groups decide every test and the key of the statement of the cube (-1: none), and the groups of h,
 * a histogram of that leaf over a whole segment, folded into its group; false when h lacks what an aggregate reads */
extern int	sift_f1_cube_seg_leaf(const SiftF1UnitSink *sink);
extern bool sift_f1_cube_fold_seg(SiftF1UnitSink *sink, const SiftSrcHist *h);
/* The segments of an index or a sift_table whose key table of that leaf answers them whole, at the first unit of each the source offers, next (the cube) the units of the others. Not for a participant
 * of a parallel scan, whose morsels split the units of a segment */
extern SiftF1UnitSink *sift_f1_ktab_begin(const struct SiftSrcFoldArgs *a, MemoryContext cx, SiftF1UnitSink *cube);
/* count(*) of one test of a string leaf answered from the row counts of the dictionaries of the segments (col/f1_engine/store_ops_dict_count.c), next the sink of the units it does not
 * answer (NULL: they are read); next when the statement is no such count. Not for a participant of a parallel scan, whose morsels split the units of a segment */
extern SiftF1UnitSink *sift_f1_dict_count_begin(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, SiftF1UnitSink *next);
/* count(*) of a range of one integer, date, timestamp or text leaf answered from the global orders of the segments (col/f1_engine/store_ops_range_count.c), next as above */
extern SiftF1UnitSink *sift_f1_range_count_begin(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, SiftF1UnitSink *next);
/* The statement is count(*) alone over an index, with no test the source alone makes (the kept rows of a match set, a bridge, JSON types, a ctid range): a sink of counts may answer it */
extern bool sift_f1_count_only(const struct SiftSrcFoldArgs *a, const SiftF1Scan *scan);
/* The leaf of the index attribute over heap column att; NULL when the index has none or several leaves hold it */
extern const SiftSrcLeaf *sift_f1_heap_att_leaf(Relation index, const SiftSrcLayout *lay, int att);

/* The JSON type tests and the text equalities of the scan keys of an index scan (the keys but the JSON tests are also the quals sift_srcfold_scankey_quals gives) */
extern SiftF1Scan sift_f1_key_scan(Relation index, ScanKey keys, int nkeys, const struct SiftAggSpec *spec);
extern void sift_f1_star_prunes(Relation index, const struct SiftAggStarRun *star, SiftF1Scan *scan);

/* The batches of the columns of in over the snapshot, only the rows that pass quals (NULL: all) and scan (NULL: no more); the source and what it holds open live in parent */
/* Begins the open source again over another range of the view and the unit sink it was opened with, its last range read to the end (col/f1/store_prune.c): a parallel participant reopens nothing between morsels */
extern void sift_f1_source_range(SiftAggSource *src, const SiftF1Range *range, const SiftF1UnitSink *cube);
extern SiftAggSource *sift_f1_source_open(MemoryContext parent, Snapshot snap, const SiftAggInput *in, const SiftAggVexpr *quals, const SiftF1Scan *scan);

/* The elements of the rows of the last batch of a source opened with a SiftF1Scan.elem: one batch for each array of the scan, in its order */
extern const SiftF1ElemBatch *const *sift_f1_source_elems(SiftAggSource *src);
/* The units the source has decoded so far: the number of the one in hand */
extern uint64 sift_f1_source_units(const SiftAggSource *src);

/* The view of the string code of a dictionary: a string of more than 12 bytes is copied into cx */
extern void sift_f1_strview(MemoryContext cx, SiftStrView *sv, const SiftSrcDict *dict, uint32 code);

/* The vector types the leaves of the shredded array of a layout are read as: false when the array or one of the columns of its elements is not one the elements of a source are read from (the array is read from the heap row) */
extern bool sift_f1_elem_spec(const SiftSrcLayout *lay, int group_leaf, int nchild, const int *child_leaf, const SiftVecType *child_type, const bool *child_kind, SiftF1ElemSpec *out);
/* The same for the elements of kind of the images of array leaf `leaf` (SiftAggXElem.image), read as type: false when the leaf keeps no image */
extern bool sift_f1_image_spec(const SiftSrcLayout *lay, int leaf, SiftArrKind kind, SiftVecType type, SiftF1ElemSpec *out);

/*
 * The float8 or the text of a member of a map of a document (f1_store_ops_member.c) as a column of a source: the leaf of the values of the map named by the keys of path (a document attribute att; -1: the index holds
 * no such map), and its reader, which gives the member of each row of a unit, or marks the row poison (its value is read from the heap row with sift_f1_member_doc).
 */
typedef struct SiftF1Member SiftF1Member;
extern int	sift_f1_member_value_leaf(const SiftSrcLayout *lay, int att, const List *path);
extern SiftF1Member *sift_f1_member_new(MemoryContext cx, const SiftSrcLayout *lay, int value_leaf, const List *path, Oid typid, const Const *numeric_match, bool jsonb_cast);
/* the values of the member are strings (SiftStrView), not float8 or integers */
extern bool sift_f1_member_text(const SiftF1Member *m);
extern int	sift_f1_member_leaf(const SiftF1Member *m, int part);
extern void sift_f1_member_bind(SiftF1Member *m, int part, int slot);
extern void sift_f1_member_unit(SiftF1Member *m, const SiftSrcVec *read);
extern void sift_f1_member_batch(SiftF1Member *m);
extern void sift_f1_member_put(SiftF1Member *m, MemoryContext cx, uint32 o, uint32 n, void *data, uint64 *valid, uint64 *raises, bool *has_raises);
extern const uint64 *sift_f1_member_poison(const SiftF1Member *m);
extern bool sift_f1_member_doc(const SiftF1Member *m, Datum doc, MemoryContext cx, void *data, uint32 n, uint64 *raises, bool *has_raises);
extern void sift_f1_member_raise(const SiftF1Member *m, Datum doc, MemoryContext cx);
/* the integer of a bool or integer datum of type typid */
extern int64 sift_f1_datum_int(Oid typid, Datum d);
/*
 * Row n of an integer cast of the float8 f a leaf holds (sift_agg_json_float_int): its value and valid bit, else its unheld bit (only the document tells the integer) or its raises bit
 */
extern void sift_f1_put_f8_int(Oid typid, double f, uint32 n, int64 *data, uint64 *valid, uint64 *unheld, bool *has_unheld, uint64 *raises, bool *has_raises);
/* jsonb_eq of the float8 f a leaf holds and the integer wanted, into *match: false when f equals wanted but is no exact integer, whose document tells the answer (sift_f1_num_match_payload) */
extern bool sift_f1_num_match(double f, int64 wanted, int64 *match);
extern int64 sift_f1_num_match_payload(const Const *wanted, const char *pay, uint32 len);

/* The elements reader of a source (f1_store_ops_elem.c), which reads the leaves of spec of each unit through the slots of the source's own reads */
typedef struct SiftF1Elems SiftF1Elems;
extern SiftF1Elems *sift_f1_elems_new(MemoryContext cx, const SiftF1ElemSpec *spec, const SiftSrcLayout *lay);
/* the unit the next batches are of, whose rows of live (in cx, until the next unit) the JSON types of its leaf of the lengths may say have no array */
extern void sift_f1_elems_unit(SiftF1Elems *e, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, const uint64 *live, MemoryContext cx);

#endif							/* SIFT_COL_F1_STORE_OPS_H */

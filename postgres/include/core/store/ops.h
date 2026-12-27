#ifndef SIFT_CORE_STORE_OPS_H
#define SIFT_CORE_STORE_OPS_H
extern void (*const sift_vtbl_runtime_crt_host[])(void);
extern void (*const sift_vtbl_runtime_csys[])(void);
#include "postgres.h"
#include "utils/relcache.h"
#include "utils/snapshot.h"
#include "access/attnum.h"
#include "access/genam.h"
#include "access/skey.h"
#include "nodes/execnodes.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"
#include "agg/vec.h"
#include "agg/vk/vk.h"
#include "col/col.h"
#include "core/scan_types.h"
#include "core/sift.h"
typedef struct SiftDeltaStats
{
	uint64		direct, parts, granules, residual, updates, ignored, deletes, inserts, peak;
	uint64		partitions, pages;
	char		reason[40];
} SiftDeltaStats;
static inline void
sift_delta_stats_merge(SiftDeltaStats *total, const SiftDeltaStats *part)
{
	total->direct += part->direct;
	total->parts += part->parts;
	total->partitions += part->partitions;
	total->pages += part->pages;
	total->granules += part->granules;
	total->residual += part->residual;
	total->updates += part->updates;
	total->ignored += part->ignored;
	total->deletes += part->deletes;
	total->inserts += part->inserts;
	total->peak = Max(total->peak, part->peak);
	if (total->reason[0] == 0 && part->reason[0])
		strlcpy(total->reason, part->reason, sizeof(total->reason));
}
typedef struct SiftDeltaWriterOps
{
	void		(*stage) (void *txn, uint64 partition, const uint8 *key, uint64 manifest_gen, const uint8 *record, uint64 anchor);
	void		(*flush) (Relation rel, void *txn, bool pressure, bool at_end);
	void		(*subxact) (void *txn, SubTransactionId sub, SubTransactionId parent, bool commit);
	void		(*finish) (void *txn);
} SiftDeltaWriterOps;
typedef struct SiftDeltaReader
{
	Snapshot	snapshot;
	void	   *source;
	uint32		position;
} SiftDeltaReader;
typedef struct SiftDeltaOps
{
	void		(*open) (SiftDeltaReader *reader, const void *baseline);
	const void *(*next) (SiftDeltaReader *reader);
	const void *(*changes) (const void *source, uint32 unit);
	void		(*close) (SiftDeltaReader *reader);
	const SiftDeltaWriterOps *writer;
} SiftDeltaOps;
struct SiftCardStatsView;
struct SiftClause;
struct SiftColSchema;
struct SiftGpuPlan;
struct SiftHybridBatch;
struct SiftGpuQuery;
struct SiftScopeRouter;
struct SiftStoreQuals;
struct SiftTidBridge;
struct SiftAggBatch;
struct SiftAggFoldCol;
struct SiftAggFuseCohort;
struct SiftAggGroup;
struct SiftAggInput;
struct SiftAggRows;
struct SiftAggScan;
struct SiftAggScanArm;
struct SiftAggScanStats;
struct SiftAggSource;
struct SiftAggStarRun;
struct SiftAggTopNSource;
struct SiftAggTopNSpec;
struct SiftAggSpec;
struct SiftAggVexpr;
struct SiftTwoCellsPlan;
struct SiftTwoExtPlan;
struct SiftTwoSharedArm;
struct TwoGranSet;
struct TwoHash;
typedef struct SiftStoreAtt
{
	AttrNumber	attno;			/* 1-based attribute number */
	Oid			typid;
	int32		typmod;
	SiftVecType vec_type;		/* native SVEC_* or SVEC_DATUM */
	int16		scale;
	uint8		prec;
	bool		is_jsonb;
	bool		is_wide;
} SiftStoreAtt;
typedef struct SiftStoreSchema
{
	int			natts;			/* 1-based attribute count */
	bool		is_table;
	bool		has_jsonb;
	SiftStoreAtt *atts;			/* palloc'd array [0..natts-1], optional */
	const struct SiftColSchema *leaves;
	const int  *att_first;
	const int  *att_nleaves;
	const Oid  *att_opfamily;
	const SiftCellKind *leaf_kinds;	/* per leaf of leaves */
	const uint8 *leaf_hints;
} SiftStoreSchema;
typedef struct SiftStoreStats
{
	double		live_rows;
	uint64		stored_bytes;	/* total on-disk bytes for b_io cost model */
	double		allvis_frac;	/* [0.0, 1.0] fraction needing no heap vet */
	double		row_frac;		/* [0.0, 1.0] share of the stored rows kept as rows (write buffers): a scan decodes and vets each, whatever its quals prune */
	double		addr_frac;		/* [0.0, 1.0] share of the stored rows a delete or a column delta may hit: a scan decodes their addresses to check each */
} SiftStoreStats;
#define SIFT_ROWS_TOTALS	0x01	/* folds the aggregates of the whole set into totals */
#define SIFT_ROWS_DERIVED	0x02	/* sorts by keys the scan computes from columns */
#define SIFT_ROWS_STAR		0x04	/* reads the dimensions of a join (star) */
#define SIFT_ROWS_TEXT		0x08	/* takes the chunks of a text match */
#define SIFT_ROWS_MORSELS	0x10
#define SIFT_ROWS_ALL		(SIFT_ROWS_TOTALS | SIFT_ROWS_DERIVED | SIFT_ROWS_STAR | SIFT_ROWS_TEXT)
typedef struct SiftRowsKeep
{
	MemoryContext cx;
	void	   *state;
} SiftRowsKeep;
typedef struct SiftOrderOps
{
	bool		(*sorted_by) (Oid relid, bool is_table, const int *atts, int n);
	int			(*lead_att) (Oid relid, bool is_table);
	void		(*scan_rows) (const struct SiftAggSpec *spec, struct SiftAggRows *rows, struct SiftAggGroup *totals, struct SiftAggStarRun *star, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals,
							  Snapshot snap, const struct SiftScopeRouter *router, struct SiftAggScanStats *stats, bool (*next_chunk) (void *arg, const struct SiftTidBridge **bridge), void *chunk_arg,
							  SiftRowsKeep *keep);
	void		(*rows_end) (SiftRowsKeep *keep);	/* NULL: scan_rows keeps nothing */
	uint8		rows_serves;	/* what scan_rows takes beyond the best rows of one relation: SIFT_ROWS_* */
	double		(*walk_rows) (const struct SiftAggSpec *spec, double sel);
	bool		(*topn_open) (EState *estate, const struct SiftAggTopNSpec *spec, const struct SiftAggInput *in, const struct SiftAggVexpr *quals, List *clauses,
							  struct SiftAggTopNSource *dst);
} SiftOrderOps;
typedef struct SiftPreaggOps
{
	bool		(*keeps_cubes) (Oid relid, bool is_table);
	double		(*answered) (Oid relid, bool is_table, const struct SiftAggSpec *spec, List *quals);
	double		(*stored_share) (const struct SiftAggSpec *spec);
	Cost		(*stored_read_cost) (const struct SiftAggSpec *spec, double rows, double stored, Oid *summary_oid_out);
	bool		(*cohort_worth_stored) (const struct SiftAggSpec *const *specs, int nspecs, double star_sel, double dead_probe_cost);
} SiftPreaggOps;
#define SIFT_SCOPE_LAYOUT_MEAS	SIFT_SCOPE_MEAS_CAP
#define SIFT_SCOPE_LAYOUT_DIMS	8
#define SIFT_SCOPE_LAYOUT_ROLLUPS 4
#define SIFT_SCOPE_LAYOUT_FLAGS	3
#define SIFT_SCOPE_LAYOUT_FLAG_LEN 64
typedef enum SiftScopeLayoutDimKind
{
	SIFT_SLDIM_INT = 0,
	SIFT_SLDIM_DICT = 1,
	SIFT_SLDIM_KEY_EXISTS = 2,
	SIFT_SLDIM_ARR_FLAGS = 3
} SiftScopeLayoutDimKind;
typedef struct SiftScopeLayoutDim
{
	int			col;			/* 1-based relation column (index pos or table attno) */
	int			path;			/* 1 + leaf id for shredded path/child, 0 for plain column */
	uint8		kind;			/* SiftScopeLayoutDimKind */
	uint8		nflags;			/* for SIFT_SLDIM_ARR_FLAGS: 1..3 */
	char		flags[SIFT_SCOPE_LAYOUT_FLAGS][SIFT_SCOPE_LAYOUT_FLAG_LEN];
} SiftScopeLayoutDim;
typedef struct SiftScopeLayoutRollup
{
	uint8		nd;
	uint8		dim[3];
} SiftScopeLayoutRollup;
#define SIFT_SCOPE_LAYOUT_LIST_CUBES	4
#define SIFT_SCOPE_LAYOUT_LC_STR		3
#define SIFT_SCOPE_LAYOUT_LC_VAL		2
typedef struct SiftScopeLayoutListCube
{
	uint16		parent_leaf;
	uint8		nstr;
	uint8		nval;
	uint8		complete;
	uint16		str_leaf[SIFT_SCOPE_LAYOUT_LC_STR];
	uint16		val_leaf[SIFT_SCOPE_LAYOUT_LC_VAL];
	uint8		val_is_float[SIFT_SCOPE_LAYOUT_LC_VAL];
} SiftScopeLayoutListCube;
typedef struct SiftScopeLayout
{
	uint64		summary_gen;
	Bitmapset  *ring_cols;
	int         topk;
	int			member_col;
	int			time_col;		/* 0: none */
	bool		has_entity_month;
	bool		has_em_day_masks;
	bool		has_dsets;
	int			nmeas;
	int			meas_col[SIFT_SCOPE_LAYOUT_MEAS];
	int			meas_path[SIFT_SCOPE_LAYOUT_MEAS];	/* 1 + the leaf of a shredded measure, 0 for an attribute */
	char		meas_key[SIFT_SCOPE_LAYOUT_MEAS][64];
	SiftMeasMask float_meas;
	SiftMeasMask bin_meas;
	SiftMeasMask complete_map_meas;	/* bit per slot: map leaf is completely covered with 0 exceptions/JNULL */
	double		bin_cut[SIFT_SCOPE_LAYOUT_MEAS][2];
	uint8		meas_scale[SIFT_SCOPE_LAYOUT_MEAS];	/* a numeric measure: the digits after the point of its scaled integer */
	int			ndims;
	SiftScopeLayoutDim dims[SIFT_SCOPE_LAYOUT_DIMS];
	int			nrollups;
	SiftScopeLayoutRollup rollups[SIFT_SCOPE_LAYOUT_ROLLUPS];
	uint8		nlist_cubes;
	SiftScopeLayoutListCube list_cubes[SIFT_SCOPE_LAYOUT_LIST_CUBES];
} SiftScopeLayout;
struct CustomScanMethods;
typedef struct SiftScopeMembers
{
	uint32		n;
	Datum	   *member;
	uint32	   *nkeys;
} SiftScopeMembers;
typedef enum SiftScopeReadiness
{
	SIFT_SCOPE_READY,
	SIFT_SCOPE_STALE,
	SIFT_SCOPE_SERIALIZABLE,
	SIFT_SCOPE_TRACKING_UNSEALED,
	SIFT_SCOPE_SNAPSHOT,
	SIFT_SCOPE_STAGED
} SiftScopeReadiness;
typedef struct SiftScopeOps
{
	bool		(*readable) (Relation rel);
	SiftScopeReadiness (*readiness) (Relation rel, Snapshot snap);
	SiftScopeReadiness (*derived_readiness) (Relation base, Relation summary, Snapshot snap);
	int			(*nscopes) (Relation rel);
	bool		(*layout) (Relation rel, int ord, SiftScopeLayout *out);
	bool		(*derived_layout) (Relation base, Relation summary, SiftScopeLayout *out);
	bool		(*excl_ok) (Relation rel, int ord, int col);
	bool		(*ring_col) (Relation rel, int col);
	bool		(*key_codes) (Oid key_type, Oid typid);
	const struct CustomScanMethods *exec;
	void		(*key_members) (Relation heap, Relation rel, int ord, Snapshot snap, Oid key_type, const Datum *keys, int nkeys, Oid member_type, const ScanKeyData *quals, int nquals, MemoryContext cx,
								bool by_key, SiftScopeMembers *out, const struct SiftScopeRouter **router);
	void		(*upper_paths) (PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);
	void		(*topk_paths) (PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel);
	bool		(*route_key) (PlannerInfo *root, RelOptInfo *fact, RelOptInfo *pairs, IndexOptInfo *ix, AttrNumber fact_att, AttrNumber pairs_att, int *ord, Expr **keys, Oid *summary);
	bool		(*route_member) (PlannerInfo *root, RelOptInfo *fact, RelOptInfo *dim, IndexOptInfo *ix, AttrNumber fact_att, int *ord, Oid *summary);
	bool		(*key_rows) (Oid base_oid, Oid summary_oid, int ord, const int64 *keys, int nkeys, uint64 *rows);
	bool		(*topk_window_in_reach) (Oid base_oid, Oid summary_oid, int ord, const int64 *keys, int nkeys, int64 hi, int want);
	bool		(*members_covered) (Oid base_oid, Oid summary_oid, int ord, int64 key, const int64 *vals, int nvals);
	bool		(*key_summary_state) (Oid base_oid, Oid summary_oid, int ord, const int64 *keys, int nkeys,
									  bool *published, int *dirty_members, double *dirty_lookup_pages);
	bool		(*route_share_est) (Oid summary_oid, int ord, const int64 *keys, int nkeys, double *share_out);
	const struct SiftScopeRouter *(*build_router) (Relation index, Relation summary, int ord, Snapshot snap, const int64 *keys, int nkeys, MemoryContext cx);
	const struct SiftScopeRouter *(*build_member_router) (Relation index, Relation summary, int ord, Snapshot snap, const int64 *members, int nmembers, MemoryContext cx);
	uint32		(*router_nparts) (const struct SiftScopeRouter *r);
	void		(*router_counts) (const struct SiftScopeRouter *r, int64 *kept, int64 *total);
	bool		(*router_equal) (const struct SiftScopeRouter *a, const struct SiftScopeRouter *b);
	const struct SiftScopeRouter *(*router_intersect) (const struct SiftScopeRouter *a, const struct SiftScopeRouter *b, MemoryContext cx);
	bool		(*probe_members) (Relation index, Relation summary, int ord, Snapshot snap,
								  const int64 *keys, int nkeys, const int64 *members, int nmembers, bool *keep);
} SiftScopeOps;
typedef struct SiftHybridScan
{
	Relation	heap;
	Relation	index;			/* the index of a sift_col; NULL for a sift_table */
	Snapshot	snap;
	ScanKey		keys;			/* the keys the store takes */
	int			nkeys;
	const SiftColPred *ext_preds;
	int			n_ext_preds;
	const int  *leaves;			/* the columns the sink reads (NULL: none) */
	int			nleaves;
	const struct SiftTidBridge *bridge;
	uint64	   *granules_seen;
	uint64	   *granules_skipped;
	uint64	   *parts_skipped;
	bool		heap_decide;
	const struct SiftStoreQuals *quals;	/* a sift_table: its predicates */
} SiftHybridScan;
typedef struct SiftHybridOps
{
	bool		numeric_keys;
	bool		facet_docvalues;	/* bridge-pruned doc-values scan compatible with caller-enforced RLS */
	void		(*scan) (const SiftHybridScan *s, void (*sink) (void *arg, const struct SiftHybridBatch *batch), void *arg);
	uint64		(*survey) (const SiftHybridScan *s);
	bool		(*table_has_preds) (const struct SiftStoreQuals *q);
	struct SiftAggScan *(*fold_begin) (const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation heap, Relation index, Snapshot snap, struct SiftAggScanStats *stats,
									  bool (*recheck) (void *arg, uint64 key), void *recheck_arg);
	const struct SiftAggFoldCol *(*fold_cols) (const struct SiftAggScan *f, int *n);
	void		(*fold_batch_scored) (struct SiftAggScan *f, const uint64 *tid, const uint64 *live, const uint64 *maybe, const void *views, const float4 *score, int n,
									  bool (*vm_trusted) (void *arg), void *vm_arg);
	void		(*fold_end) (struct SiftAggScan *f);
	bool		(*can_hybrid) (Oid relid, bool is_table);
	struct SiftAggSource *(*open_hybrid) (EState *estate, const struct SiftAggInput *in,
										 const struct SiftAggVexpr *quals, const void *match_set,
										 bool with_scores);
	bool		(*batch_scores) (struct SiftAggSource *src, const float4 **scores, uint16 *n);
} SiftHybridOps;
typedef struct SiftGpuDictView
{
	uint32		n;
	const uint32 *off;
	const char *bytes;
} SiftGpuDictView;
typedef struct SiftGpuOps
{
	struct SiftGpuPlan *(*plan) (const struct SiftGpuQuery *q, MemoryContext mcxt);
	void		(*free) (struct SiftGpuPlan *p);
	bool		(*load) (struct SiftGpuPlan *p, uint32 g0, uint32 gmax, uint64 max_bytes, const uint8 *resident, uint32 *g1, const char **why);
	void		(*unload) (struct SiftGpuPlan *p);
	void		(*keys) (const struct SiftGpuPlan *p, SiftVkKey *out);
	void		(*tab_key) (const struct SiftGpuPlan *p, uint32 g0, uint32 g1, SiftVkTabKey *out);
	void		(*part) (const struct SiftGpuPlan *p, uint32 i, uint32 *g0, uint32 *g1);
	SiftGpuDictView (*dict) (const struct SiftGpuPlan *p, uint32 i, int slot);
	void		(*locate) (const struct SiftGpuPlan *p, uint32 i, uint32 *part_id, uint64 *part_gen, uint32 *granule);
	bool		(*covers) (const struct SiftGpuPlan *p, uint64 part_gen);
} SiftGpuOps;
typedef struct SiftZoneOps
{
	bool		table_text;		/* scan_table reads the rows of a text match by the chunks of its hits (next_chunk) */
	bool		table_star;		/* scan_table reads the rows beside the dimensions of a star join (star) */
	bool		table_json;		/* compile_quals of a table takes the JSON type and key tests of its documents (jsonqual) */
	int			batch_cols;		/* the most columns a batch of the scan holds: a statement that reads more is not planned (0: no limit) */
	uint32		in_keys_max;	/* the most keys of a dimension of a star join scan_run takes as an IN key, which its point directories answer (more: their range only) */
	struct SiftStoreQuals *(*compile_quals) (Relation heap, List *indexqual, List *jsonqual, MemoryContext cx);
	void		(*bind_quals) (Relation heap, struct SiftStoreQuals *q, ExprContext *econtext);
	bool		(*quals_keys) (const struct SiftStoreQuals *q, ScanKey *keys, int *nkeys);
	void		(*scan_table) (const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation rel, const struct SiftStoreQuals *quals, Snapshot snap, const uint64 *skip,
							   int nskip, struct SiftAggScanStats *stats, struct SiftAggStarRun *star, bool (*next_chunk) (void *arg, const struct SiftTidBridge **bridge),
							   void *chunk_arg);
	void		(*scan_run) (const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const uint64 *skip,
							 int nskip, const struct SiftScopeRouter *router, struct SiftAggScanStats *stats, struct SiftAggStarRun *star,
							 bool (*next_chunk) (void *arg, const struct SiftTidBridge **bridge), void *chunk_arg);
	void		(*scan_arms) (struct SiftAggFuseCohort *cohort, const struct SiftAggScanArm *arms, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap);
} SiftZoneOps;
typedef struct SiftDictOps
{
	bool		(*has_dict32) (Oid relid, bool is_table, int att);
} SiftDictOps;
typedef struct SiftStoreParOps
{
	struct SiftAggScan *(*begin) (const struct SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap,
								 struct SiftAggScanStats *stats, struct SiftAggStarRun *star, struct SiftAggRows *rows, void (*emit) (void *arg, const struct SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec),
								 void *emit_arg);
	void		(*plan) (struct SiftAggScan *s, const struct SiftScopeRouter *router, SiftParPlan *out);
	void		(*morsel_begin) (struct SiftAggScan *s, const uint64 *staged_dead, uint32 nstaged);
	void		(*morsel) (struct SiftAggScan *s, struct SiftAggGroup *into, const SiftParPartHdr *ref, uint32 first, uint32 n);
	void		(*unmatched) (struct SiftAggScan *s);
	void		(*end) (struct SiftAggScan *s);
	bool		(*zones) (struct SiftAggScan *s, const SiftParPlan *plan, AttrNumber attno, SiftUnitZone *out);
	void		(*source_plan) (EState *estate, const struct SiftAggInput *in, SiftParPlan *out);
	Size		(*plan_window) (void);
	void		(*plan_stream) (struct SiftAggScan *s, const struct SiftScopeRouter *router, Size window_bytes,
								void (*emit) (void *arg, const SiftParPlan *page), void *arg);
	void		(*morsel_begin_stream) (struct SiftAggScan *s, bool (*is_staged_dead) (void *arg, uint64 id), void *arg);
	void		(*morsel_set_cdview) (struct SiftAggScan *s, SiftParCdViewRead read_fn, void *arg);
} SiftStoreParOps;
typedef struct SiftJsonbOps
{
	int			(*key_leaf) (Oid relid, bool is_table, int att, const List *path);
	int			(*member_leaf) (Oid relid, int att, const List *path);	/* the leaf of the float8 or text values of the members of the map `path` (its last key is the member's), or of the float8, integer or bool values of the path declared, of the document attribute att of the index or the table, -1: none */
	bool		key_exists;		/* the scan tests jsonb_exists(document, key) on the leaf of the key (SIFT_COLOP_KEY_EXISTS), the documents that are no object included */
	bool		key_presence;	/* the scan reads whether a document has a key as a column of its batches (SIFT_AGG_JPRES_VATT), the documents that are no object included */
	bool		exact_values;	/* the scan of the store gives what a document gives the heap: the value of a key that its leaf cannot hold, read from the exception of its row, and the array an index expression computes;
								 * its unnest reads any column of the table beside the elements but a document shredded into the leaves of its paths (without it, the typed leaves only: no whole document,
								 * no numeric read as datums) */
	bool		array_length;	/* the scan reads jsonb_array_length of a list the paths option declares as a member whose leaf is the group of the list (SiftAggCol.jmember), and raises PostgreSQL's error for a value that is no array */
	bool		unnest_keys;	/* its unnest reads whether a document has a key (SIFT_AGG_JPRES_VATT) beside the elements, from the chunks of the leaf of the key */
	bool		(*paths_plan_cheap) (Relation rel, bool is_table);
	bool		(*paths_exact) (Relation rel, bool is_table, const Bitmapset *paths);
	bool		(*recordset_exact) (Relation rel, bool is_table, int group_leaf, const Bitmapset *paths);
	bool		(*float8_paths_bounded) (Relation rel, bool is_table, const Bitmapset *paths, double limit);
	bool		int_casts;		/* the scan reads (doc ->> 'key')::int2, int4 or int8 from the integer leaf of the key, and a value the leaf cannot hold from the exception of its row, as the cast reads it */
	bool		doc_presence;	/* IS [NOT] NULL of a document is the test of its "<column>#present" leaf: a scan key of the column, and the integer the leaf holds (SIFT_AGG_JHELD_VATT) as a column of the batches */
	bool		row_quals;		/* its unnest narrows the rows of the table by the quals no scan key says (SiftAggSpec.vqual, agg/qual/bqual.h) */
	bool		path_casts;		/* the scan reads the cast of the jsonb of a declared top-level path to float8, an integer or bool ((doc -> 'key')::bool) from a leaf of that type, and casts a value
								 * the leaf cannot hold from the document of its row, as PostgreSQL does (exact_values: from the exception of its row, of any member and leaf) */
	bool		raise_after_quals;	/* the scan raises the error of the cast of a value of an exception (to float8, to bool) only for the rows its batch quals keep, as PostgreSQL's WHERE does */
	bool		raise_after_filter;	/* the scan raises the error of a column that only aggregates with a FILTER take only for the rows one of those FILTERs keeps, as PostgreSQL casts their arguments */
	bool		raise_in_groups;	/* the scan of a star join raises the error of a read of a fact row (not of its quals) when the row reaches the groups: a row the join drops raises nothing */
	bool		unnest_raise_rows;	/* its unnest reads a row whose cast raises again from the heap, where the quals of the table decide it in PostgreSQL's order (SiftAggExt.heap_where) */
	bool		tests_raise_in_groups;	/* its unnest of tests alone (SiftAggExt.row_tests) raises the error of a read of a row from the heap (not of its quals) when the row reaches the end of the join */
	bool		streams;		/* its unnest reads the elements of several arrays of a row (SiftAggExt.nstreams) */
	bool		where_flags;	/* the clauses of the table an unnest of an index decides read the flags of its tests (SIFT_AGG_XFLAG_VATT): a containment of lists in the WHERE is a test */
	bool		table_elems;	/* its unnest of a sift_table reads the elements of the declared paths of its store; a row they cannot hold, and every row of a statement a qual of which only the row decides, is read again by its address */
	bool		(*path_declared) (Oid relid, bool is_table, int att, const List *path);	/* the paths option of the index declares the path (a list of String keys) of the document attribute att */
	void		(*unnest_run) (const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap,
							   const struct SiftScopeRouter *router, struct SiftAggScanStats *stats, struct SiftAggStarRun *star);
	void		(*unnest_arms) (struct SiftAggFuseCohort *cohort, const struct SiftAggScanArm *arms, Relation heap, Relation index, Snapshot snap, bool *alone);
	bool		(*unnest_two_level) (const struct SiftAggSpec *outer_spec, struct SiftAggGroup *outer_group, const struct SiftTwoCellsPlan *plan,
									 const struct SiftAggSpec *inner_spec, struct SiftAggGroup *inner_group, Relation heap, Relation index, ScanKey keys, int nkeys,
									 Snapshot snap, const struct SiftScopeRouter *router, struct SiftAggScanStats *stats, struct SiftAggStarRun *star, bool *used_fallback);
	bool		(*unnest_two_level_multi) (struct SiftTwoSharedArm *arms, int narms,
										   Relation heap, Relation index, ScanKey keys, int nkeys,
										   Snapshot snap, const struct SiftScopeRouter *router);
	bool		(*two_lookup_distinct_ok) (const struct SiftAggStarRun *star, const struct SiftTwoExtPlan *ext);
	struct TwoGranSet *(*two_gran_set_new) (MemoryContext cx);
	bool		(*two_scope_eligible) (const struct SiftAggSpec *inner_spec);
	bool		(*two_stream_specs) (const struct SiftAggSpec *const *specs, int n);
	bool		(*two_scope_level) (const struct SiftAggSpec *outer_spec, struct SiftAggGroup *outer_group,
									const struct SiftTwoExtPlan *ext, const struct SiftAggSpec *inner_spec,
									PlanState *inner_ps, Relation heap, Relation index, ScanKey keys, int nkeys,
									Snapshot snap, struct SiftAggStarRun *star, struct TwoHash *spine_hash,
									TupleDesc arm_desc, bool *delta_mode_out);
	const SiftStoreParOps *unnest_par;	/* the unnest of an index in the participants of a parallel run, NULL: it runs in one process */
} SiftJsonbOps;
typedef struct SiftConnOps
{
	int			(*conn) (Relation heap, Relation index, AttrNumber fk, Oid parent, AttrNumber key, Oid *parent_index);
	const char *(*proof) (Relation index, int c, SiftConnStamp *oldest, bool *clean);
} SiftConnOps;
typedef struct SiftStoreOps
{
	const char *name;			/* "f2", "f1", "test" */
	bool		any_am;			/* owns_rel decides by the relation alone: it may own a relation of any access method (a format of ours owns the indexes of sift_col and the tables of sift_table only) */
	bool		(*owns_rel) (Oid relid, bool is_table);
	bool		(*schema) (Oid relid, bool is_table, SiftStoreSchema *out);
	bool		(*stats) (Oid relid, bool is_table, SiftStoreStats *out);
	struct SiftAggSource *(*open) (EState *estate, const struct SiftAggInput *in,
								  const struct SiftAggVexpr *quals, bool sorted);
	bool		(*leaf_holds) (Oid relid, bool is_table, int att, int cls);
	const struct SiftCardStatsView *(*card_view) (Oid relid, bool is_table);
	bool		(*cached_open) (Oid relid);
	double		(*range_prune) (Oid indexoid, const List *quals);
	int			(*card_leaf) (Oid indexoid, int col);
	const SiftDeltaOps *delta;
	const SiftOrderOps *order;
	const SiftPreaggOps *preagg;
	const SiftScopeOps *scope;
	const SiftHybridOps *hybrid;
	const SiftGpuOps *gpu;
	const SiftZoneOps *zone;
	const SiftDictOps *dict;
	const SiftStoreParOps *par;
	const SiftJsonbOps *jsonb;
	const SiftConnOps *conn;
} SiftStoreOps;
#define sift_store_ops_register ((void (*)(const SiftStoreOps *ops)) sift_vtbl_runtime_crt_host[100])
#define sift_store_ops_unregister ((void (*)(const SiftStoreOps *ops)) sift_vtbl_runtime_csys[14])
extern const SiftStoreOps *sift_store_ops_for_oid(Oid relid, bool is_table);
extern const SiftStoreOps *sift_store_ops_require(Oid relid, bool is_table);
extern const SiftOrderOps *sift_store_order_ops(Oid relid, bool is_table);
extern bool sift_store_ops_may_own(Oid relam, bool is_table);
#define sift_store_ops_any ((bool (*)(void)) sift_vtbl_runtime_csys[9])
extern bool sift_store_ops_any_am(void);
extern int	sift_store_ops_count(void);
extern const SiftStoreOps *sift_store_ops_at(int i);
extern bool sift_store_commute_opexpr(OpExpr *q, Node **lp, Node **rp);
extern void sift_store_deconstruct_array(ArrayType *arr, Oid elemtype, Datum **el, bool **nl, int *n);
extern Expr *sift_store_table_qual(const SiftStoreSchema *t, Expr *clause);
#endif /* SIFT_CORE_STORE_OPS_H */

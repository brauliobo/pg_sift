#ifndef SIFT_TABLE_F1_FFI_H
#define SIFT_TABLE_F1_FFI_H
extern void (*const sift_vtbl_core_host_pg[])(void);
extern void (*const sift_vtbl_f1_host[])(void);
extern void (*const sift_vtbl_f1_host_pg[])(void);
extern void (*const sift_vtbl_f1_host_pg_testing[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg[])(void);
extern void (*const sift_vtbl_table_host_pg[])(void);
#include "core/host.h"
#include "access/tableam.h"
#include "storage/read_stream.h"
#include "utils/snapshot.h"
#include "col/f1/portable.h"
#include "col/f1/portable.h"
#include "core/f1/page.h"
#include "core/f1/tomb/tomb.h"
#include "core/span.h"
#include "col/ffi.h"
#include "postgres.h"
#include "storage/lockdefs.h"
#include "utils/relcache.h"
#include "col/f1/ffi.h"
#define SIFT_TBL_MAX_OFF		MaxHeapTuplesPerPage
#define SIFT_TBL_MAX_WBUF_PAGES 1024
typedef struct SiftTblWbufHdr
{
	uint32		magic;
	uint32		flags;			/* reserved (was a sealed flag: a sealed segment is told by the flags of its pages) */
	uint64		vbase;			/* first vblock; page i is vblock vbase + i */
	uint32		vcap;			/* vblocks reserved (>= the pages the segment may take) */
	uint32		npages;
	BlockNumber page[SIFT_TBL_MAX_WBUF_PAGES];
} SiftTblWbufHdr;
#define TBL_WBUF_HDR_USED	(MAXALIGN(sizeof(SiftWbufHeaderData)) + sizeof(SiftTblWbufHdr))
typedef struct SiftTblPageHdr
{
	BlockNumber next;
	uint16		nrows;			/* slots used */
	uint16		flags;
	uint32		vblock;
	BlockNumber ovf_next;		/* OVERFLOW pages: the next page of the row's bytes */
	uint16		slot[SIFT_TBL_MAX_OFF];
} SiftTblPageHdr;
#define TBL_PAGE(page)	((SiftTblPageHdr *) SiftPageGetData(page))
#define TBL_PAGE_INIT	MAXALIGN(sizeof(SiftTblPageHdr))
typedef struct SiftTblRec
{
	uint32		len;			/* bytes of the row (MinimalTuple t_len) */
	TransactionId xmin;
	CommandId	cmin;
	uint16		flags;
	uint16		inline_len;		/* bytes of the row stored in this record (0 for an overflow row) */
	uint32		aux;			/* OVF: first overflow block */
	uint32		token;			/* SPEC: the speculative insertion token */
} SiftTblRec;
StaticAssertDecl(sizeof(SiftTblPageHdr) + 16 < BLCKSZ / 4, "page header leaves room for rows");
StaticAssertDecl(TBL_WBUF_HDR_USED <= SIFT_PAGE_PAYLOAD, "write buffer header fits a page");
typedef struct SiftTblSeg
{
	uint64		gen;
	BlockNumber hdr;
	uint64		vbase;
	uint32		vcap;
	uint32		npages;			/* pages known */
	BlockNumber page[SIFT_TBL_MAX_WBUF_PAGES];
} SiftTblSeg;
typedef struct SiftTblRel
{
	Oid			relid;
	RelFileNumber relnumber;
	MemoryContext cxt;
	bool		initialized;	/* blocks exist and carry the table layout */
	bool		invalid;		/* relcache invalidation: replaced by the next sift_tbl_rel */
	SiftDirSnapshot *dir;		/* in cxt: sift_tbl_dir_load replaces it */
	int			nwbuf;
	SiftTblSeg *wbuf;			/* [nwbuf], directory order = ascending vbase */
	uint32		wbuf_version;	/* the directory version wbuf was built for (dir.version is also set by the readers of the directory that do not rebuild it) */
	SiftTombLog tomb;			/* the log of deleted, updated and locked versions (core/f1/tomb/tomb.h) */
	struct HTAB *hops;
	uint64		hops_gen;
	uint64		tgt_gen;
	BlockNumber tgt_blk;
	Size		tgt_room;
	struct SiftTblLayout *layout;
	struct SiftTblGroupCache *gcache;
	bool		fresh;			/* the new table of a rewrite: nobody else reads it, its released extents are reusable at once */
	uint64		defrag_tombs;
	uint64		defrag_scans;	/* the reads of the table then (the scan count of the metapage) */
	int64		defrag_free;
	int64		defrag_at;
	uint64		defrag_vblock;	/* the next virtual block then: a write buffer opened since is a writer that reuses the free blocks */
	TransactionId settle_horizon;	/* the oldest xmin when this backend last asked for the settling of closed write buffers: they wait for it to move */
	struct SiftTblOpts *opts;	/* the options set on this table (sift.table_set_option), read with the cache entry */
} SiftTblRel;
extern void sift_tbl_refresh(Relation rel, SiftTblRel *st);
extern void sift_tbl_refresh_full(Relation rel, SiftTblRel *st);
extern uint64 sift_tbl_nvblocks(Relation rel);
#define sift_tbl_page_rec ((const SiftTblRec *(*)(Page page, uint64 gen, uint32 off)) sift_vtbl_f1_host_pg[113])
extern BlockNumber sift_tbl_wbuf_page(Relation rel, SiftTblSeg *seg, uint32 idx);
extern bool sift_tbl_load_vblock_in(Relation rel, SiftTblSeg *segs, int nsegs, BlockNumber vblock, Page copy, uint64 *gen, bool *held);
#define sift_tbl_chains ((const SiftTombLog *(*)(Relation rel)) sift_vtbl_f1_host_pg[108])
#define sift_tbl_filter_page ((int (*)(IndexFetchTableData *fetch, Snapshot snapshot, BlockNumber vblock, uint64 *offmask)) sift_vtbl_f1_host_pg[109])
extern void sift_tbl_f1_check(struct SiftCheck *ck, Relation rel);
extern Buffer sift_tbl_lock_page(Relation rel, const SiftTblSeg *seg, uint32 idx);
extern bool sift_tbl_f1_chain_end(Relation rel, uint64 tid, TransactionId *xmin, CommandId *cmin, TransactionId *xmax, CommandId *cmax);
extern TableScanDesc sift_tbl_scan_begin(Relation rel, Snapshot snapshot, int nkeys, struct ScanKeyData *key,
										 ParallelTableScanDesc pscan, uint32 flags);
extern void sift_tbl_scan_end(TableScanDesc scan);
extern void sift_tbl_scan_rescan(TableScanDesc scan, struct ScanKeyData *key, bool set_params, bool allow_strat,
								 bool allow_sync, bool allow_pagemode);
extern bool sift_tbl_scan_getnextslot(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot);
extern void sift_tbl_scan_set_tidrange(TableScanDesc scan, ItemPointer mintid, ItemPointer maxtid);
extern Size sift_tbl_parallelscan_estimate(Relation rel);
extern Size sift_tbl_parallelscan_initialize(Relation rel, ParallelTableScanDesc pscan);
extern void sift_tbl_parallelscan_reinitialize(Relation rel, ParallelTableScanDesc pscan);
extern void sift_tbl_index_fetch_reset(IndexFetchTableData *data);
extern void sift_tbl_index_fetch_end(IndexFetchTableData *data);
extern bool sift_tbl_index_fetch_tuple(IndexFetchTableData *scan, ItemPointer tid, Snapshot snapshot,
									   TupleTableSlot *slot, bool *call_again, bool *all_dead);
extern bool sift_tbl_tuple_fetch_row_version(Relation rel, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot);
extern bool sift_tbl_tuple_tid_valid(TableScanDesc scan, ItemPointer tid);
extern void sift_tbl_tuple_get_latest_tid(TableScanDesc scan, ItemPointer tid);
extern bool sift_tbl_tuple_satisfies_snapshot(Relation rel, TupleTableSlot *slot, Snapshot snapshot);
extern TransactionId sift_tbl_index_delete_tuples(Relation rel, TM_IndexDeleteOp *delstate);
#if PG_VERSION_NUM >= 180000
extern bool sift_tbl_scan_bitmap_next_tuple(TableScanDesc scan, TupleTableSlot *slot, bool *recheck,
											uint64 *lossy_pages, uint64 *exact_pages);
#endif
extern bool sift_tbl_scan_analyze_next_block(TableScanDesc scan, ReadStream *stream);
extern double sift_tbl_index_build_range_scan(Relation table_rel, Relation index_rel, struct IndexInfo *index_info,
											  bool allow_sync, bool anyvisible, bool progress, BlockNumber start_blockno,
											  BlockNumber numblocks, IndexBuildCallback callback, void *callback_state,
											  TableScanDesc scan);
extern void sift_tbl_index_validate_scan(Relation table_rel, Relation index_rel, struct IndexInfo *index_info,
										 Snapshot snapshot, struct ValidateIndexState *state);
extern void sift_tbl_relation_vacuum(Relation rel, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bstrategy);
extern bool sift_tbl_scan_sample_next_block(TableScanDesc scan, struct SampleScanState *scanstate);
extern bool sift_tbl_scan_sample_next_tuple(TableScanDesc scan, struct SampleScanState *scanstate,
											TupleTableSlot *slot);
typedef struct SiftTblLayout SiftTblLayout;
typedef struct SiftTblGroupScan SiftTblGroupScan;
extern void sift_tbl_f1_paths_check(Relation rel, AttrNumber attno, const char *spec);
extern void sift_tbl_slot_init(void);
extern const TupleTableSlotOps *sift_tbl_slot_ops(void);
extern const size_t *sift_f1_pg_off(void);
extern void sift_tbl_net_refresh(Relation rel, SiftTblRel *st);
extern PGDLLIMPORT int sift_tbl_max_segments;
extern PGDLLIMPORT int sift_tbl_vblock_floor;
extern PGDLLIMPORT int sift_tbl_init_gate;
extern Datum sift_tbl_f1_option_names(void);
extern char *sift_tbl_f1_option_default(const char *name, const char **setting);
extern PGDLLIMPORT int sift_tbl_seal_gate;
#ifdef SIFT_TESTING
#define sift_tbl_gate(number)	sift_test_hold(number)
#else
#define sift_tbl_gate(number)	((void) 0)
#endif
extern PGDLLIMPORT char *sift_tbl_compression_spec;
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_load_publish;
extern PGDLLIMPORT bool sift_test_load_reap_late;
extern PGDLLIMPORT int sift_test_load_unit_bytes;
extern PGDLLIMPORT int sift_test_load_segment_kb;
extern PGDLLIMPORT int sift_test_vacuum_batch_bytes;
extern PGDLLIMPORT bool sift_test_bitmap_no_visible;
extern PGDLLIMPORT int sift_test_bitmap_bulk_rows;
#endif
#define SIFT_TBL_KEY_MAX	8		/* columns of a key_order */
extern const TableAmRoutine sift_tbl_f1_methods;
typedef struct SiftTblMaintain
{
	bool		busy;			/* another VACUUM or pass has the table: nothing was done */
	int64		dead_rows;		/* liveness bits cleared */
	int			promoted;
	int			merged;
	BlockNumber blocks_before;
	BlockNumber blocks_after;
} SiftTblMaintain;
#define sift_tbl_maintain ((void (*)(Relation rel, bool background, bool clear, SiftTblMaintain *r)) sift_vtbl_f1_host_pg[112])
extern void sift_tbl_f1_cost_init(void);
extern bool sift_f1_tbl_owns(Oid relid);
extern SiftF1Rel sift_f1_rel_open(Oid relid, bool is_table);
extern void sift_f1_rel_close(const SiftF1Rel *r);
#define sift_f1_tbl_layout ((SiftSrcLayout *(*)(Relation rel)) sift_vtbl_f1_host_pg[40])
#define sift_f1_tbl_stats ((void (*)(Relation rel, SiftSrcStats *st)) sift_vtbl_f1_host_pg[41])
extern void sift_f1_tbl_preagg(Relation rel, SiftSrcPreagg *pa);
extern void sift_f1_tbl_read(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcVec *vec);
extern bool sift_f1_tbl_dict_match(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *lut);
extern bool sift_f1_tbl_filter_text(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, bool negate, uint64 *bits, bool *left);
typedef struct SiftTblScanSeg {
	uint64 gen;
	uint64 vbase;
	BlockNumber hdr;
	uint16 vcap;
	uint16 npages;
} SiftTblScanSeg;
StaticAssertDecl(SIFT_TBL_MAX_WBUF_PAGES <= PG_UINT16_MAX, "snapshot page counts fit");
StaticAssertDecl(SIFT_DIR_POLICY_MAX * sizeof(SiftTblScanSeg) + sizeof(SiftTblSeg) <= 32 * 1024,
				 "write buffer snapshot and current page map fit the scan window");
typedef struct SiftTblCursor {
	int index;
	uint32 first;
	bool forward;
	uint64 requests;
	uint64 comparisons;
	uint64 transitions;
	uint64 reversals;
} SiftTblCursor;
StaticAssertDecl(sizeof(SiftTblCursor) <= 128, "write buffer cursor fits");
typedef struct SiftTblParallel {
	ParallelTableScanDescData base;
	pg_atomic_uint64 next;
	uint64 nunits;
	uint64 nwbuf;
	int nsegs;
	Size dir_len;
	char data[FLEXIBLE_ARRAY_MEMBER];
} SiftTblParallel;
typedef struct F1ScanRsBox {
	MemoryContextCallback cb;
	void *rs;
} F1ScanRsBox;
typedef struct SiftTblScan {
	TableScanDescData base;
	const SiftTableFormatOps *ops;
	SiftTblRel *st;
	void *rs;
	F1ScanRsBox *rs_box;
	MemoryContext rowcxt;
	TupleDesc desc;
	bool snap_registered;
	int nseg;
	const SiftTblScanSeg *seg;
	SiftTblCursor cursor;
	SiftTblSeg map;
	uint32 ndpages;
	const SiftTblScanSeg *cur;
	BlockNumber curv;
	Page copy;
	uint32 nrows;
	const SiftTblRec *rec;
	const SiftDirSnapshot *dir;
	SiftTblGroupScan *g;
	Bitmapset *want;
	SiftTblParallel *par;
	uint64 an_p, an_m, an_v;
	uint64 *an_ranges;
	int an_nranges;
	uint32 an_keep;
	uint64 an_mask[(SIFT_TBL_MAX_OFF + 63) / 64];
} SiftTblScan;
#include "postgres.h"
#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "fmgr.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"
#include "access/heapam.h"
#include "access/skey.h"
#include "access/transam.h"
#include "catalog/namespace.h"
#include "catalog/pg_class.h"
#include "catalog/pg_type.h"
#include "commands/defrem.h"
#include "executor/tuptable.h"
#include "optimizer/optimizer.h"
#include "utils/jsonb.h"
#include "utils/tuplestore.h"
#include "col/ffi.h"
#include "col/f1/ffi.h"
#include "col/f1/portable.h"
#include "col/pg.h"
#include "col/pg.h"
#include "core/runtime.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/pg.h"
#include "core/f1/tomb/tomb.h"
#include "core/limits.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "core/sift.h"
#include "core/scan_types.h"
#include "core/span.h"
#include "postgres/ffi.h"
#define CF_TRY(err, ...) \
	do { \
		SiftStatus _cf_st = SIFT_STATUS_OK; \
		SIFT_HOST_TRY((err), _cf_st) { __VA_ARGS__; } \
		SIFT_HOST_CATCH(); \
		return _cf_st; \
	} while (0)
#define CF_CALL(rel, expr) SIFT_RS_CALL((rel), (expr))
#define CF_RET(rel, ty, init, expr) \
	do { \
		ty _cf_o = init; \
		SIFT_RS_CALL((rel), (expr)); \
		return _cf_o; \
	} while (0)
#include "datatype/timestamp.h"
extern void sift_rs_col_default_class_inval(void);
extern void sift_rs_col_expand_ko_offsets(const int *ko_names, int n, bool autochosen, int *lead_out, int *last_out, int *group_out, int *key_out);
extern SiftStatus sift_rs_col_hear_swap_xact(bool is_pre_commit, bool is_abort, bool has_xid, SiftErrBuf *err);
#define sift_rs_col_init_relopts ((SiftStatus (*)(uint32 kind, SiftErrBuf *err)) sift_vtbl_table_host_pg[13])
extern SiftStatus sift_rs_col_like_handed_pattern(const char *pat, int len, bool infix, char **out_pat, int *out_kind, SiftErrBuf *err);
extern SiftStatus sift_rs_col_maint_sql(int which, void *fcinfo, Datum *out_d, SiftErrBuf *eb);
extern SiftStatus sift_rs_col_offers_order(bool creating_ext, bool *out, SiftErrBuf *err);
#define sift_rs_col_par_participants ((int (*)(double rows, int cols, bool point_dir, int maxp)) sift_vtbl_f1_host_pg[60])
extern void sift_rs_col_plan_memo_reset(void *arg);
extern void sift_rs_col_ric_clear(void);
#define sift_rs_col_rollup_refresh ((SiftStatus (*)(Oid index_oid, int *out_n, SiftErrBuf *eb)) sift_vtbl_f1_host_pg[61])
#define sift_rs_col_rows_memo_inval ((void (*)(bool is_indexrelid, uint32 hashvalue)) sift_vtbl_f1_host_pg[62])
extern int sift_rs_col_sqlstate_for_tag(int tag);
extern bool sift_rs_col_track_concurrent_valid(void);
extern SiftStatus sift_rs_col_track_convert(int *out_n, SiftErrBuf *eb);
extern SiftStatus sift_rs_col_track_gone_xact(int event, SiftErrBuf *eb);
extern bool sift_rs_col_track_is_xact_end(int ev);
extern StrategyNumber sift_rs_col_translatecmptype(int cmptype);
extern int sift_rs_col_translatestrategy(StrategyNumber strategy);
#define sift_rs_cursor_ahead ((bool (*)(void *arg, uint64 *off, uint64 *len)) sift_vtbl_f1_host_pg[65])
extern void sift_rs_dead_evict_all(void);
extern bool sift_rs_dead_evict_one(void);
extern uint64 sift_rs_dead_oldest(void);
#define sift_rs_f1_set_made_ring_fn ((void (*)(uint32_t (*f)(void))) sift_vtbl_f1_host[51])
extern SiftStatus sift_rs_f1_test_sql(int32 id, FunctionCallInfo fcinfo, Datum *out, bool *isnull, SiftErrBuf *err);
#define sift_rs_f2b_btree_memo_inval ((void (*)(uint32 hashvalue)) sift_vtbl_f2_scope_host_pg[142])
extern MemoryContext sift_rs_gkept_evict_pick(bool *evicted);
extern uint64 sift_rs_gkept_oldest(void);
#define sift_rs_ioss_take_for_ps ((void *(*)(void *ps, void *(*get_ps)(const void *))) sift_vtbl_core_host_pg[7])
extern bool sift_rs_ks_cache_evict(void);
extern uint64 sift_rs_ks_cache_oldest(void);
#define sift_rs_ks_dir_edit_apply ((void (*)(SiftSegEntry *segs, int *nsegs_io, uint64 *next_gen_io, const void *ed_ptr)) sift_vtbl_f1_host_pg[93])
extern void sift_rs_ks_drop_subxact(int event, SubTransactionId sub, SubTransactionId parent);
extern SiftStatus sift_rs_ks_drop_unused(SiftErrBuf *err);
extern bool sift_rs_ks_is_store_rel(char relkind, Oid relam, Oid ks_am);
extern SiftStatus sift_rs_ks_layout_xact(int event, SiftErrBuf *err);
extern Size sift_rs_ks_run_cache_bytes(Size cdict_struct_bytes, uint32 n_codes, uint32 str_bytes);
extern SiftStatus sift_rs_maint_worker_step(Oid indexoid, bool last, int *out_res, SiftErrBuf *eb);
extern void sift_rs_names_before_clear(void);
extern void sift_rs_names_set_following(bool val);
extern void sift_rs_ordm_release(void *arg);
extern void sift_rs_scope_floor_lower_cb(SiftMetaPageData *meta, const SiftDirectoryData *dir, const SiftScopeStamps *mine);
extern void sift_rs_scope_floor_put_cb(SiftMetaPageData *meta, const SiftScopeStamps *fs);
extern void sift_rs_scope_probe_arm(int fail_at);
extern SiftStatus sift_rs_scope_probe_open_close(void *index, int scope, int *counted, SiftErrBuf *eb);
extern void sift_rs_shred_arr_elem_meta(Oid elem_oid, bool float8_byval, int16 *typlen_out, bool *typbyval_out, char *typalign_out);
extern bool sift_rs_shred_arr_is_int(Oid elem_oid);
extern Oid sift_rs_shred_recheck_input_fn(int shred_ty);
extern int sift_rs_shred_save_sqlstate(int code_tag);
extern void sift_rs_sj_groups_evict_all(void);
extern bool sift_rs_sj_groups_evict_one(void);
extern SiftStatus sift_rs_sj_groups_fill(void *tags, void *arg, SiftErrBuf *eb);
extern uint64 sift_rs_sj_groups_oldest(void);
#define sift_rs_srcfold_add_col ((SiftStatus (*)(void *st, int attno, int jmember, int cls, bool takes_nan, int gate, int vatt, bool jsonb_cast, bool jint, bool vatt_raises, bool reads_vqual, int next_slot, int *slot_out, bool *is_new_out, SiftErrBuf *err)) sift_vtbl_runtime_host_pg[114])
#define sift_rs_test_scope_entries ((SiftStatus (*)(void *rsi, void *index, MemoryContext mcxt, const SiftSegEntry *segs, int nsegs, SiftColBatch *batch, bool visible_only, SiftStatus (*vis_fetch)(void *, ItemPointerData *, bool *, SiftErrBuf *), void *vis_ctx, SiftErrBuf *err)) sift_vtbl_f1_host_pg_testing[0])
extern bool sift_rs_unit_spare_evict_one(void);
extern uint64 sift_rs_unit_spare_oldest(void);
#include "storage/itemptr.h"
#include "col/col.h"
#include "col/f1/portable.h"
#include "col/ffi.h"
typedef struct SiftOrdMerge SiftOrdMerge;
typedef struct SiftOrdPend
{
	uint64		tid;
	int64		key;
	bool		check;
	int			cur;			/* a text key: the source of the entry, whose string the key is the rank of (sift_ordm_pend_str) */
} SiftOrdPend;
typedef struct OrdMergeCur OrdMergeCur;
struct SiftOrdMerge
{
	SiftColSource *src;
	int			leaf;
	bool		desc;
	bool		nulls_first;
	int			grouped;		/* the leaf the arrays are grouped by (the scan reads the group of its condition), -1 */
	bool		bounded;		/* a range of the key: the rows with no value are not in it */
	uint32		nin;			/* an IN list on the key: its values (in, ascending), the one the cursors are in is the iin-th of the scan (the last first, descending) */
	uint32		iin;
	int64	   *in;
	int64		far;			/* the bound of the key at the end of the scan (the upper one ascending, the lower one descending), where a cursor with lazy set stops */
	uint32		head;			/* the entries of a chunk decoded when the scan enters it (the rows asked for, shared by the sources, at least GORD_HEAD_MIN) */
	int			ncur;
	OrdMergeCur	  **cur;
	bool		started;
	OrdMergeCur	   *prev;			/* the source of the last entry given, and the best of the others at that time (NULL: the sources are scanned) */
	OrdMergeCur	   *runner;
	int		   *tree;			/* a text key: the tournament of the cursors, tree[0] the winner and tree[1..] the loser of each match (log2 of the sources compares a step, where the scan of them compares each) */
	bool		ends;			/* some source is the ends of a segment's order */
	bool		gm;				/* some source lists its rows group after group (no skip of an OFFSET) */
	bool		short_;			/* a source of the ends is spent: the order is not known past the last entry given */
	MemoryContext cxt;
	SiftOrdPend  *pend;			/* the entries sift_ordm_skip took off the front that need the heap's word (sift_ordm_pending) */
	uint32		npend;
	uint32		cpend;
	bool		last_set;
	bool		repeat;			/* the last sift_ordm_next dropped an entry that repeated the one before it */
	int			last_cls;
	int64		last_key;
	uint64		last_tid;
	uint32		collid;			/* the keys are ranks of strings (a text key under this collation): entries compare by their strings, across sources */
	uint32		last_len;
	char		last_str[SIFT_CGORD_STR_MAX];
	MemoryContextCallback release;
};
typedef struct ColScanOpaque
{
	SiftColScanHeader hdr;		/* first: the routing of the scan callbacks (col/am/format_ops.h) */
	MemoryContext cxt;
	MemoryContext batch;		/* the values of the unit being returned */
	MemoryContext scx;			/* the source, which a rescan keeps for the next probe while the snapshot and the segments are the same (col_scan_source) */
	Relation	heap;
	int64		dirty_rows;		/* the rows of units with a dead row that the ordered sources read (the other source keeps its own count): counted in sift.stats */
	SiftColSource *src;
	Snapshot	ssnap;			/* the snapshot the source was opened with, and the flags */
	uint32		sflags;
	SiftColPred *preds;
	SiftKeyRange keys;			/* the keys the predicates confine the scan to, when they do (col_scan_begin) */
	int			npreds;
	bool		started;
	bool		unsat;			/* a key no row can satisfy */
	bool		recheck;
	int		   *first;			/* first[attno]: the leaf of attribute attno */
	int			natts;
	SiftColDef *defs;
	uint32		n,				/* the rows of the unit */
				pos,
				cap;
	ItemPointerData *tids;
	ItemPointerData *dtids;		/* the rows a point directory of heap addresses lists, returned before the units' (no unit read for them) */
	uint32		ndtids;
	ItemPointerData *ltids;		/* the addresses of the lookup handed over as the scan asks (SIFT_COLO_POINT_LAZY), nlazy of them in the last chunk; NULL once all are */
	uint32		nlazy;
	Datum	   *vals;			/* n * natts, only when the executor wants index tuples */
	bool	   *nulls;
	IndexTuple	itup;
	bool		project;		/* an index-only scan forms its tuples from the columns of want (the attribute numbers of the index the plan reads) only (sift_col_ioss_want) */
	Bitmapset  *want;
	bool		ordered;		/* the plan wants the rows in the order of the first column, in the direction of the scan (ordered.c) */
	bool		ordpair;		/* ... in the order of the first and the second column (ordered: set as well) */
	IndexFetchTableData *fetch;	/* the heap, for a string the index could not keep (an overflow value) */
	TupleTableSlot *slot;
	int			fast;
	IndexTuple	ftup;
	int			nfast;			/* the returned columns: attribute, offset in the tuple, vector of the unit being returned */
	int			fatt[INDEX_MAX_KEYS];
	uint16		foff[INDEX_MAX_KEYS];
	SiftColVec	fvec[INDEX_MAX_KEYS];
	bool		funit;			/* the unit being returned is in fvec (no NULL-valued overflow in it) */
	struct ColOrd *ord;			/* an index-only scan in the order of the first column (ordered.c) */
	struct SiftTombLog *log;	/* the tombstone log of an index with track_changes, as of the start of the scan, when the snapshot is an MVCC one and the log has entries (amscan.c, col_tomb_hides) */
} ColScanOpaque;
#endif /* SIFT_TABLE_F1_FFI_H */

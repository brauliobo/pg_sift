#ifndef SIFT_HOST_PG_COL_F1_RS_H
#define SIFT_HOST_PG_COL_F1_RS_H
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
#include "col/f1/seg/seg.h"
#include "col/pg.h"
#include "col/scope/ffi.h"
#include "core/runtime.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/pg.h"
#include "core/f1/tomb/tomb.h"
#include "core/limits.h"
#include "core/cachebudget.h"
#include "core/maint/maint.h"
#include "core/sift.h"
#include "core/sql/inspect_ops.h"
#include "core/visibility/visibility.h"
#include "host_pg/ffi_pg.h"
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
extern SiftStatus sift_rs_col_init_relopts(uint32 kind, SiftErrBuf *err);
extern SiftStatus sift_rs_col_like_handed_pattern(const char *pat, int len, bool infix, char **out_pat, int *out_kind, SiftErrBuf *err);
extern SiftStatus sift_rs_col_maint_sql(int which, void *fcinfo, Datum *out_d, SiftErrBuf *eb);
extern SiftStatus sift_rs_col_offers_order(bool creating_ext, bool *out, SiftErrBuf *err);
extern int sift_rs_col_par_participants(double rows, int cols, bool point_dir, int maxp);
extern void sift_rs_col_plan_memo_reset(void *arg);
extern void sift_rs_col_ric_clear(void);
extern SiftStatus sift_rs_col_rollup_refresh(Oid index_oid, int *out_n, SiftErrBuf *eb);
extern void sift_rs_col_rows_memo_inval(bool is_indexrelid, uint32 hashvalue);
extern int sift_rs_col_sqlstate_for_tag(int tag);
extern void sift_rs_col_track_bump_gen(void);
extern bool sift_rs_col_track_concurrent_valid(void);
extern SiftStatus sift_rs_col_track_convert(int *out_n, SiftErrBuf *eb);
extern void sift_rs_col_track_end_xact(void);
extern SiftStatus sift_rs_col_track_gone_xact(int event, SiftErrBuf *eb);
extern bool sift_rs_col_track_is_xact_end(int ev);
extern StrategyNumber sift_rs_col_translatecmptype(int cmptype);
extern int sift_rs_col_translatestrategy(StrategyNumber strategy);
extern bool sift_rs_cursor_ahead(void *arg, uint64 *off, uint64 *len);
extern void sift_rs_dead_evict_all(void);
extern bool sift_rs_dead_evict_one(void);
extern uint64 sift_rs_dead_oldest(void);
extern void sift_rs_f1_set_made_ring_fn(uint32_t (*f)(void));
extern SiftStatus sift_rs_f1_test_sql(int32 id, FunctionCallInfo fcinfo, Datum *out, bool *isnull, SiftErrBuf *err);
extern void sift_rs_f2b_btree_memo_inval(uint32 hashvalue);
extern MemoryContext sift_rs_gkept_evict_pick(bool *evicted);
extern uint64 sift_rs_gkept_oldest(void);
extern void sift_rs_ioss_add(void *w);
extern void *sift_rs_ioss_cur(void);
extern void sift_rs_ioss_remove(void *w);
extern void *sift_rs_ioss_swap_cur(void *next);
extern void *sift_rs_ioss_take_for_ps(void *ps, void *(*get_ps)(const void *));
extern bool sift_rs_ks_cache_evict(void);
extern uint64 sift_rs_ks_cache_oldest(void);
extern void sift_rs_ks_dir_edit_apply(SiftSegEntry *segs, int *nsegs_io, uint64 *next_gen_io, const void *ed_ptr);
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
extern SiftStatus sift_rs_srcfold_add_col(void *st, int attno, int jmember, int cls, bool takes_nan, int gate,
										  int vatt, bool jsonb_cast, bool jint, bool vatt_raises, bool reads_vqual,
										  int next_slot, int *slot_out, bool *is_new_out, SiftErrBuf *err);
extern SiftStatus sift_rs_test_scope_entries(void *rsi, void *index, MemoryContext mcxt, const SiftSegEntry *segs,
											 int nsegs, SiftColBatch *batch, bool visible_only,
											 SiftStatus (*vis_fetch)(void *, ItemPointerData *, bool *,
																	 SiftErrBuf *),
											 void *vis_ctx, SiftErrBuf *err);
extern bool sift_rs_unit_spare_evict_one(void);
extern uint64 sift_rs_unit_spare_oldest(void);
#include "storage/itemptr.h"
#include "col/col.h"
#include "col/f1/portable.h"
#include "col/am/ffi.h"
typedef struct SiftOrdMerge SiftOrdMerge;
/* An entry sift_ordm_skip took off the front that the heap has to confirm: the address, and its key when the block has it exactly (check) */
typedef struct SiftOrdPend
{
	uint64		tid;
	int64		key;
	bool		check;
	int			cur;			/* a text key: the source of the entry, whose string the key is the rank of (sift_ordm_pend_str) */
} SiftOrdPend;
typedef struct OrdMergeCur
{
	int			src;
	int			slot;			/* its place in the cursors of the scan (the leaf of the tournament of a text key) */
	uint32		entries;
	uint32		values;
	uint32		vs;				/* the values in the range of the scan: [vs, ve) */
	uint32		ve;
	uint32		rvs;			/* the range of all the values of the source: the window [vs, ve) is cut from it */
	uint32		rve;
	uint32		ns;				/* the NULL rows of the group of the scan: [ns, ne) */
	uint32		ne;
	uint32		sk;				/* the entries sift_ordm_skip took off the front of [vs, ve) (the back, descending) */
	int			region;			/* 0, 1: the regions in the order of the scan; 2: done */
	uint32		pos;			/* the next entry of the region (a group of a descending scan: pos in [gs, ge)) */
	uint32		end;
	uint32		gs;
	uint32		ge;
	bool		ends;			/* the source is the ends of a segment's order (cuts says where they stop being its own) */
	bool		lazy;			/* the end of [vs, ve) the scan comes to last is not sought (it is the end of the segment's values): the scan stops at the first entry past SiftOrdMerge.far */
	bool		gm;				/* the source lists its rows group after group, from the second order of another leaf: the key of an entry is its group (cur_next_g) */
	bool		gnull;			/* ... the NULL-key entries [ns, ne) of the group have been (or are being) read */
	uint32		ngrp;
	uint32		gnext;			/* ... the groups taken so far */
	uint32		gskip;			/* ... the groups sift_ordm_skip took off the front */
	int64		gval;
	SiftCGOrdCuts cuts;
	bool		have;			/* cls, k and tid are the cursor's entry */
	int			cls;			/* 0: NULL rows first, 1: values, 2: NULL rows last */
	int64		k;
	uint64		tid;
	uint32		slen;			/* a text key: the string of k (str, slen bytes) */
	int64		skey;			/* ... and the key str is the string of (-1: none yet) */
	int8		clean;			/* every entry of the source is exact (sift_col_gorder_clean): 1 yes, 2 no, 0 not asked */
	SiftCGOrdBuf *buf;			/* from the pool: the chunk of the entry in buf->key / buf->addr (a seek may have left it): the first buf->cm entries, the scan asks for more when it goes past them */
	char		str[SIFT_CGORD_STR_MAX];	/* last: a cursor clears the fields before it */
} OrdMergeCur;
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
#endif /* SIFT_HOST_PG_COL_F1_RS_H */

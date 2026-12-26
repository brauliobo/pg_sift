/* host_pg/f2_root_pg_dml_maint.c - Thin SIFT_HOST_TRY PG leaf dispatcher for DML/maint/pack/inspect/scan/storage. */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#pragma GCC diagnostic ignored "-Wunused-function"
#include "postgres.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"
#include "utils/tuplesort.h"
#include "access/heapam.h"
#include "access/visibilitymap.h"
#include "catalog/pg_operator_d.h"
#include "commands/progress.h"
#include "funcapi.h"
#include "pgstat.h"
#include "postmaster/autovacuum.h"
#include "utils/xid8.h"
#include "col/f2/derived/derived.h"
#include "col/f2/heap_probe.h"
#include "col/f2/journal.h"
#include "col/f2/pin_win.h"
#include "col/f2/plan_stream.h"
#include "col/f2/scan/par_int.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/int.h"
#include "col/f2/tid/interval.h"
#include "col/f2/tier/host.h"
#include "col/f2/uniq/unique.h"
#include "col/f2/vac_sparse.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/vacuum/vm_capture.h"
#include "col/f2/view.h"
#include "col/granule/cfilt/cc.h"
#include "col/granule/cfilt/str_simd.h"
#include "col/shred/dyn.h"
#include "col/track_hear.h"
#include "core/catname.h"
#include "core/check.h"
#include "core/f2/gate.h"
#include "core/f2/inspect.h"
#include "core/f2/progress.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/maint/maint.h"
#include "core/page_io.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/api.h"
#include "core/sql/sql.h"
#include "host_pg/ffi_pg.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/dir_cov.h"
#include "table/f2/gcache.h"
#include "table/utility/validate.h"

#define CIC_SNAPSHOT_LOG_MS 5000
#define SIFT_TID_BATCH_GRANULES 1024
#ifdef SIFT_TESTING
#define PROBE_IO_STREAM_ON sift_test_io_read_stream
#define F2E_STRESS sift_cache_stress
#define F2E_CFILT_SHM() sift_cfilt_shm_ensure()
#else
#define PROBE_IO_STREAM_ON true
#define F2E_STRESS false
#define F2E_CFILT_SHM() ((void) 0)
#endif

typedef struct F2rCall
{
	void	   *p[8];
	int64		i[6];
	uint64		u[6];
	bool		b[4];
} F2rCall;
typedef union F2eBits
{
	double		f;
	uint64		u;
} F2eBits;
typedef struct RsHandleWrap
{
	void	   *rs;
	MemoryContextCallback cb;
} RsHandleWrap;
typedef struct F2eField
{
	uint8		tag;
	bool		isnull;
	uint64		val;
} F2eField;
typedef struct CInspRelInfo
{
	Relation	rel;
	int			am;
	bool		is_derived, is_empty, is_col;
	int			ncols;
	uint16		major;
	bool		is_bm25, is_proj;
} CInspRelInfo;
typedef struct CInspScopeLens
{
	bool		cow;
	uint64		em, total, l0, l1, l2, dayblocks, topk, monthmap;
} CInspScopeLens;
typedef struct HpStreamState
{
	const SiftProbeEntry *entries;
	int			n, pos;
} HpStreamState;
typedef struct MtDerivedParts
{
	Relation	index;
	SiftF2Counts count;
} MtDerivedParts;
typedef struct SiftPinPart
{
	SiftF2PartPin *pin;
	SiftF2PinSlot *pin_slot;
	PartPreds	pp;
	const SiftColPred *preds;
	int			npreds;
	const SiftColSchema *schema;
	bool		tids_unneeded;
	const void *host;
} SiftPinPart;

static inline uint64 f64u(double v) { return ((F2eBits) {.f = v}).u; }
static inline uint64 su4(uint64 *o, uint64 a, uint64 b, uint64 d, uint64 e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }
static inline int64 si4(int64 *o, int64 a, int64 b, int64 d, int64 e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }
static inline bool sb4(bool *o, bool a, bool b, bool d, bool e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }
static inline void *sp4(void **o, void *a, void *b, void *d, void *e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }

_Thread_local SiftCfCcStats sift_cf_cc_stats;
#ifdef SIFT_TESTING
extern Datum sift_f2s3_test_stats_sql_rs(FunctionCallInfo fcinfo, int32 which, bool reset);
extern int32 sift_f2s3_loc_cache_count_rs(void);
#endif
extern uint32 sift_f2s3_hp_stream_next_rs(const SiftProbeEntry *e, int n, int *pos, int *s, int *cnt);
extern int sift_f2s3_hp_same_tid_end_rs(const SiftProbeEntry *e, int i, int end);
extern Datum sift_f2s3_inspect_breakdown_rs(FunctionCallInfo fcinfo, Oid relid, bool exact);
extern Datum sift_f2s3_inspect_sections_rs(FunctionCallInfo fcinfo, Oid relid, bool exact);
extern Datum sift_f2s3_inspect_shrink_detail_rs(FunctionCallInfo fcinfo, Oid relid, bool *isnull);
extern Datum sift_f2s3_inspect_granules_rs(FunctionCallInfo fcinfo, Oid relid);
extern uint64 sift_f2s3_loc_oldest_rs(void *ctx);
extern bool sift_f2s3_loc_evict_one_rs(void *ctx);
static const SiftCacheKind loc_tid_index_kind = {"f2_tid_indexes", sift_f2s3_loc_oldest_rs, sift_f2s3_loc_evict_one_rs, NULL};

void __attribute__((noreturn))
f2e_granule_raise(SiftStatus st, const SiftErrBuf *eb)
{
	if (sift_arena_scoped())
		sift_throw(st == SIFT_STATUS_ERR_UNSUPPORTED ? SIFT_ERR_UNSUPPORTED : st == SIFT_STATUS_ERR_LIMIT ? SIFT_ERR_LIMIT : st == SIFT_STATUS_ERR_INVALID_PARAM ? SIFT_ERR_INVALID_PARAM : SIFT_ERR_CORRUPT, (st == SIFT_STATUS_ERR_UNSUPPORTED || st == SIFT_STATUS_ERR_LIMIT) ? ((eb && eb->hint[0]) ? eb->hint : "REINDEX the index.") : NULL, "%s", (eb && eb->msg[0]) ? eb->msg : "granule codec error");
	(sift_pg_raise_status(NULL, st, eb), pg_unreachable());
}

static Datum
f2e_emit_fields(FunctionCallInfo fcinfo, ReturnSetInfo *rsi, const F2eField *fs, int n)
{
	Datum		v[16] = {0};
	bool		nulls[16] = {false};
	for (int i = 0; i < n; i++)
		if (!(nulls[i] = fs[i].isnull))
			v[i] = fs[i].tag == 1 ? Int64GetDatum((int64) fs[i].val) : fs[i].tag == 2 ? Int32GetDatum((int32) fs[i].val) : fs[i].tag == 3 ? BoolGetDatum(fs[i].val != 0) : fs[i].tag == 4 ? CStringGetTextDatum((const char *) (uintptr_t) fs[i].val) : fs[i].tag == 5 ? ObjectIdGetDatum((Oid) fs[i].val) : fs[i].tag == 6 ? TimestampTzGetDatum((TimestampTz) fs[i].val) : fs[i].tag == 7 ? TransactionIdGetDatum((TransactionId) fs[i].val) : fs[i].tag == 8 ? FullTransactionIdGetDatum(FullTransactionIdFromU64(fs[i].val)) : fs[i].tag == 9 ? DirectFunctionCall1(float8_numeric, Float8GetDatum(((F2eBits) {.u = fs[i].val}).f)) : (Datum) fs[i].val;
	return rsi ? (tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls), (Datum) 0) : sift_result_row(fcinfo, v, nulls);
}

void sift_hot_walk_begin(SiftHotWalk *w, Page page, OffsetNumber root) { *w = (SiftHotWalk) {.page = page, .next = root, .prior = InvalidTransactionId}; }

HeapTupleHeader
sift_hot_walk_next(SiftHotWalk *w)
{
	ItemId		lp = (w->next && w->next <= PageGetMaxOffsetNumber(w->page)) ? PageGetItemId(w->page, w->next) : NULL;
	HeapTupleHeader tuple;
	if (lp && !w->hops && ItemIdIsRedirected(lp))
		lp = ((w->next = ItemIdGetRedirect(lp)) && w->next <= PageGetMaxOffsetNumber(w->page)) ? PageGetItemId(w->page, w->next) : NULL;
	w->next = (w->off = w->next, InvalidOffsetNumber);
	if (!lp || !ItemIdIsNormal(lp) || w->hops++ >= MaxHeapTuplesPerPage || (TransactionIdIsValid(w->prior) && !TransactionIdEquals(HeapTupleHeaderGetRawXmin(tuple = (HeapTupleHeader) PageGetItem(w->page, lp)), w->prior)))
		return NULL;
	return (tuple = (HeapTupleHeader) PageGetItem(w->page, lp), HeapTupleHeaderIsHotUpdated(tuple) ? (w->prior = (w->next = ItemPointerGetOffsetNumber(&tuple->t_ctid), HeapTupleHeaderGetUpdateXid(tuple)), tuple) : tuple);
}

PG_FUNCTION_INFO_V1(sift_index_size_breakdown);
Datum sift_index_size_breakdown(PG_FUNCTION_ARGS) { return sift_f2s3_inspect_breakdown_rs(fcinfo, PG_GETARG_OID(0), PG_NARGS() > 1 && PG_GETARG_BOOL(1)); }
Datum sift_f2_sections(PG_FUNCTION_ARGS) { return sift_f2s3_inspect_sections_rs(fcinfo, PG_GETARG_OID(0), PG_NARGS() > 1 && PG_GETARG_BOOL(1)); }
PG_FUNCTION_INFO_V1(sift_shrink_detail);
Datum
sift_shrink_detail(PG_FUNCTION_ARGS)
{
	bool		isnull = false;
	Datum		d = sift_f2s3_inspect_shrink_detail_rs(fcinfo, PG_GETARG_OID(0), &isnull);
	if (isnull)
		PG_RETURN_NULL();
	return d;
}
PG_FUNCTION_INFO_V1(sift_col_granules);
Datum sift_col_granules(PG_FUNCTION_ARGS) { return sift_f2s3_inspect_granules_rs(fcinfo, PG_GETARG_OID(0)); }
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_f2_probe_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_vac_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_tid_indexes);
Datum sift_test_f2_tid_indexes(PG_FUNCTION_ARGS) { PG_RETURN_INT32(sift_f2s3_loc_cache_count_rs()); }
Datum sift_test_f2_probe_stats(PG_FUNCTION_ARGS) { return sift_f2s3_test_stats_sql_rs(fcinfo, 0, PG_GETARG_BOOL(0)); }
Datum sift_test_f2_vac_stats(PG_FUNCTION_ARGS) { return sift_f2s3_test_stats_sql_rs(fcinfo, 1, PG_GETARG_BOOL(0)); }
#endif

static BlockNumber hp_stream_next(ReadStream *s pg_attribute_unused(), void *cd, void *pbd) { return sift_f2s3_hp_stream_next_rs(((HpStreamState *) cd)->entries, ((HpStreamState *) cd)->n, &((HpStreamState *) cd)->pos, pbd ? &((int *) pbd)[0] : NULL, pbd ? &((int *) pbd)[1] : NULL); }

static bool
hp_probe_gone(Relation heap, TransactionId oldest, Buffer buf, uint64 tid, SiftPendDelRec *rec)
{
	SiftHotWalk w;
	HeapTupleHeader t;
	TransactionId xmax = InvalidTransactionId;
	bool		gone = true;
	sift_hot_walk_begin(&w, BufferGetPage(buf), (OffsetNumber) (tid & 0xFFFF));
	while (gone && (t = sift_hot_walk_next(&w)))
	{
		HeapTupleData ht = {.t_data = t, .t_len = ItemIdGetLength(PageGetItemId(w.page, w.off)), .t_tableOid = RelationGetRelid(heap)};
		HTSV_Result res;
		if (HeapTupleHeaderXminCommitted(t) && (t->t_infomask & HEAP_XMAX_INVALID))
			return false;
		(ItemPointerSet(&ht.t_self, (BlockNumber) (tid >> 16), w.off), res = HeapTupleSatisfiesVacuum(&ht, oldest, buf), res == HEAPTUPLE_DEAD ? (xmax = InvalidTransactionId) : res == HEAPTUPLE_RECENTLY_DEAD ? (xmax = HeapTupleHeaderGetUpdateXid(ht.t_data)) : (gone = false));
	}
	return gone ? (*rec = (SiftPendDelRec) {.tid = tid, .xmax = xmax}, true) : false;
}

static void
wr_log_older_snaps(const char *phase)
{
	TransactionId lx = ActiveSnapshotSet() ? GetActiveSnapshot()->xmin : TransactionXmin;
	VirtualTransactionId *vx;
	int			nv = 0;
	TimestampTz now;
	if (!TransactionIdIsNormal(lx))
		return;
	(vx = GetCurrentVirtualXIDs(lx, true, false, PROC_IS_AUTOVACUUM | PROC_IN_VACUUM | PROC_IN_SAFE_IC, &nv), now = nv ? GetCurrentTimestamp() : 0);
	for (int i = 0; i < nv; i++)
	{
		const PgBackendStatus *s = vx[i].procNumber != INVALID_PROC_NUMBER ? pgstat_get_beentry_by_proc_number(vx[i].procNumber) : NULL;
		if (s && s->st_procpid > 0 && s->st_xact_start_timestamp && TimestampDifferenceExceeds(s->st_xact_start_timestamp, now, CIC_SNAPSHOT_LOG_MS))
			ereport(LOG, (errmsg("CIC %s WaitForOlderSnapshots may block on PID %d (vxid %d/%u, app=%s, age=%lds)", phase, s->st_procpid, vx[i].procNumber, vx[i].localTransactionId, (s->st_appname && s->st_appname[0]) ? s->st_appname : "-", (long) ((now - s->st_xact_start_timestamp) / USECS_PER_SEC))));
	}
	pfree(vx);
}

static Relation
mt_open_f2(Oid relid, LOCKMODE tlock, bool worker)
{
	Relation	r = NULL;
	sift_inspect_expect(relid, worker ? NULL : "sift_col", NULL);
	if (worker)
		return (ConditionalLockRelationOid(relid, AccessShareLock) ? ((r = try_relation_open(relid, NoLock)) ? (sift_check_inspect(RelationGetRelid(r)), r) : (UnlockRelationOid(relid, AccessShareLock), (Relation) NULL)) : NULL);
	if (!(r = sift_try_open_index_under(relid, tlock, AccessShareLock)))
		sift_rel_missing(relid);
	return (sift_check_inspect(RelationGetRelid(r)), sift_inspect_require_ready(r), r);
}

static void
mt_chk_run(void *a)
{
	F2rCall    *c = a;
	Relation	r = c->p[1];
	if (c->i[0] == 2)
	{
		SiftManifestRead mr = sift_manifest_read_range(r, NULL, NULL);
		for (int i = 0; i < mr.n; i++)
			sift_col_delta_check(r, &mr.entries[i]);
	}
	else
		(c->i[0] == 0 ? (void) sift_fsm_check(r) : c->i[0] == 1 ? (void) sift_manifest_check(r) : c->i[0] == 3 ? sift_tier_check_remote(r) : c->i[0] == 4 ? sift_f2_check_blocks(r) : c->i[0] == 5 ? (void) sift_f2_check_keys(r) : c->i[0] == 6 ? sift_f2_journal_check(r) : sift_f2_check_heap(r));
}

static void
mt_derived_parts_cb(void *arg)
{
	MtDerivedParts *c = arg;
	bool		g = sift_horizon_read_guard(c->index);
	SiftColMetaPageData m = sift_col_meta_read(c->index);
	SiftDerivedLedger l;
	(sift_derived_ledger_read(c->index, &m, &l, false), sift_horizon_read_unguard(c->index, g));
	for (int i = 0; i < l.n; i++)
		c->count.parts += l.records[i].link.derived_gen != 0;
}

static void
pin_replay_one(Relation rel, Snapshot snap, F2Scan *s, SiftPinReplay replay, void *rarg, const SiftPinPart *pt, uint32 g, const SiftPinReplayGranule *preloaded)
{
	const SiftPartDesc *part;
	bool		tu;
	struct SiftPinWin *taken;
	if (pt->host)
		return replay(rarg, pt->host, pt->pin, g);
	(part = s->part, tu = s->tids_unneeded, taken = s->pinwin, s->pinwin = NULL, s->preloaded = preloaded, s->part = &pt->pin->desc, s->tids_unneeded = pt->tids_unneeded);
	PG_TRY();
	{
		(s->part_sink ? (sift_f2_call_part_sink(s, s->part, false, &s->tids_unneeded), 0) : 0, scan_span(rel, s, pt->schema, pt->pin, &pt->pp, g, g + 1, NULL, snap));
	}
	PG_FINALLY();
	{
		(s->pinwin = taken, s->preloaded = NULL, s->part = part, s->tids_unneeded = tu);
	}
	PG_END_TRY();
}

static int
f2e_dml_maint_exec(int32 op, F2rCall *c)
{
	Relation	rel = c->p[0];
	switch (op)
	{
		case 1:
			{
				Size		der = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1), (Size) MaxAllocSize), bud = (Size) sift_limit_or(probe_batch_bytes, der);
				SiftVmDirtySet *vm = c->p[1] = palloc0(sizeof(*vm));
				(c->b[1] = sift_tbl_is_table(rel), vm->all_dirty = true, su4(c->u, GetOldestNonRemovableTransactionId(rel), 0, 0, (Size) Max(1, bud / sizeof(SiftProbeEntry))), c->u[5] = (Size) Max(64, Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1) / sizeof(SiftProbeDeadHit), MaxAllocSize / sizeof(SiftProbeDeadHit))));
#ifdef SIFT_TESTING
				c->i[0] = (int64) sift_vm_page_reads;
#endif
				return ((c->b[0] && !c->b[1]) ? (c->u[1] = sift_vm_dirty_capture(vm, rel, SIFT_VALIDATION_VM_FLAG, (BlockNumber) Min((uint64) sift_limit_or(probe_vm_bytes, Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1), MaxAllocSize)) * 8, MaxBlockNumber)), 0) : 0, c->u[2] = vm->nheap_blocks, c->b[0] ? (c->u[4] = (Size) (Max(der / 4, Min(der, (Size) 256 * 1024)) / sizeof(uint64)), 0) : (c->p[2] = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false, Max(64, (int) (der / 1024)), NULL, TUPLESORT_NONE), 0));
			}
		case 2:
			{
				SiftVmDirtySet *vm = c->p[0];
#ifdef SIFT_TESTING
				c->u[4] = sift_vm_page_reads - c->u[0];
				if (sift_test_build_gate)
					elog(DEBUG1, "sift validation probe: " UINT64_FORMAT " VM pages, " UINT64_FORMAT " heap pages, " UINT64_FORMAT " batches", c->u[4], c->u[1], c->u[2]);
#endif
				return (vm ? (sift_vm_dirty_free(vm), pfree(vm), 0) : 0, c->p[1] ? (tuplesort_end(c->p[1]), 0) : 0, sift_mem_release_os((Size) c->u[3] + (vm ? ((Size) vm->nheap_blocks + 7) / 8 : 0)), 0);
			}
		case 4:
			if (c->i[0] == 2)
			{
				Datum		d;
				bool		isnull;
				return (c->b[0] = tuplesort_getdatum(c->p[0], true, false, &d, &isnull, NULL)) ? (c->i[1] = DatumGetInt64(d), 0) : 0;
			}
			return (c->i[0] == 0 ? tuplesort_putdatum(c->p[0], Int64GetDatum(c->i[1]), false) : c->i[0] == 1 ? tuplesort_performsort(c->p[0]) : tuplesort_reset(c->p[0]), 0);
		case 5:
			{
				Buffer		vm = (Buffer) c->i[0];
				return (c->b[0] = (visibilitymap_get_status(rel, (BlockNumber) c->u[0], &vm) & SIFT_VALIDATION_VM_FLAG) != 0, c->i[0] = (int) vm, 0);
			}
		case 6: return BufferIsValid((Buffer) c->i[0]) ? (ReleaseBuffer((Buffer) c->i[0]), 0) : 0;
		case 7:
		case 8:
			{
				TransactionId xmin = InvalidTransactionId, xmax = InvalidTransactionId;
				CommandId	cmin = 0, cmax = 0;
				uint64		tid = op == 7 ? c->u[0] : c->u[1];
				bool		found = sift_tbl_ops(rel)->row_ends(rel, tid, &xmin, &cmin, &xmax, &cmax);
				return (op == 7 && found && TransactionIdIsNormal(xmax) && !TransactionIdDidAbort(xmax)) ? (c->b[0] = true, su4(c->u, tid, xmin, TransactionIdIsCurrentTransactionId(xmin) ? cmin : 0, 0), *(SiftPendDelRec *) c->p[1] = (SiftPendDelRec) {tid, xmax, TransactionIdIsCurrentTransactionId(xmax) ? cmax : 0}, 0) : (op == 8 && found && TransactionIdIsValid(xmax) && !TransactionIdIsInProgress(xmax) && !TransactionIdDidAbort(xmax) && !(TransactionIdIsCurrentTransactionId(xmax) && cmax >= GetCurrentCommandId(false))) ? (c->b[0] = true, *(SiftPendDelRec *) c->p[1] = (SiftPendDelRec) {tid, (TransactionIdIsNormal(xmax) && !TransactionIdIsCurrentTransactionId(xmax) && !TransactionIdPrecedes(xmax, (TransactionId) c->u[0])) ? xmax : InvalidTransactionId, 0}, 0) : 0;
			}
		case 9:
			if (c->i[0] == 0)
			{
				HpStreamState *st = c->p[1];
				BufferAccessStrategy bas = NULL;
				return (BufferIsValid((Buffer) c->i[1]) ? (c->i[2] = ((void) hp_stream_next(NULL, st, NULL), st->pos), 0) : 0, (st->pos < st->n && (bas = GetAccessStrategy(BAS_BULKREAD)) && PROBE_IO_STREAM_ON) ? (c->p[2] = read_stream_begin_relation(READ_STREAM_MAINTENANCE | SIFT_READ_STREAM_BATCHING, bas, rel, MAIN_FORKNUM, hp_stream_next, st, 2 * sizeof(int)), 0) : 0, c->p[3] = bas, 0);
			}
			if (c->i[0] == 2)
				return (c->p[2] ? (read_stream_end(c->p[2]), 0) : 0, c->p[3] ? (FreeAccessStrategy(c->p[3]), 0) : 0);
			{
				HpStreamState *st = c->p[1];
				Buffer		buf, bnd = (Buffer) c->i[1];
				int			sp[2] = {0, 0};
				bool		cp = c->i[2] != 0;
				CHECK_FOR_INTERRUPTS();
				if (cp)
					(buf = bnd, sp[1] = (int) c->i[2], c->i[2] = 0, bnd = InvalidBuffer);
				else if (c->p[2])
				{
					void	   *pb = NULL;
					if (!BufferIsValid(buf = read_stream_next_buffer(c->p[2], &pb)))
						return (c->i[1] = bnd, 0);
					memcpy(sp, pb, sizeof(sp));
				}
				else
				{
					BlockNumber blk = hp_stream_next(NULL, st, sp);
					if (!BlockNumberIsValid(blk))
						return (c->i[1] = bnd, 0);
					buf = ReadBufferExtended(rel, MAIN_FORKNUM, blk, RBM_NORMAL, c->p[3]);
				}
				(c->u[3] = !cp, LockBuffer(buf, BUFFER_LOCK_SHARE));
				for (int i = sp[0], nx; i < sp[0] + sp[1]; i = nx)
				{
					SiftPendDelRec rec;
					(nx = sift_f2s3_hp_same_tid_end_rs(st->entries, i, sp[0] + sp[1]), c->u[4]++, hp_probe_gone(rel, (TransactionId) c->u[0], buf, st->entries[i].tid, &rec) ? (((void (*)(void *, uint32, uint32, SiftPendDelRec)) c->p[5])(c->p[4], (uint32) i, (uint32) nx, rec), 0) : 0);
				}
				return (LockBuffer(buf, BUFFER_LOCK_UNLOCK), BufferGetBlockNumber(buf) == (BlockNumber) c->u[1] ? (bnd = buf, 0) : (ReleaseBuffer(buf), 0), c->i[1] = bnd, c->b[0] = true, 0);
			}
		case 10:
			SIFT_TEST_GATE(sift_test_build_gate, 21);
			return 0;
		case 11: return (((SiftHeapProbeDeadBatch) c->p[0])(c->p[1], c->p[2], (int) c->i[0]), 0);
		case 20:
			{
				Relation	heap = c->p[4];
				IndexInfo  *ii = c->p[5];
				IndexUniqueCheck cu = (IndexUniqueCheck) c->i[0];
				SiftStageBy by = sift_stage_by(GetCurrentTransactionId(), GetCurrentCommandId(true));
				(cu != UNIQUE_CHECK_EXISTING ? (sift_f2_journal_added(rel, heap, c->p[1], c->p[2], c->p[3]), 0) : 0, by.unchanged = c->b[0] && !(heap->trigdesc && heap->trigdesc->trig_update_before_row) && ii->ii_Predicate == NIL);
				return cu != UNIQUE_CHECK_NO ? (by.unchanged ? (sift_f2_track_note_unchanged(rel, c->p[3]), 0) : 0, c->b[1] = sift_f2_unique_insert(rel, heap, c->p[1], c->p[2], c->p[3], cu, ii), 0) : (by.provisional = ii->ii_CheckedUnchanged && sift_col_track_on(rel), sift_f2_stage_row(rel, c->p[1], c->p[2], c->p[3], by), 0);
			}
		case 21: return (c->u[1] = sift_f2s_overlay_rows(c->u[0]), 0);
		case 25:
			if (c->i[0] == 0)
			{
				SiftVmDirtySet *vm = palloc0(sizeof(*vm));
				uint64	   *stids = NULL;
				int			snt = 0;
				vm->all_dirty = true;
				if (c->b[0])
					(SIFT_F2_GATE(SIFT_F2_GATE_CIC_PROBE), pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, 0));
				return (!c->b[1] ? (c->b[2] = (sift_vm_dirty_build(vm, c->p[1]), sift_vac_sparse_collect(vm, c->p[2], c->p[3], &stids, &snt)), 0) : 0, sp4(c->p + 4, &sift_f2_rel(rel)->spec, sift_mem_allocset_create(CurrentMemoryContext, "sift f2 bulkdelete part"), sift_mem_allocset_create(CurrentMemoryContext, "sift f2 bulkdelete partition"), vm), su4(c->u, (uint64) Max(64, Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1) / sizeof(SiftPendDelRec), MaxAllocSize / sizeof(SiftPendDelRec))), (uint64) Max(64, Min(SIFT_TID_BATCH_GRANULES, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1) / 16384))), (uintptr_t) stids, 0), c->i[1] = snt, 0);
			}
			if (c->i[0] == 2)
			{
				for (int i = 0; i < (int) c->i[1]; i++)
				{
					ItemPointerData ip;
					(sift_f2_tid_set(&ip, ((const uint64 *) c->p[2])[i]), ((uint8 *) c->p[3])[i] = ((IndexBulkDeleteCallback) c->p[0])(&ip, c->p[1]) ? 1 : 0);
				}
				return 0;
			}
			if (c->i[0] == 3)
			{
				SiftPart   *part = NULL;
				SiftGranuleDesc *dir = NULL;
				const SiftDvMask *masks = NULL;
				return (sift_vac_sparse_remaps(rel, c->p[1], c->p[2], c->p[4], c->p[5], (int) c->i[1], &part, &dir, &masks, c->p[7], c->p[6]), sp4(c->p + 1, part, dir, unconstify(SiftDvMask *, masks), NULL), 0);
			}
			if (c->i[0] == 7)
			{
				SiftPart   *part = c->p[1];
				uint64		probes = 0;
				return (!c->b[0] ? (part->io_mode = SIFT_IOS_MAINT_SEQ, 0) : 0, (c->b[1] && !part->remote) ? (sift_vac_sparse_probe_hash(rel, part, c->p[2], c->p[3], c->p[4], c->p[5], ((const uint64 *) c->p[6]) + c->i[1], (int) (c->i[2] - c->i[1]), (void (*)(void *, SiftPendDelRec)) (uintptr_t) c->u[0], c->p[7], &probes), c->b[2] = true, c->u[1] = probes, 0) : 0);
			}
			return c->i[0] == 1 ? (c->p[2] = sift_cdi_remap_load(rel, c->p[1], NULL, c->u[0]), 0) : c->i[0] == 4 ? (c->p[3] ? (pfree(c->p[3]), 0) : 0, c->p[0] ? (MemoryContextDelete(c->p[0]), 0) : 0, c->p[1] ? (MemoryContextDelete(c->p[1]), 0) : 0, sift_mem_release_os((Size) c->u[0]), c->p[2] ? (sift_vm_dirty_free(c->p[2]), pfree(c->p[2]), 0) : 0) : c->i[0] == 6 ? (pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, (int64) c->u[0]), 0) : 0;
		case 26:
			if (c->i[0] == 0)
			{
				IndexVacuumInfo *info = c->p[0];
				Relation	irel = info->index;
				SiftErrCtx *ctx = palloc0(sizeof(*ctx));
				SiftF2Trace *tr = palloc0(sizeof(*tr));
				bool		custom = info->report_progress && sift_concurrent_validation_start(info->heaprel, irel);
				return ((!info->report_progress && !AmAutoVacuumWorkerProcess()) ? ((void) sift_maint_rel_vacuum_begin(RelationGetRelid(irel), true), 0) : 0, sift_f2_pace_begin(), sift_f2_trace_begin(tr, irel, SIFT_JOB_VACUUM, false), sift_horizon_vacuum_read_begin(irel), sift_f2_trace_phase(tr, "bulkdelete"), sp4(c->p + 2, irel, info->heaprel, NULL, ctx), c->p[6] = tr, sb4(c->b, info->report_progress, custom, sift_col_track_on(irel), false), c->u[0] = info->report_progress ? sift_col_ric_origin(irel) : InvalidOid, 0);
			}
			if (c->i[0] == 1)
			{
				List	   *own = sift_col_hear_find(rel, true);
				Hear		h[2];
				return (sift_col_hear_read(RelationGetRelid((Relation) c->p[1]), rel, own, h), sb4(c->b, !sift_col_track_deaf(c->p[1]), h[0].ok && h[1].ok && h[0].witness == h[1].witness, false, false), su4(c->u, c->u[0], c->b[1] ? ((HearTrig *) linitial(own))->oid : InvalidOid, c->b[1] ? h[0].witness : 0, 0), list_free_deep(own), 0);
			}
			if (c->i[0] == 2)
			{
				bool		sr = false;
				sift_f2_trace_step(1, 0);
				SIFT_TEST_GATE(sift_test_build_gate, 20);
				if (sift_f2_scoped(rel))
				{
					Relation	h = table_open(rel->rd_index->indrelid, AccessShareLock);
					(SIFT_SCOPE_NOTE_VALIDATED(), wr_log_older_snaps("scope journal validation"), sift_scope_journals_validate());
					SIFT_F2_GATE(SIFT_TEST_PHASE_COL_FILL);
					(sift_f2_progress_scopes(h, rel), sr = sift_f2_scope_validate(h, rel), sift_f2_progress_scopes_done(h, rel), table_close(h, NoLock));
				}
				return (wr_log_older_snaps("validation"), (c->b[0] && OidIsValid((Oid) c->u[0]) && OidIsValid((Oid) c->u[1])) ? (sift_col_hear_defer_swap((Oid) c->u[0], rel), 0) : 0, c->b[2] = sr, 0);
			}
			if (c->i[0] == 4)
			{
				((c->b[3] && c->b[0]) ? (sift_f2_tail_relocate(rel, sift_f2_store_open(rel), sift_standby_safe_horizon(rel, false), sift_f2_hot_cut(sift_f2_rel(rel))), (void) sift_f2_request_tail_if_due(rel), 0) : 0, sift_f2_trace_end(c->p[3]), pfree(c->p[3]), (c->b[3] && c->b[1]) ? (sift_concurrent_validation_arm(c->p[1]), 0) : 0);
				if (c->b[3] && !c->b[2])
					SIFT_F2_GATE(SIFT_F2_GATE_VACUUM_BULK_SETTLED);
				return 0;
			}
			return c->i[0] == 3 ? (sift_horizon_vacuum_read_end(rel), 0) : 0;
		case 27: return (c->p[2] = sift_f2_vacuum_run(c->p[0], c->p[1], SIFT_F2_VACUUM_CLEANUP), 0);
		case 43: return (c->b[0] = sift_check_step(c->p[0], SIFT_CHECK_WHOLE, mt_chk_run, c), 0);
		case 49:
			{
				FunctionCallInfo fcinfo = c->p[0];
				if (c->i[0] == 0)
				{
					Oid			rid = c->u[0] ? (Oid) c->u[0] : PG_GETARG_OID(0);
					Relation	r = c->i[1] == 2 ? mt_open_f2(rid, AccessShareLock, true) : c->i[1] == 3 ? ((get_rel_relkind(rid) == RELKIND_INDEX && !sift_am_oid_is_derived(get_rel_relam(rid))) ? mt_open_f2(rid, AccessShareLock, false) : NULL) : mt_open_f2(rid, c->i[1] == 1 ? ShareUpdateExclusiveLock : AccessShareLock, false);
					if (c->i[1] == 3 && !r && (sift_inspect_expect(rid, NULL, NULL), sift_check_inspect(rid), !(r = try_relation_open(rid, AccessShareLock))))
						sift_rel_missing(rid);
					return (c->i[1] == 4 ? (sift_check_maintain(RelationGetRelid(r)), fcinfo ? (c->b[0] = PG_GETARG_BOOL(1), 0) : 0) : 0, c->p[1] = r, c->u[0] = r ? RelationGetNumberOfBlocks(r) : 0, 0);
				}
				if (c->i[0] == 2)
				{
					static const Oid t1[4] = {TEXTOID, INT8OID, NUMERICOID, NUMERICOID}, t2[3] = {TEXTOID, TEXTOID, INT8OID}, t3[11] = {INT8OID, INT8OID, INT4OID, INT4OID, INT4OID, INT4OID, BOOLOID, BOOLOID, BOOLOID, XIDOID, XIDOID};
					ReturnSetInfo *rsi = (InitMaterializedSRF(fcinfo, 0), (ReturnSetInfo *) fcinfo->resultinfo);
					return (c->i[1] == 1 ? (sift_api_check_desc(rsi->setDesc, t1, 4, 4), 0) : c->i[1] == 2 ? (sift_api_check_desc(rsi->setDesc, t2, 3, 3), 0) : c->i[1] == 3 ? (sift_api_check_desc(rsi->setDesc, t3, 11, 11), 0) : 0, c->p[1] = rsi, 0);
				}
				if (c->i[0] == 11)
				{
					Relation	idx;
					IndexVacuumInfo info = {0};
					SiftF2Trace tr;
					return (PreventCommandIfReadOnly("sift.col_maintain()"), PreventCommandDuringRecovery("sift.col_maintain()"), idx = mt_open_f2(PG_GETARG_OID(0), ShareUpdateExclusiveLock, false), sift_check_maintain(RelationGetRelid(idx)), info.index = idx, sift_f2_trace_begin(&tr, idx, SIFT_JOB_NONE, true), (void) sift_f2_vacuum_run(&info, NULL, SIFT_F2_VACUUM_FULL), sift_f2_say_maintain(&tr), index_close(idx, AccessShareLock), c->u[0] = (uint64) BoolGetDatum(true), 0);
				}
				if (c->i[0] == 13 || c->i[0] == 14)
				{
					const SiftColDef *d = &sift_col_rel(rel)->schema->cols[c->i[1]];
					return c->i[0] == 13 ? (c->b[0] = d->kind == SIFT_COLK_SCALAR, sp4(c->p + 1, (void *) sift_col_leaf_path(rel->rd_att, d), (void *) sift_col_leaf_type(rel->rd_att, d), NULL, NULL), 0) : (c->p[1] = (void *) (sift_col_def_has_path(d) ? d->path : NameStr(TupleDescAttr(rel->rd_att, d->attno - 1)->attname)), 0);
				}
				if (c->i[0] == 16)
				{
					SiftCompactChain ch = {.policy = sift_f2_compact_policy(rel), .l0_crowded = c->b[0], .rel = rel, .part_id = c->u[0]};
					SiftCompactCut cut = sift_f2_rel_cut(sift_f2_rel(rel));
					int			n = 0;
					return ((void) sift_compact_plan_chained_cut(c->p[1], (int) c->i[1], sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1), &cut, &ch, &n), c->i[2] = n, 0);
				}
				if (c->i[0] == 17)
				{
					Oid			hoid = rel->rd_index->indrelid;
					const PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry(hoid);
					Datum		blk[6];
					return (su4(c->u, hoid, (uint64) PointerGetDatum(construct_array(blk, sift_maint_collect_blockers(rel, blk), TEXTOID, -1, false, TYPALIGN_INT)), 0, 0), sb4(c->b, tab != NULL, tab && (tab->last_vacuum_time || tab->last_autovacuum_time), false, false), tab ? (si4(c->i + 1, Max(tab->last_vacuum_time, tab->last_autovacuum_time), Max(tab->dead_tuples, 0) + Max(tab->ins_since_vacuum, 0), autovacuum_vac_thresh + (int64) (autovacuum_vac_scale * Max(tab->live_tuples, 0)), 0), 0) : 0);
				}
				if (c->i[0] == 18)
				{
					SiftMaintShmem *ms = sift_maint_table();
					SiftMaintRelState q = ms ? sift_maint_rel_state(ms, MyDatabaseId, RelationGetRelid(rel)) : (SiftMaintRelState) {0};
					uint32		lec = 0, ss;
					static char lem[SIFT_COL_MAINT_ERR_LEN];
					lem[0] = '\0';
					if (c->b[0])
					{
						MtDerivedParts dctx = {.index = rel};
						ErrorData  *e = sift_run_in_subxact(mt_derived_parts_cb, &dctx, NULL, NULL, 0);
						e ? ((void) sift_damage_caught(e), lec = (uint32) e->sqlerrcode, snprintf(lem, sizeof(lem), (e->detail && e->detail[0]) ? "%s: %s" : "%s", e->message ? e->message : "", e->detail ? e->detail : ""), FreeErrorData(e), 0) : (si4(c->i + 1, dctx.count.parts, dctx.count.slabs, 0, 0), 0);
					}
					ss = c->u[0] ? (uint32) c->u[1] : (q.last_sqlstate ? q.last_sqlstate : lec);
					return (c->u[2] = ss, c->i[3] = q.next_retry, sb4(c->b, c->b[0], q.running || sift_f2_maintenance_busy(rel), q.next_retry && q.last_skip != SIFT_SKIP_NONE, false), sp4(c->p + 2, unconstify(char *, (c->u[0] && ((const char *) c->p[1])[0]) ? (const char *) c->p[1] : (q.err_detail[0] ? q.err_detail : lem)), unpack_sql_state((int) ss), NULL, NULL), 0);
				}
				if (c->i[0] == 19)
				{
					static const Oid types[8] = {INT8OID, XID8OID, XID8OID, XID8OID, BOOLOID, TEXTOID, TEXTOID, TEXTOID};
					TupleDesc	desc;
					SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "sift_internal.shrink_detail must return a row");
					sift_api_check_desc(desc, types, 6, 8);
					if (!c->b[0])
					{
						SiftFsmQuarantinePeek p = sift_fsm_quarantine_peek(c->p[1]);
						(su4(c->u, p.blocks, U64FromFullTransactionId(p.min_safexid), U64FromFullTransactionId(p.horizon), U64FromFullTransactionId(p.standby_horizon)), sb4(c->b, false, p.vacuum_reading, sift_maint_standby_blocks_tail(), false), sp4(c->p + 2, unconstify(char *, sift_fsm_reclaim_blocker(c->p[1], &p)), unconstify(char *, sift_shrink_block_name(sift_fsm_tail_blocker(c->p[1]))), unconstify(char *, sift_fsm_tail_policy()), NULL));
					}
					return 0;
				}
				if (c->i[0] == 21)
				{
					ereport(NOTICE, (errmsg("sift_col index \"%s\": %s", RelationGetRelationName(rel), sift_f2_check_keys(rel))));
					return (sift_f2_journal_check(rel), c->b[0] ? (sift_f2_check_heap(rel), 0) : 0);
				}
				return c->i[0] == 1 ? (c->u[0] = (uint64) f2e_emit_fields(fcinfo, c->p[1], c->p[2], (int) c->i[1]), 0) : c->i[0] == 3 ? ((c->b[0] ? index_close : relation_close)(rel, AccessShareLock), 0) : c->i[0] == 4 ? (c->i[1] = sift_col_rel(rel)->schema->ncols, c->p[1] = unconstify(char *, sift_simd_level_name(sift_cpu.active)), 0) : c->i[0] == 5 ? (c->p[0] = unconstify(char *, sift_shrink_block_name((SiftShrinkBlock) c->i[1])), 0) : c->i[0] == 6 ? (c->p[0] = unconstify(char *, sift_job_name((SiftJob) c->i[1]) ? sift_job_name((SiftJob) c->i[1]) : ""), 0) : c->i[0] == 7 ? (fcinfo->isnull = true, 0) : c->i[0] == 8 ? (c->u[0] = (uint64) PointerGetDatum(cstring_to_text(c->p[0])), 0) : c->i[0] == 9 ? (sift_check_maintain(RelationGetRelid(rel)), 0) : c->i[0] == 10 ? (c->u[0] = (uint64) sift_f2_col_clustering(fcinfo), 0) : c->i[0] == 12 ? (c->p[1] = fcinfo->resultinfo, 0) : c->i[0] == 15 ? (SIFT_COL_OPEN_GATE(), sift_f2_track_state(rel, &c->b[1], &c->b[2]), c->b[0] = sift_col_track_on(rel), 0) : 0;
			}
		case 50: return (mt_chk_run(c), 0);
		case 54: return c->i[0] == 0 ? (sift_uncommitted_guard_init(c->p[2] = palloc(sizeof(SiftUncommittedGuard)), rel), sift_phase_visit(sift_resource_id(col_pack_publish, swap_to_slots_visits, count)), c->b[1] = c->b[0] ? ConditionalLockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock) : false, 0) : c->i[0] == 1 ? (c->b[1] = sift_part_lock_acquire(rel, c->u[0], c->b[0] ? SIFT_PART_CHANGE : SIFT_PART_COMPACT, ExclusiveLock, !c->b[0]), 0) : c->i[0] == 2 ? (sift_phase_visit(sift_resource_id(col_pack_publish, write_bins_visits, count)), sift_uncommitted_guard_track_blocks(c->p[2], &(BlockNumber) {(BlockNumber) c->u[0]}, 1), 0) : c->i[0] == 3 ? (sift_part_lock_release(rel, c->u[0], c->b[0] ? SIFT_PART_CHANGE : SIFT_PART_COMPACT, ExclusiveLock), 0) : c->i[0] == 4 ? (UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock), 0) : c->i[0] == 5 ? ((c->b[0] ? sift_uncommitted_guard_disarm : sift_uncommitted_guard_abort_quiet)(c->p[0]), pfree(c->p[0]), 0) : c->i[0] == 6 ? (sift_derived_request_for_base(rel), SIFT_COMPACT_NOTE_PACK(c->u[0], c->u[1]), 0) : 0;
		case 55: return (c->b[0] ? sift_f2_pace_pay() : sift_maint_stage(SIFT_PHASE_PACK_TAILS, (int) c->i[0], (int) c->i[1]), 0);
		case 58: return (sift_phase_visit(c->i[0] == 0 ? sift_resource_id(col_pack_publish, pack_batch_visits, count) : sift_resource_id(col_pack_publish, pack_bins_visits, count)), 0);
		case 60:
			{
				SiftApiRel *r = c->p[0];
				return (*r = sift_api_open((Oid) c->u[0], AccessShareLock), *(CInspRelInfo *) c->p[1] = (CInspRelInfo) {r->rel, (int) r->am, sift_api_am_is_derived(r->am), r->peek.status == SIFT_FMT_EMPTY, r->am == SIFT_API_COL, r->am == SIFT_API_COL ? sift_col_rel(r->rel)->schema->ncols : 0, r->peek.major, r->am == SIFT_API_BM25, r->am == SIFT_API_PROJ}, 0);
			}
		case 61: return (sift_api_close(c->p[0], AccessShareLock), 0);
		case 62: return (c->b[1] = c->b[0] && sift_horizon_read_guard(rel), c->u[0] = RelationGetNumberOfBlocks(rel), 0);
		case 63: return (sift_horizon_read_unguard(rel, c->b[0]), 0);
		case 67:
			{
				SiftScopeMeta m;
				if ((c->b[0] = sift_f2_scope_open_part(rel, c->p[1], &m, SIFT_SMETA_OPEN_LAZY_TOPK)))
				{
					ScopeChunkReader *cr = m.chunk_reader;
					(*(CInspScopeLens *) c->p[2] = (CInspScopeLens) {cr->cow != NULL, cr->em_len, m.len, m.l0.len, m.l1.len, m.l2.len + m.l2_year.len, m.dayblocks.len, m.topk_packed ? m.topk_stored : m.topk.len, m.monthmap.len}, sift_scope_meta_close(&m));
				}
				return 0;
			}
		case 68:
			{
				SiftColMetaPageData m = sift_col_meta_read(rel);
				return (sift_derived_inspect_parts(rel, &m, c->p[1], c->p[2]), 0);
			}
		default: return 0;
	}
}

static int
f2e_scan_storage_exec(int32 op, F2rCall *c)
{
	Relation	rel = c->p[0];
	switch (op)
	{
		case 80:
			if (c->i[0] == 1)
			{
				SiftXidCache xc;
				sift_xid_cache_init(&xc, c->p[0]);
				for (int r = 0; r < (int) c->i[1]; r++)
					((uint8 *) c->p[3])[r] = sift_vis_inserted_cached(&xc, ((const uint32 *) c->p[1])[r], ((const uint32 *) c->p[2])[r]) ? 1 : 0;
				return 0;
			}
			if (c->i[0] == 2)
			{
				SiftRows	r = sift_rowbuf_rows(c->p[2], palloc(Max(((const SiftPartSpec *) c->p[1])->ncols, 1) * sizeof(SiftColIn)), c->p[1]);
				return (c->p[4] = sift_part_rows_in_memory(rel, (uint32) c->u[0], SIFT_TIER_HOT_L0, &r, c->p[3]), 0);
			}
			return c->i[0] == 0 ? (sp4(c->p + 1, unconstify(SiftPartSpec *, &((const SiftF2Store *) c->p[0])->spec), ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot(), NULL, NULL), c->b[0] = RecoveryInProgress(), 0) : c->i[0] == 3 ? (c->p[4] = unconstify(SiftPlanSnapshot *, c->p[2] ? sift_plan_hydrated_get_matching(rel, c->p[1], c->p[2], c->p[3]) : sift_plan_hydrated_get(rel, c->p[1])), 0) : 0;
		case 84:
			SIFT_F2_GATE(SIFT_F2_GATE_SLAB_REREAD);
			return 0;
		case 89: return (sift_phase_visit(sift_resource_id(core_cache_eviction, keep_rows_visits, count)), 0);
		case 91: return (sift_phase_visit(sift_resource_id(agg_parallel_stream, f2_plan_window_visits, count)), 0);
		case 93:
			if (c->i[0] == 3)
			{
				SiftPartTailView tv = *(const SiftPartTailView *) c->p[1];
				SiftColDeltaDiskReader dr = {.rel = rel, .part_id = (uint32) c->u[0], .snap_manifest_ver = c->u[1]};
				SiftColDeltaPageReader rdr = sift_col_delta_disk_reader(&dr);
				BlockNumber *dblks = NULL;
				int			ndir = 0;
				if (!sift_cddir_chain_entries_cov(&tv.col_delta, &rdr, &tv.cd_entries, &tv.cd_cov, &tv.ncd_cov, &tv.cd_cov_complete, &dblks, &ndir) && tv.cd_entries)
				{
					StringInfoData cb;
					(tv.ncd_entries = tv.col_delta.npages, initStringInfo(&cb), (void) sift_par_cdview_append(&cb, &tv), cb.len > 0 ? (c->p[2] = cb.data, c->u[2] = (uint32) cb.len, 0) : (pfree(cb.data), 0));
				}
				return (dblks ? (pfree(dblks), 0) : 0, tv.cd_entries ? (pfree(tv.cd_entries), 0) : 0, tv.cd_cov ? (pfree(tv.cd_cov), 0) : 0);
			}
			if (c->i[0] == 4)
			{
				sift_phase_visit(sift_resource_id(col_scan_schedule, stream_partition_visits, count));
#ifdef SIFT_TESTING
				if (c->b[0])
					sift_f2_note_plan_tail_hydration(c->p[0]);
#endif
				return 0;
			}
			return c->i[0] == 0 ? (c->p[2] = AllocSetContextCreate(c->p[1], "sift plan stream", ALLOCSET_SMALL_SIZES), c->p[3] = AllocSetContextCreate(c->p[2], "sift plan part", ALLOCSET_SMALL_SIZES), c->b[0] = RecoveryInProgress(), 0) : c->i[0] == 1 ? (((SiftPlanEmit) c->p[0])(c->p[1], c->p[2]), 0) : c->i[0] == 2 ? (c->b[0] ? (c->b[1] = ((SiftPlanPartMatch) c->p[0])(c->p[1], c->p[2]), 0) : (((SiftPlanVisit) c->p[0])(c->p[1], c->p[2], c->p[3], c->p[4], c->u[0], c->p[5]), 0)) : 0;
		case 94:
			if (c->i[0] == 0)
			{
				IndexScanDesc scan = c->p[0];
				F2Scan	   *s = scan->opaque;
				Relation	irel = scan->indexRelation;
				Snapshot	snap = scan->xs_snapshot ? scan->xs_snapshot : GetActiveSnapshot();
				return (!s->prepared ? (sift_f2_scan_prepare(scan, s), 0) : 0, (s->possible && !s->compiled) ? (compile_preds(s, sift_col_rel(irel)->schema), 0) : 0, sp4(c->p + 1, irel, snap, s, sift_f2_rel(irel)), sp4(c->p + 5, (void *) s->router, &s->keys, &s->time, NULL), sb4(c->b, s->possible, s->union_keys, s->survey, RecoveryInProgress()), c->i[1] = s->npreds, c->u[0] = sift_f2_deletes_heard(irel, scan->heapRelation, snap) ? U64FromFullTransactionId(sift_vis_snap_xmin(snap)) : 0, 0);
			}
			if (c->i[0] == 1)
			{
				F2Scan	   *s = c->p[1];
				SiftF2Spans sp;
				int			ns = sift_f2_granule_spans(rel, sift_part_open_desc(rel, c->p[3], (uint32) c->u[0]), c->p[2], &s->keys, &s->keyplan, &sp, CurrentMemoryContext);
				return (c->i[1] = ns, c->p[4] = ns > 0 ? memcpy(palloc((Size) ns * sizeof(sp.items[0])), sp.items, (Size) ns * sizeof(sp.items[0])) : NULL, sift_f2_spans_release(&sp), 0);
			}
			if (c->i[0] == 2)
			{
				F2Scan	   *s = c->p[1];
				const SiftPlanSnapshot *plan = sift_f2_scan_plan_get(rel, s);
				StringInfo	sh = makeStringInfo();
				uint64		hdr[2] = {c->u[0], (uint64) c->i[1]};
				return (sift_plan_ensure_hydrated(rel, &plan, s->cx), appendBinaryStringInfo(sh, (const char *) hdr, sizeof(hdr)), c->i[1] > 0 ? (appendBinaryStringInfo(sh, c->p[3], (Size) c->i[1] * sizeof(uint64)), 0) : 0, walk_units(rel, s, plan, c->p[2], c->p[3], (int) c->i[1], false, c->p[4], c->p[5]), c->p[6] = sh, 0);
			}
			if (c->i[0] == 5)
			{
				StringInfo	sh = c->p[0];
				return (sh->len % sizeof(uint64) ? (appendBinaryStringInfo(sh, "\0\0\0\0\0\0\0", (int) (sizeof(uint64) - (sh->len % sizeof(uint64)))), 0) : 0, c->p[1] = sh->data, c->u[0] = (uint32) (sh->len / sizeof(uint64)), pfree(sh), 0);
			}
			return c->i[0] == 3 ? (c->b[0] = c->p[4] ? sift_f2_part_wanted(c->p[1], c->p[3], c->p[4]) : sift_f2_slab_wanted(rel, c->p[1], c->p[2], c->p[3]), 0) : c->i[0] == 4 ? (c->u[0] = sift_par_cdview_append(c->p[0], c->p[1]), 0) : 0;
		case 96:
			{
				IndexScanDesc scan = c->p[0];
				F2Scan	   *s = scan->opaque;
				MemoryContext old = MemoryContextSwitchTo(s->cx);
				MemoryContextCallback *cb;
				(sift_standby_recycled_attach(), s->sink = c->p[1], s->sink_arg = c->p[2], s->sink_leaves = c->p[3], s->nsink_leaves = (int) c->i[0], sift_f2_scan_prepare(scan, s));
				if ((c->b[0] = s->recheck_all))
					return (MemoryContextSwitchTo(old), 0);
				return (!s->compiled ? (compile_preds(s, sift_col_rel(scan->indexRelation)->schema), 0) : 0, cb = palloc0(sizeof(*cb)), cb->func = c->p[5], cb->arg = c->p[4], MemoryContextRegisterResetCallback(s->cx, cb), s->morsel = c->p[4], c->p[6] = sift_mem_allocset_exact_create(s->cx, "sift f2 morsel part"), c->p[7] = palloc0(sizeof(PartCx)), MemoryContextSwitchTo(old), 0);
			}
		case 97: return (c->p[1] = ((F2Scan *) ((IndexScanDesc) c->p[0])->opaque)->morsel, 0);
		case 98:
			if (c->i[0] == 4 || c->i[0] == 5)
				return c->i[0] == 4 ? (sift_f2_pin_slot_detach(c->p[1]), ((SiftF2PartPin *) c->p[0])->ext_holds--, 0) : (c->p[3] = ((SiftParCdViewRead) c->p[0])(c->p[1], (uint32) c->u[0], c->p[2]), 0);
			{
				IndexScanDesc scan = c->p[0];
				F2Scan	   *s = scan->opaque;
				Relation	irel = scan->indexRelation;
				const SiftColSchema *sc = sift_col_rel(irel)->schema;
				Snapshot	snap = scan->xs_snapshot ? scan->xs_snapshot : GetActiveSnapshot();
				MemoryContext old = MemoryContextSwitchTo(s->cx);
				SiftErrCtx	ctx;
				SiftScanCacheStats *pc = s->grans ? sift_cache_stats_push(&s->grans->cache) : NULL;
				PG_TRY();
				{
					sift_errctx_push(&ctx, RelationGetRelid(irel));
					if (c->i[0] == 2)
					{
						SiftF2PartPin **held = c->p[7];
						(sift_f2_pin_slot_attach(sift_f2_scan_pin(irel, c->p[1], (uint32) c->u[0]), c->p[2], held), (*held)->ext_holds++, s->part = c->p[1], s->tids_unneeded = false, s->cands = NULL);
						F2_STAT(parts_read);
						(MemoryContextSwitchTo(c->p[3]), c->b[0] = part_open(irel, s, sc, c->p[4], c->p[5], c->u[1], *held, snap, PG_UINT32_MAX, c->p[6]), MemoryContextSwitchTo(s->cx));
					}
					else
						(c->i[0] == 0 && c->b[0] ? (c->p[2] = sift_f2_pending_index_head(irel, c->u[0], (BlockNumber) c->u[1], snap, c->p[1]), 0) : c->i[0] == 1 ? (scan_slab(irel, s, sift_f2_rel(irel), sc, c->p[1], (BlockNumber) c->u[0], c->p[2], snap), 0) : c->i[0] == 3 ? (c->b[0] ? (scan_span(irel, s, sc, c->p[1], &((PartCx *) c->p[2])->pp, (uint32) c->u[0], (uint32) (c->u[0] + c->u[1]), c->p[3], snap), 0) : (s->grans ? (s->grans->pruned_dict += (uint32) c->u[1], 0) : 0)) : 0);
					sift_errctx_pop(&ctx);
				}
				PG_FINALLY();
				{
					(s->grans ? (sift_cache_stats_pop(pc), 0) : 0, MemoryContextSwitchTo(old));
				}
				PG_END_TRY();
				return 0;
			}
		case 100: return (sift_cache_register(&loc_tid_index_kind), f2_gbuf_register_invalidation(), 0);
		case 101: return (su4(c->u, RelationGetRelid(rel), sift_f2_rel_hash(rel), 0, 0), c->b[0] = rel->rd_rel->relkind == RELKIND_INDEX, 0);
		case 102: return (c->u[0] = (Size) sift_limit_or(tid_index_max, 64), 0);
		case 103: return !((SiftF2PartPin *) c->p[0])->uncached ? (sift_cache_resync_context(((SiftF2PartPin *) c->p[0])->cx), !sift_cache_commit() ? (sift_f2_pin_uncache(c->p[0]), 0) : 0) : 0;
		case 105: return (c->p[1] = sift_f2_rel(rel), 0);
		case 111: return c->i[0] == 0 ? (c->p[6] = ((SiftF2GranuleLoader) c->p[5])(rel, c->p[1], c->p[2], (uint32) c->u[0]), 0) : c->i[0] == 1 ? (c->b[0] = ((SiftF2GranuleVisit) c->p[4])(c->p[0], c->p[1], c->p[2], c->p[3]), 0) : (c->b[0] = ((SiftF2RowAccept) c->p[3])(c->p[0], c->p[1], (int) c->i[1], c->p[2]), 0);
		case 112: return (c->b[0] = ((SiftF2PackedHit) c->p[0])(c->p[1], c->p[2], c->p[3], (int) c->i[0], c->p[4]), 0);
		case 114: return (c->b[1] = RecoveryInProgress(), c->u[2] = !c->b[1] ? sift_part_appends(&rel->rd_locator, (uint32) c->u[0]) : 0, 0);
		case 115:
			if (c->i[0] == 1)
			{
				SIFT_STEP(LOCATE_RETRY);
				c->p[2] = unconstify(SiftPlanSnapshot *, sift_plan_cache_get(rel, c->p[1]));
				if (c->b[0])
					SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_AGAIN);
				return 0;
			}
			if (c->i[0] == 9)
			{
				SiftF2Loc  *loc = c->p[3];
				bool		found = c->b[0], pub = c->b[1];
				if (!found && c->p[4])
				{
					found = ((SiftF2LocateRemap) c->p[4])(c->p[1], c->p[2], c->u[0], loc, c->p[6]);
					if (!c->i[1] && !pub)
						SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_MISS);
				}
				if (found && c->p[5])
					(loc->captured_version = ((const SiftPlanSnapshot *) c->p[1])->manifest_version, ((SiftF2RowCheck) c->p[5])(rel, c->u[0], loc, c->p[6]), loc->captured_version = 0);
				if (!c->i[1] && pub)
					SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_PUBLISHED);
				return (c->b[0] = found, 0);
			}
			return c->i[0] == 0 ? (sift_phase_visit(sift_resource_id(col_tid_locate, locate_guarded_visits, count)), sb4(c->b, sift_horizon_read_guard(rel), rel->rd_rel->relkind == RELKIND_INDEX, false, false), 0) : c->i[0] == 2 ? (((SiftF2PackedTry *) c->p[0])->manifest_ver = c->u[0], sp4(c->p + 1, (void *) ((SiftF2PackedTry *) c->p[0])->hit, ((SiftF2PackedTry *) c->p[0])->arg, NULL, NULL), 0) : c->i[0] == 3 ? (c->b[0] = ((SiftF2PackedTry *) c->p[0])->found, 0) : c->i[0] == 4 ? (sift_phase_visit(sift_resource_id(col_tid_locate, visit_candidates_visits, count)), 0) : 0;
		case 117: return (c->p[0] = (void *) sift_f2_gbuf_load, 0);
		case 118: return (sift_phase_visit(sift_resource_id(col_tid_locate, tid_index_build_visits, count)), 0);
		case 120: return (c->b[0] = F2E_STRESS, 0);
		case 121:
			{
				MemoryContext cx = c->p[2] = sift_mem_allocset_create(CurrentMemoryContext, "sift pin window");
				MemoryContextCallback *cb = MemoryContextAllocZero(cx, sizeof(*cb));
				return (F2E_CFILT_SHM(), cb->func = c->p[1], cb->arg = c->p[0], MemoryContextRegisterResetCallback(cx, cb), 0);
			}
		case 122: return ((SiftPinPart *) c->p[0])->pin_slot->pin ? (c->p[1] = ((SiftPinPart *) c->p[0])->pin_slot->pin, sift_f2_pin_slot_detach(((SiftPinPart *) c->p[0])->pin_slot), ((SiftF2PartPin *) c->p[1])->ext_holds--, sift_f2_pin_release(c->p[1]), 0) : 0;
		case 123: return (c->p[1] = sift_arena_alloc0(c->p[0], sizeof(SiftStrMemo), SIFT_ARENA_ALIGN), 0);
		case 124:
			{
				SiftPinPart *p = c->p[6] = MemoryContextAllocZero(c->p[0], sizeof(*p));
				return (p->pin = c->p[2], sift_f2_pin_slot_attach(p->pin, p->pin_slot = MemoryContextAlloc(c->p[0], sizeof(SiftF2PinSlot)), NULL), p->pin->refcnt++, p->pin->ext_holds++, p->pp = *(const PartPreds *) c->p[3], p->pp.cd_map = NULL, p->preds = c->p[4], p->npreds = (int) c->i[0], p->schema = c->p[1], p->tids_unneeded = c->b[0], p->host = c->p[5], c->u[0] = p->pin->part_gen, c->p[7] = ((const PartPreds *) c->p[3])->cf, 0);
			}
		case 125:
			{
				const SiftColSchema *sc = c->p[1];
				const PartPreds *pp = c->p[3];
				bool		ok = true;
				for (int k = 0; ok && k < (int) c->i[0]; k++)
					if (((const bool *) c->p[4])[k] && (sift_f2_exc_has(pp->exc, pp->nexc, (uint32) c->u[0], k) || (sc->cols[k].path[0] && (!sift_col_def_has_kinds(&sc->cols[k]) || sift_col_def_is_wide(&sc->cols[k])))))
						ok = false;
				return (c->b[0] = ok, 0);
			}
		case 126:
			{
				F2Scan	   *s = c->p[0];
				const PartPreds *pp = c->p[2];
				bool		ok = !c->p[4] && !s->cands && !s->bridge && s->sink && !s->sink_maybe && !s->heap_decide && !s->survey && !sift_cdi_map_granule(pp->cd_map, (uint32) c->u[0]) && !(pp->sub_km && pp->sub_km->has_sub && (pp->sub_plan || pp->sub_time_use)) && ((SiftPinPartOk) c->p[5])(c->p[6], &((SiftF2PartPin *) c->p[1])->desc);
				for (int k = 0; ok && k < s->npreds; k++)
					if (!((const bool *) c->p[3])[k] && (!s->cf_ok[k] || (s->preds[k].op != SIFT_COLOP_KEY_EXISTS && sift_f2_exc_has(pp->exc, pp->nexc, (uint32) c->u[0], s->preds[k].col))))
						ok = false;
				return (sb4(c->b, ok, s->tids_unneeded, false, false), c->p[7] = s->preds, c->i[0] = s->npreds, 0);
			}
		case 127:
			{
				const SiftColSchema *sc = c->p[1];
				const SiftColPred *pr = c->p[2];
				SiftCfiltPred *tcf = c->p[3] = MemoryContextAlloc(c->p[0], Max((int) c->i[0], 1) * sizeof(*tcf));
				bool	   *ok_arr = c->p[4] = MemoryContextAllocZero(c->p[0], Max((int) c->i[0], 1)), ok = true;
				for (int k = 0; ok && k < (int) c->i[0]; k++)
					ok = ok_arr[k] = sift_cfilt_compile(&tcf[k], &sc->cols[pr[k].col], &pr[k]);
				return (c->b[0] = ok, 0);
			}
		case 128:
			{
				const SiftF2PartPin *pin = c->p[3];
				PartPreds  *pp = memset(c->p[7], 0, sizeof(PartPreds));
				int			ntp = (int) c->i[0], nexc = (int) c->i[1];
				if (!(c->b[1] = !pin->col_map))
					return 0;
				(pp->exc = (const SiftVariantExcSummary *) (uintptr_t) c->u[1], pp->nexc = nexc);
				if (c->b[0])
					pp->cf = c->p[5];
				else if (ntp > 0)
				{
					MemoryContext old = MemoryContextSwitchTo(c->p[0]);
					(pp->cf = memcpy(palloc(ntp * sizeof(SiftCfiltPred)), c->p[5], ntp * sizeof(SiftCfiltPred)), sift_f2_part_cfilt(c->p[1], pin->part, c->p[2], pp->exc, nexc, c->p[4], ntp, c->p[6], pp->cf), MemoryContextSwitchTo(old));
				}
				return 0;
			}
		case 129:
			if (c->i[0] == 1)
				return (sift_granule_prepare_dicts(c->p[0], c->p[1]), 0);
			{
				const SiftPinPart *pt = c->p[1];
				SiftPinSlot *slot = c->p[4];
				for (int k = 0; k < pt->npreds; k++)
					if (!c->p[2] || !((const bool *) c->p[2])[k])
						((bool *) c->p[3])[pt->preds[k].col] = true;
				if ((Size) c->u[0] > slot->slab_cap)
				{
					void	   *ns = MemoryContextAllocAligned(c->p[0], (Size) c->u[0], SIFT_ARENA_ALIGN, MCXT_ALLOC_HUGE);

					if (slot->slab)
						pfree(slot->slab);
					slot->slab = ns;
					slot->slab_cap = (Size) c->u[0];
				}
				return 0;
			}
		case 131: return (pin_replay_one(rel, c->p[1], c->p[2], c->p[3], c->p[4], c->p[5], (uint32) c->u[0], c->p[6]), 0);
		case 132:
			{
				const SiftPinPart *pt = c->p[5];
				SiftLazyGranule batch[SIFT_GRANULE_READ_BATCH];
				CHECK_FOR_INTERRUPTS();
				sift_lazy_granule_open_batch(rel, pt->pin->part, pt->pin->gdir, c->p[6], (int) c->i[0], batch);
				for (int j = 0; j < (int) c->i[0]; j++)
				{
					SiftPinReplayGranule pr = {&batch[j], ((const bool *const *) c->p[7])[j]};
					(load_rest(rel, c->p[2], pt->schema, &batch[j], pr.decided, !pt->tids_unneeded), pin_replay_one(rel, c->p[1], c->p[2], c->p[3], c->p[4], pt, ((const uint32 *) c->p[6])[j], &pr));
				}
				return 0;
			}
		case 133:
			for (int i = 0; i < (int) c->i[0]; i++)
				if (sift_col_def_has_kinds(&((const SiftColDef *) c->p[0])[((const int *) c->p[1])[i]]))
					c->b[0] = true;
			return 0;
		case 134: return (((F2Scan *) c->p[0])->caller_cx = (c->p[2] = ((F2Scan *) c->p[0])->caller_cx, c->p[1]), 0);
		case 135: return (c->i[0] = ((const SiftPinPart *) c->p[0])->npreds, c->p[1] = ((const SiftPinPart *) c->p[0])->pp.cf, c->u[0] = sizeof(SiftCfiltPred), 0);
		case 137: return (sift_err_fill(c->p[0], SIFT_ERR_SERIAL, (int) c->i[0], 0, "a predicate the stored chunk cannot test"), 0);
		case 138: return (c->b[1] = sift_f2_decode_view_a(c->p[2], c->p[3], c->p[4], &((const SiftPinPart *) c->p[0])->schema->cols[c->i[0]], c->p[1], (int) c->i[0], (uint16) c->u[0], c->b[0], c->p[5], (int) c->i[1], c->p[6]), 0);
		case 200: return (c->b[0] && c->u[0] < lengthof(sift_cf_cc_stats.node) ? sift_cf_cc_stats.node[c->u[0]]++ : !c->b[0] ? sift_cf_cc_stats.declined++ : 0, 0);
		case 201: return (c->p[2] = palloc0(sizeof(RsHandleWrap)), ((RsHandleWrap *) c->p[2])->rs = c->p[0], ((RsHandleWrap *) c->p[2])->cb = (MemoryContextCallback) {.func = c->p[1], .arg = c->p[2]}, MemoryContextRegisterResetCallback(CurrentMemoryContext, &((RsHandleWrap *) c->p[2])->cb), 0);
		case 202:
			{
				const JsonbValue *v = c->p[0];
				if (v->type == jbvNumeric)
				{
					bool		he = false;
					int64		iv = sift_numeric_int8(v->val.numeric, &he);
					return (!he && !DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(v->val.numeric)))) ? (si4(c->i, 4, iv, 0, 0), 0) : (c->i[0] = 5, c->u[0] = f64u(DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, NumericGetDatum(v->val.numeric)))), 0);
				}
				return v->type == jbvNull ? (c->i[0] = 1, 0) : v->type == jbvBool ? (c->b[0] = (c->i[0] = 2, v->val.boolean), 0) : v->type == jbvString ? (c->i[0] = 3, c->p[1] = v->val.string.val, c->u[0] = (uint32) v->val.string.len, 0) : v->type == jbvBinary ? (si4(c->i, 6, JsonContainerIsArray(v->val.binary.data) ? SIFT_DYN_ARRAY : SIFT_DYN_OBJECT, 0, 0), c->p[1] = v->val.binary.data, c->u[0] = (uint32) v->val.binary.len, 0) : 0;
			}
		case 203: return c->i[0] == 0 ? (c->p[1] = c->p[0] ? VARDATA_ANY((Jsonb *) c->p[0]) : NULL, c->u[0] = c->p[0] ? (Size) VARSIZE_ANY_EXHDR((Jsonb *) c->p[0]) : 0, 0) : (c->p[1] = palloc(VARHDRSZ + (Size) c->u[0]), SET_VARSIZE(c->p[1], VARHDRSZ + (Size) c->u[0]), c->u[0] > 0 ? (memcpy(VARDATA(c->p[1]), c->p[0], (Size) c->u[0]), 0) : 0);
		case 204: return c->i[0] == 0 ? (c->u[0] > 0 ? (sift_sb_append(c->p[0], c->p[1], (int) c->u[0]), 0) : 0, c->b[0] ? (sift_sb_pad8(c->p[0]), 0) : 0) : (c->i[0] == 1 ? appendBinaryStringInfo(c->p[0], c->p[1], (int) c->u[0]) : sift_part_buf_append(c->p[0], c->p[1], c->u[0]), 0);
		case 205: return (c->u[2] = (uint64) sift_limit(skip_off_max, SIFT_SKIP_MAX_OFF), sift_aux_skip_caps(c->p[0] ? sift_aux_skip_budget(c->p[0]) : PG_UINT32_MAX, c->u[2], &c->u[0], &c->u[1]), 0);
		case 206: return ((c->i[0] == 0 || c->i[0] == 1) && c->p[0] && (c->p[2] = c->i[0] == 1 ? &((SiftScopeMeta *) c->p[0])->list_cube : c->p[0]) && ((const SiftScopeSection *) c->p[2])->len > 0) ? (sift_scope_bytes_read(c->p[2], 0, c->u[0] = ((const SiftScopeSection *) c->p[2])->len, c->p[1] = palloc((Size) ((const SiftScopeSection *) c->p[2])->len)), 0) : c->i[0] == 2 ? (sp4(c->p + 1, &((SiftScopeMeta *) c->p[0])->list_meas, &((SiftScopeMeta *) c->p[0])->map_meas, &((SiftScopeMeta *) c->p[0])->base_bins, NULL), 0) : c->i[0] == 3 ? (c->u[2] = c->p[0] ? ((const SiftScopeSection *) c->p[0])->len : 0, (c->b[0] = c->p[0] && ((const SiftScopeSection *) c->p[0])->len >= c->u[0] + c->u[1]) ? (sift_scope_bytes_read(c->p[0], c->u[0], c->u[1], c->p[1]), 0) : 0) : c->i[0] == 4 ? (c->u[0] = c->p[0] ? ((const SiftScopeSection *) c->p[0])->len : 0, 0) : 0;
		default: return 0;
	}
}

SiftStatus
f2e_host_call(int32 op, F2rCall *c, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		(void) (op < 80 ? f2e_dml_maint_exec : f2e_scan_storage_exec)(op, c);
	}
	SIFT_HOST_CATCH();
	if (op == 26 && c->i[0] == 0 && st == SIFT_STATUS_OK)
		sift_errctx_push(c->p[5], RelationGetRelid((Relation) c->p[2]));
	else if (op == 26 && c->i[0] == 4 && c->p[2] != NULL)
	{
		sift_errctx_pop(c->p[2]);
		pfree(c->p[2]);
	}
	else if (op == 49 && c->i[0] == 0 && c->i[1] == 4 && st == SIFT_STATUS_OK)
		sift_errctx_push_diagnostic(c->p[2], RelationGetRelid((Relation) c->p[1]));
	else if (op == 49 && c->i[0] == 3 && c->p[1] != NULL)
		sift_errctx_pop(c->p[1]);
	return st;
}

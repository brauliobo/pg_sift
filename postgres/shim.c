/* What the Rust declarations of PostgreSQL (rust/crates/sift-pg-sys) cannot express, and the check of those declarations against the headers of this build. */
#include <math.h>
#include "../rust/crates/sift-pg-sys/bindings/headers.h"

#define SIZE(type, size) StaticAssertDecl(sizeof(type) == (size), "sizeof(" #type ") is not the one of sift-pg-sys: run scripts/build/pg-bindings.py");
#define AT(type, field, at) StaticAssertDecl(offsetof(type, field) == (at), #type "." #field " is not where sift-pg-sys has it: run scripts/build/pg-bindings.py");
#define VALUE(name, value) StaticAssertDecl((name) == (value), #name " is not the value of sift-pg-sys: run scripts/build/pg-bindings.py");
#if PG_VERSION_NUM >= 200000
#error "sift-pg-sys has no declarations of this PostgreSQL major: run scripts/build/pg-bindings.py"
#elif PG_VERSION_NUM >= 190000
#include "../rust/crates/sift-pg-sys/bindings/pg19_check.h"
#elif PG_VERSION_NUM >= 180000
#include "../rust/crates/sift-pg-sys/bindings/pg18_check.h"
#else
#include "../rust/crates/sift-pg-sys/bindings/pg17_check.h"
#endif

#include "../rust/crates/sift-pg-sys/bindings/datum.inc"

void sift_shim_count_index_scan(Relation index)
{
	pgstat_count_index_scan(index);
}

IndexFetchTableData *sift_shim_index_fetch_begin(Relation table)
{
#if PG_VERSION_NUM >= 190000
	return table_index_fetch_begin(table, SO_NONE);
#else
	return table_index_fetch_begin(table);
#endif
}

void sift_shim_index_fetch_end(IndexFetchTableData *fetch)
{
	table_index_fetch_end(fetch);
}

bool sift_shim_index_fetch_tuple(IndexFetchTableData *fetch, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot, bool *again, bool *all_dead)
{
	return table_index_fetch_tuple(fetch, tid, snapshot, slot, again, all_dead);
}

TupleTableSlot *sift_shim_clear_slot(TupleTableSlot *slot)
{
	return ExecClearTuple(slot);
}

TupleTableSlot *sift_shim_copy_slot(TupleTableSlot *to, TupleTableSlot *from)
{
	return ExecCopySlot(to, from);
}

MinimalTuple sift_shim_copy_minimal(TupleTableSlot *slot)
{
	return ExecCopySlotMinimalTuple(slot);
}

bool sift_shim_qual(ExprState *qual, ExprContext *context)
{
	return ExecQual(qual, context);
}

Datum sift_shim_eval_expr(ExprState *state, ExprContext *context, bool *is_null)
{
	return ExecEvalExprSwitchContext(state, context, is_null);
}

void sift_shim_check_interrupts(void)
{
	CHECK_FOR_INTERRUPTS();
}

void sift_shim_table_relation_fetch_toast_slice(Relation toast, Oid value, int32 size, int32 offset, int32 length, struct varlena *slice)
{
	table_relation_fetch_toast_slice(toast, value, size, offset, length, slice);
}

TransactionId sift_shim_tuple_xmin(HeapTupleHeader tuple)
{
	return HeapTupleHeaderGetXmin(tuple);
}

TransactionId sift_shim_tuple_update_xid(HeapTupleHeader tuple)
{
	return HeapTupleHeaderGetUpdateXid(tuple);
}

bool sift_shim_xmax_is_locked_only(uint16 infomask)
{
	return HEAP_XMAX_IS_LOCKED_ONLY(infomask);
}

double sift_shim_index_build_scan(Relation table, Relation index, IndexInfo *info, bool progress,
								  IndexBuildCallback callback, void *state, TableScanDesc scan)
{
	return table_index_build_scan(table, index, info, true, progress, callback, state, scan);
}

void sift_shim_relation_estimate_size(Relation rel, BlockNumber *pages, double *tuples, double *allvisfrac)
{
	table_relation_estimate_size(rel, NULL, pages, tuples, allvisfrac);
}

ExprContext *sift_shim_per_tuple_context(EState *estate)
{
	return GetPerTupleExprContext(estate);
}

TransactionId sift_shim_tuple_raw_xmin(HeapTupleHeader tuple)
{
	return HeapTupleHeaderGetRawXmin(tuple);
}

bool sift_shim_tuple_xmin_frozen(HeapTupleHeader tuple)
{
	return HeapTupleHeaderXminFrozen(tuple);
}

bool sift_shim_tuple_is_heap_only(HeapTuple tuple)
{
	return HeapTupleIsHeapOnly(tuple);
}

TableScanDesc sift_shim_beginscan_tidrange(Relation rel, Snapshot snapshot, ItemPointer low, ItemPointer high)
{
#if PG_VERSION_NUM >= 190000
	return table_beginscan_tidrange(rel, snapshot, low, high, SO_NONE);
#else
	return table_beginscan_tidrange(rel, snapshot, low, high);
#endif
}

void sift_shim_rescan_tidrange(TableScanDesc scan, ItemPointer low, ItemPointer high)
{
	table_rescan_tidrange(scan, low, high);
}

bool sift_shim_getnextslot_tidrange(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot)
{
	return table_scan_getnextslot_tidrange(scan, direction, slot);
}

ssize_t sift_shim_file_read(File file, void *buffer, size_t amount, pgoff_t offset, uint32 wait)
{
	return FileRead(file, buffer, amount, offset, wait);
}

ssize_t sift_shim_file_write(File file, const void *buffer, size_t amount, pgoff_t offset, uint32 wait)
{
	return FileWrite(file, buffer, amount, offset, wait);
}

int sift_shim_parallel_workers(Relation rel, int fallback)
{
	return RelationGetParallelWorkers(rel, fallback);
}

void sift_shim_count_index_tuples(Relation index, int64 delta)
{
	pgstat_count_index_tuples(index, delta);
}

TupleTableSlot *sift_shim_project(ProjectionInfo *proj)
{
	return ExecProject(proj);
}

Datum sift_shim_eval_expr_direct(ExprState *state, ExprContext *context, bool *is_null)
{
	return ExecEvalExpr(state, context, is_null);
}

Datum sift_shim_slot_getsysattr(TupleTableSlot *slot, int attnum, bool *is_null)
{
	return slot_getsysattr(slot, attnum, is_null);
}

int sift_shim_apply_sort_comparator(Datum a, bool a_null, Datum b, bool b_null, SortSupport ssup)
{
	return ApplySortComparator(a, a_null, b, b_null, ssup);
}

bool sift_shim_fetch_row_version(Relation rel, ItemPointer tid, Snapshot snap, TupleTableSlot *slot)
{
	return table_tuple_fetch_row_version(rel, tid, snap, slot);
}

bool sift_shim_epq_has_sub(EPQState *epq, Index rti)
{
	return epq && rti > 0 && (epq->relsubs_done[rti - 1] || epq->relsubs_slot[rti - 1] || epq->relsubs_rowmark[rti - 1]);
}

bool sift_shim_epq_take_done(EPQState *epq, Index rti, TupleTableSlot **test_out)
{
	if (epq->relsubs_done[rti - 1])
		return false;
	epq->relsubs_done[rti - 1] = true;
	*test_out = epq->relsubs_slot[rti - 1];
	return true;
}

Datum *sift_shim_exec_param_slot(EState *es, int grp)
{
	return &es->es_param_exec_vals[grp - 1].value;
}

void sift_shim_reset_per_tuple_ecxt(EState *es)
{
	ResetPerTupleExprContext(es);
}

void sift_shim_reset_ecxt(ExprContext *ec)
{
	ResetExprContext(ec);
}

void sift_shim_fill_ts_lexeme(void *buf, char *lexeme, bool filter)
{
	TSLexeme *res = (TSLexeme *) buf;
	res[0] = (TSLexeme) {.lexeme = lexeme, .flags = filter ? TSL_FILTER : 0};
}

Size sift_shim_ts_lexeme_size(void)
{
	return sizeof(TSLexeme);
}

void sift_shim_spin_init(slock_t *lock)
{
	SpinLockInit(lock);
}

void sift_shim_spin_acquire(slock_t *lock)
{
	SpinLockAcquire(lock);
}

void sift_shim_spin_release(slock_t *lock)
{
	SpinLockRelease(lock);
}

bool sift_shim_isolation_serializable(void)
{
	return IsolationIsSerializable();
}

bool sift_shim_is_parallel_worker(void)
{
	return IsParallelWorker();
}

uint64 sift_shim_full_xid_allowable(FullTransactionId next_fxid, TransactionId xid)
{
#if PG_VERSION_NUM >= 180000
	return U64FromFullTransactionId(FullTransactionIdFromAllowableAt(next_fxid, xid));
#else
	uint32		epoch;

	if (!TransactionIdIsNormal(xid))
		return U64FromFullTransactionId(FullTransactionIdFromEpochAndXid(0, xid));
	epoch = EpochFromFullTransactionId(next_fxid);
	if (unlikely(xid > XidFromFullTransactionId(next_fxid)))
		epoch--;
	return U64FromFullTransactionId(FullTransactionIdFromEpochAndXid(epoch, xid));
#endif
}

void sift_shim_release_variable_stats(VariableStatData *vd)
{
	ReleaseVariableStats(*vd);
}

double sift_shim_index_build_scan_ex(Relation table, Relation index, IndexInfo *info, bool allow_sync, bool progress,
									 IndexBuildCallback callback, void *state, TableScanDesc scan)
{
	return table_index_build_scan(table, index, info, allow_sync, progress, callback, state, scan);
}

int sift_shim_ts_config_lenmap(const TSConfigCacheEntry *c)
{
	return c->lenmap;
}

int sift_shim_ts_config_dict_len(const TSConfigCacheEntry *c, int token)
{
	return token < c->lenmap ? c->map[token].len : 0;
}

Oid sift_shim_ts_config_dict_id(const TSConfigCacheEntry *c, int token, int dict)
{
	return c->map[token].dictIds[dict];
}

void sift_shim_ts_dict_lexize(TSDictionaryCacheEntry *d, FmgrInfo **flinfo, void **dict_data)
{
	*flinfo = &d->lexize;
	*dict_data = d->dictData;
}

int sift_shim_ts_lexeme_at(const void *lex, int idx, char **str_out, uint16 *flags_out)
{
	const TSLexeme *r = ((const TSLexeme *) lex) + idx;
	*str_out = r->lexeme;
	*flags_out = r->flags;
	return r->lexeme ? (int) strlen(r->lexeme) : -1;
}

void sift_shim_set_locktag_relation(LOCKTAG *tag, Oid dbid, Oid relid)
{
	SET_LOCKTAG_RELATION(*tag, dbid, relid);
}

TransactionId sift_shim_proc_xid(int proc_number)
{
	return ProcNumberGetProc(proc_number)->xid;
}

int sift_shim_support_kind(const Node *req)
{
	if (IsA(req, SupportRequestSimplify))
		return 1;
	if (IsA(req, SupportRequestIndexCondition))
		return 2;
	if (IsA(req, SupportRequestSelectivity))
		return 3;
	return 0;
}

void sift_shim_support_simplify(const Node *req, PlannerInfo **root, FuncExpr **fcall)
{
	const SupportRequestSimplify *r = (const SupportRequestSimplify *) req;
	*root = r->root;
	*fcall = r->fcall;
}

void sift_shim_support_index_cond(Node *req, Oid *funcid, Node **node, int *indexarg, IndexOptInfo **index, Oid *collation, bool clear_lossy)
{
	SupportRequestIndexCondition *r = (SupportRequestIndexCondition *) req;
	*funcid = r->funcid;
	*node = r->node;
	*indexarg = r->indexarg;
	*index = r->index;
	*collation = r->indexcollation;
	if (clear_lossy)
		r->lossy = false;
}

void sift_shim_support_selectivity(Node *req, PlannerInfo **root, Oid *funcid, List **args, bool *is_join, int *var_relid)
{
	SupportRequestSelectivity *r = (SupportRequestSelectivity *) req;
	*root = r->root;
	*funcid = r->funcid;
	*args = r->args;
	*is_join = r->is_join;
	*var_relid = r->varRelid;
}

void sift_shim_support_set_selectivity(Node *req, double sel)
{
	((SupportRequestSelectivity *) req)->selectivity = sel;
}

void sift_shim_ts_cache_ids(int out[5])
{
	out[0] = TSCONFIGOID;
	out[1] = TSCONFIGMAP;
	out[2] = TSDICTOID;
	out[3] = TSPARSEROID;
	out[4] = NAMESPACEOID;
}

uint32 sift_gpu_pg_cursor(const EState *es, int eflags)
{
	bool pv = PortalIsValid(ActivePortal);
	const int rescannable = EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK;
	return ((eflags & rescannable) != 0 ? 1U : 0U) |
		   (es && (es->es_top_eflags & rescannable) != 0 ? 2U : 0U) | (pv ? 4U : 0U) |
		   (pv && (!es || (ActivePortal->queryDesc && ActivePortal->queryDesc->estate == es)) ? 8U : 0U) |
		   (pv && ActivePortal->commandTag == CMDTAG_DECLARE_CURSOR ? 16U : 0U) |
		   (pv && ActivePortal->name && ActivePortal->name[0] ? 32U : 0U) |
		   (pv && (ActivePortal->cursorOptions &
				   (CURSOR_OPT_SCROLL | CURSOR_OPT_HOLD | CURSOR_OPT_FAST_PLAN | CURSOR_OPT_BINARY))
				? 64U
				: 0U);
}

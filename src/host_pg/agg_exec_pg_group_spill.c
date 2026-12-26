/*
 * host_pg/agg_exec_pg_group_spill.c - unified PG C-API leaf dispatcher (group/spill/first/
 * partsort/topk/rows/two-hash/two-fold/stream/vet/gpu) and thin PG AST/DSM leaves.
 */
/* check-memory: allow-allocs statement-scoped leaf primitives only */
#include "postgres.h"
#ifdef SIFT_TESTING
#include "core/test_phase.h"
#endif
#include "access/visibilitymap.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "optimizer/optimizer.h"
#include "storage/latch.h"
#include "storage/proc.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "utils/varlena.h"
#include "agg/datum.h"
#include "agg/exec/int.h"
#include "agg/fifo.h"
#include "agg/first/first.h"
#include "agg/gen/gen.h"
#include "agg/group/nan.h"
#include "agg/order/bsort.h"
#include "agg/par/par.h"
#include "agg/plan/ast.h"
#include "agg/safety.h"
#include "agg/spill.h"
#include "agg/two/hash.h"
#include "agg/two/int.h"
#include "agg/vet.h"
#include "agg/vexpr/ext.h"
#include "col/hll.h"
#include "core/int_key.h"
#include "core/progress.h"
#include "host_pg/ffi_pg.h"

#define FIRST_NULL_HASH 0x2545F491
#define SHORT_TEXT_MAX 126

typedef struct SiftAggLeafArgs {
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} SiftAggLeafArgs;
typedef struct FirstPgState {
	TupleDesc	desc;
	FmgrInfo	hashfn[SIFT_AGG_FIRST_MAX_COLS];
	FmgrInfo	eqfn[SIFT_AGG_FIRST_MAX_COLS];
	SortSupportData ss[SIFT_AGG_FIRST_MAX_COLS];
	TupleTableSlot *held, *spilled;
	TupleDesc	sdesc;
	TupleTableSlot *sput, *sget;
	MemoryContext row_cx;
} FirstPgState;
typedef struct R3RowCand {
	const SiftAggRows *r;
	SiftVec    *const *keyvec;
	uint16		row;
	char		sbuf[SHORT_TEXT_MAX + 1];
} R3RowCand;
typedef struct R3RowsPrefix {
	const SiftAggSpec *spec;
	SiftAggTopKRun *run;
	SiftBlockSort *sort;
	TupleTableSlot *in, *out;
	MemoryContext tmp;
	Datum		values[SIFT_AGG_MAX_KEYS + 1];
	bool		isnull[SIFT_AGG_MAX_KEYS + 1];
	Oid			base_typid[SIFT_AGG_MAX_KEYS];
	char		sbuf[SIFT_AGG_MAX_KEYS][SHORT_TEXT_MAX + 1];
	SiftF2Bound bound;
	SiftAtomicBound *shared_bound;
	bool		bounded, by_code, simd_key0;
	uint32		text_items;
} R3RowsPrefix;
typedef struct R3HashRow {
	MinimalTuple tuple;
	uint64		hash;
	bool		matched;
	int64		next;
	Datum	   *key;
	bool	   *isnull;
} R3HashRow;
typedef struct R3TwoHashPg {
	ExprState **cell_key, **spine_key;
	FmgrInfo   *eq, *spine_eq, *cell_hash, *spine_hash;
	ExprState  *match;
	ExprContext *econtext;
} R3TwoHashPg;
typedef struct R3TwoHash {
	int			nkeys;
	R3TwoHashPg *pg_keys;
	Oid		   *coll;
	bool	   *null_safe;
	int16	   *key_len;
	bool	   *key_byval;
	Oid		   *spine_typid;
	int16	   *cell_len;
	bool	   *cell_byval;
	bool		left, allow_spill, unique_keys, has_match;
	TupleTableSlot *slot;
	R3HashRow  *row;
	int64		nrows;
	Size		bytes;
	uint64		budget;
	MemoryContext cx, rows_cx, eval_cx, probe_cx;
	SiftSpillSet *spill, *cell_spill;
	uint32		nparts;
	uint8	   *buf;
	uint32		buf_cap;
	uint8	   *cell_buf;
	uint32		cell_cap;
	uint8	   *record;
	Size		record_cap;
	Datum	   *keys;
	bool	   *key_nulls;
	int64	   *bucket;
	uint64		mask;
	Datum	   *probe;
	bool	   *probe_null;
	uint64		probe_hash;
	int64		at;
} R3TwoHash;
struct SiftSpillSet {
	MemoryContext cx;
	SiftRsOwned *own;
	void	   *rs;
};
typedef struct SpillWhere {
	uint32		part, nparts;
} SpillWhere;
typedef struct PipeRunCtx {
	SiftAggPipe *p;
	SiftVec    *const *fact;
	SiftBatchSel *bs;
} PipeRunCtx;

StaticAssertDecl(offsetof(SiftAggGroup, budget) == 208, "G_BUDGET");
StaticAssertDecl(offsetof(SiftAggGroup, dist_budget) == 160, "G_DIST_BUDGET");
StaticAssertDecl(offsetof(SiftAggGroup, spilled) == 480, "G_SPILLED");
StaticAssertDecl(offsetof(SiftAggGroup, wb) == 520, "G_WB");
StaticAssertDecl(offsetof(SiftWideBatch, cap) == 8, "WB_CAP");
StaticAssertDecl(offsetof(SiftTextArena, cap) == 16, "TARENA_CAP");
StaticAssertDecl(offsetof(SiftHugeBytes, buf) == 8, "HB_BUF");
StaticAssertDecl(offsetof(SiftHugeBytes, len) == 16, "HB_LEN");

extern SiftStatus sift_rs_group_own_flush(const void *sh, const void *ht, void *put_fn, void *arg, SiftErrBuf *err),
	sift_rs_group_own_merge(const void *sh, void *m, const uint8 *rec, SiftErrBuf *err),
	sift_rs_group_own_begin(const void *sh, SiftErrBuf *err),
	sift_rs_ps_next(void *ps, SiftAggBatch *out, bool *got_out, SiftErrBuf *err),
	sift_rs_topk_cand_lazy_cb(void *ctx, int item, bool *isnull, uint64 *val_out, SiftErrBuf *err),
	sift_rs_two_hash_join_spilled(TwoHash *h, TupleTableSlot *cell_slot, TupleTableSlot *none_slot, SiftTwoPairFn emit, void *arg, SiftErrBuf *err),
	sift_rs_spill_put(void *p, uint32 part, uint64 tag, const uint8 *bytes, uint32 len, bool *check_int, SiftErrBuf *err),
	sift_rs_spill_get(void *p, uint32 part, uint64 *tag_out, uint8 **buf_io, uint32 *cap_io, uint32 *len_out, bool *found_out, bool *check_int, SiftErrBuf *err),
	sift_agg_leaf_op(uint32 op, SiftAggLeafArgs *a, SiftErrBuf *err);
extern uint64 sift_rs_group_own_held(const void *sh), sift_agg_leaf_query(uint32 op, const void *p0, const void *p1, int64 i0);
extern void sift_rs_wide_acc_decimal(const AggAcc *acc, int scale, char *out_buf), sift_rs_ps_close(void *ps),
	sift_rs_rows_text_at(const SiftVec *v, uint16 row, const uint8 **ptr_out, uint32 *len_out),
	sift_rs_agg_par_dsm_layout(const SiftAggParShape *sh, SiftAggParDsmHdr *h),
	sift_r3_mcxt_reset(void *cx), sift_r3_mcxt_delete(void *cx),
	sift_r3_ps_vtable(bool (**n) (SiftAggSource *, SiftAggBatch *), bool (**f) (SiftAggSource *, uint64, const AttrNumber *, int, Datum *, bool *), void (**c) (SiftAggSource *));
extern uint32 sift_rs_spill_nparts_of(const void *p);
extern SiftTopKValue sift_r3_topk_cand_lazy_fn(void);
extern SiftTopKCompare sift_r3_rows_cand_compare_fn(void);

/* ---- 1. Spill ErrorContext, Carry Open, Pipe Gate, Vet, Pct, Rows-Plan ---- */
static void spill_err_ctx(void *arg) {
	const SpillWhere *w = arg;
	const int	ec = geterrcode();
	if (ec == ERRCODE_CONFIGURATION_LIMIT_EXCEEDED || ec == ERRCODE_IO_ERROR || ec == ERRCODE_DISK_FULL)
		errcontext("partition %u of %u of the spill files of an aggregate scan; more work_mem spills less", w->part, w->nparts);
}
void sift_spill_put(SiftSpillSet *s, uint32 part, uint64 tag, const void *bytes, uint32 len) {
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	bool		ci = false;
	SpillWhere	w = {part, sift_rs_spill_nparts_of(s->rs)};
	ErrorContextCallback cb = {.callback = spill_err_ctx, .arg = &w, .previous = error_context_stack};
	error_context_stack = &cb;
	SIFT_RS_CALL(NULL, sift_rs_spill_put(s->rs, part, tag, bytes, len, &ci, &_sift_eb));
	error_context_stack = cb.previous, MemoryContextSwitchTo(old);
	if (ci)
		CHECK_FOR_INTERRUPTS();
}
bool sift_spill_get(SiftSpillSet *s, uint32 part, uint64 *tag, uint8 **buf, uint32 *cap, uint32 *len) {
	bool		found = false, ci = false;
	SpillWhere	w = {part, sift_rs_spill_nparts_of(s->rs)};
	ErrorContextCallback cb = {.callback = spill_err_ctx, .arg = &w, .previous = error_context_stack};
	error_context_stack = &cb;
	SIFT_RS_CALL(NULL, sift_rs_spill_get(s->rs, part, tag, buf, cap, len, &found, &ci, &_sift_eb));
	error_context_stack = cb.previous;
	if (ci)
		CHECK_FOR_INTERRUPTS();
	return found;
}
void sift_agg_pipe_gated(SiftAggPipe *p, const SiftAggPipeGate *g, void (*run) (void *), void *arg) {
	const SiftAggPipeGate *volatile outer = p->gate;
	p->gate = g;
	PG_TRY(); {
		run(arg);
	} PG_FINALLY(); {
		p->gate = outer;
	} PG_END_TRY();
}
static void pipe_run_cb(void *arg) { sift_agg_pipe_run(((const PipeRunCtx *) arg)->p, ((const PipeRunCtx *) arg)->fact, ((const PipeRunCtx *) arg)->bs); }
void sift_agg_pipe_run_gated(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, const SiftAggPipeGate *g) {
	PipeRunCtx	r = {p, fact, bs};
	sift_agg_pipe_gated(p, g, pipe_run_cb, &r);
}
void sift_agg_vet_begin(SiftAggVet *v, Relation heap, Snapshot snap, SiftAggScanStats *stats) { *v = (SiftAggVet) {.heap = heap, .snap = snap, .stats = stats, .vm_blk = InvalidBlockNumber, .fetch = sift_table_index_fetch_begin(heap), .slot = table_slot_create(heap, NULL)}; }
void sift_agg_vet_end(SiftAggVet *v) { (BufferIsValid(v->vmbuf) ? ReleaseBuffer(v->vmbuf) : (void) 0), ExecDropSingleTupleTableSlot(v->slot), table_index_fetch_end(v->fetch); }
bool sift_agg_vet_fetch_tid(IndexFetchTableData *fetch, Snapshot snap, TupleTableSlot *slot, uint64 addr) {
	ItemPointerData tid;
	bool		again = false, dead = false;
	return sift_f2_tid_set(&tid, addr), table_index_fetch_tuple(fetch, &tid, snap, slot, &again, &dead);
}
bool sift_agg_vet_fetch(SiftAggVet *v, uint64 addr) { return sift_agg_vet_fetch_tid(v->fetch, v->snap, v->slot, addr); }
int64 sift_agg_offset_value(ExprState *offset, ExprContext *ec) {
	bool		isn = true;
	int64		n = offset ? DatumGetInt64(ExecEvalExprSwitchContext(offset, ec, &isn)) : 0;
	if (!isn && n < 0)
		ereport(ERROR, (errcode(ERRCODE_INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE), errmsg("OFFSET must not be negative")));
	return isn ? 0 : n;
}
static void dsm_init_shared_words(SiftAggParDsmHdr *h) {
	BarrierInit(&h->phase_barrier, 0), pg_atomic_init_u32(&h->next_pid, 0), pg_atomic_init_u32(&h->keeper, 0), pg_atomic_init_u32(&h->final_emitter, 0), pg_atomic_init_u32(&h->escalated, 0), pg_atomic_init_u32(&h->overflow_risk, 0), pg_atomic_init_u32(&h->overflow_next_part, 0), pg_atomic_init_u32(&h->aborted, 0), pg_atomic_init_u64(&h->ring.total_recs, 0), pg_atomic_init_u64(&h->ring.total_bytes, 0);
	for (uint32 i = 0; h->strategy == SAGG_P_RADIX_UNGROUPED_DIST && i < h->n_dist; i++)
		pg_atomic_init_u64(sift_agg_par_dist_total(h, i), 0);
}
#ifdef SIFT_TESTING
static void dsm_admission_detach(dsm_segment *seg, Datum gate) {
	elog(LOG, "ADMIT %d %d detach seg=%u", DatumGetInt32(gate), MyProcPid, dsm_segment_handle(seg));
}
#endif
SiftAggParDsmHdr *sift_agg_par_dsm_init(void *raw, dsm_segment *seg, const SiftAggParShape *sh, const uint32 *granules) {
	SiftAggParDsmHdr *h = sift_agg_par_dsm_block(raw);
	const uint32 mc = sh->strategy != SAGG_P_ROWS ? Min(Max(sh->max_chunks, 1U), SIFT_RADIX_DSM_POOL_MAX_CHUNKS) : 0;
	Size		shared, res;
	SiftParMemBudget *b;
	Assert(sh->strategy != SAGG_P_SERIAL && sh->n_dist <= SIFT_PAR_MAX_DIST);
	memset(h, 0, sizeof(*h)), sift_rs_agg_par_dsm_layout(sh, h), memset((char *) h + h->plain_off, 0, h->lookup_off - h->plain_off);
	h->magic = SIFT_AGG_PAR_DSM_MAGIC, h->strategy = (uint16) sh->strategy, h->nworkers_planned = (uint16) sh->nworkers, h->n_parts = sh->n_parts, h->n_staged_dead = sh->n_staged_dead, h->n_children = sh->n_children, h->n_aggs = sh->n_aggs, h->n_dist = sh->n_dist, h->radix_nparts = sh->radix_nparts, h->radix_max_chunks = mc, h->plain_slot_bytes = sh->plain_slot_bytes, h->seg_handle = dsm_segment_handle(seg), h->ring.max_chunks = mc;
	shared = h->total_bytes + SIFT_PAR_SHM_ALIGN + sh->prefix_bytes + sh->shared_bytes, b = &h->mem_budget, res = shared + sh->leader_bytes;
	SIFT_INVARIANT(sift_par_budget_init(b, sh->nworkers == 0 ? Max(sh->mem_budget, res) : sh->mem_budget, res), "the admitted aggregate layout fits its budget");
	b->leader_bytes = sh->leader_bytes, b->slots = sh->nworkers == 0 ? 0 : sh->consumers, b->slot_bytes = sh->nworkers == 0 ? 0 : sh->strategy == SAGG_P_ROWS ? sift_par_budget_worker_limit(b, b->slots, SIFT_PAR_MIN_SHARE_BYTES) : sift_agg_par_worker_budget(h);
	dsm_init_shared_words(h), sift_morsel_init(sift_agg_par_morsels(h), sh->n_parts, granules, (uint32) sh->nworkers + 1);
	if (sh->strategy != SAGG_P_ROWS)
		sift_par_coord_init_custom((char *) h + h->coord_off, seg, sh->radix_nparts, mc, sh->nworkers, SIFT_PAR_LOCAL_GROUPS)->stage_cap = TYPEALIGN_DOWN(8, Max(SIFT_RADIX_STAGE_MIN, Min(SIFT_RADIX_STAGE, b->slot_bytes / 16 / sh->radix_nparts)));
#ifdef SIFT_TESTING
	if (sift_test_phase_gate) {
		on_dsm_detach(seg, dsm_admission_detach, Int32GetDatum(sift_test_phase_gate));
		elog(LOG, "ADMIT %d %d layout seg=%u gen=%u plan=%u strategy=%u bound=" UINT64_FORMAT " shared=%zu align=%zu header=%zu refs=%zu dead=%zu queue=%zu coord=%zu pool=" UINT64_FORMAT " plain=%zu dist=%zu stats=%zu lookup=%zu", sift_test_phase_gate, MyProcPid, h->seg_handle, h->rescan_gen, h->nworkers_planned, h->strategy, h->mem_budget.total_budget, h->total_bytes + SIFT_PAR_SHM_ALIGN, (Size) SIFT_PAR_SHM_ALIGN, h->parts_off, h->staged_dead_off - h->parts_off, h->morsel_off - h->staged_dead_off, h->coord_off - h->morsel_off, h->plain_off - h->coord_off, (uint64) mc * SIFT_RADIX_CHUNK_SIZE, h->dist_off - h->plain_off, h->stats_off - h->dist_off, h->lookup_off - h->stats_off, h->total_bytes - h->lookup_off);
	}
#endif
	return h;
}
void sift_agg_par_dsm_reinit(SiftAggParDsmHdr *h, const uint32 *granules) {
	SiftParMemBudget *b = &h->mem_budget;
	SIFT_INVARIANT(sift_par_budget_reset(b), "the previous scan released its grants");
	b->slots = h->nworkers_planned + parallel_leader_participation, h->rescan_gen = b->generation;
	memset((char *) h + h->plain_off, 0, h->lookup_off - h->plain_off), dsm_init_shared_words(h), sift_morsel_init(sift_agg_par_morsels(h), h->n_parts, granules, (uint32) h->nworkers_planned + 1);
	if (h->strategy != SAGG_P_ROWS)
		sift_par_coord_reset(sift_agg_par_coord(h));
}

/* ---- 3. Leaf Callbacks, Helpers & Non-Throwing Query Dispatcher ---- */
void sift_r3_mcxt_reset(void *cx) { MemoryContextReset((MemoryContext) cx); }
void sift_r3_mcxt_delete(void *cx) { MemoryContextDelete((MemoryContext) cx); }
static void r3_own_flush(const SiftRadixShape *sh, const SiftSaltedHT *ht, SiftRecBuf *b pg_attribute_unused(), SiftRecPut p, void *a) { SIFT_RS_CALL(NULL, sift_rs_group_own_flush(sh, ht, (void *) p, a, &_sift_eb)); }
static void r3_own_merge(const SiftRadixShape *sh, SiftRecMerge *m, const uint8 *rec) { SIFT_RS_CALL(NULL, sift_rs_group_own_merge(sh, m, rec, &_sift_eb)); }
static void r3_own_begin(const SiftRadixShape *sh) { SIFT_RS_CALL(NULL, sift_rs_group_own_begin(sh, &_sift_eb)); }
static uint64 r3_own_held(const SiftRadixShape *sh) { return sift_rs_group_own_held(sh); }
static bool r3_ps_next_cb(SiftAggSource *s, SiftAggBatch *out) {
	bool		got = false;
	SIFT_RS_CALL(NULL, sift_rs_ps_next((void *) s, out, &got, &_sift_eb));
	return got;
}
static bool r3_ps_fetch_cb(SiftAggSource *s, uint64 tag, const AttrNumber *a, int n, Datum *v, bool *nl) { return (*((SiftAggSource **) ((char *) s + sizeof(SiftAggSource))))->fetch(*((SiftAggSource **) ((char *) s + sizeof(SiftAggSource))), tag, a, n, v, nl); }
static void r3_ps_close_cb(SiftAggSource *s) { sift_rs_ps_close((void *) s); }
void sift_r3_ps_vtable(bool (**n) (SiftAggSource *, SiftAggBatch *), bool (**f) (SiftAggSource *, uint64, const AttrNumber *, int, Datum *, bool *), void (**c) (SiftAggSource *)) { *n = r3_ps_next_cb, *f = r3_ps_fetch_cb, *c = r3_ps_close_cb; }
static Datum r3_cand_lazy_tramp(void *ctx, int item, bool *isnull) {
	uint64		v = 0;
	SIFT_RS_CALL(NULL, sift_rs_topk_cand_lazy_cb(ctx, item, isnull, &v, &_sift_eb));
	return (Datum) v;
}
SiftTopKValue sift_r3_topk_cand_lazy_fn(void) { return r3_cand_lazy_tramp; }
static Datum r3_text_datum_raw(const uint8 *p, uint32 len, char *sbuf) { return len > SHORT_TEXT_MAX ? PointerGetDatum(cstring_to_text_with_len((const char *) p, (int) len)) : (SET_VARSIZE_SHORT(sbuf, len + VARHDRSZ_SHORT), memcpy(sbuf + VARHDRSZ_SHORT, p, len), PointerGetDatum(sbuf)); }
static Datum r3_key_datum_raw(const SiftAggSpec *spec, Oid base_typid, int k, const SiftVec *v, uint16 row, bool *isnull, char *sbuf) {
	const SiftAggCol *c = &spec->key[k];
	if (v->type == SVEC_DICT32 || ((c->typid == TEXTOID || c->typid == VARCHAROID) && v->type == SVEC_STRVIEW)) {
		uint32		len = 0;
		const uint8 *p = NULL;
		if ((*isnull = !is_valid(v, row)))
			return (Datum) 0;
		return sift_rs_rows_text_at(v, row, &p, &len), r3_text_datum_raw(p, len, sbuf);
	}
	return sift_agg_vec_datum(v, row, base_typid, c->scale, isnull);
}
static int r3_rows_cand_compare(void *ctx, int item, Datum worst, bool worst_null, SortSupport order) {
	R3RowCand  *c = ctx;
	const R3RowsPrefix *r = (const R3RowsPrefix *) c->r;
	const int	pos = r->spec->topk_item[item].pos;
	const SiftVec *v = c->keyvec[pos];
	bool		isnull;
	if (((r->text_items >> item) & 1) && (v->type == SVEC_STRVIEW || v->type == SVEC_DICT32)) {
		uint32		len = 0;
		const uint8 *bytes = NULL;
		const text *other;
		int			res;
		if ((isnull = !is_valid(v, c->row)) || worst_null)
			return ApplySortComparator(0, isnull, worst, worst_null, order);
		sift_rs_rows_text_at(v, c->row, &bytes, &len), other = DatumGetTextPP(worst);
		res = varstr_cmp((const char *) bytes, len, VARDATA_ANY(other), VARSIZE_ANY_EXHDR(other), order->ssup_collation);
		return order->ssup_reverse ? INVERT_COMPARE_RESULT(res) : res;
	}
	Datum		a = r3_key_datum_raw(r->spec, r->base_typid[pos], pos, v, c->row, &isnull, c->sbuf);
	return ApplySortComparator(a, isnull, worst, worst_null, order);
}
SiftTopKCompare sift_r3_rows_cand_compare_fn(void) {
	return r3_rows_cand_compare;
}
static bool first_same_group(FirstPgState *ps, const SiftAggFirstKeys *k, TupleTableSlot *a, TupleTableSlot *b) {
	for (int i = 0; i < k->nkey; i++) {
		bool		an, bn;
		Datum		x = slot_getattr(a, k->key_att[i], &an), y = slot_getattr(b, k->key_att[i], &bn);
		if (an != bn || (!an && !DatumGetBool(FunctionCall2Coll(&ps->eqfn[i], k->key_coll[i], x, y))))
			return false;
	}
	return true;
}
static bool r3_simd_key0_op(Oid base, Oid op, bool *desc) {
	static const struct {
		Oid			t, lt, gt;
	}			ops[] = {{INT2OID, F_INT2LT, F_INT2GT}, {INT4OID, F_INT4LT, F_INT4GT}, {DATEOID, F_DATE_LT, F_DATE_GT}, {INT8OID, F_INT8LT, F_INT8GT}, {TIMESTAMPOID, F_TIMESTAMP_LT, F_TIMESTAMP_GT}, {TIMESTAMPTZOID, F_TIMESTAMP_LT, F_TIMESTAMP_GT}, {TIMEOID, F_TIME_LT, F_TIME_GT}, {FLOAT4OID, F_FLOAT4LT, F_FLOAT4GT}, {FLOAT8OID, F_FLOAT8LT, F_FLOAT8GT}};
	for (int i = 0; i < (int) lengthof(ops); i++)
		if (ops[i].t == base)
			return (op == ops[i].lt || op == ops[i].gt) ? ((*desc = (op == ops[i].gt)), true) : false;
	return false;
}
static uint64 th_keys_hash(const R3TwoHash *h, ExprState **keys, FmgrInfo *fns, Datum *out, bool *isnull) {
	uint64		hash = 0;
	for (int k = 0; k < h->nkeys; k++)
		out[k] = ExecEvalExpr(keys[k], h->pg_keys->econtext, &isnull[k]), hash = sift_fold64(hash, (uint64) (isnull[k] ? 0u : DatumGetUInt32(FunctionCall1Coll(&fns[k], h->coll[k], out[k]))));
	return sift_fmix64(hash);
}
static bool th_can_match(const R3TwoHash *h, const bool *isnull) {
	for (int k = 0; k < h->nkeys; k++)
		if (isnull[k] && !h->null_safe[k])
			return false;
	return true;
}
static bool th_spine_eq_raw(const R3TwoHash *h, const R3HashRow *r0, const R3HashRow *r1) {
	if (r0->hash != r1->hash)
		return false;
	for (int k = 0; k < h->nkeys; k++)
		if (r0->isnull[k] || r1->isnull[k]) {
			if (!(h->null_safe[k] && r0->isnull[k] && r1->isnull[k]))
				return false;
		} else if (OidIsValid(h->pg_keys->spine_eq[k].fn_oid) && !DatumGetBool(FunctionCall2Coll(&h->pg_keys->spine_eq[k], h->coll[k], r0->key[k], r1->key[k])))
			return false;
	return true;
}
static Datum out_wide_num(const AggAcc *acc, int scale) {
	char		out[96];
	if (acc_wide_fits_i128(acc))
		return sift_agg_scaled_numeric(acc_i128(acc), scale);
	return sift_rs_wide_acc_decimal(acc, scale, out), DirectFunctionCall3(numeric_in, CStringGetDatum(out), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}
static Datum leaf_agg_datum_rest(const SiftAggGroup *g, const SiftAggCall *a, const AggAcc *acc, bool *isnull) {
	*isnull = false;
	if (group_is_gen(a))
		return agg_gen_datum(g->gen, (int) (a - g->spec->agg), (AggAcc *) acc, isnull);
	if (a->kind == SAGG_SUM || a->kind == SAGG_AVG || a->kind == SAGG_SUM_DISTINCT || a->kind == SAGG_AVG_DISTINCT) {
		if (sift_agg_class(a->arg.typid) == SAGG_C_F64) {
			const int64 n = sift_agg_exact_float ? acc->n : fsum_count(acc), fm = sift_limit(float_sum_rows, SIFT_AGG_FSUM_MAX_ROWS);
			const double sum = sift_agg_exact_float ? acc_f64(acc) : fsum_value(acc);
			if ((*isnull = (n == 0)))
				return (Datum) 0;
			if ((uint64) n >= (uint64) fm && !sift_agg_exact_float)
				ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("float8 sum over more than %lld rows", (long long) fm)));
			return (sift_agg_kind_base(a->kind) == SAGG_SUM && a->arg.typid == FLOAT4OID) ? DirectFunctionCall1(dtof, Float8GetDatum(sum)) : Float8GetDatum(sift_agg_kind_base(a->kind) == SAGG_SUM ? sum : (sum + 0.0) / (double) n);
		}
		if (group_sum_wide(a))
			return acc_wide_is_nan(acc) ? sift_agg_numeric_nan() : (*isnull = (acc->n == 0)) ? (Datum) 0 : sift_agg_kind_base(a->kind) == SAGG_AVG ? DirectFunctionCall2(numeric_div, out_wide_num(acc, a->arg.scale), NumericGetDatum(int64_to_numeric(acc->n))) : out_wide_num(acc, a->arg.scale);
		if (acc_is_nan(a, acc))
			return sift_agg_numeric_nan();
		if ((*isnull = (acc->n == 0)))
			return (Datum) 0;
		if (sift_agg_kind_base(a->kind) == SAGG_AVG)
			return DirectFunctionCall2(numeric_div, sift_agg_scaled_numeric(acc_i128(acc), a->arg.scale), NumericGetDatum(int64_to_numeric(acc->n)));
		if (a->restype == INT8OID) {
			const SiftI128 s = acc_i128(acc);
			if ((s.hi == 0 && (int64) s.lo >= 0) || (s.hi == -1 && (int64) s.lo < 0))
				return Int64GetDatum((int64) s.lo);
			ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
		}
		return sift_agg_scaled_numeric(acc_i128(acc), a->arg.scale);
	}
	return acc_is_nan(a, acc) ? sift_agg_numeric_nan() : (*isnull = (acc->n == 0)) ? (Datum) 0 : a->arg.typid == FLOAT4OID ? sift_f4_datum(acc_f64(acc)) : a->arg.typid == FLOAT8OID ? Float8GetDatum(acc_f64(acc)) : a->arg.typid == NUMERICOID ? sift_agg_scaled_numeric((SiftI128) {.lo = acc->v0, .hi = (int64) acc->v0 < 0 ? -1 : 0}, a->arg.scale) : group_int_datum(a->arg.typid, (int64) acc->v0);
}
uint64 sift_agg_leaf_query(uint32 op, const void *p0, const void *p1, int64 i0) {
	if (op == 17) {
		double		r = (p0 && ((const PlanState *) p0)->plan) ? ((const PlanState *) p0)->plan->plan_rows : 0.0;
		uint64		b;
		return memcpy(&b, &r, sizeof(b)), b;
	}
	if (op == 28) {
		FirstPgState *ps = (FirstPgState *) p0;
		return ExecDropSingleTupleTableSlot(ps->held), ExecDropSingleTupleTableSlot(ps->spilled), ExecDropSingleTupleTableSlot(ps->sput), ExecDropSingleTupleTableSlot(ps->sget), FreeTupleDesc(ps->sdesc), MemoryContextDelete(ps->row_cx), pfree(ps), 0;
	}
	if (op == 33) {
		R3TwoHash  *h = (R3TwoHash *) p0;
		return ExecDropSingleTupleTableSlot(h->slot), ResetExprContext(h->pg_keys->econtext), MemoryContextDelete(h->rows_cx), MemoryContextDelete(h->eval_cx), MemoryContextDelete(h->probe_cx), 0;
	}
	if (op == 42) {
		AggSet	   *s = (AggSet *) p0;
		return s->shape.flush = r3_own_flush, s->shape.merge_rec = r3_own_merge, s->shape.part_begin = r3_own_begin, s->shape.held = r3_own_held, 0;
	}
	if (op == 43) {
		const text *t = DatumGetTextPP((Datum) (uintptr_t) p0);
		return (*(const uint8 **) p1 = (const uint8 *) VARDATA_ANY(t)), (uint64) VARSIZE_ANY_EXHDR(t);
	}
	if (op == 52) {
		CHECK_FOR_INTERRUPTS();
		return 0;
	}
	return op == 3 ? sift_spill_arena_limit() : op == 6 ? (uint64) IsMVCCSnapshot((Snapshot) p0) : op == 7 ? (uint64) (((Relation) p0)->rd_rel->relam != HEAP_TABLE_AM_OID ? 0 : Min((int) i0, effective_io_concurrency)) : op == 13 ? (SetLatch(&GetPGProcByNumber((ProcNumber) i0)->procLatch), 0) : op == 20 ? (uint64) (uintptr_t) ExecStoreMinimalTuple((MinimalTuple) p0, (TupleTableSlot *) p1, false) : op == 21 ? ((((ExprContext *) p0)->ecxt_outertuple = (TupleTableSlot *) p1), 0) : op == 23 ? (uint64) sift_int_key_datum((Oid) (uintptr_t) p0, i0) : op == 24 ? (uint64) (uintptr_t) &((SortSupportData *) p0)[i0] : op == 25 ? (uint64) MemoryContextMemAllocated((MemoryContext) p0, false) + (uint64) ((TupleTableSlot *) p1)->tts_tupleDescriptor->natts * sizeof(Datum) + sizeof(MinimalTupleData) : op == 26 ? (MemoryContextReset(((FirstPgState *) p0)->row_cx), 0) : op == 30 ? (((SiftAggSource *) p0)->close((SiftAggSource *) p0), 0) : op == 32 ? (MemoryContextReset(((R3TwoHash *) p0)->eval_cx), ResetExprContext(((R3TwoHash *) p0)->pg_keys->econtext), 0) : op == 34 ? (uint64) (uintptr_t) ExecStoreMinimalTuple((MinimalTuple) p1, ((R3TwoHash *) p0)->slot, false) : op == 38 ? (uint64) (uintptr_t) sift_rs_own((MemoryContext) p0, (void *) p1, (void (*) (void *)) (uintptr_t) i0) : op == 47 ? (uint64) sift_agg_spec_nvec((const SiftAggSpec *) p0) : op == 48 ? (uint64) group_row_takes((const SiftAggGroup *) p0, (const SiftAggCall *) p1, (uint16) i0) : op == 50 ? (uint64) group_set_needs_check((const SiftAggGroup *) ((const SiftAggLeafArgs *) p0)->p[0], (const AggSet *) ((const SiftAggLeafArgs *) p0)->p[1], ((const SiftAggLeafArgs *) p0)->u[0], ((const SiftAggLeafArgs *) p0)->u[1] != 0, (uint16) ((const SiftAggLeafArgs *) p0)->u[2]) : op == 51 ? agg_set_bytes((const AggSet *) p0) : 0;
}

/* ---- 4. Unified Throwing Leaf-Op Dispatcher ---- */
static void leaf_op_first_rows(uint32 op, SiftAggLeafArgs *a, MemoryContext saved_cx) {
	if (op == 41) {
		const SiftAggFirstKeys *k = a->p[2];
		TupleDesc	td = a->p[1];
		FirstPgState *ps;
		MemoryContextSwitchTo(a->p[0]), ps = palloc0(sizeof(FirstPgState)), ps->desc = td;
		for (int i = 0; i < k->nkey; i++) {
			Oid			l, r;
			SIFT_INVARIANT(get_op_hash_functions(k->key_eqop[i], &l, &r), "the planner offers a DISTINCT ON of columns whose equality has a hash function");
			fmgr_info(l, &ps->hashfn[i]), fmgr_info(get_opcode(k->key_eqop[i]), &ps->eqfn[i]);
		}
		for (int i = 0; i < k->nord; i++)
			ps->ss[i] = (SortSupportData) {.ssup_cxt = a->p[0], .ssup_collation = k->ord_coll[i], .ssup_nulls_first = k->ord_nulls_first[i], .ssup_attno = k->ord_att[i]}, PrepareSortSupportFromOrderingOp(k->ord_sortop[i], &ps->ss[i]);
		ps->held = MakeSingleTupleTableSlot(td, &TTSOpsMinimalTuple), ps->spilled = MakeSingleTupleTableSlot(td, &TTSOpsMinimalTuple), ps->sdesc = CreateTemplateTupleDesc(td->natts + 1);
		for (int i = 1; i <= td->natts; i++)
			TupleDescCopyEntry(ps->sdesc, i, td, i);
		TupleDescInitEntry(ps->sdesc, td->natts + 1, "seq", INT8OID, -1, 0), sift_tupdesc_finalize(ps->sdesc);
		ps->sput = MakeSingleTupleTableSlot(ps->sdesc, &TTSOpsVirtual), ps->sget = MakeSingleTupleTableSlot(ps->sdesc, &TTSOpsMinimalTuple), ps->row_cx = sift_mem_allocset_create(a->p[0], "sift agg first row"), a->p[3] = ps;
	} else if (op == 42) {
		FirstPgState *ps = a->p[1];
		const SiftAggFirstKeys *k = a->p[2];
		MemoryContext cx = sift_mem_allocset_create(a->p[0], "sift agg first pass");
		SiftBlockSort *sort = NULL;
		if (a->u[1] != 0) {
			const int	n = k->nkey + k->nord + 1;
			AttrNumber	att[SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
			Oid			sop[SIFT_AGG_FIRST_MAX_COLS * 2 + 1], coll[SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
			bool		nf[SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
			MemoryContextSwitchTo(cx);
			for (int i = 0; i < k->nkey; i++)
				att[i] = k->key_att[i], sop[i] = k->key_sortop[i], coll[i] = k->key_coll[i], nf[i] = k->key_nulls_first[i];
			for (int i = 0; i < k->nord; i++)
				att[k->nkey + i] = k->ord_att[i], sop[k->nkey + i] = k->ord_sortop[i], coll[k->nkey + i] = k->ord_coll[i], nf[k->nkey + i] = k->ord_nulls_first[i];
			att[n - 1] = (AttrNumber) ps->sdesc->natts, sop[n - 1] = Int8LessOperator, coll[n - 1] = InvalidOid, nf[n - 1] = false;
			sort = sift_bsort_begin_tuple(cx, ps->sdesc, n, att, sop, coll, nf, a->u[0], -1, false);
		}
		a->p[3] = cx, a->p[4] = sort;
	} else if (op == 43) {
		FirstPgState *ps = a->p[0];
		const SiftAggFirstKeys *k = a->p[1];
		uint32		h = murmurhash32((uint32) a->i[0] + 1);
		MemoryContextSwitchTo(ps->row_cx);
		for (int i = 0; i < k->nkey; i++) {
			bool		isn;
			Datum		d = slot_getattr(a->p[2], k->key_att[i], &isn);
			h = hash_combine(h, isn ? FIRST_NULL_HASH : DatumGetUInt32(FunctionCall1Coll(&ps->hashfn[i], k->key_coll[i], d)));
		}
		a->u[0] = murmurhash32(h);
	} else if (op == 45) {
		FirstPgState *ps = a->p[0];
		const SiftAggFirstKeys *k = a->p[1];
		bool		bef = false;
		MemoryContextSwitchTo(ps->row_cx);
		for (int i = 0; i < k->nord; i++) {
			bool		an, bn;
			Datum		x = slot_getattr(a->p[2], k->ord_att[i], &an), y = slot_getattr(ps->held, k->ord_att[i], &bn);
			int			c = ApplySortComparator(x, an, y, bn, &ps->ss[i]);
			if (c != 0) {
				bef = c < 0;
				break;
			}
		}
		a->u[0] = bef;
	} else if (op == 48) {
		FirstPgState *ps = a->p[0];
		TupleTableSlot *sl = a->p[2];
		const int	na = sl->tts_tupleDescriptor->natts;
		MemoryContextSwitchTo(ps->row_cx), slot_getallattrs(sl), ExecClearTuple(ps->sput);
		memcpy(ps->sput->tts_values, sl->tts_values, na * sizeof(Datum)), memcpy(ps->sput->tts_isnull, sl->tts_isnull, na * sizeof(bool));
		ps->sput->tts_values[na] = Int64GetDatum(a->i[0]), ps->sput->tts_isnull[na] = false, ExecStoreVirtualTuple(ps->sput), sift_bsort_put_slot(a->p[1], ps->sput);
	} else if (op == 49) {
		FirstPgState *ps = a->p[0];
		void	  **last = a->p[4];
		TupleTableSlot *sl = a->p[5];
		bool		got = false;
		if (a->u[0] != 0)
			sift_bsort_finish(a->p[3]);
		while (sift_bsort_get_slot(a->p[3], true, ps->sget)) {
			bool		diff;
			CHECK_FOR_INTERRUPTS();
			MemoryContextSwitchTo(ps->row_cx);
			diff = *last == NULL || (ExecStoreMinimalTuple(*last, ps->held, false), !first_same_group(ps, a->p[1], ps->sget, ps->held));
			MemoryContextSwitchTo(saved_cx), MemoryContextReset(ps->row_cx);
			if (diff) {
				ExecClearTuple(ps->held), ExecClearTuple(sl), MemoryContextSwitchTo(a->p[2]);
				if (*last)
					pfree(*last);
				slot_getallattrs(ps->sget), *last = sift_form_minimal_tuple(ps->desc, ps->sget->tts_values, ps->sget->tts_isnull);
				MemoryContextSwitchTo(saved_cx), ExecStoreMinimalTuple(*last, sl, false), got = true;
				break;
			}
		}
		a->u[1] = got;
	} else if (op == 58) {
		const SiftAggTopKItem *it = a->p[2];
		SortSupportData *ss = MemoryContextAllocZero(a->p[0], Max((int) a->i[0], 1) * sizeof(SortSupportData));
		for (int i = 0; i < (int) a->i[0]; i++)
			ss[i] = (SortSupportData) {.ssup_cxt = a->p[0], .ssup_collation = it[i].collid, .ssup_nulls_first = it[i].nulls_first, .ssup_attno = it[i].pos + 1}, PrepareSortSupportFromOrderingOp(it[i].sortop, &ss[i]);
		a->i[1] = ((TupleDesc) a->p[1])->natts, a->p[3] = ss;
	} else if (op == 60) {
		TupleDesc	d = a->p[0];
		const uint64 *v = a->p[1];
		const bool *nl = a->p[2];
		if (a->u[0] == 0) {
			uint64		tot = 0;
			for (int c = 0; c < d->natts; c++)
				if (!nl[c] && !TupleDescAttr(d, c)->attbyval)
					tot += MAXALIGN(datumGetSize((Datum) v[c], false, TupleDescAttr(d, c)->attlen));
			if (tot > MaxAllocSize)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a row of an ORDER BY .. LIMIT of the groups is over 1 GB"),
						 errhint("Select fewer or narrower columns.")));
			a->u[1] = tot;
		} else {
			uint64	   *dv = a->p[3];
			bool	   *dn = a->p[4];
			uint8	   *vb = a->p[5];
			uint32		at = 0;
			for (int c = 0; c < d->natts; c++) {
				const Form_pg_attribute att = TupleDescAttr(d, c);
				dn[c] = nl[c];
				if (nl[c] || att->attbyval)
					dv[c] = nl[c] ? 0 : v[c];
				else {
					const Size	sz = datumGetSize((Datum) v[c], false, att->attlen);
					memcpy(vb + at, DatumGetPointer((Datum) v[c]), sz), dv[c] = (uint64) PointerGetDatum(vb + at), at += MAXALIGN(sz);
				}
			}
		}
	} else if (op == 61 && a->u[0] == 0) {
		const SiftAggTopKItem *it = a->p[2];
		const uint32 k = (uint32) a->u[1];
		const bool	ties = a->u[2] != 0;
		AttrNumber	att[SIFT_AGG_MAX_TOPK_ITEMS];
		Oid			sop[SIFT_AGG_MAX_TOPK_ITEMS], coll[SIFT_AGG_MAX_TOPK_ITEMS];
		bool		nf[SIFT_AGG_MAX_TOPK_ITEMS];
		Tuplesortstate *s;
		MemoryContextSwitchTo(a->p[0]);
		for (int i = 0; i < (int) a->i[0]; i++)
			att[i] = (AttrNumber) (it[i].pos + 1), sop[i] = it[i].sortop, coll[i] = it[i].collid, nf[i] = it[i].nulls_first;
		s = tuplesort_begin_heap(a->p[1], (int) a->i[0], att, sop, coll, nf, work_mem, NULL, (ties || k > INT_MAX) ? TUPLESORT_NONE : TUPLESORT_ALLOWBOUNDED);
		if (!ties && k <= INT_MAX)
			tuplesort_set_bound(s, k);
		a->p[3] = s, a->p[4] = MakeSingleTupleTableSlot(a->p[1], &TTSOpsVirtual), a->p[5] = MakeSingleTupleTableSlot(a->p[1], &TTSOpsMinimalTuple);
	} else if (op == 63) {
		const SiftAggSpec *sp = a->p[1];
		Oid		   *bt = a->p[2];
		TupleDesc	d;
		uint32		ti = 0;
		bool		df = false;
		MemoryContextSwitchTo(a->p[0]), d = CreateTemplateTupleDesc(sp->nkeys + 1);
		for (int i = 0; i < sp->nkeys; i++)
			TupleDescInitEntry(d, i + 1, NULL, sp->key[i].typid, -1, 0), bt[i] = getBaseType(sp->key[i].typid);
		TupleDescInitEntry(d, sp->nkeys + 1, NULL, INT8OID, -1, 0), sift_tupdesc_finalize(d);
		for (int i = 0; i < sp->ntopk; i++) {
			const Oid	cmp = get_opcode(sp->topk_item[i].sortop), kt = sp->key[sp->topk_item[i].pos].typid;
			if ((kt == TEXTOID || kt == VARCHAROID) && (cmp == F_TEXT_LT || cmp == F_TEXT_GT))
				ti |= UINT32_C(1) << i;
		}
		a->u[2] = ti, a->u[3] = r3_simd_key0_op(bt[sp->topk_item[0].pos], get_opcode(sp->topk_item[0].sortop), &df);
		if (a->u[0] != 0 || a->u[1] != 0) {
			Oid			of, oc;
			SiftCmpStrategy ct;
			get_ordering_op_properties(sp->topk_item[0].sortop, &of, &oc, &ct), df = (ct == SIFT_CMP_GT);
		}
		a->u[4] = df, a->p[3] = d, a->p[7] = sift_mem_allocset_create(a->p[0], "sift agg rows");
		if (sp->topk == SIFT_AGG_ROWS_ALL) {
			AttrNumber	cols[SIFT_AGG_MAX_TOPK_ITEMS];
			Oid			ops[SIFT_AGG_MAX_TOPK_ITEMS], colls[SIFT_AGG_MAX_TOPK_ITEMS];
			bool		nf[SIFT_AGG_MAX_TOPK_ITEMS];
			for (int i = 0; i < sp->ntopk; i++)
				cols[i] = (AttrNumber) (sp->topk_item[i].pos + 1), ops[i] = sp->topk_item[i].sortop, colls[i] = sp->topk_item[i].collid, nf[i] = sp->topk_item[i].nulls_first;
			a->p[4] = sift_bsort_begin_tuple(a->p[0], d, sp->ntopk, cols, ops, colls, nf, (uint64) work_mem * 1024, -1, false), a->p[5] = MakeSingleTupleTableSlot(d, &TTSOpsVirtual), a->p[6] = MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple);
		}
	} else if (op == 55) {
		TypeCacheEntry *te = lookup_type_cache(getBaseType((Oid) a->u[0]), TYPECACHE_CMP_PROC_FINFO);
		FmgrInfo   *fn = OidIsValid(te->cmp_proc) ? MemoryContextAllocZero(a->p[0], sizeof(FmgrInfo)) : NULL;
		if (fn)
			fmgr_info_copy(fn, &te->cmp_proc_finfo, a->p[0]);
		a->i[0] = te->typlen, a->u[1] = te->typbyval, a->p[1] = fn;
	} else if (op == 59) {
		bool		an = false;
		Datum		av = a->u[0] > 1 ? ((SiftTopKValue) a->p[0])(a->p[1], (int) a->i[0], &an) : (Datum) 0;
		a->i[1] = a->u[0] == 0 ? ApplySortComparator((Datum) a->u[1], a->u[2] != 0, (Datum) a->u[3], a->u[4] != 0, &((SortSupportData *) a->p[0])[a->i[0]]) : a->u[0] == 1 ? ((SiftTopKCompare) a->p[0])(a->p[1], (int) a->i[0], (Datum) a->u[1], a->u[2] != 0, a->p[2]) : ApplySortComparator(av, an, (Datum) a->u[1], a->u[2] != 0, a->p[2]);
	} else {
		bool		an = false;
		(void) (op == 44 ? (MemoryContextSwitchTo(((FirstPgState *) a->p[0])->row_cx), ExecStoreMinimalTuple(a->p[3], ((FirstPgState *) a->p[0])->held, false), a->u[0] = first_same_group(a->p[0], a->p[1], a->p[2], ((FirstPgState *) a->p[0])->held)) : op == 50 ? (a->u[0] = tuplestore_gettupleslot(a->p[1], true, false, ((FirstPgState *) a->p[0])->spilled), a->p[2] = ((FirstPgState *) a->p[0])->spilled, 0) : op == 61 ? (a->u[0] == 1 ? (ExecClearTuple(a->p[1]), memcpy(((TupleTableSlot *) a->p[1])->tts_values, a->p[2], (size_t) a->i[0] * sizeof(Datum)), memcpy(((TupleTableSlot *) a->p[1])->tts_isnull, a->p[3], (size_t) a->i[0] * sizeof(bool)), ExecStoreVirtualTuple(a->p[1]), tuplesort_puttupleslot(a->p[0], a->p[1]), 0) : (tuplesort_gettupleslot(a->p[0], true, false, a->p[1], NULL), slot_getallattrs(a->p[1]), a->p[2] = ((TupleTableSlot *) a->p[1])->tts_values, a->p[3] = ((TupleTableSlot *) a->p[1])->tts_isnull, 0)) : op == 62 ? (ExecClearTuple(a->p[2]), memcpy(((TupleTableSlot *) a->p[2])->tts_values, a->p[3], (size_t) a->i[0] * sizeof(Datum)), memcpy(((TupleTableSlot *) a->p[2])->tts_isnull, a->p[4], (size_t) a->i[0] * sizeof(bool)), ExecStoreVirtualTuple(a->p[2]), ((ExprContext *) a->p[1])->ecxt_scantuple = a->p[2], a->u[0] = ExecQual(a->p[0], a->p[1]), ResetExprContext((ExprContext *) a->p[1]), 0) : op == 64 ? (a->u[0] == 0 ? (ExecClearTuple(a->p[1]), memcpy(((TupleTableSlot *) a->p[1])->tts_values, a->p[2], (size_t) a->i[0] * sizeof(Datum)), memcpy(((TupleTableSlot *) a->p[1])->tts_isnull, a->p[3], (size_t) a->i[0] * sizeof(bool)), sift_bsort_put_slot(a->p[0], ExecStoreVirtualTuple(a->p[1])), 0) : a->u[0] == 1 ? (sift_bsort_finish(a->p[0]), 0) : a->u[0] == 2 ? ((a->u[1] = sift_bsort_get_slot(a->p[0], true, a->p[1])) ? (slot_getallattrs(a->p[1]), memcpy(a->p[2], ((TupleTableSlot *) a->p[1])->tts_values, (size_t) a->i[0] * sizeof(Datum)), memcpy(a->p[3], ((TupleTableSlot *) a->p[1])->tts_isnull, (size_t) a->i[0] * sizeof(bool)), 0) : 0) : (sift_bsort_skip(a->p[0], a->i[0]), 0)) : (a->u[0] == 0 ? (a->u[2] = (uint64) r3_text_datum_raw(a->p[0], (uint32) a->u[1], a->p[1])) : (a->u[3] = (uint64) r3_key_datum_raw(a->p[0], (Oid) a->u[1], (int) a->i[0], a->p[1], (uint16) a->u[2], &an, a->p[2]), a->u[4] = an)));
	}
}
static void leaf_op_two(uint32 op, SiftAggLeafArgs *a, MemoryContext saved_cx) {
	if (op == 66) {
		List	   *dim = a->p[0], *ck = lsecond(dim), *sk = lthird(dim), *ol = lfourth(dim), *ops = linitial(ol), *colls = lsecond(ol), *ns = lthird(ol);
		R3TwoHash  *h = a->p[4];
		R3TwoHashPg *pg;
		int			nk = list_length(ck);
		MemoryContextSwitchTo(a->p[3]), pg = palloc0(sizeof(R3TwoHashPg));
		h->left = (intVal(linitial(dim)) == TWO_DIM_SPINE_LEFT), h->budget = sift_hash_budget(), h->rows_cx = sift_mem_allocset_create(a->p[3], "sift spine rows"), h->eval_cx = AllocSetContextCreate(a->p[3], "sift spine keys", ALLOCSET_SMALL_SIZES), h->probe_cx = AllocSetContextCreate(a->p[3], "sift spine probe", ALLOCSET_SMALL_SIZES);
		h->nkeys = nk, h->pg_keys = pg, pg->econtext = a->p[2], pg->cell_key = palloc(nk * sizeof(ExprState *)), pg->spine_key = palloc(nk * sizeof(ExprState *)), pg->eq = palloc0(nk * sizeof(FmgrInfo)), pg->spine_eq = palloc0(nk * sizeof(FmgrInfo)), pg->cell_hash = palloc(nk * sizeof(FmgrInfo)), pg->spine_hash = palloc(nk * sizeof(FmgrInfo));
		h->coll = palloc(nk * sizeof(Oid)), h->null_safe = palloc(nk * sizeof(bool)), h->key_len = palloc(nk * sizeof(int16)), h->key_byval = palloc(nk * sizeof(bool)), h->spine_typid = palloc(nk * sizeof(Oid)), h->cell_len = palloc(nk * sizeof(int16)), h->cell_byval = palloc(nk * sizeof(bool)), h->probe = palloc(nk * sizeof(Datum)), h->probe_null = palloc(nk * sizeof(bool)), h->keys = palloc0(nk * sizeof(Datum)), h->key_nulls = palloc(nk * sizeof(bool));
		for (int k = 0; k < nk; k++) {
			const Oid	o = list_nth_oid(ops, k);
			Oid			l, r, req = InvalidOid;
			pg->cell_key[k] = ExecInitExpr(list_nth(ck, k), NULL), pg->spine_key[k] = ExecInitExpr(list_nth(sk, k), NULL), h->spine_typid[k] = exprType(list_nth(sk, k));
			get_typlenbyval(h->spine_typid[k], &h->key_len[k], &h->key_byval[k]), get_typlenbyval(exprType(list_nth(ck, k)), &h->cell_len[k], &h->cell_byval[k]);
			fmgr_info(get_opcode(o), &pg->eq[k]);
			if (get_compatible_hash_operators(o, NULL, &req))
				fmgr_info(get_opcode(req), &pg->spine_eq[k]);
			SIFT_INVARIANT(get_op_hash_functions(o, &l, &r), "an equality of the spine of a two-level aggregate has no hash function");
			fmgr_info(l, &pg->cell_hash[k]), fmgr_info(r, &pg->spine_hash[k]), h->coll[k] = list_nth_oid(colls, k), h->null_safe[k] = (list_nth_int(ns, k) != 0);
		}
		pg->match = ExecInitQual(lfourth(ol), NULL), h->has_match = (pg->match != NULL), h->slot = MakeSingleTupleTableSlot(ExecGetResultType(a->p[1]), &TTSOpsMinimalTuple);
	} else if (op == 67) {
		R3TwoHash  *h = a->p[0];
		TupleTableSlot *s = a->p[1];
		MemoryContextSwitchTo(h->eval_cx), h->pg_keys->econtext->ecxt_outertuple = s;
		a->u[0] = th_keys_hash(h, h->pg_keys->spine_key, h->pg_keys->spine_hash, h->keys, h->key_nulls), a->u[3] = (h->left || th_can_match(h, h->key_nulls));
		if (a->u[3]) {
			MinimalTuple mt = ExecCopySlotMinimalTuple(s);
			Size		b = sizeof(R3HashRow) + mt->t_len + h->nkeys * (sizeof(Datum) + sizeof(bool)) + 4 * sizeof(int64);
			for (int k = 0; k < h->nkeys; k++)
				if (!h->key_nulls[k] && !h->key_byval[k])
					b = add_size(b, datumGetSize(h->keys[k], false, h->key_len[k]));
			a->p[2] = mt, a->u[1] = mt->t_len, a->u[2] = (uint64) b;
		}
	} else if (op == 68 || op == 73) {
		R3TwoHash  *h = a->p[0];
		R3HashRow  *dst = a->p[op == 68 ? 2 : 1];
		Size		tlen = op == 68 ? (Size) a->u[0] : ((MinimalTuple) h->buf)->t_len;
		char	   *at = op == 73 ? (char *) h->buf + tlen : NULL;
		MemoryContextSwitchTo(h->rows_cx), dst->tuple = palloc(tlen), memcpy(dst->tuple, op == 68 ? a->p[1] : h->buf, tlen), dst->key = palloc(h->nkeys * sizeof(Datum)), dst->isnull = palloc(h->nkeys * sizeof(bool));
		if (op == 68) {
			memcpy(dst->isnull, h->key_nulls, h->nkeys * sizeof(bool));
			for (int k = 0; k < h->nkeys; k++)
				dst->key[k] = h->key_nulls[k] ? (Datum) 0 : datumCopy(h->keys[k], h->key_byval[k], h->key_len[k]);
		} else {
			dst->hash = a->u[0], dst->matched = false, dst->next = -1;
			for (int k = 0; k < h->nkeys; k++)
				dst->key[k] = datumRestore(&at, &dst->isnull[k]);
		}
	} else if (op == 69 && a->u[0] == 1) {
		const R3TwoHash *h = a->p[0];
		const R3HashRow *r = a->p[1];
		bool		eq = (r->hash == h->probe_hash);
		for (int k = 0; eq && k < h->nkeys; k++)
			eq = (h->probe_null[k] || r->isnull[k]) ? (h->null_safe[k] && h->probe_null[k] && r->isnull[k]) : DatumGetBool(FunctionCall2Coll(&h->pg_keys->eq[k], h->coll[k], h->probe[k], r->key[k]));
		a->u[1] = eq;
	} else if (op == 70) {
		R3TwoHash  *h = a->p[0];
		MemoryContextReset(h->probe_cx), MemoryContextSwitchTo(h->probe_cx), h->pg_keys->econtext->ecxt_scantuple = a->p[1];
		h->probe_hash = th_keys_hash(h, h->pg_keys->cell_key, h->pg_keys->cell_hash, h->probe, h->probe_null);
		for (int k = 0; k < h->nkeys; k++)
			if (!h->probe_null[k] && !h->cell_byval[k])
				h->probe[k] = datumCopy(h->probe[k], false, h->cell_len[k]);
		a->u[0] = th_can_match(h, h->probe_null), ResetExprContext(h->pg_keys->econtext);
	} else if (op == 71) {
		R3TwoHash  *h = a->p[0];
		const R3HashRow *r = a->p[1];
		Size		sz = r->tuple->t_len;
		char	   *at;
		for (int k = 0; k < h->nkeys; k++)
			sz = add_size(sz, datumEstimateSpace(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k]));
		if (sz > h->record_cap)
			h->record = h->record ? repalloc_huge(h->record, sz) : MemoryContextAllocHuge(h->cx, sz), h->record_cap = sz;
		memcpy(h->record, r->tuple, r->tuple->t_len), at = (char *) h->record + r->tuple->t_len;
		for (int k = 0; k < h->nkeys; k++)
			datumSerialize(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k], &at);
		sift_spill_put(h->spill, sift_spill_level_part(r->hash, 0, h->nparts), r->hash, h->record, sz);
	} else if (op == 72) {
		R3TwoHash  *h = a->p[0];
		MemoryContextReset(h->probe_cx), MemoryContextSwitchTo(h->probe_cx), h->pg_keys->econtext->ecxt_scantuple = a->p[1];
		h->probe_hash = th_keys_hash(h, h->pg_keys->cell_key, h->pg_keys->cell_hash, h->probe, h->probe_null);
		if (th_can_match(h, h->probe_null)) {
			bool		sf = false;
			MinimalTuple mt = ExecFetchSlotMinimalTuple(a->p[1], &sf);
			MemoryContextSwitchTo(h->cx);
			if (!h->cell_spill)
				h->cell_spill = sift_spill_create(h->cx, h->nparts);
			sift_spill_put(h->cell_spill, sift_spill_level_part(h->probe_hash, 0, h->nparts), h->probe_hash, mt, mt->t_len);
			if (sf)
				pfree(mt);
		}
		ResetExprContext(h->pg_keys->econtext);
	} else if (op == 69 || op == 76 || op == 78 || op == 79) {
		bool		nl = false;
		(void) (op == 69 ? (a->u[0] == 0 ? (a->u[1] = th_spine_eq_raw(a->p[0], a->p[1], a->p[2])) : (((R3TwoHash *) a->p[0])->pg_keys->econtext->ecxt_outertuple = ExecStoreMinimalTuple(a->p[1], ((R3TwoHash *) a->p[0])->slot, false), a->u[1] = ExecQual(((R3TwoHash *) a->p[0])->pg_keys->match, ((R3TwoHash *) a->p[0])->pg_keys->econtext), ResetExprContext(((R3TwoHash *) a->p[0])->pg_keys->econtext), 0)) : op == 76 ? (sift_agg_result_put(TEXTOID, a->p[0], (uint16) a->u[0], datumCopy((Datum) a->u[1], false, -1)), 0) : op == 78 ? ((a->p[1] ? (void) (((ExprContext *) a->p[0])->ecxt_scantuple = a->p[1]) : (void) 0), ((a->p[2] || a->p[1]) ? (void) (((ExprContext *) a->p[0])->ecxt_outertuple = a->p[2]) : (void) 0), a->u[1] = (uint64) ExecEvalExpr(a->p[3], a->p[0], &nl), a->u[2] = nl, (a->u[0] ? (ResetExprContext((ExprContext *) a->p[0]), 0) : 0)) : (a->u[0] = (uint64) slot_getattr(a->p[0], (int) a->i[0], &nl), a->u[1] = nl));
	} else
		SIFT_INVARIANT(false, "unknown agg leaf op %u", op);
}
SiftStatus sift_agg_leaf_op(uint32 op, SiftAggLeafArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st) {
		if (op >= 41 && op <= 65)
			leaf_op_first_rows(op, a, saved_cx);
		else if (op >= 66 && op <= 81)
			leaf_op_two(op, a, saved_cx);
		else if (op == 15) {
			Datum		d = (Datum) a->u[0];
			int16		tl = (int16) a->i[0];
			struct varlena *fl = (tl == -1 && VARATT_IS_EXTERNAL(DatumGetPointer(d))) ? pg_detoast_datum((struct varlena *) DatumGetPointer(d)) : NULL;
			const void *p = fl ? (const void *) fl : DatumGetPointer(d);
			const uint32 len = (uint32) datumGetSize(PointerGetDatum(p), false, tl);
			sift_hbytes_put(a->p[0], &len, sizeof(len)), sift_hbytes_put(a->p[0], p, len);
			if (fl && (Pointer) fl != DatumGetPointer(d))
				pfree(fl);
		} else if (op == 34 && a->u[0] <= 1) {
			if (a->u[0] == 0) {
				SiftAggGroup *g = a->p[0];
				SiftAggFifo *h = a->p[2];
				const SiftAggSpec *sp = g->spec;
				TupleDesc	d;
				MemoryContextSwitchTo(a->p[1]), d = CreateTemplateTupleDesc(sp->nkeys + sp->naggs);
				for (int i = 0; i < sp->nkeys; i++)
					TupleDescInitEntry(d, i + 1, NULL, (g->gkeys && sift_agg_genkeys_is(g->gkeys, i)) ? sift_agg_genkeys_typid(g->gkeys, i) : sp->key[i].typid, -1, 0);
				for (int j = 0; j < sp->naggs; j++)
					TupleDescInitEntry(d, sp->nkeys + j + 1, NULL, sp->agg[j].restype, -1, 0);
				sift_tupdesc_finalize(d), sift_agg_fifo_open(h, a->p[1]), a->p[5] = MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple), MemoryContextSwitchTo(h->row_cx);
				while (group_tables_next(g, a->p[3], a->p[4]))
					sift_agg_fifo_put(h, d, a->p[3], a->p[4]);
			} else {
				TupleTableSlot *sl = sift_agg_fifo_get(a->p[0], a->p[1]);
				a->u[1] = sl != NULL;
				if (sl) {
					const TupleDesc d = sl->tts_tupleDescriptor;
					slot_getallattrs(sl);
					for (int c = 0; c < d->natts; c++)
						((bool *) a->p[3])[c] = sl->tts_isnull[c], ((Datum *) a->p[2])[c] = sl->tts_isnull[c] ? (Datum) 0 : datumCopy(sl->tts_values[c], TupleDescAttr(d, c)->attbyval, TupleDescAttr(d, c)->attlen);
				}
			}
		} else if (op == 84 && a->u[0] >= 3) {
			SiftAggVet *v = a->p[0];
			if (a->u[0] == 3) {
				ItemPointerData ptr;
				bool		ag = false, dd = false;
				ItemPointerSet(&ptr, (BlockNumber) a->u[1], (OffsetNumber) a->u[2]), a->u[3] = table_index_fetch_tuple(v->fetch, &ptr, v->snap, v->slot, &ag, &dd);
			} else if ((a->u[2] = sift_agg_vet_fetch(v, a->u[1])))
				a->u[3] = ((uint64) ItemPointerGetBlockNumberNoCheck(&v->slot->tts_tid) << 16) | ItemPointerGetOffsetNumberNoCheck(&v->slot->tts_tid);
		} else if (op == 85 && a->u[0] == 0) {
			if (a->u[1] != 0)
				ResetLatch(MyLatch);
			(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, (int) a->i[0], PG_WAIT_EXTENSION);
			if (a->u[1] == 0)
				ResetLatch(MyLatch);
			CHECK_FOR_INTERRUPTS();
		} else if (op == 82 && a->u[0] >= 3) {
			double		va, vb, r;
			memcpy(&va, &a->u[3], sizeof(va)), memcpy(&vb, &a->u[4], sizeof(vb)), r = sift_f8_add(sift_nan_op(a->u[1] != 0, a->u[2] != 0), va, vb), memcpy(&a->u[5], &r, sizeof(r));
		} else if (op == 94 && a->u[0] == 0) {
			double		d;
			memcpy(&d, &a->u[1], sizeof(d)), group_sum_f64(a->p[0], d, sift_agg_nan_op(a->p[1]));
		} else if (op == 25) {
			if (a->u[0] == 0)
				sift_mem_init_slice(&((SiftAggGroup *) a->p[0])->mt, a->u[1] != 0 ? "agg_group" : "agg_group_nospill", ((SiftAggGroup *) a->p[0])->cx, false, SIFT_BUDGET_HASH_MEM, ((SiftAggGroup *) a->p[0])->budget);
			else if (a->u[1] != 0)
				sift_mem_assert_within(a->p[0]);
			else
				sift_mem_assert_sampled((SiftMemTracker *) a->p[0]);
		} else {
			bool		nl = false;
			Datum		dm = 0;
			TupleTableSlot *ts;
			(void) (op == 1 ? (a->i[0] == 4 ? (a->p[2] = sift_mem_allocset_create(a->p[0], "sift agg top k"), a->i[1] = ((TupleDesc) a->p[1])->natts) : (a->p[1] = a->i[0] == 1 ? AllocSetContextCreate(a->p[0], "sift window frame emit", ALLOCSET_SMALL_SIZES) : a->i[0] == 2 ? AllocSetContextCreate(a->p[0], "sift window spill batch", ALLOCSET_SMALL_SIZES) : a->i[0] == 3 ? sift_mem_allocset_create(a->p[0], "sift window partsort mem") : sift_mem_allocset_create(a->p[0], "sift window frame"), 0)) : op == 12 ? (ts = ExecProcNode(a->p[0]), a->p[1] = TupIsNull(ts) ? NULL : ts, 0) : op == 22 ? (a->u[0] == 0 ? (a->p[1] = sift_fused_create(a->p[0], a->u[1]), 0) : a->u[0] == 1 ? (a->u[2] = sift_fused_add_batch(a->p[0], a->p[1], a->p[2], a->p[3], (uint32) a->u[1])) : a->u[0] == 2 ? (sift_fused_set_budget(a->p[0], a->u[1]), sift_fused_each(a->p[0], (SiftFusedVisitFn) a->p[1], a->p[2]), 0) : (sift_fused_drain(a->p[0], (SiftFusedVisitFn) a->p[1], a->p[2]), 0)) : op == 23 ? (a->u[0] == 0 ? (sift_hbytes_init(a->p[0], CurrentMemoryContext), 0) : a->u[0] == 1 ? (sift_hbytes_init(a->p[0], a->p[1]), 0) : a->u[0] == 2 ? (sift_hbytes_free(a->p[0]), 0) : a->u[0] == 3 ? (sift_hbytes_put(a->p[0], a->p[1], (size_t) a->u[1]), 0) : a->u[0] == 4 ? (sift_hbytes_put1(a->p[0], (uint8) a->u[1]), 0) : a->u[0] == 5 ? (memset(sift_hbytes_room(a->p[0], (size_t) a->u[1]), 0, (size_t) a->u[1]), 0) : (sift_hbytes_align(a->p[0]), 0)) : op == 27 ? (MemoryContextSwitchTo(((SiftAggGroup *) a->p[0])->cx), (a->u[1] != 0 ? (a->u[0] == UINT64_MAX ? group_filter_use(a->p[0], a->p[1], a->p[3]) : group_filter_use_mask(a->p[0], a->p[1], a->p[3], a->u[0])) : (void) 0), ((((SiftAggGroup *) a->p[0])->spec->nkeys > 0 && ((SiftAggGroup *) a->p[0])->gkeys) ? (void) (*(SiftVec *const **) a->p[2] = sift_agg_genkeys_apply(((SiftAggGroup *) a->p[0])->gkeys, a->p[1], *(SiftVec *const **) a->p[2], true)) : (void) 0), a->p[4] = saved_cx, saved_cx = ((SiftAggGroup *) a->p[0])->cx, 0) : op == 32 ? (MemoryContextSwitchTo(a->p[0]), a->p[2] = (void *) TYPEALIGN(SIFT_VEC_ALIGN, palloc0((Size) a->u[0])), sift_hbytes_init(a->p[1], a->p[0]), 0) : op == 33 ? (a->u[0] == 0 ? (MemoryContextSwitchTo(a->p[0]), a->p[1] = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, (int) a->i[0], NULL, TUPLESORT_NONE), 0) : a->u[0] == 1 ? (SET_VARSIZE(a->p[1], (uint32) a->u[1]), tuplesort_putdatum(a->p[0], PointerGetDatum(a->p[1]), false), 0) : (a->p[1] = tuplesort_getdatum(a->p[0], true, false, &dm, &nl, NULL) ? (void *) VARDATA_ANY(DatumGetByteaPP(dm)) : NULL, 0)) : op == 84 ? (a->u[2] = VM_ALL_VISIBLE(((SiftAggVet *) a->p[0])->heap, (BlockNumber) a->u[1], &((SiftAggVet *) a->p[0])->vmbuf)) : op == 86 ? (a->u[2] = (uint64) leaf_agg_datum_rest(a->p[0], a->p[1], a->p[2], &nl), a->u[3] = nl) : op == 95 ? (a->u[1] = (uint64) group_ht_any(a->p[0], (uint32) a->u[0], a->p[1], group_acc_may_overflow)) : (sift_tslot_offer(a->p[0], a->p[1], a->u[1] != 0, a->p[2], (uint32) a->u[2], NULL, NULL), 0));
		}
	} SIFT_HOST_CATCH();
	if (CurrentMemoryContext != saved_cx)
		MemoryContextSwitchTo(saved_cx);
	return st;
}

/* ---- 5. Two-Hash Spilled Join & Filter/Derive ---- */
void sift_two_hash_join_spilled(TwoHash *h, TupleDesc cd, SiftTwoPairFn emit, void *arg) {
	TupleTableSlot *volatile cs = cd ? MakeSingleTupleTableSlot(cd, &TTSOpsMinimalTuple) : NULL;
	TupleTableSlot *volatile ns = ((R3TwoHash *) h)->left && cd ? ExecStoreAllNullTuple(MakeSingleTupleTableSlot(cd, &TTSOpsVirtual)) : NULL;
	PG_TRY(); {
		SIFT_RS_CALL(NULL, sift_rs_two_hash_join_spilled(h, cs, ns, emit, arg, &_sift_eb));
	} PG_FINALLY(); {
		if (ns)
			ExecDropSingleTupleTableSlot(ns);
		if (cs)
			ExecDropSingleTupleTableSlot(cs);
	} PG_END_TRY();
}

/* ---- 6. Core-B Leaf Primitives, OSA Round, Col-Scan CB, Core & Explain Dispatchers ---- */
typedef struct SiftCoreBArgs {
	void	   *p0, *p1, *p2, *p3, *p4;
	int64		i0, i1;
	uint64		u0, u1, u2;
	double		d0, d1;
	bool		b0, b1;
} SiftCoreBArgs;
typedef struct VexprExtReq {
	MemoryContext cxt, *batch_cxt;
	SiftVec    *d;
	uint64	   *valid;
	const SiftVec *src_a, *src_b, *reg_a, *reg_b;
	SiftVec    *regs;
	bool	   *own;
	uint64	   (*valid_all)[SIFT_VEC_WORDS];
	uint8	   *bufs, *scratch;
	size_t		reg_bytes;
	const SiftVecOp *op;
	const uint64 *act_v;
	uint64	   *dst_v, *dst_k;
	const uint64 *chk;
	Fail	   *fail;
	uint32		act;
	uint16		n;
} VexprExtReq;
typedef struct ExplainStateSnap {
	const SiftAggSpec *spec;
	const SiftAggScanStats *stats;
	void	   *fallback, *par, *rows, *topk, *group, *order, *star;
	uint64		budget_total, budget_peak;
	const uint64 *comp_peak;
	TupleDesc	source0_desc;
	const SiftAggSpec *source0_spec;
	int			nsources, eflags;
	uint32		star_passes, star_shared;
	bool		star_multipass, analyze, verbose, par_ran;
	uint64		par_heap_reread_rows, par_topk_dropped;
} ExplainStateSnap;
extern bool sift_par_host_ordering_desc(Oid sortop);
extern int sift_pg_qual_var_count(List *indexqual, List *vqual);
extern SiftStatus sift_cb_osa_round(void *ctx, uint32 op, uint64 a, uint64 b, int64 c, uint64 *out, SiftErrBuf *err), sift_col_scan_pg_cb(uint32 op, uint64 a, uint64 b, uint64 c, uint64 *out, SiftErrBuf *err), sift_cb_core_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err), sift_cb_explain_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err);
extern SiftHll *sift_host_approx_ensure_acc(AggGenAgg *ga, AggAcc *acc);
extern Oid sift_host_approx_arg0_typid(const AggGenAgg *ga);
extern void sift_agg_explain_group_keys(CustomScanState *css, List *anc, const SiftAggSpec *sp, ExplainState *es), sift_agg_explain_sets(const SiftAggSpec *sp, ExplainState *es), sift_agg_explain_topn_groups(const SiftAggSpec *sp, ExplainState *es), sift_agg_explain_pushed_aggs(CustomScanState *css, List *anc, ExplainState *es), sift_agg_explain_rows_counted(const SiftAggSpec *sp, ExplainState *es), sift_agg_explain_groups(const SiftAggSpec *sp, const SiftAggOrder *o, uint64 g, ExplainState *es), sift_agg_explain_lookup_joins(CustomScanState *css, const SiftAggExt *x, uint64 r, ExplainState *es), sift_agg_explain_reads(const SiftAggSpec *sp, Relation h, Relation ix, ExplainState *es), sift_agg_rows_explain(ExplainState *es, const SiftAggSpec *sp);
bool sift_par_host_ordering_desc(Oid sortop) {
	bool volatile desc = false;
	SIFT_PG_TRY_QUIET(); {
		Oid			of, oi;
		SiftCmpStrategy cs;
		get_ordering_op_properties(sortop, &of, &oi, &cs), desc = (cs == SIFT_CMP_GT);
	} SIFT_PG_CATCH_QUIET(); {
		FlushErrorState();
	} SIFT_PG_END_TRY_QUIET();
	return desc;
}
int sift_pg_qual_var_count(List *iq, List *vq) {
	int volatile cnt = 0;
	SIFT_PG_TRY_QUIET(); {
		Bitmapset  *atts = NULL;
		foreach_node(Var, v, pull_var_clause((Node *) list_concat_copy(iq, vq), PVC_RECURSE_PLACEHOLDERS))
			atts = bms_add_member(atts, v->varattno - FirstLowInvalidHeapAttributeNumber);
		cnt = bms_num_members(atts);
	} SIFT_PG_CATCH_QUIET(); {
		FlushErrorState();
	} SIFT_PG_END_TRY_QUIET();
	return cnt;
}
static double osa_sample_col(bool arr, double frac, int n, int z, double lo, double hi) {
	ExprContext *ec = CreateStandaloneExprContext();
	MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
	SortGroupClause ord = {.type = T_SortGroupClause, .tleSortGroupRef = 1, .sortop = Float8LessOperator, .eqop = get_equality_op_for_ordering_op(Float8LessOperator, NULL)};
	TargetEntry *in = makeTargetEntry((Expr *) makeConst(FLOAT8OID, -1, InvalidOid, sizeof(double), 0, true, FLOAT8PASSBYVAL), 1, NULL, false);
	Aggref		ref = {.xpr.type = T_Aggref, .args = list_make1(in), .aggorder = list_make1(&ord)};
	AggStatePerTransData pt = {.aggref = &ref};
	AggStatePerAggData pa = {.aggref = &ref};
	AggState	as = {.ss.ps.type = T_AggState, .curaggcontext = ec, .curpertrans = &pt};
	FmgrInfo	fn;
	LOCAL_FCINFO(fc, 3);
	Datum		st = 0, fr = Float8GetDatum(frac), res;
	double		val;
	in->ressortgroupref = 1, fmgr_info(F_ORDERED_SET_TRANSITION, &fn);
	InitFunctionCallInfoData(*fc, &fn, 2, InvalidOid, (Node *) &as, NULL);
	for (int i = 0; i < n; i++)
		fc->args[0] = (NullableDatum) {st, i == 0}, fc->args[1] = (NullableDatum) {Float8GetDatum(i < z ? lo : hi), false}, st = FunctionCallInvoke(fc);
	as.curpertrans = NULL, as.curperagg = &pa, fmgr_info(arr ? F_PERCENTILE_CONT_FLOAT8_MULTI_FINAL : F_PERCENTILE_CONT_FLOAT8_FINAL, &fn);
	InitFunctionCallInfoData(*fc, &fn, 3, InvalidOid, (Node *) &as, NULL);
	fc->args[0] = (NullableDatum) {st, false}, fc->args[1] = (NullableDatum) {arr ? PointerGetDatum(sift_construct_float8_array(&fr, 1)) : fr, false}, fc->args[2] = (NullableDatum) {0, true};
	res = FunctionCallInvoke(fc), val = arr ? ((const double *) ARR_DATA_PTR(DatumGetArrayTypeP(res)))[0] : DatumGetFloat8(res);
	return MemoryContextSwitchTo(old), FreeExprContext(ec, true), val;
}
SiftStatus sift_cb_osa_round(void *ctx pg_attribute_unused(), uint32 op, uint64 a, uint64 b pg_attribute_unused(), int64 c, uint64 *out, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		Datum		s3[3] = {Float8GetDatum(2.0), Float8GetDatum(2000000000.014), Float8GetDatum(0.0)};
		double		v = op == 1 ? (c == 0 ? osa_sample_col(a != 0, 0.56593902927640549, 34, 19, 0.0, 1.0) : osa_sample_col(a != 0, 0.518606283111404, 2, 1, 118.1387346305022, 265.62691770481342)) : op == 2 ? ((const double *) ARR_DATA_PTR(DatumGetArrayTypeP(DirectFunctionCall2(float8_accum, PointerGetDatum(sift_construct_float8_array(s3, 3)), Float8GetDatum(1000000000.001)))))[2] : 0.0;
		memcpy(out, &v, sizeof(v));
	} SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_col_scan_pg_cb(uint32 op, uint64 a, uint64 b, uint64 c, uint64 *out, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			const IndexOptInfo *ix = (const IndexOptInfo *) (uintptr_t) a;
			int64		pos = -1;
			for (int k = 0; (AttrNumber) (int64) b > 0 && k < ix->nkeycolumns; k++)
				if (ix->indexkeys[k] == (AttrNumber) (int64) b)
					pos = k;
			out[0] = (uint64) pos;
		} else if (op == 6)
			SIFT_OUT2(out, SIFT_U64_PTR(((const RowCompareExpr *) (uintptr_t) a)->largs), SIFT_U64_PTR(((const RowCompareExpr *) (uintptr_t) a)->opnos));
		else if (op == 7)
			SIFT_OUT3(out, ((const ScalarArrayOpExpr *) (uintptr_t) a)->useOr, ((const ScalarArrayOpExpr *) (uintptr_t) a)->opno, SIFT_U64_PTR(((const ScalarArrayOpExpr *) (uintptr_t) a)->args));
		else
			out[0] = op == 2 ? op_in_opfamily((Oid) c, ((const IndexOptInfo *) (uintptr_t) a)->opfamily[(int) b]) : op == 3 ? OidIsValid(get_opfamily_member(((const IndexOptInfo *) (uintptr_t) a)->opfamily[(int) b], (Oid) c, (Oid) c, BTEqualStrategyNumber)) : op == 4 ? get_commutator((Oid) a) : bms_is_member((int) c, pull_varnos((PlannerInfo *) (uintptr_t) a, (Node *) (uintptr_t) b));
	} SIFT_HOST_CATCH();
	return st;
}
SiftHll *sift_host_approx_ensure_acc(AggGenAgg *ga, AggAcc *acc) {
	SiftHll    *h = MemoryContextAlloc(ga->cx->ecxt_per_tuple_memory, sizeof(SiftHll));
	return sift_hll_init(h, ga->cx->ecxt_per_tuple_memory), acc->v0 = (uint64) PointerGetDatum(h), acc->n = AGGGEN_INIT, h;
}
Oid sift_host_approx_arg0_typid(const AggGenAgg *ga) { return ga->col[ga->arg[0].col].typid; }
static MemoryContext vx_bcxt(MemoryContext cxt, MemoryContext *bcxt) { return *bcxt ? *bcxt : (*bcxt = AllocSetContextCreate(cxt, "sift vexpr batch", ALLOCSET_SMALL_SIZES)); }
extern void sift_cb_raise_ed(void *ed, bool rethrow);
void sift_cb_raise_ed(void *ed, bool rethrow) { rethrow ? sift_error_rethrow(ed) : sift_error_throw(ed); }
SiftStatus sift_cb_core_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 11) {
			struct varlena *v = PG_DETOAST_DATUM_PACKED((Datum) a->u0);
			int			len = (int) VARSIZE_ANY_EXHDR(v);
			a->p0 = VARDATA_ANY(v), a->p1 = (Pointer) v != DatumGetPointer((Datum) a->u0) ? v : NULL, a->u0 = (uint64) (a->b0 ? bpchartruelen(VARDATA_ANY(v), len) : len);
		} else if (op == 12) {
			if (a->b0) {
				bytea	   *w = DatumGetByteaP(DirectFunctionCall1(numeric_send, (Datum) a->u0));
				memset(VARDATA(w) + 6, 0, sizeof(uint16)), a->p0 = w, a->p1 = VARDATA(w), a->u0 = (uint64) (VARSIZE(w) - VARHDRSZ);
			} else
				a->i0 = numeric_is_nan(DatumGetNumeric((Datum) a->u0)) ? 1 : numeric_is_inf(DatumGetNumeric((Datum) a->u0)) ? (DatumGetBool(DirectFunctionCall2(numeric_lt, (Datum) a->u0, NumericGetDatum(int64_to_numeric(0)))) ? 3 : 2) : (a->p0 = DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) a->u0)), 0);
		} else if (op == 14) {
			VexprExtReq *r = a->p0;
			const SiftVecOp *vo = r->op;
			r->act == 5 ? vx_ext_num_arith(vx_bcxt(r->cxt, r->batch_cxt), r->d, r->valid, r->src_a, r->src_b, (SiftVecOpCode) vo->op, r->chk, r->n, r->fail) : r->act == 6 ? vx_ext_cast_to_datum(vx_bcxt(r->cxt, r->batch_cxt), r->d, r->src_a, (SiftVecType) vo->type, vo->aux, r->chk, r->n) : r->act == 7 ? vx_ext_cmp_numeric(r->reg_a, r->reg_b, (SiftCmpOp) vo->aux, r->act_v, r->n, r->dst_v) : r->act == 8 ? vx_ext_cmp_str(r->reg_a, r->reg_b, vo->ext, (vo->flags & VOP_FLAG_CONST_B) != 0, (SiftCmpOp) vo->aux, vo->collid, r->act_v, r->n, r->dst_v) : vx_ext_op_run(vx_bcxt(r->cxt, r->batch_cxt), r->regs, r->own, r->valid_all, r->bufs, r->scratch, r->reg_bytes, vo, r->act_v, r->n, vo->op == VOP_STR_MATCH ? r->dst_v : NULL, vo->op == VOP_STR_MATCH ? r->dst_k : NULL, r->fail);
		} else if (op == 15 && !a->b0) {
			const Aggref *ar = a->p0;
			bool		ok = (ar->aggkind == AGGKIND_ORDERED_SET || ar->aggkind == AGGKIND_HYPOTHETICAL) && (ar->aggkind == AGGKIND_HYPOTHETICAL ? list_length(ar->aggorder) == list_length(ar->args) : (list_length(ar->aggorder) == 1 && list_length(ar->args) == 1));
			foreach_node(SortGroupClause, sc, ar->aggorder)
				ok &= OidIsValid(sc->sortop);
			a->b0 = ok;
		} else
			(void) (op == 2 ? (a->p0 =
#ifdef SIFT_TESTING
							   &sift_du_stats
#else
							   NULL
#endif
							   , 0) : op == 7 ? (a->u0 == 1 ? (sift_phase_visit(sift_resource_id(agg_topn_frontier, tourn_page_frontier_visits, count)), 0) : a->u0 == 2 ? (sift_phase_visit(sift_resource_id(agg_topn_execute, tourn_push_visits, count)), 0) : a->u0 == 3 ? (sift_progress_value(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens), a->u1), 0) : a->u0 == 4 ? (sift_phase_visit(sift_resource_id(agg_topn_winners, win_add_visits, count)), 0) : a->u0 == 5 ? (sift_progress_value(sift_resource_id(agg_topn_f2_expand, winners_rows, rows), a->u1), 0) : (sift_progress_value(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens), a->u1), sift_progress_value(sift_resource_id(agg_topn_f2_expand, winners_rows, rows), a->u2), sift_progress_pass(SIFT_PHASE_agg_topn_f2_expand), 0)) : op == 15 ? (a->b0 = ((const AggGenAgg *) a->p0)->hyp) : a->u1 == 0 ? (a->p0 = DatumGetUUIDP((Datum) a->u0)->data, 0) : (a->i0 = sift_cpu.active));
	} SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_cb_explain_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 6) {
			SiftAggState *as = a->p0;
			ExplainState *es = a->p1;
			SiftAggParSummary ps = {0};
			if (es->analyze && as->par)
				sift_agg_par_node_summary(as->par, &ps);
			*(ExplainStateSnap *) a->p2 = (ExplainStateSnap) {as->spec, &as->stats, as->fallback, as->par, as->rows, as->topk, as->group, as->order, as->star, as->exec_budget ? as->exec_budget->total : 0, as->exec_budget ? as->exec_budget->peak_total : 0, as->exec_budget ? as->exec_budget->comp_peak : NULL, as->nsources > 0 ? RelationGetDescr(as->sources[0].index ? as->sources[0].index : as->sources[0].heap) : NULL, as->nsources > 0 ? as->sources[0].spec : NULL, as->nsources, as->eflags, as->star_passes, as->star_shared, as->star_multipass, es->analyze, es->verbose, ps.ran, ps.heap_reread_rows, ps.topk_dropped};
		} else if (op == 12 && !a->b0) {
			const SiftAggSpec *sp = a->p0;
			const SiftAggCol c = sift_agg_member_col(sp, sift_agg_member_vatt((int) a->i0, false));
			a->p0 = NameStr(TupleDescAttr((TupleDesc) a->p1, c.attno - 1)->attname), a->p1 = sift_agg_member_path(sp, (int) a->i0), a->p2 = format_type_be(c.typid);
		} else
			(void) (op == 7 ? (sift_agg_explain_index(a->p1, sift_agg_spec_part_oid(((SiftAggState *) a->p0)->spec, 0), sift_agg_spec_part_is_table(((SiftAggState *) a->p0)->spec, 0)), (((SiftAggState *) a->p0)->nsources > 0 ? (sift_agg_explain_reads(((SiftAggState *) a->p0)->sources[0].spec, ((SiftAggState *) a->p0)->sources[0].heap, ((SiftAggState *) a->p0)->sources[0].index, a->p1), 0) : 0), (((SiftAggState *) a->p0)->spec->rows ? (sift_agg_rows_explain(a->p1, ((SiftAggState *) a->p0)->spec), 0) : 0)) : op == 8 ? (sift_agg_explain_group_keys(&((SiftAggState *) a->p0)->css, a->p1, sift_agg_spec_of_source(((SiftAggState *) a->p0)->spec, 0), a->p2), sift_agg_explain_sets(((SiftAggState *) a->p0)->spec, a->p2), (((SiftAggState *) a->p0)->spec->topk > 0 ? (sift_agg_explain_topn_groups(((SiftAggState *) a->p0)->spec, a->p2), 0) : 0), sift_agg_explain_pushed_aggs(&((SiftAggState *) a->p0)->css, a->p1, a->p2), ((((ExplainState *) a->p2)->verbose && !a->b0) ? (sift_agg_explain_rows_counted(((SiftAggState *) a->p0)->spec, a->p2), 0) : 0)) : op == 9 ? (sift_agg_fuse_explain(&((SiftAggState *) a->p0)->arm, a->p1), sift_agg_explain_groups(((SiftAggState *) a->p0)->spec, ((SiftAggState *) a->p0)->order, a->u0, a->p1), sift_agg_explain_dist_sweep(&((SiftAggState *) a->p0)->stats, a->p1), ((((SiftAggState *) a->p0)->spec->ext && ((SiftAggState *) a->p0)->spec->ext->ndims > 0) ? ((((ExplainState *) a->p1)->verbose ? (ExplainPropertyInteger("Lookup Relation Count", NULL, ((SiftAggState *) a->p0)->spec->ext->ndims, a->p1), 0) : 0), sift_agg_explain_lookup_joins(&((SiftAggState *) a->p0)->css, ((SiftAggState *) a->p0)->spec->ext, ((SiftAggState *) a->p0)->par ? sift_agg_par_node_lookup_rows(((SiftAggState *) a->p0)->par) : 0, a->p1), 0) : 0)) : op == 10 ? ((a->p2 ? (sift_agg_found_explain(a->p2, a->p1), 0) : 0), sift_agg_gpu_explain(&((SiftAggState *) a->p0)->gpu, a->p1), 0) : op == 12 ? (a->p0 = strVal((String *) a->p0), 0) : op == 13 ? (a->p1 = NameStr(TupleDescAttr((TupleDesc) a->p0, (int) a->i0)->attname), 0) : (sift_agg_par_node_explain(((SiftAggState *) a->p0)->par, a->p2), 0));
	} SIFT_HOST_CATCH();
	return st;
}

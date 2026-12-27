/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "access/table.h"
#include "catalog/pg_aggregate_d.h"
#include "executor/nodeIndexscan.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/planmain.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "partitioning/partdesc.h"
#include "partitioning/partprune.h"
#include "rewrite/rewriteManip.h"
#include "utils/datum.h"
#include "utils/partcache.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "utils/typcache.h"
#include "agg/ffi.h"
#include "agg/ext.h"
#include "agg/par/ffi.h"
#include "agg/expr/pg.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "core/sift.h"
#include "postgres/ffi.h"

/* check-memory: allow-allocs statement-scoped leaf primitives only */
#ifdef SIFT_TESTING
#include "core/span.h"
#endif
#include "access/visibilitymap.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/latch.h"
#include "storage/proc.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/par/ffi.h"
#include "agg/gen/gen.h"
#include "agg/expr/pg.h"
#include "agg/two/ffi.h"
#include "col/hll.h"
#include "core/ffi.h"
#include "postgres/ffi.h"
#include "postgres/pg_exec_group.h"

static inline const char * sift_tslot_bytes(const SiftTextSlot *s, uint32 *len) {
	*len = (uint32) s->v1;
	return (s->pad & SIFT_TSLOT_INLINE) ? (const char *) &s->v0 : (const char *) (uintptr_t) s->v0;
}
static inline int sift_tslot_cmp(SiftTextCmpFn fn, void *arg, const char *a, uint32 alen, const char *b, uint32 blen) {
	int			c;

	if (fn != NULL)
		return fn(arg, a, alen, b, blen);
	c = memcmp(a, b, Min(alen, blen));
	return c != 0 ? c : (alen < blen ? -1 : alen > blen);
}
static inline void sift_tslot_set(SiftTextArena *ar, SiftTextSlot *s, const char *p, uint32 len) {
	const Size	room = (Size) s->pad >> 8;
	char	   *dst;

	if (len <= SIFT_TSLOT_INLINE_MAX) {
		if (room > 0)
			sift_tarena_resize(ar, (void *) (uintptr_t) s->v0, room, 0);
		s->v0 = 0;
		dst = (char *) &s->v0;
		s->pad = SIFT_TSLOT_INLINE;
	}
	else {
		dst = room >= len ? (char *) (uintptr_t) s->v0 :
			sift_tarena_resize(ar, room != 0 ? (void *) (uintptr_t) s->v0 : NULL, room, len);
		s->v0 = (uintptr_t) dst;
		s->pad = (int64) Max(room, len) << 8;
	}
	memcpy(dst, p, len);
	s->v1 = len;
}

static inline bool acc_wide_fits_i128(const AggAcc *a) { return a->aux == (a->v1 >> 63); }
static inline void sift_tslot_offer(SiftTextArena *ar, SiftTextSlot *s, bool is_min, const char *p, uint32 len, SiftTextCmpFn fn, void *arg) {
	if (s->n > 0) {
		uint32		wlen;
		const char *w = sift_tslot_bytes(s, &wlen);
		const int	c = sift_tslot_cmp(fn, arg, p, len, w, wlen);

		if (is_min ? c >= 0 : c <= 0) {
			s->n++;
			return;
		}
	}
	sift_tslot_set(ar, s, p, len);
	s->n++;
}
static inline bool acc_is_nan(const SiftAggCall *a, const AggAcc *acc) { return acc->aux != 0 && (a->kind != SAGG_MIN || acc->n == 0); }
static inline SiftParCoord * sift_agg_par_coord(SiftAggParDsmHdr *h) { return (SiftParCoord *) ((char *) h + h->coord_off); }
static inline SiftMorselQueue * sift_agg_par_morsels(SiftAggParDsmHdr *h) { return (SiftMorselQueue *) ((char *) h + h->morsel_off); }
static inline pg_atomic_uint64 * sift_agg_par_dist_total(SiftAggParDsmHdr *h, uint32 s) { return &((SiftAggParDistTotal *) ((char *) h + h->dist_off))[s].v; }
static inline bool sift_par_budget_reset(SiftParMemBudget *b) {
	if (pg_atomic_read_u32(&b->active_workers) != 0 || b->generation == UINT32_MAX)
		return false;
	b->generation++;
	b->claimed = 0;
	b->peak_reserved = pg_atomic_read_u64(&b->reserved_bytes);
	return true;
}

struct SiftSpillSet {
	MemoryContext cx;
	SiftRsOwned *own;
	void *rs;
};
typedef struct SpillWhere {
	uint32 part, nparts;
} SpillWhere;
typedef struct PipeRunCtx {
	SiftAggPipe *p;
	SiftVec *const *fact;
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

#define sift_rs_ps_next ((SiftStatus (*)(void *ps, SiftAggBatch *out, bool *got_out, SiftErrBuf *err)) sift_vtbl_agg_exec_host_pg[167])
#define sift_rs_two_hash_join_spilled ((SiftStatus (*)(TwoHash *h, TupleTableSlot *cell_slot, TupleTableSlot *none_slot, SiftTwoPairFn emit, void *arg, SiftErrBuf *err)) sift_vtbl_agg_exec_host_pg[172])
#define sift_rs_spill_put ((SiftStatus (*)(void *p, uint32 part, uint64 tag, const uint8 *bytes, uint32 len, bool *check_int, SiftErrBuf *err)) sift_vtbl_agg_exec_host_pg[171])
#define sift_rs_spill_get ((SiftStatus (*)(void *p, uint32 part, uint64 *tag_out, uint8 **buf_io, uint32 *cap_io, uint32 *len_out, bool *found_out, bool *check_int, SiftErrBuf *err)) sift_vtbl_agg_exec_host_pg[169])
extern void sift_rs_wide_acc_decimal(const AggAcc *acc, int scale, char *out_buf), sift_rs_ps_close(void *ps),
	sift_rs_agg_par_dsm_layout(const SiftAggParShape *sh, SiftAggParDsmHdr *h), sift_r3_mcxt_reset(void *cx),
	sift_r3_mcxt_delete(void *cx),
	sift_r3_ps_vtable(bool (**n)(SiftAggSource *, SiftAggBatch *),
					  bool (**f)(SiftAggSource *, uint64, const AttrNumber *, int, Datum *, bool *),
					  void (**c)(SiftAggSource *));
#define sift_rs_spill_nparts_of ((uint32 (*)(const void *p)) sift_vtbl_agg_exec_host_pg[170])

/* ---- 1. Spill ErrorContext, Carry Open, Pipe Gate, Vet, Pct, Rows-Plan ---- */
static void
spill_err_ctx(void *arg)
{
	const SpillWhere *w = arg;
	const int ec = geterrcode();
	if (ec == ERRCODE_CONFIGURATION_LIMIT_EXCEEDED || ec == ERRCODE_IO_ERROR || ec == ERRCODE_DISK_FULL)
		errcontext("partition %u of %u of the spill files of an aggregate scan; more work_mem spills less",
				   w->part, w->nparts);
}
SiftStatus sift_pg_spill_write(HostBufFile *file, uint32 part, uint32 nparts, const uint8 *data, size_t len, SiftErrBuf *err) {
	SpillWhere w = {part, nparts};
	ErrorContextCallback cb = {.callback = spill_err_ctx, .arg = &w, .previous = error_context_stack};
	SiftStatus status;

	error_context_stack = &cb;
	status = sift_host_buffile_write(file, data, len, err);
	error_context_stack = cb.previous;
	return status;
}
void sift_spill_put(SiftSpillSet *s, uint32 part, uint64 tag, const void *bytes, uint32 len) {
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	bool ci = false;
	SpillWhere w = {part, sift_rs_spill_nparts_of(s->rs)};
	ErrorContextCallback cb = {.callback = spill_err_ctx, .arg = &w, .previous = error_context_stack};
	error_context_stack = &cb;
	SIFT_RS_CALL(NULL, sift_rs_spill_put(s->rs, part, tag, bytes, len, &ci, &_sift_eb));
	error_context_stack = cb.previous, MemoryContextSwitchTo(old);
	if (ci)
		CHECK_FOR_INTERRUPTS();
}
bool sift_spill_get(SiftSpillSet *s, uint32 part, uint64 *tag, uint8 **buf, uint32 *cap, uint32 *len) {
	bool found = false, ci = false;
	SpillWhere w = {part, sift_rs_spill_nparts_of(s->rs)};
	ErrorContextCallback cb = {.callback = spill_err_ctx, .arg = &w, .previous = error_context_stack};
	error_context_stack = &cb;
	SIFT_RS_CALL(NULL, sift_rs_spill_get(s->rs, part, tag, buf, cap, len, &found, &ci, &_sift_eb));
	error_context_stack = cb.previous;
	if (ci)
		CHECK_FOR_INTERRUPTS();
	return found;
}
void sift_agg_pipe_gated(SiftAggPipe *p, const SiftAggPipeGate *g, void (*run)(void *), void *arg) {
	const SiftAggPipeGate *volatile outer = p->gate;
	p->gate = g;
	PG_TRY();
	{
		run(arg);
	}
	PG_FINALLY();
	{
		p->gate = outer;
	}
	PG_END_TRY();
}
static void pipe_run_cb(void *arg) { sift_agg_pipe_run(((const PipeRunCtx *)arg)->p, ((const PipeRunCtx *)arg)->fact, ((const PipeRunCtx *)arg)->bs); }
void sift_agg_pipe_run_gated(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, const SiftAggPipeGate *g) {
	PipeRunCtx r = {p, fact, bs};
	sift_agg_pipe_gated(p, g, pipe_run_cb, &r);
}
void sift_agg_vet_begin(SiftAggVet *v, Relation heap, Snapshot snap, SiftAggScanStats *stats) {
	*v = (SiftAggVet){.heap = heap,
					  .snap = snap,
					  .stats = stats,
					  .vm_blk = InvalidBlockNumber,
					  .fetch = sift_table_index_fetch_begin(heap),
					  .slot = table_slot_create(heap, NULL)};
}
void sift_agg_vet_end(SiftAggVet *v) { (BufferIsValid(v->vmbuf) ? ReleaseBuffer(v->vmbuf) : (void)0), ExecDropSingleTupleTableSlot(v->slot), table_index_fetch_end(v->fetch); }
bool sift_agg_vet_fetch_tid(IndexFetchTableData *fetch, Snapshot snap, TupleTableSlot *slot, uint64 addr) {
	ItemPointerData tid;
	bool again = false, dead = false;
	return sift_f2_tid_set(&tid, addr), table_index_fetch_tuple(fetch, &tid, snap, slot, &again, &dead);
}
bool sift_agg_vet_fetch(SiftAggVet *v, uint64 addr) { return sift_agg_vet_fetch_tid(v->fetch, v->snap, v->slot, addr); }
int64 sift_agg_offset_value(ExprState *offset, ExprContext *ec) {
	bool isn = true;
	int64 n = offset ? DatumGetInt64(ExecEvalExprSwitchContext(offset, ec, &isn)) : 0;
	if (!isn && n < 0)
		ereport(ERROR, (errcode(ERRCODE_INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE),
						errmsg("OFFSET must not be negative")));
	return isn ? 0 : n;
}
static void
dsm_init_shared_words(SiftAggParDsmHdr *h)
{
	BarrierInit(&h->phase_barrier, 0), pg_atomic_init_u32(&h->next_pid, 0), pg_atomic_init_u32(&h->keeper, 0),
		pg_atomic_init_u32(&h->final_emitter, 0), pg_atomic_init_u32(&h->escalated, 0),
		pg_atomic_init_u32(&h->overflow_risk, 0), pg_atomic_init_u32(&h->overflow_next_part, 0),
		pg_atomic_init_u32(&h->aborted, 0), pg_atomic_init_u64(&h->ring.total_recs, 0),
		pg_atomic_init_u64(&h->ring.total_bytes, 0);
	for (uint32 i = 0; h->strategy == SAGG_P_RADIX_UNGROUPED_DIST && i < h->n_dist; i++)
		pg_atomic_init_u64(sift_agg_par_dist_total(h, i), 0);
}
#ifdef SIFT_TESTING
static void dsm_admission_detach(dsm_segment *seg, Datum gate) { elog(LOG, "ADMIT %d %d detach seg=%u", DatumGetInt32(gate), MyProcPid, dsm_segment_handle(seg)); }
#endif
SiftAggParDsmHdr * sift_agg_par_dsm_init(void *raw, dsm_segment *seg, const SiftAggParShape *sh, const uint32 *granules) {
	SiftAggParDsmHdr *h = sift_agg_par_dsm_block(raw);
	const uint32 mc =
		sh->strategy != SAGG_P_ROWS ? Min(Max(sh->max_chunks, 1U), SIFT_RADIX_DSM_POOL_MAX_CHUNKS) : 0;
	Size shared, res;
	SiftParMemBudget *b;
	Assert(sh->strategy != SAGG_P_SERIAL && sh->n_dist <= SIFT_PAR_MAX_DIST);
	memset(h, 0, sizeof(*h)), sift_rs_agg_par_dsm_layout(sh, h),
		memset((char *)h + h->plain_off, 0, h->lookup_off - h->plain_off);
	h->magic = SIFT_AGG_PAR_DSM_MAGIC, h->strategy = (uint16)sh->strategy,
	h->nworkers_planned = (uint16)sh->nworkers, h->n_parts = sh->n_parts,
	h->n_staged_dead = sh->n_staged_dead, h->n_children = sh->n_children, h->n_aggs = sh->n_aggs,
	h->n_dist = sh->n_dist, h->radix_nparts = sh->radix_nparts, h->radix_max_chunks = mc,
	h->plain_slot_bytes = sh->plain_slot_bytes, h->seg_handle = dsm_segment_handle(seg),
	h->ring.max_chunks = mc;
	shared = h->total_bytes + SIFT_PAR_SHM_ALIGN + sh->prefix_bytes + sh->shared_bytes, b = &h->mem_budget,
	res = shared + sh->leader_bytes;
	SIFT_INVARIANT(
		sift_par_budget_init(b, sh->nworkers == 0 ? Max(sh->mem_budget, res) : sh->mem_budget, res),
		"the admitted aggregate layout fits its budget");
	b->leader_bytes = sh->leader_bytes, b->slots = sh->nworkers == 0 ? 0 : sh->consumers,
	b->slot_bytes = sh->nworkers == 0 ? 0
					: sh->strategy == SAGG_P_ROWS
						? sift_par_budget_worker_limit(b, b->slots, SIFT_PAR_MIN_SHARE_BYTES)
						: sift_agg_par_worker_budget(h);
	dsm_init_shared_words(h),
		sift_morsel_init(sift_agg_par_morsels(h), sh->n_parts, granules, (uint32)sh->nworkers + 1);
	if (sh->strategy != SAGG_P_ROWS)
		sift_par_coord_init_custom((char *)h + h->coord_off, seg, sh->radix_nparts, mc, sh->nworkers,
								   SIFT_PAR_LOCAL_GROUPS)
			->stage_cap = TYPEALIGN_DOWN(
			8, Max(SIFT_RADIX_STAGE_MIN, Min(SIFT_RADIX_STAGE, b->slot_bytes / 16 / sh->radix_nparts)));
#ifdef SIFT_TESTING
	if (sift_test_phase_gate) {
		on_dsm_detach(seg, dsm_admission_detach, Int32GetDatum(sift_test_phase_gate));
		elog(LOG,
			 "ADMIT %d %d layout seg=%u gen=%u plan=%u strategy=%u bound=" UINT64_FORMAT
			 " shared=%zu align=%zu header=%zu refs=%zu dead=%zu queue=%zu coord=%zu pool=" UINT64_FORMAT
			 " plain=%zu dist=%zu stats=%zu lookup=%zu",
			 sift_test_phase_gate, MyProcPid, h->seg_handle, h->rescan_gen, h->nworkers_planned, h->strategy,
			 h->mem_budget.total_budget, h->total_bytes + SIFT_PAR_SHM_ALIGN, (Size)SIFT_PAR_SHM_ALIGN,
			 h->parts_off, h->staged_dead_off - h->parts_off, h->morsel_off - h->staged_dead_off,
			 h->coord_off - h->morsel_off, h->plain_off - h->coord_off, (uint64)mc * SIFT_RADIX_CHUNK_SIZE,
			 h->dist_off - h->plain_off, h->stats_off - h->dist_off, h->lookup_off - h->stats_off,
			 h->total_bytes - h->lookup_off);
	}
#endif
	return h;
}
void sift_agg_par_dsm_reinit(SiftAggParDsmHdr *h, const uint32 *granules) {
	SiftParMemBudget *b = &h->mem_budget;
	SIFT_INVARIANT(sift_par_budget_reset(b), "the previous scan released its grants");
	b->slots = h->nworkers_planned + parallel_leader_participation, h->rescan_gen = b->generation;
	memset((char *)h + h->plain_off, 0, h->lookup_off - h->plain_off), dsm_init_shared_words(h),
		sift_morsel_init(sift_agg_par_morsels(h), h->n_parts, granules, (uint32)h->nworkers_planned + 1);
	if (h->strategy != SAGG_P_ROWS)
		sift_par_coord_reset(sift_agg_par_coord(h));
}

/* ---- 3. Leaf Callbacks, Helpers & Non-Throwing Query Dispatcher ---- */
void sift_r3_mcxt_reset(void *cx) { MemoryContextReset((MemoryContext)cx); }
void sift_r3_mcxt_delete(void *cx) { MemoryContextDelete((MemoryContext)cx); }
static bool r3_ps_next_cb(SiftAggSource *s, SiftAggBatch *out) {
	bool got = false;
	SIFT_RS_CALL(NULL, sift_rs_ps_next((void *)s, out, &got, &_sift_eb));
	return got;
}
static bool r3_ps_fetch_cb(SiftAggSource *s, uint64 tag, const AttrNumber *a, int n, Datum *v, bool *nl) {
	return (*((SiftAggSource **)((char *)s + sizeof(SiftAggSource))))
		->fetch(*((SiftAggSource **)((char *)s + sizeof(SiftAggSource))), tag, a, n, v, nl);
}
static void r3_ps_close_cb(SiftAggSource *s) { sift_rs_ps_close((void *)s); }
void sift_r3_ps_vtable(bool (**n)(SiftAggSource *, SiftAggBatch *), bool (**f)(SiftAggSource *, uint64, const AttrNumber *, int, Datum *, bool *), void (**c)(SiftAggSource *)) {
	*n = r3_ps_next_cb, *f = r3_ps_fetch_cb, *c = r3_ps_close_cb;
}
static Datum out_wide_num(const AggAcc *acc, int scale) {
	char out[96];
	if (acc_wide_fits_i128(acc))
		return sift_agg_scaled_numeric(acc_i128(acc), scale);
	return sift_rs_wide_acc_decimal(acc, scale, out),
		   DirectFunctionCall3(numeric_in, CStringGetDatum(out), ObjectIdGetDatum(InvalidOid),
							   Int32GetDatum(-1));
}
static Datum leaf_agg_datum_rest(const SiftAggGroup *g, const SiftAggCall *a, const AggAcc *acc, bool *isnull) {
	*isnull = false;
	if (group_is_gen(a))
		return agg_gen_datum(g->gen, (int)(a - g->spec->agg), (AggAcc *)acc, isnull);
	if (a->kind == SAGG_SUM || a->kind == SAGG_AVG || a->kind == SAGG_SUM_DISTINCT ||
		a->kind == SAGG_AVG_DISTINCT)
	{
		if (sift_agg_class(a->arg.typid) == SAGG_C_F64) {
			const int64 n = sift_agg_exact_float ? acc->n : fsum_count(acc),
						fm = sift_limit(float_sum_rows, SIFT_AGG_FSUM_MAX_ROWS);
			const double sum = sift_agg_exact_float ? acc_f64(acc) : fsum_value(acc);
			if ((*isnull = (n == 0)))
				return (Datum)0;
			if ((uint64)n >= (uint64)fm && !sift_agg_exact_float)
				ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE),
								errmsg("float8 sum over more than %lld rows", (long long)fm)));
			return (sift_agg_kind_base(a->kind) == SAGG_SUM && a->arg.typid == FLOAT4OID)
					   ? DirectFunctionCall1(dtof, Float8GetDatum(sum))
					   : Float8GetDatum(sift_agg_kind_base(a->kind) == SAGG_SUM ? sum
																				: (sum + 0.0) / (double)n);
		}
		if (group_sum_wide(a))
			return acc_wide_is_nan(acc)		   ? sift_agg_numeric_nan()
				   : (*isnull = (acc->n == 0)) ? (Datum)0
				   : sift_agg_kind_base(a->kind) == SAGG_AVG
					   ? DirectFunctionCall2(numeric_div, out_wide_num(acc, a->arg.scale),
											 NumericGetDatum(int64_to_numeric(acc->n)))
					   : out_wide_num(acc, a->arg.scale);
		if (acc_is_nan(a, acc))
			return sift_agg_numeric_nan();
		if ((*isnull = (acc->n == 0)))
			return (Datum)0;
		if (sift_agg_kind_base(a->kind) == SAGG_AVG)
			return DirectFunctionCall2(numeric_div, sift_agg_scaled_numeric(acc_i128(acc), a->arg.scale),
									   NumericGetDatum(int64_to_numeric(acc->n)));
		if (a->restype == INT8OID) {
			const SiftI128 s = acc_i128(acc);
			if ((s.hi == 0 && (int64)s.lo >= 0) || (s.hi == -1 && (int64)s.lo < 0))
				return Int64GetDatum((int64)s.lo);
			ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
		}
		return sift_agg_scaled_numeric(acc_i128(acc), a->arg.scale);
	}
	return acc_is_nan(a, acc)		   ? sift_agg_numeric_nan()
		   : (*isnull = (acc->n == 0)) ? (Datum)0
		   : a->arg.typid == FLOAT4OID ? sift_f4_datum(acc_f64(acc))
		   : a->arg.typid == FLOAT8OID ? Float8GetDatum(acc_f64(acc))
		   : a->arg.typid == NUMERICOID
			   ? sift_agg_scaled_numeric((SiftI128){.lo = acc->v0, .hi = (int64)acc->v0 < 0 ? -1 : 0},
										 a->arg.scale)
			   : group_int_datum(a->arg.typid, (int64)acc->v0);
}
/* ---- 4. Unified Throwing Leaf-Op Dispatcher ---- */

SiftStatus sift_pg_group_datum(void *ptr0, void *ptr1, void *ptr2, uint64 *value2, uint64 *value3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool nl = false;
		(*value2) = (uint64)leaf_agg_datum_rest(ptr0, ptr1, ptr2, &nl);
		(*value3) = nl;
	); }

SiftStatus sift_pg_dist_callback(void *ptr0, void *ptr1, void *ptr2, uint64 value1, uint64 value2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tslot_offer(ptr0, ptr1, value1 != 0, ptr2, (uint32)value2, NULL, NULL)); }
/* ---- 5. Two-Hash Spilled Join & Filter/Derive ---- */
void sift_two_hash_join_spilled(TwoHash *h, TupleDesc cd, SiftTwoPairFn emit, void *arg) {
	TupleTableSlot *volatile cs = cd ? MakeSingleTupleTableSlot(cd, &TTSOpsMinimalTuple) : NULL;
	TupleTableSlot *volatile ns = ((R3TwoHash *)h)->left && cd
									  ? ExecStoreAllNullTuple(MakeSingleTupleTableSlot(cd, &TTSOpsVirtual))
									  : NULL;
	PG_TRY();
	{
		SIFT_RS_CALL(NULL, sift_rs_two_hash_join_spilled(h, cs, ns, emit, arg, &_sift_eb));
	}
	PG_FINALLY();
	{
		if (ns)
			ExecDropSingleTupleTableSlot(ns);
		if (cs)
			ExecDropSingleTupleTableSlot(cs);
	}
	PG_END_TRY();
}

/* ---- 6. Core-B Leaf Primitives, OSA Round, Col-Scan CB, Core & Explain Dispatchers ---- */
typedef struct VexprExtReq {
	MemoryContext cxt, *batch_cxt;
	SiftVec *d;
	uint64 *valid;
	const SiftVec *src_a, *src_b, *reg_a, *reg_b;
	SiftVec *regs;
	bool *own;
	uint64 (*valid_all)[SIFT_VEC_WORDS];
	uint8 *bufs, *scratch;
	size_t reg_bytes;
	const SiftVecOp *op;
	const uint64 *act_v;
	uint64 *dst_v, *dst_k;
	const uint64 *chk;
	Fail *fail;
	uint32 act;
	uint16 n;
} VexprExtReq;
typedef struct ExplainStateSnap {
	const SiftAggSpec *spec;
	const SiftAggScanStats *stats;
	void *fallback, *par, *rows, *topk, *group, *order, *star;
	uint64 budget_total, budget_peak;
	const uint64 *comp_peak;
	TupleDesc source0_desc;
	const SiftAggSpec *source0_spec;
	int nsources, eflags;
	uint32 star_passes, star_shared;
	bool star_multipass, analyze, verbose, par_ran;
	uint64 par_heap_reread_rows, par_topk_dropped;
} ExplainStateSnap;

extern void sift_agg_explain_group_keys(CustomScanState *css, List *anc, const SiftAggSpec *sp,
										ExplainState *es),
	sift_agg_explain_sets(const SiftAggSpec *sp, ExplainState *es),
	sift_agg_explain_topn_groups(const SiftAggSpec *sp, ExplainState *es),
	sift_agg_explain_pushed_aggs(CustomScanState *css, List *anc, ExplainState *es),
	sift_agg_explain_rows_counted(const SiftAggSpec *sp, ExplainState *es),
	sift_agg_explain_groups(const SiftAggSpec *sp, const SiftAggOrder *o, uint64 g, ExplainState *es),
	sift_agg_explain_lookup_joins(CustomScanState *css, const SiftAggExt *x, uint64 r, ExplainState *es),
	sift_agg_explain_reads(const SiftAggSpec *sp, Relation h, Relation ix, ExplainState *es),
	sift_agg_rows_explain(ExplainState *es, const SiftAggSpec *sp);
#include "postgres/callbacks/exec.h"
bool sift_par_host_ordering_desc(Oid sortop) {
	bool volatile desc = false;
	SIFT_PG_TRY_QUIET();
	{
		Oid of, oi;
		SiftCmpStrategy cs;
		get_ordering_op_properties(sortop, &of, &oi, &cs), desc = (cs == SIFT_CMP_GT);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
	return desc;
}
int sift_pg_qual_var_count(List *iq, List *vq) {
	int volatile cnt = 0;
	SIFT_PG_TRY_QUIET();
	{
		Bitmapset *atts = NULL;
		foreach_node (Var, v, pull_var_clause((Node *)list_concat_copy(iq, vq), PVC_RECURSE_PLACEHOLDERS))
			atts = bms_add_member(atts, v->varattno - FirstLowInvalidHeapAttributeNumber);
		cnt = bms_num_members(atts);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
	return cnt;
}
static double
osa_sample_col(bool arr, double frac, int n, int z, double lo, double hi)
{
	ExprContext *ec = CreateStandaloneExprContext();
	MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
	SortGroupClause ord = {.type = T_SortGroupClause,
						   .tleSortGroupRef = 1,
						   .sortop = Float8LessOperator,
						   .eqop = get_equality_op_for_ordering_op(Float8LessOperator, NULL)};
	TargetEntry *in = makeTargetEntry(
		(Expr *)makeConst(FLOAT8OID, -1, InvalidOid, sizeof(double), 0, true, FLOAT8PASSBYVAL), 1, NULL,
		false);
	Aggref ref = {.xpr.type = T_Aggref, .args = list_make1(in), .aggorder = list_make1(&ord)};
	AggStatePerTransData pt = {.aggref = &ref};
	AggStatePerAggData pa = {.aggref = &ref};
	AggState as = {.ss.ps.type = T_AggState, .curaggcontext = ec, .curpertrans = &pt};
	FmgrInfo fn;
	LOCAL_FCINFO(fc, 3);
	Datum st = 0, fr = Float8GetDatum(frac), res;
	double val;
	in->ressortgroupref = 1, fmgr_info(F_ORDERED_SET_TRANSITION, &fn);
	InitFunctionCallInfoData(*fc, &fn, 2, InvalidOid, (Node *)&as, NULL);
	for (int i = 0; i < n; i++)
		fc->args[0] = (NullableDatum){st, i == 0},
		fc->args[1] = (NullableDatum){Float8GetDatum(i < z ? lo : hi), false}, st = FunctionCallInvoke(fc);
	as.curpertrans = NULL, as.curperagg = &pa,
	fmgr_info(arr ? F_PERCENTILE_CONT_FLOAT8_MULTI_FINAL : F_PERCENTILE_CONT_FLOAT8_FINAL, &fn);
	InitFunctionCallInfoData(*fc, &fn, 3, InvalidOid, (Node *)&as, NULL);
	fc->args[0] = (NullableDatum){st, false},
	fc->args[1] = (NullableDatum){arr ? PointerGetDatum(sift_construct_float8_array(&fr, 1)) : fr, false},
	fc->args[2] = (NullableDatum){0, true};
	res = FunctionCallInvoke(fc),
	val = arr ? ((const double *)ARR_DATA_PTR(DatumGetArrayTypeP(res)))[0] : DatumGetFloat8(res);
	return MemoryContextSwitchTo(old), FreeExprContext(ec, true), val;
}
SiftStatus sift_osa_sample(bool arr, double frac, int n, int zeros, double lo, double hi, double *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = osa_sample_col(arr, frac, n, zeros, lo, hi)); }
SiftStatus sift_osa_accum(double *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum s3[3] = {Float8GetDatum(2.0), Float8GetDatum(2000000000.014), Float8GetDatum(0.0)};
		*out = ((const double *)ARR_DATA_PTR(DatumGetArrayTypeP(
			DirectFunctionCall2(float8_accum, PointerGetDatum(sift_construct_float8_array(s3, 3)),
								Float8GetDatum(1000000000.001)))))[2];
	); }
int
sift_col_position(const IndexOptInfo *ix, AttrNumber att)
{
	for (int k = ix->nkeycolumns - 1; att > 0 && k >= 0; k--)
		if (ix->indexkeys[k] == att)
			return k;
	return -1;
}
SiftStatus sift_col_member(const IndexOptInfo *ix, size_t k, Oid oid, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = op_in_opfamily(oid, ix->opfamily[k])); }
SiftStatus sift_col_equality(const IndexOptInfo *ix, size_t k, Oid oid, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = OidIsValid(get_opfamily_member(ix->opfamily[k], oid, oid, BTEqualStrategyNumber))); }
SiftStatus sift_col_commute(Oid oid, Oid *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = get_commutator(oid)); }
SiftStatus sift_col_references(PlannerInfo *root, Node *expr, Index relid, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = bms_is_member(relid, pull_varnos(root, expr))); }
uint64 sift_col_row_args(const RowCompareExpr *rc, uint64 *ops) {
	*ops = SIFT_U64_PTR(rc->opnos);
	return SIFT_U64_PTR(rc->largs);
}
uint64 sift_col_array_args(const ScalarArrayOpExpr *sa, bool *use_or, Oid *oid) {
	*use_or = sa->useOr;
	*oid = sa->opno;
	return SIFT_U64_PTR(sa->args);
}
SiftHll *
sift_host_approx_ensure_acc(AggGenAgg *ga, AggAcc *acc)
{
	SiftHll *h = MemoryContextAlloc(ga->cx->ecxt_per_tuple_memory, sizeof(SiftHll));
	return sift_hll_init(h, ga->cx->ecxt_per_tuple_memory), acc->v0 = (uint64)PointerGetDatum(h),
															acc->n = AGGGEN_INIT, h;
}
Oid sift_host_approx_arg0_typid(const AggGenAgg *ga) { return ga->col[ga->arg[0].col].typid; }
static MemoryContext vx_bcxt(MemoryContext cxt, MemoryContext *bcxt) { return *bcxt ? *bcxt : (*bcxt = AllocSetContextCreate(cxt, "sift vexpr batch", ALLOCSET_SMALL_SIZES)); }
void sift_cb_raise_ed(void *ed, bool rethrow) { rethrow ? sift_error_rethrow(ed) : sift_error_throw(ed); }
void sift_vector_arithmetic(VexprExtReq *r) {
	const SiftVecOp *vo = r->op;

	vx_ext_num_arith(vx_bcxt(r->cxt, r->batch_cxt), r->d, r->valid, r->src_a, r->src_b, (SiftVecOpCode)vo->op,
					 r->chk, r->n, r->fail);
}

void sift_vector_cast(VexprExtReq *r) {
	const SiftVecOp *vo = r->op;

	vx_ext_cast_to_datum(vx_bcxt(r->cxt, r->batch_cxt), r->d, r->src_a, (SiftVecType)vo->type, vo->aux,
						 r->chk, r->n);
}

void sift_vector_numeric(VexprExtReq *r) {
	const SiftVecOp *vo = r->op;

	vx_ext_cmp_numeric(r->reg_a, r->reg_b, (SiftCmpOp)vo->aux, r->act_v, r->n, r->dst_v);
}

void sift_vector_string(VexprExtReq *r) {
	const SiftVecOp *vo = r->op;

	vx_ext_cmp_str(r->reg_a, r->reg_b, vo->ext, (vo->flags & VOP_FLAG_CONST_B) != 0, (SiftCmpOp)vo->aux,
				   vo->collid, r->act_v, r->n, r->dst_v);
}

void sift_vector_run(VexprExtReq *r) {
	const SiftVecOp *vo = r->op;

	vx_ext_op_run(vx_bcxt(r->cxt, r->batch_cxt), r->regs, r->own, r->valid_all, r->bufs, r->scratch,
				  r->reg_bytes, vo, r->act_v, r->n, vo->op == VOP_STR_MATCH ? r->dst_v : NULL,
				  vo->op == VOP_STR_MATCH ? r->dst_k : NULL, r->fail);
}

void sift_explain_snapshot(SiftAggState *as, ExplainState *es, ExplainStateSnap *snap) {
	SiftAggParSummary ps = {0};
	if (es->analyze && as->par)
		sift_agg_par_node_summary(as->par, &ps);
	*snap = (ExplainStateSnap){
		as->spec,
		&as->stats,
		as->fallback,
		as->par,
		as->rows,
		as->topk,
		as->group,
		as->order,
		as->star,
		as->exec_budget ? as->exec_budget->total : 0,
		as->exec_budget ? as->exec_budget->peak_total : 0,
		as->exec_budget ? as->exec_budget->comp_peak : NULL,
		as->nsources > 0 ? RelationGetDescr(as->sources[0].index ? as->sources[0].index : as->sources[0].heap)
						 : NULL,
		as->nsources > 0 ? as->sources[0].spec : NULL,
		as->nsources,
		as->eflags,
		as->star_passes,
		as->star_shared,
		as->star_multipass,
		es->analyze,
		es->verbose,
		ps.ran,
		ps.heap_reread_rows,
		ps.topk_dropped};
}

void sift_explain_member(const SiftAggSpec *sp, TupleDesc desc, int index, const char **name, List **path, const char **type) {
	const SiftAggCol col = sift_agg_member_col(sp, sift_agg_member_vatt(index, false));

	*name = NameStr(TupleDescAttr(desc, col.attno - 1)->attname);
	*path = sift_agg_member_path(sp, index);
	*type = format_type_be(col.typid);
}

const char * sift_explain_string(const String *str) { return str->sval; }

const char * sift_explain_attribute(TupleDesc desc, int index) { return NameStr(TupleDescAttr(desc, index)->attname); }

void sift_explain_sources(SiftAggState *as, ExplainState *es) {
	if (as->nsources > 0)
		sift_agg_explain_reads(as->sources[0].spec, as->sources[0].heap, as->sources[0].index, es);
	if (as->spec->rows)
		sift_agg_rows_explain(es, as->spec);
}

void sift_explain_aggregates(SiftAggState *as, List *ancestors, ExplainState *es) {
	sift_agg_explain_group_keys(&as->css, ancestors, sift_agg_spec_of_source(as->spec, 0), es);
	sift_agg_explain_sets(as->spec, es);
	if (as->spec->topk > 0)
		sift_agg_explain_topn_groups(as->spec, es);
	sift_agg_explain_pushed_aggs(&as->css, ancestors, es);
	if (es->verbose && !as->star_multipass)
		sift_agg_explain_rows_counted(as->spec, es);
}

void sift_explain_group_stats(SiftAggState *as, ExplainState *es, uint64 spills) {
	sift_agg_fuse_explain(&as->arm, es);
	sift_agg_explain_groups(as->spec, as->order, spills, es);
	sift_agg_explain_dist_sweep(&as->stats, es);
	if (as->spec->ext && as->spec->ext->ndims > 0) {
		if (es->verbose)
			ExplainPropertyInteger("Lookup Relation Count", NULL, as->spec->ext->ndims, es);
		sift_agg_explain_lookup_joins(&as->css, as->spec->ext,
									  as->par ? sift_agg_par_node_lookup_rows(as->par) : 0, es);
	}
}

void sift_explain_devices(SiftAggState *as, ExplainState *es, const SiftAggFoundStats *found) {
	if (found)
		sift_agg_found_explain(found, es);
	sift_agg_gpu_explain(&as->gpu, es);
}

/* check-memory: allow-allocs statement/planner/scan leaf primitives only */


static inline void sift_agg_release_src_cx(SiftAggSource **src, MemoryContext *cx) {
	if (*src != NULL) {
		(*src)->close(*src);
		*src = NULL;
	}
	if (*cx != NULL) {
		MemoryContextDelete(*cx);
		*cx = NULL;
	}
}

typedef struct SipEmitReq {
	AttrNumber *attnos;
	Datum *fvals;
	bool *fnull;
	int *slots;
	SiftAggInCol *cols;
	uint64 *fetches;
	int nattrs;
} SipEmitReq;
typedef struct RsCScanState {
	CustomScanState css;
	void *rs;
} RsCScanState;

static bool has_exec_param_w(Node *n, void *ctx) { return n != NULL && ((IsA(n, Param) && ((const Param *)n)->paramkind != PARAM_EXTERN) || expression_tree_walker(n, has_exec_param_w, ctx)); }
void sift_scan_pg_fallback(SiftAggState *state) {
	const CustomScan *plan = (const CustomScan *)state->css.ss.ps.plan;
	if (state->par != NULL || state->spec->ext != NULL) {
		if (state->pg_fallback == NULL)
			state->pg_fallback =
				ExecInitNode(llast(plan->custom_plans), state->css.ss.ps.state, state->eflags);
		state->fallback = state->pg_fallback;
	}
	else {
		if (state->css.custom_ps == NIL)
			state->css.custom_ps =
				list_make1(ExecInitNode(llast(plan->custom_plans), state->css.ss.ps.state, state->eflags));
		state->fallback = linitial(state->css.custom_ps);
	}
}

void
sift_scan_pg_detach(PlanState *ps)
{
	while (ps != NULL && IsA(ps, SubqueryScanState))
		ps = ((SubqueryScanState *)ps)->subplan;
	if (ps != NULL && IsA(ps, NestLoopState) && outerPlanState(ps) != NULL &&
		IsA(outerPlanState(ps), CustomScanState) &&
		sift_has_agg_spec((const CustomScan *)outerPlanState(ps)->plan))
		((SiftAggState *)outerPlanState(ps))->arm.detached = true;
}
uint64 sift_scan_pg_relation(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte, Index *id, List **quals) {
	Bitmapset *attrs = NULL;
	int first;
	foreach_node (RestrictInfo, r, rel->baserestrictinfo)
	{
		pull_varattnos((Node *)r->clause, rel->relid, &attrs);
	}
	pull_varattnos((Node *)rel->reltarget->exprs, rel->relid, &attrs);
	first = bms_next_member(attrs, -1);
	*id = rel->relid;
	*quals = rel->baserestrictinfo;
	return (uint64)sift_enable_agg | ((uint64)sift_enable_col_scan << 1) | ((uint64)enable_indexscan << 2) |
		   ((uint64)sift_planning_without_sift_agg << 3) | ((uint64)(rte->rtekind == RTE_RELATION) << 4) |
		   ((uint64)(rel->reloptkind == RELOPT_BASEREL) << 5) |
		   ((uint64)(rel->baserestrictinfo != NIL) << 6) |
		   ((uint64)(root->rowMarks != NIL || root->parse->rowMarks != NIL) << 7) |
		   ((uint64)(root->parse->resultRelation == rel->relid) << 8) |
		   ((uint64)(root->parse->hasAggs || root->parse->groupClause != NIL ||
					 root->parse->groupingSets != NIL || root->parse->distinctClause != NIL)
			<< 9) |
		   ((uint64)sift_agg_base_rel_ok(root, rel) << 10) |
		   ((uint64)(first >= 0 && first < -FirstLowInvalidHeapAttributeNumber) << 11);
}
bool sift_scan_pg_clause(PlannerInfo *root, RestrictInfo *ri, SiftAggInput *input, const SiftAggInput *source, Index id, Expr **clause, Node **batch) {
	SiftAggVexpr vx;
	SiftAggInput probe = *input;
	if (ri->pseudoconstant || ri->security_level || contain_volatile_functions((Node *)ri->clause) ||
		contain_subplans((Node *)ri->clause) || has_exec_param_w((Node *)ri->clause, NULL) ||
		agg_node_may_raise((Node *)ri->clause))
		return false;
	*clause = ri->clause;
	if (sift_agg_vexpr_quals(CurrentMemoryContext, list_make1(ri->clause), id, NULL, &probe, &vx)) {
		*input = probe;
		return true;
	}
	*batch = copyObject((Node *)ri->clause);
	ChangeVarNodes(*batch, id, SIFT_AGG_BQ_RELID, 0);
	return sift_agg_bq_plan_ok(root, source, (Expr *)*batch);
}
int sift_scan_pg_value(SiftAggInput *input, Index relid, AttrNumber att, Oid typid, int typmod, Oid collid) { return sift_agg_input_add_value(input, makeVar(relid, att, typid, typmod, collid, 0)); }

AttrNumber *
sift_scan_pg_attrs(RelOptInfo *rel, Oid heapoid, int *count)
{
	Relation heap = table_open(heapoid, NoLock);
	AttrNumber *atts = palloc_array(AttrNumber, Max(RelationGetNumberOfAttributes(heap), 1));
	*count = sift_agg_sip_read_attrs(
		heap, list_make2(rel->reltarget->exprs, extract_actual_clauses(rel->baserestrictinfo, false)),
		rel->relid, atts);
	table_close(heap, NoLock);
	return atts;
}
void sift_scan_pg_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *src, List *quals, List *pushed, bool cover, double *c) {
	if (cover)
		sift_agg_scan_price(root, rel, src->ix, 0, quals, &c[0], &c[1]);
	else {
		PathTarget empty = {.exprs = NIL};
		RelOptInfo filt = *rel;
		filt.reltarget = &empty;
		c[10] = list_length(pushed) == list_length(rel->baserestrictinfo)
					? rel->rows
					: clamp_row_est(rel->tuples *
									clauselist_selectivity(root, pushed, rel->relid, JOIN_INNER, NULL));
		sift_agg_scan_price(root, &filt, src->ix, 0, quals, &c[0], &c[1]);
		get_tablespace_page_costs(rel->reltablespace, &c[13], NULL);
		c[11] = sift_agg_fetch_cost(false);
		c[12] = sift_agg_cold_share(rel->pages);
	}
	c[2] = rel->reltarget->cost.startup;
	c[3] = rel->reltarget->cost.per_tuple;
	c[4] = rel->baserestrictcost.startup;
	c[5] = rel->baserestrictcost.per_tuple;
	c[6] = cpu_tuple_cost;
	c[7] = cpu_operator_cost;
	c[8] = rel->rows;
	c[9] = (double)rel->pages;
}
void sift_scan_pg_add(RelOptInfo *rel, Oid oid, Index id, bool cover, List *vector, List *batch, double startup, double total) {
	sift_agg_add_path(rel, &sift_agg_col_scan_path_methods, startup, total, rel->rows, NIL,
					  list_make3(list_make3_int((int)oid, (int)id, (int)cover), vector, batch), NIL);
}
Plan * sift_scan_pg_plan(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses) {
	CustomScan *scan =
		sift_agg_sip_plan_init(rel, best, tlist, clauses, &sift_agg_col_scan_plan_methods, 1, 2);
	if (best->custom_private != NIL && linitial(best->custom_private) != NIL)
		root->glob->relationOids =
			lappend_oid(root->glob->relationOids, (Oid)linitial_int(linitial(best->custom_private)));
	return &scan->scan.plan;
}
MemoryContext sift_scan_pg_begin(RsCScanState *cs, EState *estate, List **priv, AttrNumber **atts, int *count, Datum **values, bool **nulls) {
	const CustomScan *plan = (const CustomScan *)cs->css.ss.ps.plan;
	sift_agg_sip_begin_attrs(cs->css.ss.ss_currentRelation, plan, atts, count, values, nulls);
	*priv = plan->custom_private;
	return estate->es_query_cxt;
}

MemoryContext
sift_scan_pg_open(RsCScanState *cs, SiftAggInput *input, List *vector, Node *raw, Oid indexoid, Index relid,
				  List **batch, SiftAggVexpr **expr, Oid *heapoid)
{
	EState *estate = cs->css.ss.ps.state;
	Relation source = sift_agg_source_open(indexoid, false, AccessShareLock, input);
	MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift col scan");
	sift_agg_source_enter(source, false, estate->es_snapshot);
	sift_agg_source_close(source, false, NoLock);
	if (raw) {
		MemoryContext old = MemoryContextSwitchTo(cx);
		*batch = (List *)sift_agg_bind_param_node(raw, estate->es_param_list_info);
		MemoryContextSwitchTo(old);
	}
	if (vector) {
		*expr = MemoryContextAllocZero(cx, sizeof(SiftAggVexpr));
		SIFT_INVARIANT(sift_agg_vexpr_quals(cx, vector, relid, estate->es_param_list_info, input, *expr),
					   "columnar scan vexpr quals of index %u failed to compile", indexoid);
	}
	*heapoid = RelationGetRelid(cs->css.ss.ss_currentRelation);
	sift_agg_input_bind(input, estate);
	return cx;
}
TupleTableSlot * sift_scan_pg_emit(RsCScanState *cs, SipEmitReq *req, SiftAggSource *src, SiftAggBatch *batch, uint16 *pos) {
	return sift_agg_sip_emit_row(cs->css.ss.ss_ScanTupleSlot, src, batch, pos, req->attnos, req->nattrs,
								 req->fvals, req->fnull, req->slots, req->cols,
								 cs->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory, req->fetches);
}
void sift_scan_pg_release(SiftAggSource **src, MemoryContext *ctx, CustomScanState *node, bool rescan) {
	sift_agg_release_src_cx(src, ctx);
	if (rescan)
		sift_cscan_rescan(node);
}

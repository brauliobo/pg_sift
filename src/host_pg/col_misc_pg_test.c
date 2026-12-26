/*
 * src/host_pg/col_misc_pg_test.c - Thin SIFT_TESTING SQL trampolines, worker/GUC hooks,
 * and flat SIFT_HOST_TRY PG leaf dispatcher for Format 1 / col tests.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#ifndef SIFT_TESTING
typedef int sift_col_misc_pg_test_empty_tu;
#else
#include "access/visibilitymap.h"
#include "agg/engine.h"
#include "col/f1/maint/int.h"
#include "col/f1/order/bound.h"
#undef corrupt
#include "col/f1/seg/int.h"
#include "col/f1/wbuf/int.h"
#include "core/f1/store/test_int.h"
#include "core/subxact.h"
#include "host_pg/ffi_pg.h"
#include "storage/lock.h"
#include "table/f1/reader.h"
#include "utils/ruleutils.h"
#include "utils/uuid.h"
#undef SIFT_DV_BITMAP
#include "core/f1/tomb/dv.h"

#define KEY_SHARED UINT64CONST(0x5352504152)
#define PAR_KEYS 64
#define PAR_RUN 1
#define WAIT_KEY 0x51F7

static char *open_stats_unused;
static const char *show_open_stats(void) { return sift_test_col_open_stats; }
extern int64 sift_test_eq_sel_cnt;
extern SiftStatus sift_rs_col_test_gucs(SiftErrBuf *eb);
extern void sift_test_par_count_rows(void *arg, const SiftBatchSel *bs, SiftVec *const *kv, SiftVec *const *av);
PGDLLEXPORT void sift_store_par_test_worker(dsm_segment *seg, shm_toc *toc);

void sift_col_test_gucs(void) {
	sift_col_btree_test_gucs();
	CF_CALL(NULL, sift_rs_col_test_gucs(&_sift_eb));
}
void sift_col_test_inval(Relation idx) {
	if (!sift_test_col_rel_inval || idx->rd_refcnt == 0)
		return;
	sift_col_rel_poison(sift_col_rel(idx));
	if (idx->rd_options) {
		Size sz = VARSIZE(idx->rd_options);
		(void) (pfree(idx->rd_options), (idx->rd_options = NULL), memset(MemoryContextAlloc(CacheMemoryContext, sz), 0x7f, sz));
	}
	RelationCacheInvalidateEntry(RelationGetRelid(idx));
}
const char *sift_cpg_errdata_msg(const void *edata) { return ((const ErrorData *) edata)->message; }
int64 sift_cpg_shred_kern_run(int w, const uint8 *st, const int64 *v, const uint32 *end, uint32 np, uint32 n, uint32 *cnt, uint64 *nl, uint64 *ov, uint32 *par, int64 *mni, int64 *mxi, double *mnf, double *mxf) {
	return w == 0 ? (sift_shred_kern->state_counts(st, n, cnt), cnt[2]) : w == 1 ? (sift_shred_kern->state_bits(st, n, nl, ov), (int64) (nl[0] & 1)) : w == 2 ? sift_shred_kern->minmax_i64(st, v, n, mni, mxi) : w == 3 ? sift_shred_kern->minmax_f64(st, (const double *) v, n, mnf, mxf) : (sift_colk->expand_parents(end, np, par), par[0]);
}
SiftStatus sift_cpg_f1t_rows_within(SiftColSegment *seg, const SiftBound *lo, const SiftBound *hi, bool *ok, SiftErrBuf *eb) { CF_TRY(eb, *ok = sift_colk_rows_within(seg, lo, hi)); }
SiftStatus sift_cpg_f1t_pred_text_cb(Oid rel, void *pred_p, bool *isnull, Datum *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = (*isnull = ((List *) pred_p) == NIL) ? (Datum) 0 : CStringGetTextDatum(deparse_expression((Node *) make_ands_explicit((List *) pred_p), deparse_context_for(get_rel_name(rel), rel), false, false)));
}
static Datum f1t_sql(int32 id, FunctionCallInfo fcinfo) {
	Datum out = 0;
	bool isnull = false;
	SIFT_RS_CALL(NULL, sift_rs_f1_test_sql(id, fcinfo, &out, &isnull, &_sift_eb));
	if (isnull)
		PG_RETURN_NULL();
	return out;
}
#define F1T_D(fn, id) \
	PG_FUNCTION_INFO_V1(fn); \
	Datum fn(PG_FUNCTION_ARGS) { return f1t_sql((id), fcinfo); }

F1T_D(sift_test_eq_sel_calls, 0)
F1T_D(sift_test_vet_offsets, 1)
F1T_D(sift_test_gorder_decoded, 2)
F1T_D(sift_test_gorder_answered, 3)
F1T_D(sift_test_key_sorts, 4)
F1T_D(sift_test_col_log_hidden, 5)
F1T_D(sift_test_hf_taken, 6)
F1T_D(sift_test_hf_pages_asked, 7)
F1T_D(sift_test_col_segments_opened, 8)
F1T_D(sift_test_col_dead_segments, 9)
F1T_D(sift_test_probe_dead, 10)
F1T_D(sift_test_hf_block_hits, 11)
F1T_D(sift_test_catalog_memos, 12)
F1T_D(sift_test_col_cut_probes, 13)
F1T_D(sift_test_col_cut_sort_rows, 14)
F1T_D(sift_test_col_cut_sort_disk_kb, 15)
F1T_D(sift_test_col_cut_sort_cut, 16)
F1T_D(sift_test_col_fold_counts, 17)
F1T_D(sift_test_col_mem_encodes, 18)
F1T_D(sift_test_col_segment_keys, 20)
F1T_D(sift_test_col_cuts, 21)
F1T_D(sift_test_col_mirror, 22)
F1T_D(sift_test_col_dict_tsig, 23)
F1T_D(sift_test_col_dict_count, 24)
F1T_D(sift_test_col_unit_of_block, 25)
F1T_D(sift_test_col_gorder, 26)
F1T_D(sift_test_col_scope_stamps, 27)
F1T_D(sift_test_col_scope_journal_stamps, 28)
F1T_D(sift_test_col_conn_stamps, 29)
F1T_D(sift_test_col_formats, 30)
F1T_D(sift_test_col_cube_damage, 31)
F1T_D(sift_test_col_damage, 32)
F1T_D(sift_test_col_set_damage, 33)
F1T_D(sift_test_col_run_damage, 34)
F1T_D(sift_test_col_super_damage, 35)
F1T_D(sift_test_col_run_file_damage, 36)
F1T_D(sift_test_col_set_file_damage, 37)
F1T_D(sift_test_col_ktab_file_damage, 38)
F1T_D(sift_test_col_point_file_damage, 39)
F1T_D(sift_test_col_tids, 41)
F1T_D(sift_test_col_zones, 42)
F1T_D(sift_test_col_types, 43)
F1T_D(sift_test_col_pagg_fold, 44)
F1T_D(sift_test_col_zone_flags, 45)
F1T_D(sift_test_col_read, 46)
F1T_D(sift_test_col_counters, 47)
F1T_D(sift_test_col_pre_stats, 48)
F1T_D(sift_test_leaf_fold, 49)
F1T_D(sift_test_col_pre_folds, 50)
F1T_D(sift_test_dyn_jsonb_roundtrip, 51)
F1T_D(sift_test_shred, 52)
F1T_D(sift_test_shred_count, 53)
F1T_D(sift_test_shred_payloads, 54)
F1T_D(sift_test_shred_recheck, 55)
F1T_D(sift_test_shred_summary, 56)
F1T_D(sift_test_shred_kern_rate, 57)
F1T_D(sift_test_f2_framed_chunks, 58)
F1T_D(sift_test_s55_granule_point, 59)
F1T_D(sift_test_store_agg, 60)
F1T_D(sift_test_store_dict, 61)
F1T_D(sift_test_simd_detected, 62)
F1T_D(sift_test_row_key_bytes, 63)
F1T_D(sift_test_option_syntax_bytes, 64)
F1T_D(sift_test_unit_room_failure, 65)
F1T_D(sift_test_col_dict_cache, 66)
F1T_D(sift_test_col_dict_pinned, 67)
F1T_D(sift_test_col_stream_dicts, 68)
F1T_D(sift_test_scope_exact, 69)
F1T_D(sift_test_col_leaf_stats, 70)
F1T_D(sift_test_col_part_bounds, 71)
F1T_D(sift_test_col_part_shift, 72)
F1T_D(sift_test_col_cut_near, 73)
F1T_D(sift_test_col_part_damage, 74)
F1T_D(sift_test_col_adopt, 75)
F1T_D(sift_test_col_cut_sorts_reset, 76)
F1T_D(sift_test_seg_flip, 77)
F1T_D(sift_test_eq_sel, 78)
F1T_D(sift_test_vis_counts, 79)
F1T_D(sift_test_member_hash, 80)
F1T_D(sift_test_scope_expand, 81)
F1T_D(sift_test_col_scope_entries, 82)
F1T_D(sift_test_col_scope_filled, 83)
F1T_D(sift_test_col_scope_floor, 84)
F1T_D(sift_test_col_scope_unfill, 85)
F1T_D(sift_test_in_scope, 86)
F1T_D(sift_test_in_scope_set, 87)
F1T_D(sift_test_scope_legs, 88)
F1T_D(sift_test_scope_preagg_kept, 89)
F1T_D(sift_test_scope_take, 90)
F1T_D(sift_test_scope_price, 91)
F1T_D(sift_test_scope_journal_changes, 92)
F1T_D(sift_test_scope_vouch, 93)
F1T_D(sift_test_scope_stamps, 94)
F1T_D(sift_test_scope_journals_open, 95)
F1T_D(sift_test_scope_refresh, 96)
F1T_D(sift_test_scope_paid, 97)
F1T_D(sift_test_scope_balance, 98)
F1T_D(sift_test_scope_paid_flush, 99)
F1T_D(sift_test_col_log_create, 100)
F1T_D(sift_test_col_fold_marks, 101)
F1T_D(sift_test_col_relocate, 102)
F1T_D(sift_test_col_marks_paid, 103)
F1T_D(sift_test_col_fold_due, 104)
F1T_D(sift_test_col_log_append, 105)
F1T_D(sift_test_col_log_entries, 106)
F1T_D(sift_test_col_log_records, 107)
F1T_D(sift_test_col_log_format, 108)
F1T_D(sift_test_col_log_cache, 109)
F1T_D(sift_test_tomb_header, 110)
F1T_D(sift_test_log_chan, 111)
F1T_D(sift_test_xid_state, 112)
F1T_D(sift_test_col_unit_tombs, 113)
F1T_D(sift_test_conn_enable, 114)
F1T_D(sift_test_conn_connect, 115)
F1T_D(sift_test_conn_take, 116)
F1T_D(sift_test_conn_changed, 117)
F1T_D(sift_test_conn_gen, 118)
F1T_D(sift_test_conn_inserted_since, 119)
F1T_D(sift_test_col_wbuf_prepare, 121)
F1T_D(sift_test_col_wbuf_append, 122)
F1T_D(sift_test_col_wbuf_torn, 123)
F1T_D(sift_test_col_wbuf_long, 124)
F1T_D(sift_test_col_wbuf_rows, 125)
F1T_D(sift_test_col_wbuf_batches, 126)
F1T_D(sift_test_col_wbuf_keyed, 127)
F1T_D(sift_test_col_wbuf_pages, 128)
F1T_D(sift_test_col_dir_version, 129)
F1T_D(sift_test_col_gkept_stats, 130)
F1T_D(sift_test_col_set_stats, 131)
F1T_D(sift_test_col_gdead_stats, 132)
F1T_D(sift_test_col_wbuf_delete, 133)
F1T_D(sift_test_col_wbuf_seal, 134)
F1T_D(sift_test_col_hold_maint, 135)
F1T_D(sift_test_col_wbuf_segments, 136)
F1T_D(sift_test_col_wbuf_reads, 137)
F1T_D(sift_test_arena_slots, 138)
F1T_D(sift_test_arena_gc, 139)
F1T_D(sift_test_wbuf_format, 140)
F1T_D(sift_test_store_par, 141)
F1T_D(sift_test_cfilt_stats, 142)
F1T_D(sift_test_col_ioss_pending, 143)

static SiftStatus qt_parse_special(const SiftColDef *def, const char *tok, SiftColValue *v, SiftErrBuf *eb) {
	CF_TRY(eb,
		if (sift_col_def_value_lanes(def) > 1 && def->type == SIFT_COLT_INTERVAL) {
			int64 md;
			sift_col_interval_lanes(DatumGetIntervalP(DirectFunctionCall3(interval_in, CStringGetDatum(tok), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1))), &v->v.i, &v->lo, &md);
		} else if (sift_col_def_value_lanes(def) > 1) {
			Datum d = DirectFunctionCall3(numeric_in, CStringGetDatum(tok), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
			int32 dscale;
			if (def->store == SIFT_COLS_STR)
				v->v.s = (const char *) sift_col_numeric_image(d, &v->len, &dscale);
			else if (sift_col_numeric_wide_key(def->scale, d, SIFT_COL_ROUND_NEAREST, &v->v.i, &v->lo) == 2)
				ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift test: \"%s\" is not a number of a wide numeric leaf", tok)));
		} else if (def->type == SIFT_COLT_UUID)
			(void) ((v->v.s = (const char *) DatumGetUUIDP(DirectFunctionCall1(uuid_in, CStringGetDatum(tok)))), (v->len = UUID_LEN));
	);
}
static int qt_value_lanes(const SiftColDef *def) { return sift_col_def_value_lanes(def); }
static SiftStatus qt_check_holdoff(bool after, SiftErrBuf *eb) { CF_TRY(eb, if (InterruptHoldoffCount != 0) elog(ERROR, after ? "the column source holds a buffer lock after reading a unit" : "the column source holds a buffer lock between calls")); }
static uint64 qt_dict_hash(const SiftColDict *d, uint32 code) { return hash_bytes_extended((const unsigned char *) SIFT_COL_DICT_STR(d, code), SIFT_COL_DICT_LEN(d, code), 0); }
static const struct {
	SiftStatus (*parse_special)(const SiftColDef *, const char *, SiftColValue *, SiftErrBuf *);
	int (*value_lanes)(const SiftColDef *);
	SiftStatus (*check_holdoff)(bool, SiftErrBuf *);
	uint64 (*dict_str_hash)(const SiftColDict *, uint32);
} sift_qt_cbs = {qt_parse_special, qt_value_lanes, qt_check_holdoff, qt_dict_hash};

typedef struct FlipCtx {
	Relation index;
	const SiftSegEntry *entry;
	uint64 at;
	uint8 mask;
	MemoryContext cx;
	bool super_only;
} FlipCtx;
typedef struct PartDamage {
	uint64 gen;
	SiftSegEntry entry;
	uint8 lo[SIFT_BOUND_BYTES];
} PartDamage;
typedef struct PartShift {
	uint32 first, n;
	uint8 lo[SIFT_BOUND_BYTES];
} PartShift;
typedef struct ScopeVisCtx {
	SiftVis *vis;
	TupleTableSlot *slot;
} ScopeVisCtx;
typedef struct ParQuery {
	Oid relid;
	bool is_table;
	int key_att, sum_att, qual_att;
	int64 qual_gt;
} ParQuery;
typedef struct Participant {
	int64 n[PAR_KEYS], sum[PAR_KEYS], batches, runs;
} Participant;
typedef struct ParShared {
	ParQuery q;
	pg_atomic_uint32 next_run;
	uint32 ngranules, nstaged;
	int nparticipants;
	Size staged_off;
	Participant part[FLEXIBLE_ARRAY_MEMBER];
} ParShared;

static void flip_cb(void *arg) {
	FlipCtx *ctx = arg;
	(void) ((sift_test_seg_flip_at = ctx->at), (sift_test_seg_flip_mask = ctx->mask));
	SiftColSegment *seg = sift_cseg_open(ctx->index, ctx->entry, ctx->cx);
	(void) (ctx->super_only ? (sift_cseg_verify_super(seg), 0) : (int) sift_cseg_verify(seg), (sift_test_seg_flip_at = UINT64_MAX), sift_cseg_close(seg));
}
static bool dyn_jsonb_eq_cb(const uint8 *orig, const uint8 *got, size_t got_len) {
	Jsonb *gj = memcpy(palloc(got_len), got, got_len);
	bool eq = DatumGetBool(DirectFunctionCall2(jsonb_eq, JsonbPGetDatum((const Jsonb *) orig), JsonbPGetDatum(gj)));
	pfree(gj);
	return eq;
}
static void damage_switch(SiftMetaPageData *m, SiftDirectoryData *d, Page x, void *arg) { sift_dir_part_replace(&((PartDamage *) arg)->gen, 1, &((PartDamage *) arg)->entry, 1, &((PartDamage *) arg)->lo); }
static void shift_partition(SiftMetaPageData *m, SiftDirectoryData *d, Page x, void *arg) {
	const PartShift *ps = arg;
	uint64 *gens = palloc(ps->n * sizeof(uint64));
	for (uint32 i = 0; i < ps->n; i++)
		gens[i] = d->segs[ps->first + i].gen;
	sift_dir_part_replace(gens, ps->n, &d->segs[ps->first], ps->n, (const uint8(*)[SIFT_BOUND_BYTES]) ps->lo);
}
static void clear_floor(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg) { memset(meta->scope_floor, 0, sizeof(meta->scope_floor)); }
static void set_hash(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg) { meta->analyzer_hash = *(uint32 *) arg; }
static SiftStatus scope_vis_fetch_cb(void *cp, ItemPointerData *tid, bool *ok, SiftErrBuf *eb) { CF_TRY(eb, *ok = sift_vis_fetch(((ScopeVisCtx *) cp)->vis, tid, ((ScopeVisCtx *) cp)->slot)); }

static SiftAggSpec *par_make_spec(const ParQuery *q) {
	SiftStoreSchema sc;
	sift_store_ops_for_oid(q->relid, q->is_table)->schema(q->relid, q->is_table, &sc);
	SiftAggSpec *spec = palloc0(sizeof(SiftAggSpec));
	(void) ((*spec = (SiftAggSpec) {.relid = q->relid, .is_table = q->is_table, .nkeys = 1, .key = palloc0(sizeof(SiftAggCol)), .naggs = q->sum_att > 0 ? 2 : 1, .agg = palloc0((q->sum_att > 0 ? 2 : 1) * sizeof(SiftAggCall))}), (spec->key[0] = (SiftAggCol) {.attno = q->key_att, .typid = sc.atts[q->key_att - 1].typid}), (spec->agg[0] = (SiftAggCall) {.kind = SAGG_COUNT_STAR, .restype = INT8OID}), (q->sum_att > 0 ? ((spec->agg[1] = (SiftAggCall) {.kind = SAGG_SUM, .arg = {.attno = q->sum_att, .typid = sc.atts[q->sum_att - 1].typid}, .restype = INT8OID}), 0) : 0));
	return spec;
}
static int par_index_keys(const ParQuery *q, ScanKeyData *key) {
	if (q->qual_att == 0)
		return 0;
	SiftStoreSchema sc;
	sift_store_ops_for_oid(q->relid, false)->schema(q->relid, false, &sc);
	Oid t = sc.atts[q->qual_att - 1].typid;
	ScanKeyInit(key, q->qual_att, BTGreaterStrategyNumber, F_INT8GT, t == INT2OID ? Int16GetDatum((int16) q->qual_gt) : t == INT4OID ? Int32GetDatum((int32) q->qual_gt) : Int64GetDatum(q->qual_gt));
	return 1;
}
static void par_participate(ParShared *s, int slot) {
	Participant *p = &s->part[slot];
	const SiftStoreParOps *par = sift_store_ops_for_oid(s->q.relid, false)->par;
	Relation idx = index_open(s->q.relid, AccessShareLock), heap = table_open(idx->rd_index->indrelid, AccessShareLock);
	SiftAggScanStats stats = {0};
	ScanKeyData key;
	SiftAggScan *scan = par->begin(par_make_spec(&s->q), heap, idx, &key, par_index_keys(&s->q, &key), NULL, GetActiveSnapshot(), &stats, NULL, NULL, sift_test_par_count_rows, p);
	uint64 *staged = (uint64 *) ((char *) s + s->staged_off);
	const SiftParPartHdr *ref = (const SiftParPartHdr *) (staged + s->nstaged);
	uint32 run;
	par->morsel_begin(scan, staged, s->nstaged);
	while ((run = pg_atomic_fetch_add_u32(&s->next_run, 1)) * PAR_RUN < s->ngranules)
		(void) (par->morsel(scan, NULL, ref, run * PAR_RUN, Min(PAR_RUN, s->ngranules - run * PAR_RUN)), p->runs++);
	(void) (par->end(scan), table_close(heap, AccessShareLock), index_close(idx, AccessShareLock));
}
void sift_store_par_test_worker(dsm_segment *seg, shm_toc *toc) { par_participate(shm_toc_lookup(toc, KEY_SHARED, false), ParallelWorkerNumber + 1); }

static int wt_lock_busy(void *idx_p, SiftCWbufHint *hint, uint64 rnd, int *bufs) {
	SiftDirSnapshot *snap = sift_dir_read(idx_p);
	int n = 0;
	for (int i = 0; i < snap->nsegs; i++) {
		SiftWbufHeaderData hdr;
		if (snap->segs[i].kind != SIFT_SEG_WBUF_OPEN)
			continue;
		(void) (sift_lane_read_header(idx_p, &snap->segs[i], &hdr), (hint->gen = hint->gen == snap->segs[i].gen ? hint->gen : 0));
		for (int l = 0; l < SIFT_LANES; l++)
			hint->tail[l] = hdr.lanes[l].tail;
		for (int k = 0; hint->gen != 0 && k < (int) (rnd % 7); k++)
			bufs[n++] = sift_lane_read_locked(idx_p, hdr.lanes[((uint32) MyProcNumber + k) % SIFT_LANES].tail, SIFT_BUF_LOCK_EXCLUSIVE);
	}
	sift_dir_free(snap);
	return n;
}
static void wt_unlock_busy(const int *bufs, int n) {
	for (int k = 0; k < n; k++)
		UnlockReleaseBuffer(bufs[k]);
}
static void wt_fail_grow(int n) { sift_cwbuf_fail_grow = n; }
static BlockNumber *wt_lane_blocks(void *idx, const SiftSegEntry *e, int *nb) { return sift_lane_blocks(idx, e, nb); }
static void wt_page_head(void *idx, BlockNumber blk, uint16 *nrecs, uint16 *flags, int64 *kmin, int64 *kmax) {
	Buffer buf = sift_lane_read_locked(idx, blk, SIFT_BUF_LOCK_SHARE);
	const SiftColPageHead *h = SiftColPageKeys(BufferGetPage(buf));
	(void) ((*nrecs = h->lane.nrecs), (*flags = h->lane.flags), (*kmin = h->kmin), (*kmax = h->kmax), UnlockReleaseBuffer(buf));
}
static int wt_lanes_used(void *idx, const SiftSegEntry *e) {
	SiftWbufHeaderData hdr;
	int used = 0;
	sift_lane_read_header(idx, e, &hdr);
	for (int l = 0; l < SIFT_LANES; l++) {
		bool any = false;
		for (BlockNumber blk = hdr.lanes[l].head; BlockNumberIsValid(blk);) {
			Buffer buf = sift_lane_read_locked(idx, blk, SIFT_BUF_LOCK_SHARE);
			(void) ((any |= SiftLaneHead(BufferGetPage(buf))->nrecs > 0), (blk = SiftLaneHead(BufferGetPage(buf))->next), UnlockReleaseBuffer(buf));
		}
		used += any;
	}
	return used;
}
static uint64 wt_rand_u64(void) { return pg_prng_uint64(&pg_global_prng_state); }
static const struct {
	int (*lock_busy)(void *, SiftCWbufHint *, uint64, int *);
	void (*unlock_busy)(const int *, int);
	void (*set_fail_grow)(int);
	BlockNumber *(*lane_blocks)(void *, const SiftSegEntry *, int *);
	void (*page_head)(void *, BlockNumber, uint16 *, uint16 *, int64 *, int64 *);
	int (*lanes_used)(void *, const SiftSegEntry *);
	uint64 (*global_rand_u64)(void);
} wt_cbs = {wt_lock_busy, wt_unlock_busy, wt_fail_grow, wt_lane_blocks, wt_page_head, wt_lanes_used, wt_rand_u64};

static void test_op_body(int32 op, CpgCall *c) {
	FunctionCallInfo fcinfo = c->p[0];
	int w = (int) c->i[0];
	if (op == 2) {
		Relation idx = sift_test_open_index_am((Oid) c->u[0], (LOCKMODE) w, "sift_col");
		if (c->i[1] == 0 && sift_col_format_major(idx) != SIFT_FORMAT_MAJOR)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col index \"%s\" is an index of Format %u.0, which this function does not read", RelationGetRelationName(idx), sift_col_format_major(idx)), errdetail("The function reads the storage of a sift_col index of Format 1."), errhint("SET sift.test_create_format1 = on before the build makes an index of Format 1.")));
		c->p[0] = idx;
	} else if (op == 5) {
		SiftDirPart *part;
		SiftSegEntry *segs;
		c->i[0] = sift_test_dir_parts_srf(c->p[0], c->p[1], &segs, &part);
		(void) ((c->p[2] = fcinfo->resultinfo), (c->p[3] = segs), (c->p[4] = part));
	} else if (op == 6) {
		SiftColRel *rel = sift_col_rel(c->p[0]); /* check-memory: allow no catalog read or lock before last use */
		(void) ((c->p[1] = (void *) rel->schema), (c->p[2] = &rel->f1->pagg), (c->p[3] = (void *) &sift_qt_cbs), (c->p[4] = (void *) &wt_cbs), (c->p[5] = (void *) dyn_jsonb_eq_cb), (c->i[0] = rel->schema->ncols), (c->u[0] = SIFT_SB_SHIFT));
		if (c->b[0]) {
			LOCKTAG tag;
			SET_LOCKTAG_ADVISORY(tag, MyDatabaseId, WAIT_KEY, 1, 2);
			(void) LockAcquire(&tag, ShareLock, false, false);
			LockRelease(&tag, ShareLock, false);
		}
	} else if (op == 9) {
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "segment damage");
		SiftErrCtx errctx;
		FlipCtx ctx = {c->p[0], c->p[1], c->u[0], (uint8) c->u[1], cx, c->b[0]};
		ErrorData *e = NULL;
		PG_TRY();
		{
			sift_errctx_push_diagnostic(&errctx, RelationGetRelid((Relation) c->p[0]));
			e = sift_run_in_subxact(flip_cb, &ctx, cx, NULL, 0);
			sift_errctx_pop(&errctx);
		}
		PG_FINALLY();
		{
			sift_test_seg_flip_at = UINT64_MAX;
		}
		PG_END_TRY();
		if ((c->b[1] = e != NULL))
			FreeErrorData(e);
		MemoryContextDelete(cx);
	} else if (op == 12) {
		if (w == 0) {
			Datum *elems = NULL;
			bool *nulls = NULL;
			int nelems = 0;
			if (!fcinfo->resultinfo || !IsA(fcinfo->resultinfo, ReturnSetInfo))
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("set-valued function called in context that cannot accept a set")));
			InitMaterializedSRF(fcinfo, 0);
			deconstruct_array(PG_GETARG_ARRAYTYPE_P(0), JSONBOID, -1, false, TYPALIGN_INT, &elems, &nulls, &nelems);
			const uint8 **jbs = palloc0(Max(nelems, 1) * sizeof(uint8 *));
			size_t *jblens = palloc0(Max(nelems, 1) * sizeof(size_t));
			for (int i = 0; i < nelems; i++)
				if (!nulls[i]) {
					Jsonb *jb = DatumGetJsonbP(elems[i]);
					(void) ((jbs[i] = (const uint8 *) jb), (jblens[i] = VARSIZE(jb)));
				}
			(void) ((c->p[1] = jbs), (c->p[2] = jblens), (c->p[3] = nulls), (c->p[4] = (void *) dyn_jsonb_eq_cb), (c->p[5] = fcinfo->resultinfo), (c->i[1] = nelems));
		} else
			c->p[1] = PG_GETARG_JSONB_P(0);
	} else if (op == 7 || op == 13 || op == 19 || op == 22 || op == 23) {
		if (op == 13 && w != 1)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift test: unknown section \"%s\"", (const char *) c->p[0])));
		else if (op == 23)
			SIFT_CORRUPT((Relation) c->p[0], "%s", (const char *) c->p[1]);
		else
			(void) (op == 7 ? (c->b[0] = sift_col_key_range(c->p[0], c->p[1], w, c->p[2])) : op == 13 ? (c->b[0] = sift_meta_resolve_major(c->p[0]) == SIFT_FORMAT_MAJOR) : op == 19 ? (int) (c->u[0] = DirectFunctionCall3(numeric_in, CStringGetDatum(c->p[0]), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1))) : (int) (uintptr_t) (c->p[1] = (void *) &wt_cbs));
	} else if (op == 30) {
		ParQuery q = {(Oid) c->u[0], c->b[0], w, (int) c->i[1], (int) c->i[2], c->i[3]};
		const SiftStoreOps *ops = sift_store_ops_for_oid(q.relid, q.is_table);
		if (!ops || !ops->zone)
			ereport(ERROR, (errmsg("no storage format with a zone scan owns relation %u", q.relid)));
		SiftAggSpec *spec = par_make_spec(&q);
		TupleDesc desc = CreateTemplateTupleDesc(1 + spec->naggs);
		TupleDescInitEntry(desc, 1, "k", spec->key[0].typid, -1, 0);
		for (int j = 0; j < spec->naggs; j++)
			TupleDescInitEntry(desc, 2 + j, "a", INT8OID, -1, 0);
		(void) (sift_tupdesc_finalize(desc), BlessTupleDesc(desc));
		SiftAggGroup *g = sift_agg_group_new(spec, CurrentMemoryContext, desc);
		SiftAggScanStats stats = {0};
		Relation rel = relation_open(q.relid, AccessShareLock);
		if (q.is_table) {
			if (q.qual_att > 0) {
				SiftStoreSchema sc;
				ops->schema(q.relid, true, &sc);
				Oid t = sc.atts[q.qual_att - 1].typid;
				Datum dv = t == INT2OID ? Int16GetDatum((int16) q.qual_gt) : t == INT4OID ? Int32GetDatum((int32) q.qual_gt) : Int64GetDatum(q.qual_gt);
				spec->indexqual = list_make1(make_opclause(OpernameGetOprid(list_make1(makeString(">")), t, t), BOOLOID, false, (Expr *) makeVar(INDEX_VAR, q.qual_att, t, -1, InvalidOid, 0), (Expr *) makeConst(t, -1, InvalidOid, t == INT2OID ? 2 : t == INT4OID ? 4 : 8, dv, false, t != INT8OID || FLOAT8PASSBYVAL), InvalidOid, InvalidOid));
			}
			ops->zone->scan_table(spec, g, rel, ops->zone->compile_quals(rel, spec->indexqual, spec->jsonqual, CurrentMemoryContext), GetActiveSnapshot(), NULL, 0, &stats, NULL, NULL, NULL);
		} else {
			ScanKeyData key;
			Relation heap = relation_open(rel->rd_index->indrelid, AccessShareLock);
			(void) (ops->zone->scan_run(spec, g, heap, rel, &key, par_index_keys(&q, &key), GetActiveSnapshot(), NULL, 0, NULL, &stats, NULL, NULL, NULL), relation_close(heap, AccessShareLock));
		}
		Oid outfn;
		bool iv;
		(void) (sift_agg_group_finish(g), getTypeOutputInfo(spec->key[0].typid, &outfn, &iv), (c->p[1] = g), (c->p[2] = rel), (c->u[1] = outfn), (c->i[4] = (int64) stats.batches), (c->i[5] = spec->naggs));
	} else if (op == 31) {
		Datum values[3] = {0};
		bool nulls[3] = {false};
		if ((c->b[0] = sift_agg_group_next(c->p[0], values, nulls)))
			(void) ((c->u[0] = nulls[0] ? 0 : CStringGetTextDatum(OidOutputFunctionCall((Oid) c->u[1], values[0]))), (c->u[2] = values[1]), (c->u[3] = values[2]), (c->b[1] = nulls[0]));
	} else if (op == 32) {
		if (w == 4) {
			MemoryContext outer = CurrentMemoryContext, failed = AllocSetContextCreate(outer, "sift test failed segment", ALLOCSET_SMALL_SIZES), next = AllocSetContextCreate(outer, "sift test next segment", ALLOCSET_SMALL_SIZES);
			SiftColSegment fseg = {.mcxt = failed}, nseg = {.mcxt = next};
			SegPriv fpv = {0}, npv = {0};
			SIFT_PG_TRY_QUIET();
			{
				sift_cseg_unit_room(&fseg, &fpv, UINT32_C(1) << 31);
			}
			SIFT_PG_CATCH_QUIET();
			{
				(void) (MemoryContextSwitchTo(outer), FlushErrorState());
			}
			SIFT_PG_END_TRY_QUIET();
			(void) (MemoryContextDelete(failed), sift_cseg_unit_room(&nseg, &npv, 100000), memset(npv.unitbuf, 0x5a, npv.unitcap), (c->b[0] = npv.unitcap >= 100000 + SIFT_COL_PAD), MemoryContextDelete(next));
		} else if (w == 6) {
			SiftSrcStats *st = palloc(sizeof(SiftSrcStats));
			Relation rel = c->p[1];
			bool is_idx = rel->rd_rel->relkind == RELKIND_INDEX;
			if (c->b[0])
				(void) ((c->b[1] = sift_f1_idx_scope_stats(rel, st)), (c->d[0] = st->exact_frac));
			else
				(void) ((c->i[1] = (is_idx ? sift_f1_idx_layout(rel) : sift_f1_tbl_layout(rel))->nleaves), (is_idx ? (sift_f1_idx_stats(rel, st), 0) : (sift_f1_tbl_stats(rel, st), 0)), (c->p[2] = st));
		} else if (w == 2) {
			MemoryContextCounters mc = {0};
			(void) (MemoryContextMemConsumed(c->p[1], &mc), (c->i[2] = (int64) (mc.totalspace - mc.freespace)));
		} else if (w == 7) {
			const SiftSrcStats *st = c->p[1];
			int col = (int) c->i[1];
			double *dst = c->p[2];
			(void) ((dst[0] = st->ndistinct[col]), (dst[1] = st->min[col]), (dst[2] = st->max[col]), (dst[3] = st->elems_per_row[col]), (dst[4] = st->allvisible_frac));
		} else if (w == 11) {
			const SiftColDef *def = c->p[1];
			c->p[3] = DatumGetCString(def->type == SIFT_COLT_INTERVAL ? DirectFunctionCall1(interval_out, IntervalPGetDatum(sift_col_lanes_interval(c->i[1], c->i[2], c->i[3]))) : DirectFunctionCall1(numeric_out, def->store == SIFT_COLS_STR ? sift_col_image_numeric(c->p[2], (uint32) c->u[0], (int32) c->i[2]) : sift_col_w128_numeric(sift_col_wide_join(c->i[1], c->i[2]), def->scale)));
		} else
			(void) (w == 1 ? (c->b[1] = sift_store_ops_for_oid((Oid) c->u[0], c->b[0])->dict && sift_store_ops_for_oid((Oid) c->u[0], c->b[0])->dict->has_dict32((Oid) c->u[0], c->b[0], (int) c->i[1])) : w == 8 ? (sift_test_eq_sel_cnt++, (int) (c->u[0] = DirectFunctionCall4Coll(eqsel, PG_GET_COLLATION(), PG_GETARG_DATUM(0), PG_GETARG_DATUM(1), PG_GETARG_DATUM(2), PG_GETARG_DATUM(3)))) : w == 10 ? (int) (uintptr_t) (c->p[1] = (void *) float8out_internal(c->d[0])) : ((w == 9 || w == 12 ? (c->i[1] = sift_col_index_defs(c->p[1])->ncols) : 0), (w == 9 || w == 13 ? (int) (uintptr_t) (c->p[w == 9 ? 2 : 1] = (void *) sift_cschema_create(TopMemoryContext, c->p[2], (int) c->i[w == 9 ? 2 : 1])) : 0)));
	} else if (op == 33) {
		if (w == 0) {
			PartShift ps = {.first = (uint32) c->u[0], .n = (uint32) c->u[1]};
			(void) (memcpy(ps.lo, c->p[2], SIFT_BOUND_BYTES), MAINT_LOCK(c->p[1], ShareLock), sift_dir_update(c->p[1], &(SiftDirChange) {.fn = shift_partition, .arg = &ps, .extra = InvalidBuffer}), MAINT_UNLOCK(c->p[1], ShareLock));
		} else if (w == 1) {
			PartDamage d = {.gen = c->u[0]};
			(void) (memcpy(&d.entry, c->p[2], sizeof(SiftSegEntry)), memcpy(d.lo, c->p[3], SIFT_BOUND_BYTES), sift_maint_lock(c->p[1], true), sift_dir_update(c->p[1], &(SiftDirChange) {.fn = damage_switch, .arg = &d, .extra = InvalidBuffer}), sift_maint_unlock(c->p[1]));
		} else if (w >= 2 && w <= 4) {
			uint32 hash = (uint32) c->u[0];
			sift_dir_update(c->p[1], &(SiftDirChange) {.fn = w == 2 ? clear_floor : w == 3 ? set_hash : NULL, .arg = w == 3 ? &hash : NULL, .extra = InvalidBuffer});
		} else if (w == 5) {
			SiftDirSnapshot *snap = sift_dir_read(c->p[1]);
			SiftDirPart *part;
			SiftSegEntry *segs;
			SiftDirChain chain;
			if (c->b[0])
				c->i[1] = sift_dir_parts_read(c->p[1], snap, &segs, &part);
			else {
				if (snap->nchain == 0)
					elog(ERROR, "sift test: the directory of \"%s\" has no partitions", RelationGetRelationName((Relation) c->p[1]));
				(void) (sift_dirchain_read(c->p[1], snap->chain[0], snap->version, 0, &segs, &chain), (c->i[1] = sift_dirchain_parts(&chain, &part)));
			}
			(void) ((c->p[2] = segs), (c->p[3] = part));
		} else if (w == 6) {
			SiftBound b;
			if ((c->b[0] = sift_colk_segment_bound(c->p[1], true, &b)))
				sift_bound_pack(&b, c->p[2]);
		}
	} else if (op == 34) {
		BlockNumber vis = 0, cln = 0;
		Buffer vmbuf = (Buffer) c->i[1];
		(void) (c->b[0] ? (sift_vis_count(c->p[1], (BlockNumber) c->u[0], &vis, &cln), (c->u[1] = vis), (c->u[2] = cln), 0) : c->b[1] ? ((c->b[2] = (visibilitymap_get_status(c->p[1], (BlockNumber) c->u[0], &vmbuf) & VISIBILITYMAP_ALL_VISIBLE) != 0), (c->i[1] = vmbuf), 0) : BufferIsValid(vmbuf) ? (ReleaseBuffer(vmbuf), 0) : 0);
	} else if (op == 36) {
		ParQuery q = {(Oid) c->u[0], false, w, (int) c->i[1], (int) c->i[2], c->i[3]};
		int workers = (int) c->i[4];
		const SiftStoreParOps *par = sift_store_ops_for_oid(q.relid, false)->par;
		Relation idx = index_open(q.relid, AccessShareLock), heap = table_open(idx->rd_index->indrelid, AccessShareLock);
		SiftAggScanStats stats = {0};
		ScanKeyData key;
		SiftAggScan *scan = par->begin(par_make_spec(&q), heap, idx, &key, par_index_keys(&q, &key), NULL, GetActiveSnapshot(), &stats, NULL, NULL, NULL, NULL);
		SiftParPlan plan;
		par->plan(scan, NULL, &plan);
		Size base = add_size(offsetof(ParShared, part), mul_size(workers + 1, sizeof(Participant))), sz = add_size(base, add_size(mul_size(plan.nstaged, sizeof(uint64)), plan.nrefs > 0 ? plan.ref_bytes : 0));
		EnterParallelMode();
		ParallelContext *pcxt = CreateParallelContext("pg_sift", "sift_store_par_test_worker", workers);
		(void) (shm_toc_estimate_chunk(&pcxt->estimator, sz), shm_toc_estimate_keys(&pcxt->estimator, 1), InitializeParallelDSM(pcxt));
		if (!pcxt->seg)
			elog(ERROR, "no shared memory for the parallel test");
		ParShared *s = memset(shm_toc_allocate(pcxt->toc, sz), 0, sz);
		(void) ((s->q = q), pg_atomic_init_u32(&s->next_run, 0), (s->ngranules = plan.nrefs > 0 ? ((const SiftParPartHdr *) plan.refs)->ngranules : 0), (s->nstaged = plan.nstaged), (s->nparticipants = workers + 1), (s->staged_off = base), (plan.nstaged > 0 ? memcpy((char *) s + base, plan.staged_dead, plan.nstaged * sizeof(uint64)) : NULL), (plan.nrefs > 0 ? memcpy((uint64 *) ((char *) s + base) + plan.nstaged, plan.refs, plan.ref_bytes) : NULL), shm_toc_insert(pcxt->toc, KEY_SHARED, s), LaunchParallelWorkers(pcxt), (c->i[5] = pcxt->nworkers_launched), par_participate(s, 0), WaitForParallelWorkersToFinish(pcxt), memcpy(c->p[1], s->part, (workers + 1) * sizeof(Participant)), DestroyParallelContext(pcxt), ExitParallelMode(), par->end(scan), table_close(heap, AccessShareLock), index_close(idx, AccessShareLock));
	} else if (op == 37) {
		if (w == 1) {
			Relation idx = c->p[1], heap = c->b[0] ? table_open(idx->rd_index->indrelid, AccessShareLock) : NULL;
			TupleTableSlot *slot = heap ? table_slot_create(heap, NULL) : NULL;
			SiftDirSnapshot *dir = sift_dir_read(idx);
			SiftVis vis;
			ScopeVisCtx vctx = {&vis, slot};
			if (heap)
				sift_vis_begin(&vis, heap, GetActiveSnapshot(), idx, 0);
			CF_CALL(idx, sift_rs_test_scope_entries(c->p[2], idx, CurrentMemoryContext, dir->segs, dir->nsegs, sift_cbatch_create(CurrentMemoryContext, sift_col_rel(idx)->schema), c->b[0], heap ? scope_vis_fetch_cb : NULL, &vctx, &_sift_eb));
			(void) (sift_dir_free(dir), heap ? (ExecDropSingleTupleTableSlot(slot), sift_vis_end(&vis), table_close(heap, AccessShareLock), 0) : 0);
		} else if (w == 2) {
			SiftScopeSpecs *sp = sift_scope_specs(c->p[1]);
			(void) ((c->i[1] = sp ? sp->n : 0), sp && c->i[2] >= 0 && c->i[2] < sp->n ? ((c->p[2] = (void *) sp->s[(int) c->i[2]]->key_name), (c->i[3] = sift_scope_njournals(sp->s[(int) c->i[2]]))) : 0);
		} else if (w == 6) {
			ArrayType *units = PG_GETARG_ARRAYTYPE_P(1);
			int32 *u = (int32 *) ARR_DATA_PTR(units);
			uint64 recut = 0;
			for (int i = 0; i < ArrayGetNItems(ARR_NDIM(units), ARR_DIMS(units)); i++)
				recut |= UINT64CONST(1) << u[i];
			c->b[0] = sift_maint_relocate_test(c->p[1], recut);
		} else if (w == 9) {
			Snapshot snap = GetActiveSnapshot();
			Oid fkty = get_fn_expr_argtype(fcinfo->flinfo, 2);
			(void) ((c->u[0] = snap->xmin), (c->u[1] = snap->xmax), (c->u[2] = snap->curcid), (c->i[1] = fkty == INT2OID ? PG_GETARG_INT16(2) : fkty == INT4OID ? PG_GETARG_INT32(2) : PG_GETARG_INT64(2)));
		} else {
			uint32 n = 0;
			bool failed = false;
			(void) (w == 0 ? (c->u[1] = PG_GETARG_DATUM(0)) : w == 3 ? (sift_scope_floor_get(c->p[1], (int) c->i[1], c->p[2]), 0) : w == 4 ? ((c->p[4] = sift_scope_members(c->p[1], c->p[2], c->p[3], NULL, GetActiveSnapshot(), c->p[5], (int) c->i[1], &n)), (c->u[0] = n)) : w == 5 ? ((c->i[3] = sift_scope_journals_probe(c->p[1], (int) c->i[1], (int) c->i[2], &failed)), (c->b[0] = failed)) : w == 7 ? (sift_conn_connect(c->p[1], c->p[2], c->p[3]), 0) : (sift_test_wait((int) c->i[1]), 0));
		}
	} else if (op == 38) {
		if (w == 1) {
			Buffer buf = ReadBuffer(c->p[1], (BlockNumber) c->u[0]);
			sift_pg_lock_buffer(buf, c->b[0] ? SIFT_BUF_LOCK_EXCLUSIVE : SIFT_BUF_LOCK_SHARE);
			Page pg = BufferGetPage(buf);
			if (c->b[0])
				(void) (SiftPageSetUsed(pg, MAXALIGN(sizeof(SiftWbufHeaderData)) + offsetof(SiftTombHdr, chan)), (!c->b[1] ? memset(&SIFT_TOMB_HDR(pg)->chan, 0xFF, sizeof(SiftTombChan)) : NULL), MarkBufferDirty(buf));
			(void) ((c->b[2] = SiftPageGetUsed(pg) >= MAXALIGN(sizeof(SiftWbufHeaderData)) + sizeof(SiftTombHdr)), (c->i[1] = (int64) SIFT_TOMB_HDR(pg)->chan.flags), UnlockReleaseBuffer(buf));
		} else if (w == 2) {
			SiftTombLog *log = c->p[2];
			SiftTombChan ch = log->chan;
			(void) (c->b[0] ? (ch.flags = (uint32) c->u[0]) : 0, c->b[1] ? (ch.base_xid = (TransactionId) c->u[1]) : 0, c->b[2] ? ((ch.witness[0] ^= 1), (ch.witness[1] ^= 1)) : 0, (c->b[0] || c->b[1] || c->b[3]) ? (sift_tomb_set_chan(c->p[1], log, &ch), 0) : 0, (c->u[2] = log->chan.flags), (c->u[3] = log->chan.base_xid));
		} else if (w == 3) {
			SiftKey *keys = NULL;
			uint32 nslots = 0;
			SiftTomb *e = c->i[1] == 4 ? sift_tomb_walk_next_rec(c->p[1], c->p[2], &nslots) : NULL;
			(void) (c->i[1] == 0 ? (int) (uintptr_t) (c->p[2] = sift_col_dv_settle_begin(c->p[1])) : c->i[1] == 1 ? ((c->u[1] = sift_col_dv_record_keys(c->p[1], c->p[2], (uint32) c->u[0], &keys)), (int) (uintptr_t) (c->p[3] = keys)) : c->i[1] == 2 ? (sift_col_dv_settle_end(c->p[1]), 0) : c->i[1] == 3 ? (sift_tomb_walk_begin(c->p[1], c->p[2]), 0) : c->i[1] == 4 ? ((c->p[3] = e), (c->u[0] = nslots), (e && nslots > 1 ? (sift_dv_decode(e, nslots, c->p[4]), 0) : 0)) : (sift_tomb_walk_end(c->p[1]), 0));
		} else if (w == 0) {
			SiftTombLog *log = c->p[1];
			(void) ((c->p[2] = log ? log->ents : NULL), (c->p[3] = log ? log->recent : NULL), (c->u[0] = log ? log->nents : 0), (c->u[1] = log ? log->nrecent : 0));
		} else {
			SiftCUnitView *v = c->p[1];
			(void) (c->i[1] == 0 ? (sift_cunit_keyed_load(v), 0) : ((c->u[1] = sift_cunit_page_block(v, (uint32) c->u[0], (uint32) c->i[2])), sift_cunit_page_offmask(v, (uint32) c->i[2], c->p[2]), 0));
		}
	} else {
		double mx = 0;
		memcpy(&mx, &c->u[0], sizeof(double));
		(void) (op == 100 ? (DefineCustomBoolVariable(c->p[0], c->p[1], NULL, c->p[2], c->b[0], PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL), 0) : op == 101 ? (DefineCustomIntVariable(c->p[0], c->p[1], NULL, c->p[2], w, (int) c->i[1], c->i[2] ? (int) c->i[2] : INT_MAX, c->b[1] ? PGC_SIGHUP : PGC_USERSET, (c->b[0] ? GUC_UNIT_KB : 0) | GUC_NOT_IN_SAMPLE, NULL, NULL, NULL), 0) : op == 102 ? (DefineCustomRealVariable(c->p[0], c->p[1], NULL, c->p[2], c->d[0], c->d[1], mx, PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL), 0) : (DefineCustomStringVariable(c->p[0], c->p[1], NULL, w == 1 ? &open_stats_unused : (char **) c->p[2], "", PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, w == 1 ? show_open_stats : NULL), 0));
	}
}
SiftStatus sift_cm_test_op(int32 op, CpgCall *c, SiftErrBuf *eb) { CF_TRY(eb, test_op_body(op, c)); }
#endif /* SIFT_TESTING */

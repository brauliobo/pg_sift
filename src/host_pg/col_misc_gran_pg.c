#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "agg/datum.h"
#include "agg/expr/num.h"
#include "agg/expr/pg.h"
#include "agg/filter/pg.h"
#include "agg/fuse/fuse.h"
#include "agg/kern/kern.h"
#include "agg/scope/scope.h"
#include "agg/star/run.h"
#include "agg/text_qual.h"
#include "agg/win/datebin_pg.h"
#include "col/am/preds.h"
#include "col/compress.h"
#include "col/dict_stats.h"
#include "col/f1/seg/int.h"
#include "col/f2/daymask.h"
#include "col/f2/lookup/build.h"
#include "col/f2/marks.h"
#include "col/f2/part/agg_totals.h"
#include "col/f2/pred/ext.h"
#include "col/f2/store/store.h"
#include "col/f2/tid/hash.h"
#include "col/fsst.h"
#include "col/granule/cfilt/cc.h"
#include "col/granule/cfilt/str_simd.h"
#include "col/granule/part/range_zone.h"
#include "col/granule/part/vers_codec.h"
#include "col/skip/skip.h"
#include "col/source_fold.h"
#include "core/cachebudget.h"
#include "core/shm/dsmreg.h"
#include "utils/inet.h"
#include "utils/rangetypes.h"
#include "utils/relfilenumbermap.h"

/* ---- 1. Shm notes (used by bm25 unit tests and admin) ---- */
#define NOTES_NAME "sift_shm_notes_1"
#define NOTES_MAX 24
typedef struct ShmNotes {
	slock_t mutex;
	int n;
	char note[NOTES_MAX][SIFT_DSM_NAME_LEN + 200];
} ShmNotes;
static void notes_init(SIFT_DSM_INIT_ARGS) { SpinLockInit(&((ShmNotes *) memset(ptr, 0, sizeof(ShmNotes)))->mutex); }
bool sift_shm_first(const char *name, const char *reason) {
	ShmNotes *s = sift_dsm_try(NOTES_NAME, sizeof(ShmNotes), notes_init);
	bool first = true;
	int i = 0;
	if (!s)
		return true;
	SpinLockAcquire(&s->mutex);
	while (i < s->n && strcmp(s->note[i], name) != 0)
		i++;
	first = i >= s->n || strcmp(s->note[i] + SIFT_DSM_NAME_LEN, reason) != 0;
	if (i < NOTES_MAX)
		(void) (strlcpy(s->note[i], name, SIFT_DSM_NAME_LEN), strlcpy(s->note[i] + SIFT_DSM_NAME_LEN, reason, 200), (s->n = Max(s->n, i + 1)));
	SpinLockRelease(&s->mutex);
	return first;
}
int sift_shm_notes_snapshot(void *dst) {
	ShmNotes *notes = sift_dsm_find(NOTES_NAME, NULL);
	int n = 0;
	if (notes) {
		SpinLockAcquire(&notes->mutex);
		(void) ((n = notes->n), memcpy(dst, notes->note, n * sizeof(notes->note[0])));
		SpinLockRelease(&notes->mutex);
	}
	return n;
}

/* ---- 2. Granule arena/PG error bridge, memo, ReadStream, flat dispatchers ---- */
static SiftStatus gran_capture_err(const SiftErr *gerr, SiftErrBuf *eb) {
	static const SiftStatus map[] = {
		[SIFT_ERR_CORRUPT] = SIFT_STATUS_ERR_CORRUPT_DATA, [SIFT_ERR_UNSUPPORTED] = SIFT_STATUS_ERR_UNSUPPORTED,
		[SIFT_ERR_RANGE] = SIFT_STATUS_ERR_RANGE, [SIFT_ERR_INVALID_PARAM] = SIFT_STATUS_ERR_INVALID_PARAM,
		[SIFT_ERR_LIMIT] = SIFT_STATUS_ERR_LIMIT, [SIFT_ERR_ARENA_FULL] = SIFT_STATUS_ERR_ARENA_FULL,
		[SIFT_ERR_SERIAL] = SIFT_STATUS_ERR_SERIAL_FALLBACK, [SIFT_ERR_WORK_MEM] = SIFT_STATUS_ERR_WORK_MEM,
	};
	SiftStatus st = (size_t) gerr->code < lengthof(map) && map[gerr->code] ? map[gerr->code] : SIFT_STATUS_ERR_CORRUPT_DATA;
	size_t mlen = Min(strnlen(gerr->msg, sizeof(gerr->msg)), sizeof(eb->msg) - 1);
	(void) ((eb->status = st), (eb->arg0 = gerr->arg0), (eb->arg1 = gerr->arg1), (gerr->code == SIFT_ERR_ARENA_FULL && sift_arena_scoped() && (gerr->arg0 || gerr->arg1) ? ((sift_scope->err->arg0 = gerr->arg0), (sift_scope->err->arg1 = gerr->arg1)) : 0), memcpy(eb->msg, gerr->msg, mlen), (eb->msg[mlen] = '\0'), (eb->msg_len = (uint32_t) mlen));
	return st;
}
static SiftErrCode gran_status_to_arena(SiftStatus st, const SiftErrBuf *eb) {
	return st == SIFT_STATUS_ERR_UNSUPPORTED ? SIFT_ERR_UNSUPPORTED : st == SIFT_STATUS_ERR_RANGE ? SIFT_ERR_RANGE : st == SIFT_STATUS_ERR_INVALID_PARAM ? SIFT_ERR_INVALID_PARAM : st == SIFT_STATUS_ERR_LIMIT ? SIFT_ERR_LIMIT : (st == SIFT_STATUS_ERR_ARENA_FULL || st == SIFT_STATUS_ERR_OOM) ? SIFT_ERR_ARENA_FULL : st == SIFT_STATUS_ERR_SERIAL_FALLBACK ? SIFT_ERR_SERIAL : st == SIFT_STATUS_ERR_WORK_MEM ? SIFT_ERR_WORK_MEM : (eb && strstr(eb->msg, "scratch arena exhausted")) ? SIFT_ERR_ARENA_FULL : SIFT_ERR_CORRUPT;
}
bool sift_gran_is_scoped(void) { return sift_arena_scoped(); }
MemoryContext sift_r3_mcxt_current(void) { return CurrentMemoryContext; }
void __attribute__((noreturn)) sift_gran_raise(Relation rel, SiftFfiFrame *frame, SiftStatus st, const SiftErrBuf *eb) {
	if (sift_arena_scoped()) {
		if (eb->arg0 || eb->arg1)
			(void) ((sift_scope->err->arg0 = eb->arg0), (sift_scope->err->arg1 = eb->arg1));
		sift_throw(gran_status_to_arena(st, eb), NULL, "%s", eb->msg[0] ? eb->msg : "granule error");
	}
	sift_pg_raise_status(frame, !rel && st == SIFT_STATUS_ERR_CORRUPT_INDEX ? SIFT_STATUS_ERR_CORRUPT_DATA : st, eb);
}
#define GRAN_TRY(err, ...) \
	do { \
		SiftStatus _gst = SIFT_STATUS_OK; \
		if (sift_arena_scoped()) { \
			SiftErr _gerr = {0}; \
			SiftScope _gsc; \
			jmp_buf _gjmp; \
			sift_scope_enter(&_gsc, sift_scope->arena, &_gerr, &_gjmp); \
			if (_setjmp(_gjmp) == 0) { __VA_ARGS__; sift_scope_leave(&_gsc); } \
			else { sift_scope_leave(&_gsc); _gst = gran_capture_err(&_gerr, (err)); } \
		} else { \
			SIFT_HOST_TRY((err), _gst) { __VA_ARGS__; } \
			SIFT_HOST_CATCH(); \
		} \
		return _gst; \
	} while (0)

void *sift_f2d_scope_alloc(size_t bytes, bool zero, SiftErrBuf *err) {
	size_t n = bytes > 0 ? bytes : 1;
	if (!sift_arena_scoped())
		return sift_host_alloc(NULL, NULL, n, 8, zero, err);
	SiftErr gerr = {0};
	SiftScope sc;
	jmp_buf jmp;
	void *p = NULL;
	sift_scope_enter(&sc, sift_scope->arena, &gerr, &jmp);
	if (_setjmp(jmp) == 0) {
		p = zero ? sift_alloc0(n) : sift_alloc(n);
		sift_scope_leave(&sc);
	} else {
		sift_scope_leave(&sc);
		(void) gran_capture_err(&gerr, err);
	}
	return p;
}
void *sift_f2d_scope_alloc_huge(size_t bytes, SiftErrBuf *err) {
	size_t n = bytes > 0 ? bytes : 1;
	if (sift_arena_scoped())
		return sift_f2d_scope_alloc(n, false, err);
	void *p = NULL;
	SiftStatus st;
	SIFT_HOST_TRY(err, st) { p = MemoryContextAllocHuge(CurrentMemoryContext, n); }
	SIFT_HOST_CATCH();
	return st == SIFT_STATUS_OK ? p : NULL;
}
void sift_f2d_scope_free(void *ptr) {
	if (ptr)
		sift_free(ptr);
}

typedef struct R3PgMemo {
	MemoryContextCallback gone;
	SiftStrMemo m;
} R3PgMemo;
static R3PgMemo *r3_memo_active;
static void r3_memo_gone(void *arg) {
	if (r3_memo_active == arg)
		r3_memo_active = NULL;
}
void sift_cfstr_memo_open(MemoryContext cx) {
	R3PgMemo *pm = MemoryContextAllocZero(cx, sizeof(R3PgMemo));
	(void) ((pm->m.cx = cx), (pm->gone = (MemoryContextCallback) {.func = r3_memo_gone, .arg = pm}), MemoryContextRegisterResetCallback(cx, &pm->gone), (r3_memo_active = pm));
}
SiftStrMemo *sift_cfstr_memo_active(void) { return r3_memo_active ? &r3_memo_active->m : NULL; }

#ifdef SIFT_TESTING
uint64 sift_test_granule_dir_loads = 0;
typedef struct R3CfiltShm {
	pg_atomic_uint64 v[SIFT_CFSTAT_COUNT];
} R3CfiltShm;
static R3CfiltShm *r3_cfilt_shm;
static bool r3_cfilt_shm_tried;
static void r3_cfilt_shm_init(SIFT_DSM_INIT_ARGS) {
	for (int i = 0; i < SIFT_CFSTAT_COUNT; i++)
		pg_atomic_init_u64(&((R3CfiltShm *) ptr)->v[i], 0);
}
static void r3_cfilt_shm_hook(SiftCfiltStatId id, uint64 d) {
	if (r3_cfilt_shm && (uint32) id < SIFT_CFSTAT_COUNT)
		pg_atomic_fetch_add_u64(&r3_cfilt_shm->v[id], d);
}
void sift_cfilt_shm_ensure(void) {
	if (r3_cfilt_shm || r3_cfilt_shm_tried || sift_arena_scoped())
		return;
	r3_cfilt_shm_tried = true;
	if ((r3_cfilt_shm = sift_dsm_try("sift_cfilt_test_1", sizeof(R3CfiltShm), r3_cfilt_shm_init)) != NULL)
		sift_cfilt_stat_set_hook(r3_cfilt_shm_hook);
}
#endif

typedef struct R3VisitStreamCtx {
	const SiftBlockReq *reqs;
	uint32 nreqs, cursor;
} R3VisitStreamCtx;
static BlockNumber r3_visit_stream_cb(ReadStream *s pg_attribute_unused(), void *d, void *p) {
	R3VisitStreamCtx *st = d;
	if (st->cursor >= st->nreqs)
		return InvalidBlockNumber;
	*(SiftIoBufMeta *) p = (SiftIoBufMeta) {.req_idx = st->cursor, .blkno = st->reqs[st->cursor].blkno};
	return st->reqs[st->cursor++].blkno;
}
extern SiftStatus sift_r3_join_fill(void *arg, uint64 off, uint64 n, char *out, SiftErrBuf *err);
static void r3_join_fill_cb(void *arg, uint64 off, uint64 n, char *out) { CF_CALL(*(Relation *) arg, sift_r3_join_fill(arg, off, n, out, &_sift_eb)); }

static void gran_read_stream_blocks(Relation rel, const SiftPart *part, const SiftBlockReq *reqs, uint32 nreqs, const SiftCopySlice *slices, char *dst_base) {
#ifdef SIFT_TESTING
	bool use_stream = sift_test_io_read_stream;
#else
	bool use_stream = true;
#endif
	BufferAccessStrategy bas = sift_maint_ring ? sift_maint_ring : GetAccessStrategyWithSize(BAS_BULKREAD, 2048);
	R3VisitStreamCtx ctx = {reqs, nreqs, 0};
	ReadStream *rs = use_stream ? read_stream_begin_relation(READ_STREAM_FULL | READ_STREAM_MAINTENANCE | READ_STREAM_SEQUENTIAL | SIFT_READ_STREAM_BATCHING, bas, rel, MAIN_FORKNUM, r3_visit_stream_cb, &ctx, sizeof(SiftIoBufMeta)) : NULL;
	for (;;) {
		void *pb = NULL;
		Buffer buf = rs ? read_stream_next_buffer(rs, &pb) : ctx.cursor < ctx.nreqs ? ReadBufferExtended(rel, MAIN_FORKNUM, reqs[ctx.cursor].blkno, RBM_NORMAL, bas) : InvalidBuffer;
		if (!BufferIsValid(buf))
			break;
		SiftIoBufMeta m = rs ? *(SiftIoBufMeta *) pb : (SiftIoBufMeta) {.req_idx = ctx.cursor, .blkno = reqs[ctx.cursor].blkno};
		if (!rs)
			ctx.cursor++;
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		sift_page_expect(rel, BufferGetPage(buf), m.blkno, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id);
		const SiftBlockReq *r = &reqs[m.req_idx];
		for (uint32 s = r->slice_first; s < r->slice_first + r->slice_count; s++)
			memcpy(dst_base + slices[s].dst_off, SiftPageGetData(BufferGetPage(buf)) + slices[s].page_off, slices[s].len);
		UnlockReleaseBuffer(buf);
	}
	if (rs)
		read_stream_end(rs);
	if (bas && bas != sift_maint_ring)
		FreeAccessStrategy(bas);
}

void sift_r3_arena_enter(void *sc, void *a, void *err) { sift_scope_enter(sc, a, err, NULL); }
void sift_r3_arena_fill_err(void *p0, SiftStatus st, void *p1) { SiftErr *err = p0; const SiftErrBuf *eb = p1; size_t n = Min(eb->msg_len, sizeof(err->msg) - 1); (err->code = gran_status_to_arena((SiftStatus) st, eb)), (eb->arg0 || eb->arg1 ? ((err->arg0 = eb->arg0), (err->arg1 = eb->arg1)) : 0), (err->hint = NULL), memcpy(err->msg, eb->msg, n), (err->msg[n] = '\0'); }
void sift_r3_arena_leave(void *sc) { sift_scope_leave(sc); }
bool sift_r3_arena_scoped(void) { return sift_arena_scoped(); }
void sift_r3_bytes_to_bits(const uint8 *flags, uint32 n, bool invert, uint8 *out) { sift_cck->bytes_to_bits(flags, (uint32) n, invert, out); }
void sift_r3_cfilt_shm_ensure(void) {
#ifdef SIFT_TESTING
	sift_cfilt_shm_ensure();
#endif
}
void sift_r3_cfilt_stat_add(int id, uint64 delta) { SIFT_CFSTAT_ADD((SiftCfiltStatId) id, delta); }
void * sift_cm_col_rel_rowcxt(void *r_ptr) { return GetMemoryChunkContext(r_ptr); }
uint32 sift_r3_count_nonzero_u8(const uint8 *flags, uint32 n) { return sift_cck->count_nonzero_u8(flags, n); }
void sift_cm_filter_counts(void *p0, bool b0) {
#ifdef SIFT_TESTING
	uint64 *out = p0;
	sift_cfilt_shm_ensure(), sift_cfilt_stat_read_local(out, b0);
	for (int i = 0; i < SIFT_CFSTAT_COUNT && r3_cfilt_shm; i++)
	out[i] += b0 ? pg_atomic_exchange_u64(&r3_cfilt_shm->v[i], 0) : pg_atomic_read_u64(&r3_cfilt_shm->v[i]);
#endif
}
void sift_r3_gp_cache_stats_dict(bool hit) { sift_cache_stats_note(SIFT_CACHE_CLS_DICT, hit); }
void sift_r3_gp_count_gdir_load(void) {
#ifdef SIFT_TESTING
	++sift_test_granule_dir_loads;
#endif
}
void sift_cm_gp_phase_visit(int64 i0) { if (i0) { sift_phase_visit(sift_resource_id(col_dictionary_decode, read_str_dict_visits, count)); } else { sift_phase_visit(sift_resource_id(col_dictionary_decode, str_chunks_visits, count)); } }
uint16 sift_r3_gpw_aux_kll_explicit_k(void *aux, uint16 k) { return sift_aux_kll_explicit_k(aux, (uint16) k); }
int sift_r3_gpw_f2_granule_rows(void) { return sift_f2_granule_rows(); }
uint32 sift_r3_gpw_granule_tid_end(void *rec) { return sift_granule_tid_end(rec); }
bool sift_r3_gpw_indexed_table(void *p0, int ncol_ids) { Relation rel = p0; return ncol_ids > 0 && rel->rd_rel->relkind != RELKIND_INDEX && rel->rd_rel->relhasindex; }
void * sift_cm_gpw_join_fill_fn(void) { return (void *) r3_join_fill_cb; }
uint32 sift_r3_gpw_part_zones_time_bounds(void *zones, int ng, int stride, int step, void *time_cols, void *tmin, void *tmax) { return sift_part_zones_time_bounds(zones, (int) ng, (int) stride, (int) step, time_cols, tmin, tmax); }
void sift_cm_gpw_phase_visit(int64 i0) { if (i0) { sift_phase_visit(sift_resource_id(col_derived_lineage, source_granules_match_visits, count)); } else { sift_phase_visit(sift_resource_id(col_derived_lineage, write_rows_visits, count)); } }
void * sift_r3_gpw_tstride_check(void *pts, uint64 len, uint32 ng) { return (void *) sift_tstride_check(pts, len, (uint32) ng); }
void sift_f2d_gran_bss_decode_f8(const uint8 *planes, uint32 cnt, uint32 lo, uint32 n, void *out) { sift_cck->bss_decode_f8(planes, (uint32) cnt, (uint32) lo, (uint32) n, out); }
void sift_f2d_gran_bss_encode_f8(void *vals, uint32 cnt, uint8 *planes) { sift_cck->bss_encode_f8(vals, (uint32) cnt, planes); }
void sift_f2d_gran_cc_min_max(void *cc, int64 *min_out, int64 *max_out) { ((*min_out = sift_cc_min(cc)), (*max_out = sift_cc_max(cc))); }
void sift_f2d_gran_cfilt_blocks_skipped(void) { SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_SKIPPED, 1); }
void sift_f2d_gran_cfilt_framed_begin(void) { SIFT_CFSTAT_FRAMED_BEGIN(); }
void sift_f2d_gran_cfilt_framed_end(void) { SIFT_CFSTAT_FRAMED_END(); }
void sift_f2d_gran_dict_stat_code_u32(void) { SIFT_EXEC_DICT_STAT_INC(code_u32_decodes); }
int sift_f2d_gran_double_shortest(double v, void *out) { return double_to_shortest_decimal_bufn(v, out); }
uint32 sift_f2d_gran_part_desc_crc(const uint8 *rec, size_t len) { return sift_crc32c(rec, len); }
void * sift_cm_gran_part_dict_load_fn(void) { return (void *) sift_part_dict_load; }
void * sift_f2d_gran_part_dicts_of(void *part) { return (void *) ((const SiftPart *) part)->dicts; }
uint64 sift_cm_gran_xid_to_fxid(bool b0, uint64 u0) { return b0 ? U64FromFullTransactionId(sift_xid_to_fxid((TransactionId) u0)) : TransactionIdIsNormal((uint32) u0) ? FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), (uint32) u0).value : FullTransactionIdFromEpochAndXid(0, FrozenTransactionId).value; }
uint16 sift_r3_mask_to_sel16(uint16 *out, const uint64 *words, uint16 n) { return sift_aggk->mask_to_sel16(out, words, n); }
bool sift_r3_memo_owns(void *m, void *p) { return !((const SiftStrMemo *) m)->cx || GetMemoryChunkContext(p) == ((const SiftStrMemo *) m)->cx; }
typedef struct CmRangeAttribute { bool is_index; uint64 type_oid; } CmRangeAttribute;
CmRangeAttribute sift_cm_range_attribute(void *p0, int64 i1) {
	CmRangeAttribute result = {0}; Relation rel = p0; ((result.is_index = rel->rd_rel->relkind == RELKIND_INDEX), (!result.is_index && i1 > 0 ? (result.type_oid = TupleDescAttr(RelationGetDescr(rel), (int) i1 - 1)->atttypid) : 0));
	return result;
}

SiftStatus sift_cm_alloc_aligned(uint64 bytes, uint64 u1, void **result_out, SiftErrBuf *eb) { GRAN_TRY(eb, (*result_out = sift_alloc_aligned((size_t) bytes, (size_t) u1))); }
SiftStatus sift_r3_alp_put_try(void *s, void *blob, void *vals, void *keys, int nn, uint32 npatch, SiftErrBuf *err) { GRAN_TRY(err, sift_alp_put(s, blob, vals, keys, (int) nn, (uint32) npatch)); }
SiftStatus sift_r3_cc_open_rows_try(const uint8 *blob, size_t len, uint32 nrows, void **out_cc, SiftErrBuf *err) { GRAN_TRY(err, (*out_cc = sift_cc_open_rows(NULL, blob, (size_t) len, false, (uint32) nrows))); }
SiftStatus sift_r3_ctest_make_try(void *def, void *p, void *out, SiftErrBuf *err) { GRAN_TRY(err, sift_ctest_make(def, NULL, p, out)); }
SiftStatus sift_r3_ctype_is_c(uint32 collid, bool *out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_ctype_is_c((Oid) collid))); }
SiftStatus sift_r3_f2_iin_dict_try(void *p, uint32 n, void *off, const uint8 *bytes, uint64 *bits, uint64 *maybe_bits, SiftErrBuf *err) { GRAN_TRY(err, sift_f2_iin_dict(p, (uint32) n, off, bytes, bits, maybe_bits)); }
SiftStatus sift_r3_fsst_put_table_try(void *s, void *t, SiftErrBuf *err) { GRAN_TRY(err, sift_fsst_put_table(s, t)); }
SiftStatus sift_cm_gp_visit_read_ranges(void *rel, void *part, void *reqs, uint64 nreqs, void *slices, void *dst_base, SiftErrBuf *eb) { GRAN_TRY(eb, gran_read_stream_blocks(rel, part, reqs, (uint32) nreqs, slices, dst_base)); }
SiftStatus sift_cm_gp_visit_tids_cb(void *visit, void *arg, uint64 u0, void *tids, uint64 nrows, SiftErrBuf *eb) { GRAN_TRY(eb, ((SiftGranuleTidsVisit) visit)(arg, (uint32) u0, tids, (uint16) nrows)); }
SiftStatus sift_r3_gp_zstd_create_ddict_try(void *cx, const char *bytes, uint64 len, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = (void *) sift_colz_zstd_create_ddict((MemoryContext) cx, bytes, len))); }
SiftStatus sift_r3_gpw_agg_totals_add_try(void *at, uint32 g, int cnt, int nc, void *gcols, SiftErrBuf *err) { GRAN_TRY(err, sift_part_agg_totals_add_granule(at, (uint32) g, (int) cnt, (int) nc, gcols)); }
SiftStatus sift_r3_gpw_agg_totals_begin_try(int nc, void *cols, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_part_agg_totals_begin((int) nc, cols, 0))); }
SiftStatus sift_r3_gpw_agg_totals_finish_try(void *at, uint32 ng, uint64 *len_out, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_part_agg_totals_finish(at, (uint32) ng, len_out))); }
SiftStatus sift_r3_gpw_buf_reserve_try(void *b, uint64 cap, SiftErrBuf *err) { GRAN_TRY(err, sift_part_buf_reserve(b, cap)); }
SiftStatus sift_r3_gpw_col_stats_begin_try(uint16 nc, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_col_stats_begin((uint16) nc))); }
SiftStatus sift_cm_gpw_col_stats_finish(void *p0, int64 i0, void *p1, int64 i1, void **out_p2, uint64 *out_u0, SiftErrBuf *eb) { GRAN_TRY(eb, (*out_p2 = sift_f2_col_stats_finish(p0, (int) i0, p1, (int) i1, out_u0))); }
SiftStatus sift_r3_gpw_col_stats_granule_try(void *cs, int col_idx, void *col, int nv, uint32 nnull, void *cref, void *dict, SiftErrBuf *err) { GRAN_TRY(err, sift_f2_col_stats_granule(cs, (int) col_idx, col, (int) nv, (uint32) nnull, cref, dict)); }
SiftStatus sift_r3_gpw_daymask_add_try(void *dm, void *col, int cnt, SiftErrBuf *err) { GRAN_TRY(err, sift_daymask_add_granule(dm, col, (int) cnt)); }
SiftStatus sift_r3_gpw_daymask_begin_try(void *p0, int tcol0, void **out, SiftErrBuf *err) { GRAN_TRY(err, Relation rel = p0; int tcol = (int) tcol0 - 1; (*out = sift_daymask_begin((uint16) tcol, rel->rd_rel->relkind == RELKIND_INDEX ? sift_f2_rel(rel)->time_unit[0] == 1 : sift_f2_store_open(rel)->schema->cols[tcol].type != SIFT_COLT_DATE))); }
SiftStatus sift_r3_gpw_derived_add_try(void *dl, int g, void *gcols, int cnt, void *dicts, uint64 gran_len, SiftErrBuf *err) { GRAN_TRY(err, sift_derived_list_add(dl, (int) g, gcols, (int) cnt, dicts, gran_len, NULL)); }
SiftStatus sift_r3_gpw_derived_begin_try(void *rel, int nc, void *rows, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_derived_list_begin(rel, (int) nc, ((const SiftRows *) rows)->preagg_decl, ((const SiftRows *) rows)->derived, NULL, rows))); }
SiftStatus sift_r3_gpw_derived_finish_try(void *dl, int ng, uint64 *len_out, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_derived_list_finish(dl, (int) ng, NULL, len_out))); }
SiftStatus sift_r3_gpw_key_marks_add_try(void *m, void *gcols, int cnt, SiftErrBuf *err) { GRAN_TRY(err, sift_f2_key_marks_add_granule(m, gcols, (int) cnt)); }
SiftStatus sift_r3_gpw_key_marks_begin_try(void *cols, void *sc, const uint8 *sf, int ns, void *rel, bool in_mem, int tcol0, void **out, SiftErrBuf *err) { GRAN_TRY(err, SiftF2KeyMarksStream *m = sift_f2_key_marks_begin(cols, sc, sf, (int) ns); if (m && rel && !in_mem && sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_4) sift_f2_key_marks_enable_subgran(m, (uint16) tcol0); *out = m); }
SiftStatus sift_r3_gpw_key_marks_finish_try(void *m, uint64 cap_bytes, int ng, uint64 *len_out, void **out, SiftErrBuf *err) { GRAN_TRY(err, (sift_f2_key_marks_cap_subgran(m, cap_bytes), (*out = sift_f2_key_marks_finish(m, (int) ng, len_out)))); }
SiftStatus sift_r3_gpw_kll_build_sec_try(void *cx, void *p1, uint64 seed, void *aux, void *p3, void *p4, SiftErrBuf *err) { GRAN_TRY(err, const SiftRows *rows = p1;
	SiftF2KllCols kcols = *rows->kll;
	int *nsec = p4, before = *nsec;
	SiftSecInput *secs = p3;
	for (int s = 0; s < kcols.n; s++)
	kcols.k[s] = (uint16) Min(kcols.k[s], sift_aux_kll_explicit_k(aux, kcols.k[s]));
	SiftF2KllBuild *kll = sift_f2_kll_begin((MemoryContext) cx, &kcols, seed);
	for (int s = 0; s < kcols.n; s++)
	sift_f2_kll_add_col(kll, s, &rows->cols[kcols.col[s]], rows->nrows);
	(void) (sift_f2_kll_add_section(kll, secs, nsec), (*nsec > before ? (int) sift_aux_charge(aux, secs[*nsec - 1].len) : 0)));
}
SiftStatus sift_cm_gpw_meta_minor(bool b0, void *rel, bool *out_b1, uint64 *out_u0, SiftErrBuf *eb) { GRAN_TRY(eb, (b0 ? (*out_b1 = (rel ? sift_meta_resolve_minor(rel) : sift_format_version) >= SIFT_F2_FMT_2_4) : (*out_u0 = sift_meta_resolve_minor(rel)))); }
SiftStatus sift_r3_gpw_mstats_begin_try(uint16 nc, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_mstats_begin((uint16) nc))); }
SiftStatus sift_cm_gpw_mstats_finish(void *p0, uint64 ng, uint64 nrows, void **out_p2, uint64 *out_u2, SiftErrBuf *eb) { GRAN_TRY(eb, (*out_p2 = sift_mstats_finish(p0, (uint32) ng, nrows, out_u2))); }
SiftStatus sift_r3_gpw_mstats_granule_try(void *ms, void *gcols, int nc, int cnt, SiftErrBuf *err) { GRAN_TRY(err, sift_f2_mstats_granule(ms, gcols, (int) nc, (int) cnt)); }
SiftStatus sift_cm_gpw_preagg_add(void *p0, int64 i0, void *p1, int64 i1, void *p2, uint64 gran_len, bool *result_out, SiftErrBuf *eb) { GRAN_TRY(eb, (*result_out = sift_preagg_v2_add_granule(p0, (int) i0, p1, (int) i1, p2, gran_len))); }
SiftStatus sift_r3_gpw_preagg_begin_for_rows_try(void *rel, void *p1, void *dicts, void *gstart, int ng, void **out, SiftErrBuf *err) { GRAN_TRY(err, SiftPreaggPlan plan; const SiftRows *rows = p1; *out = NULL; if (sift_preagg_v2_plan(rows, dicts, gstart, (int) ng, &plan)) (plan.extrema_counts = sift_col_meta_preagg_extrema(rel)), (*out = sift_preagg_v2_begin(&plan, (int) ng, rows->preagg_share ? &rows->preagg_share->budget : NULL))); }
SiftStatus sift_r3_gpw_preagg_finish_try(void *pa, uint64 *len_out, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_preagg_v2_finish(pa, len_out))); }
SiftStatus sift_r3_gpw_promo_infer_try(void *col, int nrows, void *dict, void *out, bool *matched, SiftErrBuf *err) { GRAN_TRY(err, (*matched = sift_promo_infer(col, (int) nrows, dict, out))); }
SiftStatus sift_r3_gpw_promo_zone_try(void *promo, void *col, int cnt, void *z, SiftErrBuf *err) { GRAN_TRY(err, sift_promo_zone(promo, col, (int) cnt, z)); }
SiftStatus sift_cm_gpw_put_str_dict_chunk(void *raw, void *off, void *bytes, uint64 cnt, void *pol, SiftErrBuf *eb) { GRAN_TRY(eb, sift_cc_encode_strs(raw, off, bytes, (uint32) cnt, pol, NULL)); }
SiftStatus sift_r3_gpw_range_zone_types_try(void *rel, void *rows, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = (void *) sift_range_zone_types(rel, rows))); }
SiftStatus sift_r3_gpw_skip_join_try(void *rel, void *src, int n, void *aux, void *out_buf, bool *ok, SiftErrBuf *err) { GRAN_TRY(err, (*ok = sift_skip_join(rel, src, (int) n, aux, out_buf))); }
SiftStatus sift_r3_gpw_vers_maybe_compact_try(bool allow, void *vers, uint32 *fmt21_flags, SiftErrBuf *err) { GRAN_TRY(err, sift_vers_v2_maybe_compact(allow, vers, fmt21_flags)); }
SiftStatus sift_f2d_gran_cc_decode_try(void *cc, int64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode(cc, out)); }
SiftStatus sift_f2d_gran_cc_decode_range_try(void *cc, uint32 from, uint32 cnt, int64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_range(cc, (uint32) from, (uint32) cnt, out)); }
SiftStatus sift_f2d_gran_cc_decode_sel_try(void *cc, void *idx, uint32 m, int64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_sel(cc, idx, (uint32) m, out)); }
SiftStatus sift_cm_gran_cc_decode_strs_dict(void *blob, uint64 len, int64 cnt, void *off, void *bytes, void *ddict, SiftErrBuf *eb) { GRAN_TRY(eb, sift_cc_decode_strs_dict(NULL, blob, (uint32) len, (int) cnt, (int) cnt, 0, off, bytes, ddict)); }
SiftStatus sift_f2d_gran_cc_decode_strs_into_try(const uint8 *blob, uint32 len, int cnt, uint32 *off, void *dst, uint64 cap, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_strs_into(blob, (uint32) len, (int) cnt, off, dst, cap)); }
SiftStatus sift_f2d_gran_cc_decode_u32_try(void *cc, uint32 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_u32(cc, out)); }
SiftStatus sift_f2d_gran_cc_strs_bytes_try(const uint8 *blob, uint32 len, int cnt, uint64 *out_bytes, SiftErrBuf *err) { GRAN_TRY(err, (*out_bytes = sift_cc_strs_bytes(blob, (uint32) len, (int) cnt))); }
SiftStatus sift_f2d_gran_chunk_put_tids_try(void *body, const uint64 *tids, int n, void *ref_, void *opt, SiftErrBuf *err) { GRAN_TRY(err, sift_chunk_put_tids(body, tids, (int) n, ref_, opt)); }
SiftStatus sift_f2d_gran_chunk_tids_head_try(void *ck, int nrows, int w, uint64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_chunk_tids_head(ck, (int) nrows, (int) w, out)); }
SiftStatus sift_cm_gran_part_buf_pad8(void *p0, SiftErrBuf *eb) { GRAN_TRY(eb, sift_part_buf_pad8(p0)); }
SiftStatus sift_cm_gran_part_buf_zero(void *p0, uint64 len, SiftErrBuf *eb) { GRAN_TRY(eb, sift_part_buf_zero(p0, len)); }
SiftStatus sift_f2d_gran_prefix_get_head_try(void *b, void *end, void *px, size_t *consumed, SiftErrBuf *err) { GRAN_TRY(err, (*consumed = (uint64) sift_prefix_get_head(b, end, px))); }
SiftStatus sift_f2d_gran_prefix_put_head_try(void *s, void *px, SiftErrBuf *err) { GRAN_TRY(err, sift_prefix_put_head(s, px)); }
SiftStatus sift_f2d_gran_sb_append(void *s, const uint8 *data, size_t len, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_append(s, data, (size_t) len)); }
SiftStatus sift_f2d_gran_sb_init(void *s, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_init(s)); }
SiftStatus sift_f2d_gran_sb_pad8(void *s, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_pad8(s)); }
SiftStatus sift_f2d_gran_sb_spaces(void *s, int n, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_spaces(s, (int) n)); }
SiftStatus sift_r3_granule_part_dict_try(void *v, int col, int kind, void **out_pd, SiftErrBuf *err) { GRAN_TRY(err, (*out_pd = (void *) sift_granule_part_dict(v, (int) col, (SiftDictKind) kind))); }
SiftStatus sift_cm_part_buf_append(void *p0, void *p1, uint64 len, SiftErrBuf *eb) { GRAN_TRY(eb, sift_part_buf_append(p0, p1, len)); }
SiftStatus sift_r3_sb_char(void *s, char ch, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_char(s, (char) ch)); }
SiftStatus sift_r3_gpw_tid_hash_add_try(void *b, const uint64 *tids, uint16 nrows, SiftErrBuf *err) { GRAN_TRY(err, sift_tid_hash_build_add(b, tids, (uint16) nrows)); }
SiftStatus sift_r3_gpw_tid_hash_begin_try(void *b, uint64 nrows, uint32 ng, uint64 *len_out, SiftErrBuf *err) { GRAN_TRY(err, sift_tid_hash_build_begin(b, nrows, (uint32) ng, len_out)); }
SiftStatus sift_r3_gpw_tid_hash_build_try(void *rows, uint16 level, void *gstart, int ng, bool has_rpack, uint64 *len_out, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_tid_hash_build(rows, (uint16) level, gstart, (int) ng, has_rpack, len_out))); }
SiftStatus sift_r3_gpw_tid_hash_end_try(void *b, void *dir, uint32 ng, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_tid_hash_build_end(b, dir, (uint32) ng))); }

/* ---- 3. JSONB / Array Shredding PG Fallback Leaves ---- */
typedef struct CR3JsonbVal {
	int ty;
	bool boolean;
	const void *ptr;
	int len;
} CR3JsonbVal;
typedef struct CR3ArrElem {
	bool isnull, is_int;
	int64 ival;
	const char *str_ptr;
	int str_len;
	void *str_free_ptr;
} CR3ArrElem;
typedef struct Flip7ShredKeysCleanup {
	dlist_node link;
	MemoryContextCallback reset;
	SiftShred *shred;
} Flip7ShredKeysCleanup;
static dlist_head flip7_live_shred_keys = DLIST_STATIC_INIT(flip7_live_shred_keys);
static void flip7_shred_keys_unlink(void *a) { dlist_delete(&((Flip7ShredKeysCleanup *) a)->link); }
static void flip7_shred_keys_at_exit(int c, Datum a) {
	dlist_iter it;
	dlist_foreach(it, &flip7_live_shred_keys)
		sift_shred_reset_keys(dlist_container(Flip7ShredKeysCleanup, link, it.cur)->shred);
}
static void decode_jbv(const JsonbValue *v, CR3JsonbVal *o) {
	*o = (CR3JsonbVal) {(int) v->type, v->type == jbvBool && v->val.boolean, v->type == jbvString ? (const void *) v->val.string.val : v->type == jbvNumeric ? (const void *) v->val.numeric : v->type == jbvBinary ? (const void *) v->val.binary.data : NULL, v->type == jbvString ? v->val.string.len : v->type == jbvBinary ? v->val.binary.len : 0};
}
const char *sift_shred_pay_jsonb(const void *ev, uint32 *len) {
	Jsonb *jb = JsonbValueToJsonb((JsonbValue *) ev);
	*len = VARSIZE(jb);
	return (const char *) jb;
}
void sift_r3_arr_iter_end(void *it) { (it ? (array_free_iterator(it), 0) : 0); }
bool sift_cm_jsonb_desc_attr_info(uint64 typid) { return sift_shred_array_elem_ok(get_element_type((Oid) typid)); }
void sift_cm_jsonb_present_mask(uint64 info, int64 col, bool *result_out) { HeapTuple tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum((Oid) info), Int16GetDatum((AttrNumber) col)); *result_out = !HeapTupleIsValid(tp) || !((Form_pg_attribute) GETSTRUCT(tp))->attnotnull; if (HeapTupleIsValid(tp)) ReleaseSysCache(tp); }
bool sift_r3_recheck_json_null_cast_raises(void) { return SIFT_JSON_NULL_CAST_RAISES; }
void sift_cm_recheck_numeric_int8(void *p0, int64 *out_i0, bool *out_b0) { (uint64) (*out_i0 = sift_numeric_int8(p0, out_b0)); }
uint32 sift_r3_shred_limit(int which, uint32 def) { uint32 d = (uint32) def; return which == 0 ? sift_limit_or(shred_elems, d) : which == 1 ? sift_limit_or(shred_keys, d) : which == 3 ? sift_limit_or(shred_spec_bytes, d) : which == 4 ? sift_limit_or(shred_leaves, d) : which == 5 ? sift_limit_or(shred_groups, d) : which == 6 ? sift_limit_or(shred_steps, d) : which == 7 ? sift_limit_or(shred_text, d) : sift_limit_or(shred_key_bytes, d); }
SiftStatus sift_r3_arr_iter_begin(void *p0, uint32 *elem_oid_out, void **it_out, SiftErrBuf *err) { CF_TRY(err, ArrayType *arr = p0; Oid elem = ARR_ELEMTYPE(arr); ArrayMetaState meta = {.element_type = elem}; sift_rs_shred_arr_elem_meta(elem, FLOAT8PASSBYVAL, &meta.typlen, &meta.typbyval, &meta.typalign), (*elem_oid_out = elem), (*it_out = array_create_iterator(arr, 0, &meta))); }
SiftStatus sift_r3_arr_iter_next(void *it, uint32 elem_oid, void *out, bool *has_next_out, SiftErrBuf *err) {
	CF_TRY(err, Datum d;
	bool nl = false;
	if ((*has_next_out = array_iterate(it, &d, &nl))) {
	Oid eo = (Oid) elem_oid;
	text *t = !nl && !sift_rs_shred_arr_is_int(eo) ? DatumGetTextPP(d) : NULL;
	*(CR3ArrElem *) out = (CR3ArrElem) {.isnull = nl, .is_int = !nl && !t, .ival = !nl && !t ? (eo == INT2OID ? DatumGetInt16(d) : eo == INT4OID ? DatumGetInt32(d) : DatumGetInt64(d)) : 0, .str_ptr = t ? VARDATA_ANY(t) : NULL, .str_len = t ? (int) VARSIZE_ANY_EXHDR(t) : 0, .str_free_ptr = t && (Pointer) t != DatumGetPointer(d) ? (void *) t : NULL};
	});
}
SiftStatus sift_r3_check_stack_depth(SiftErrBuf *err) { CF_TRY(err, if (unlikely(stack_is_too_deep())) check_stack_depth()); }
SiftStatus sift_r3_int8_out(int64 v, void **out, SiftErrBuf *err) { CF_TRY(err, ((*out = DatumGetCString(DirectFunctionCall1(int8out, Int64GetDatum(v)))))); }
SiftStatus sift_cm_jb_get_key(void *cont, void *key, int64 len, void *jbv_buf, void *p3, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, ((*result_out = getKeyJsonValueFromContainer((JsonbContainer *) cont, key, len, jbv_buf) != NULL), *result_out ? (decode_jbv(jbv_buf, p3), 0) : 0)); }
SiftStatus sift_cm_jb_iter_init(void *cont, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = JsonbIteratorInit((JsonbContainer *) cont))); }
SiftStatus sift_cm_jb_iter_next(void *it_io, void *jbv_buf, void *p2, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, JsonbIterator *it = *(void **) it_io; JsonbIteratorToken tok = JsonbIteratorNext(&it, jbv_buf, true); (*(void **) it_io = it), (*result_out = (int) tok), (tok == WJB_KEY || tok == WJB_VALUE || tok == WJB_ELEM ? (decode_jbv(jbv_buf, p2), 0) : 0)); }
SiftStatus sift_cm_jsonb_shred_ensure(void *p1, void *p0, SiftErrBuf *eb) { CF_TRY(eb, static bool hooked = false; Flip7ShredKeysCleanup *e = MemoryContextAlloc(p1, sizeof*e); (void) (!hooked && (hooked = true) ? (sift_shm_register_before_exit(flip7_shred_keys_at_exit, 0), 0) : 0, (*e = (Flip7ShredKeysCleanup) {.shred = p0, .reset = {.func = flip7_shred_keys_unlink, .arg = e}}), dlist_push_head(&flip7_live_shred_keys, &e->link), MemoryContextRegisterResetCallback(p1, &e->reset))); }
SiftStatus sift_cm_jsonb_shred_row_fill(bool b0, uint64 u0, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = b0 ? (void *) DatumGetArrayTypeP((Datum) u0) : (void *) DatumGetJsonbP((Datum) u0))); }
SiftStatus sift_r3_numeric_float8(void *num, double *out, SiftErrBuf *err) { CF_TRY(err, ((*out = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, NumericGetDatum((Numeric) num)))))); }
SiftStatus sift_r3_numeric_out(void *num, void **out, SiftErrBuf *err) { CF_TRY(err, ((*out = DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum((Numeric) num)))))); }
SiftStatus sift_cm_numeric_scale(void *p0, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, ((*result_out = DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum((Numeric) p0)))))); }
SiftStatus sift_r3_recheck_format_type(uint32 typid, void **out, SiftErrBuf *err) { CF_TRY(err, *out = format_type_be((Oid) typid)); }
SiftStatus sift_r3_recheck_init_fmgr(void *mcxt, void *spec, void **err_cx_out, void **in_fns_out, SiftErrBuf *err) { CF_TRY(err, MemoryContext old = MemoryContextSwitchTo(mcxt); const SiftShredSpec *sp = spec; FmgrInfo *fns = palloc0(Max(sp->ncols, 1) * sizeof(FmgrInfo)); *err_cx_out = AllocSetContextCreate(mcxt, "sift shred recheck errors", ALLOCSET_SMALL_SIZES); for (int i = 0; i < sp->ncols; i++) if (OidIsValid(sift_rs_shred_recheck_input_fn((int) sp->cols[i].type))) fmgr_info(sift_rs_shred_recheck_input_fn((int) sp->cols[i].type), &fns[i]); (*in_fns_out = fns), MemoryContextSwitchTo(old)); }
SiftStatus sift_r3_recheck_input_call_safe(void *in_fns, int col, int shred_ty, void *err_cx, void *text, bool *ok_out, int64 *ival_out, double *fval_out, void **edata_out, SiftErrBuf *err) {
	CF_TRY(err, ErrorSaveContext esc = {T_ErrorSaveContext, .details_wanted = true};
	MemoryContext old = MemoryContextSwitchTo(err_cx);
	Datum d = 0;
	bool ok = false;
	ok = InputFunctionCallSafe(&((FmgrInfo *) in_fns)[col], text, InvalidOid, -1, (Node *) &esc, &d);
	MemoryContextSwitchTo(old);
	SiftShredType st = (SiftShredType) shred_ty;
	(void) (pfree(text), (*ok_out = ok), (*edata_out = ok ? NULL : esc.error_data), ok ? (st == SIFT_SHRED_FLOAT4 || st == SIFT_SHRED_FLOAT8 ? (*fval_out = st == SIFT_SHRED_FLOAT4 ? sift_f4_datum_wide(d) : DatumGetFloat8(d)) : (*ival_out = st == SIFT_SHRED_BOOL ? DatumGetBool(d) : st == SIFT_SHRED_INT2 ? DatumGetInt16(d) : st == SIFT_SHRED_INT4 ? DatumGetInt32(d) : DatumGetInt64(d))) : 0));
}
SiftStatus sift_r3_recheck_save_error(void *err_cx, int code_tag, const char *msg, void **edata_out, SiftErrBuf *err) { CF_TRY(err, ErrorSaveContext esc = {T_ErrorSaveContext, .details_wanted = true}; MemoryContext old = MemoryContextSwitchTo(err_cx); errsave((Node *) &esc, (errcode(sift_rs_shred_save_sqlstate((int) code_tag)), errmsg("%s", (const char *) msg))); MemoryContextSwitchTo(old); *edata_out = esc.error_data); }
SiftStatus sift_cm_recheck_value_text(void *p0, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, const CR3JsonbVal *v = p0; *result_out = v->ty == jbvString ? pnstrdup(v->ptr, v->len) : v->ty == jbvNumeric ? DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum((Numeric) v->ptr))) : v->ty == jbvBool ? pstrdup(v->boolean ? "true" : "false") : v->ty == jbvBinary ? JsonbToCString(NULL, (JsonbContainer *) v->ptr, v->len) : NULL); }
SiftStatus sift_cm_shred_call_pay_fn(void *p0, void *p1, void **out_p2, uint64 *out_u0, SiftErrBuf *eb) { CF_TRY(eb, uint32 l = 0; ((*out_p2 = (void *) ((const char *(*)(const void *, uint32 *)) p0)(p1, &l)), (*out_u0 = l))); }
SiftStatus sift_cm_shred_ctx_create(bool small, void *parent, bool cached, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = small ? AllocSetContextCreate(parent ? parent : CurrentMemoryContext, "sift shred keys", ALLOCSET_SMALL_SIZES) : sift_mem_allocset_create(parent ? parent : CurrentMemoryContext, cached ? "sift cache shred" : "sift shred"))); }
SiftStatus sift_cm_shred_held_int(uint64 len, SiftErrBuf *eb) { CF_TRY(eb, SIFT_FAIL_CORRUPT("sift: a kept jsonb value of %u bytes is not one", (uint32) len)); }

/* ---- 4. Types / Numeric / DictCache / Shape Leaves ---- */
typedef struct Flip7DictKey {
	Oid spc_oid, db_oid;
	RelFileNumber rel_number;
	BlockNumber header_blk;
	uint64 gen_id, ndocs;
	int32 col;
	uint32 unit;
} Flip7DictKey;
typedef struct Flip7Unpin {
	MemoryContextCallback cb;
	uint64 ent_id;
	void (*unpin_cb)(uint64);
} Flip7Unpin;
static SiftCacheCounts flip7_dc_counts;
static SiftCacheKind flip7_dc_kind;
static void (*flip7_relcache_cb)(void);
static void flip7_relcache_tramp(Datum a, int c, uint32 h) {
	if (flip7_relcache_cb)
		flip7_relcache_cb();
}
static void flip7_unpin_tramp(void *a) {
	Flip7Unpin *u = a;
	if (u->unpin_cb)
		u->unpin_cb(u->ent_id);
}
static Datum flip7_pow10(int scale) {
	static Datum pow10[SIFT_COL_MAX_WIDE_SCALE + 1];
	if (pow10[scale] == (Datum) 0) {
		MemoryContext old = MemoryContextSwitchTo(TopMemoryContext);
		char txt[SIFT_COL_MAX_WIDE_SCALE + 2] = "1";
		memset(txt + 1, '0', scale);
		txt[scale + 1] = '\0';
		pow10[scale] = DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
		MemoryContextSwitchTo(old);
	}
	return pow10[scale];
}
static Datum flip7_num_scaled(int scale, Datum val, SiftColRound round) {
	Datum sc = DirectFunctionCall2(numeric_mul, val, flip7_pow10(scale));
	return round == SIFT_COL_ROUND_DOWN ? DirectFunctionCall1(numeric_floor, sc) : round == SIFT_COL_ROUND_UP ? DirectFunctionCall1(numeric_ceil, sc) : DirectFunctionCall2(numeric_round, sc, Int32GetDatum(0));
}
static int64 shape_ekey(Oid sub, Datum d) { return sub == INT4OID ? DatumGetInt32(d) : sub == DATEOID ? DatumGetDateADT(d) : DatumGetInt64(d); }
static const Oid flip7_shape_fn[] = {
	[SIFT_COLW_R_CONTAINS - SIFT_COLW_SHAPE_FIRST] = F_RANGE_CONTAINS, [SIFT_COLW_R_CONTAINED - SIFT_COLW_SHAPE_FIRST] = F_RANGE_CONTAINED_BY, [SIFT_COLW_R_OVERLAPS - SIFT_COLW_SHAPE_FIRST] = F_RANGE_OVERLAPS,
	[SIFT_COLW_R_BEFORE - SIFT_COLW_SHAPE_FIRST] = F_RANGE_BEFORE, [SIFT_COLW_R_AFTER - SIFT_COLW_SHAPE_FIRST] = F_RANGE_AFTER, [SIFT_COLW_R_OVERLEFT - SIFT_COLW_SHAPE_FIRST] = F_RANGE_OVERLEFT,
	[SIFT_COLW_R_OVERRIGHT - SIFT_COLW_SHAPE_FIRST] = F_RANGE_OVERRIGHT, [SIFT_COLW_R_ADJACENT - SIFT_COLW_SHAPE_FIRST] = F_RANGE_ADJACENT, [SIFT_COLW_R_ELEM - SIFT_COLW_SHAPE_FIRST] = F_RANGE_CONTAINS_ELEM,
	[SIFT_COLW_N_SUB - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUB, [SIFT_COLW_N_SUBEQ - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUBEQ, [SIFT_COLW_N_SUP - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUP,
	[SIFT_COLW_N_SUPEQ - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUPEQ, [SIFT_COLW_N_OVERLAP - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_OVERLAP, [SIFT_COLW_R_EQ - SIFT_COLW_SHAPE_FIRST] = F_RANGE_EQ,
	[SIFT_COLW_N_EQ - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_EQ, [SIFT_COLW_R_EMPTY - SIFT_COLW_SHAPE_FIRST] = F_ISEMPTY_ANYRANGE, [SIFT_COLW_R_NONEMPTY - SIFT_COLW_SHAPE_FIRST] = F_ISEMPTY_ANYRANGE,
	[SIFT_COLW_R_LOWER_INF - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INF_ANYRANGE, [SIFT_COLW_R_LOWER_FIN - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INF_ANYRANGE, [SIFT_COLW_R_UPPER_INF - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INF_ANYRANGE,
	[SIFT_COLW_R_UPPER_FIN - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INF_ANYRANGE, [SIFT_COLW_R_LOWER_INC - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INC_ANYRANGE, [SIFT_COLW_R_LOWER_EXC - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INC_ANYRANGE,
	[SIFT_COLW_R_UPPER_INC - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INC_ANYRANGE, [SIFT_COLW_R_UPPER_EXC - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INC_ANYRANGE,
};
int sift_flip7_col_unit_def_shape(void *unit, int col) { return sift_col_def_shape(sift_col_def(((const SiftColUnit *) unit)->src, (int) col)); }
int sift_flip7_dc_backend_cache_kb(void) { return sift_backend_cache_kb; }
void sift_flip7_dc_dict_meta(void *d, uint32 *n_out, bool *needs_built_cb) { ((*n_out = ((SiftCDict *) d)->n), (*needs_built_cb = !((SiftCDict *) d)->slots || !((SiftCDict *) d)->sorted)); }
void sift_cm_dc_dict_set_built(void *p0, void *cb, void *p2) { (((SiftCDict *) p0)->built = (void (*)(SiftCDict *, void *)) cb), (((SiftCDict *) p0)->built_arg = p2); }
void sift_flip7_dc_entry_key(void *index, void *entry, int col, uint32 unit, void *out) { Relation idx = index; const SiftSegEntry *e = entry; *(Flip7DictKey *) out = (Flip7DictKey) {idx->rd_locator.spcOid, idx->rd_locator.dbOid, idx->rd_locator.relNumber, e->header_blk, e->gen, e->ndocs, (int32) col, (uint32) unit}; }
bool sift_flip7_dc_head_matches(void *hd, void *h) { return ((const SegHead *) hd)->hdrlen == SEG_HDRLEN((const SiftSegHeaderData *) h) && memcmp(((const SegHead *) hd)->hdr, h, ((const SegHead *) hd)->hdrlen) == 0; }
void sift_flip7_dc_index_loc(void *index, uint32 *spc, uint32 *db, uint32 *rel) { (*spc = ((Relation) index)->rd_locator.spcOid), (*db = ((Relation) index)->rd_locator.dbOid), (*rel = ((Relation) index)->rd_locator.relNumber); }
void sift_flip7_dc_note_hit(bool hit) { sift_cache_counted(&flip7_dc_counts, hit), sift_cache_stats_note(SIFT_CACHE_CLS_DICT, hit); }
void sift_flip7_dc_seg_key(void *seg, int col, uint32 unit, void *out, void **seg_mcxt_out) { Relation idx = ((SiftColSegment *) seg)->index; const SiftSegEntry *e = &((SiftColSegment *) seg)->entry; *(Flip7DictKey *) out = (Flip7DictKey) {idx->rd_locator.spcOid, idx->rd_locator.dbOid, idx->rd_locator.relNumber, e->header_blk, e->gen, e->ndocs, (int32) col, (uint32) unit}; *seg_mcxt_out = ((SiftColSegment *) seg)->mcxt; }
uint64 sift_flip7_dc_snap_gen(void *snap, int idx) { return ((const SiftDirSnapshot *) snap)->segs[idx].gen; }
void sift_flip7_dc_snap_info(void *snap, uint32 *version_out, int *nsegs_out) { ((*version_out = ((const SiftDirSnapshot *) snap)->version), (*nsegs_out = ((const SiftDirSnapshot *) snap)->nsegs)); }
void sift_cm_types_att_info(void *p0, uint64 *out_u0, int64 *out_i0, void **out_p1) { Form_pg_attribute a = p0; int32 tm = a->atttypmod; *out_u0 = getBaseTypeAndTypmod(a->atttypid, &tm); *out_i0 = tm; *out_p1 = NameStr(a->attname); }
uint8 sift_flip7_types_classify_extra(uint32 typid) { return type_is_enum((Oid) typid) ? SIFT_COLT_ENUM : (OidIsValid(get_element_type((Oid) typid)) || type_is_range((Oid) typid) || type_is_multirange((Oid) typid)) ? SIFT_COLT_VARLENA : SIFT_COLT_OTHER; }
bool sift_flip7_types_is_array(uint32 typid) { Oid e = get_element_type((Oid) typid); return OidIsValid(e) && get_array_type(e) == (Oid) typid; }
SiftStatus sift_cm_col_image_numeric(uint64 len, SiftErrBuf *eb) { CF_TRY(eb, SIFT_DAMAGE_DATA(NULL, errmsg("sift_col: a numeric image of %u bytes is damaged", (uint32) len))); }
SiftStatus sift_cm_dc_pin_register(void *mcxt, uint64 ent_id, void *unpin_cb, SiftErrBuf *eb) { CF_TRY(eb, Flip7Unpin *u = MemoryContextAlloc(mcxt, sizeof(Flip7Unpin)); (*u = (Flip7Unpin) {{flip7_unpin_tramp, u, NULL}, ent_id, unpin_cb}), MemoryContextRegisterResetCallback(mcxt, &u->cb)); }
SiftStatus sift_cm_dc_register(void *p0, void *p1, void *p2, void *p3, void *p4, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_cache_create_context("sift cache dictionaries")), (flip7_dc_kind = (SiftCacheKind) {.name = "col_dictcache", .oldest = p0, .evict_one = p1, .evict_all = p2, .counts = &flip7_dc_counts, .bytes = p3}), (flip7_relcache_cb = p4), sift_cache_register(&flip7_dc_kind), sift_syscache_register(RELOID, flip7_relcache_tramp, 0)); }
SiftStatus sift_cm_dc_rel_exists(uint64 spc_oid, uint64 rel_number, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = OidIsValid(RelidByRelfilenumber((Oid) spc_oid == MyDatabaseTableSpace ? InvalidOid : (Oid) spc_oid, (RelFileNumber) rel_number)))); }
SiftStatus sift_cm_shape_decide(void *p2, void *p0, int64 i1, bool unary, void *fn_info, uint64 operand, bool negate, SiftErrBuf *eb) {
	CF_TRY(eb, SiftColSel *rows = p2;
	SiftColVec v;
	uint32 *idx = palloc((rows->count + SIFT_COL_IDXPAD) * sizeof(uint32)); /* check-memory: allow bounded by unit, granule, plan, or directory size */
	sift_col_read(p0, (int) i1, rows, &v), sift_col_sel_idx(rows, idx);
	for (uint32 k = 0; k < rows->count; k++) {
	uint32 len = SIFT_COL_DICT_LEN(v.dict, v.codes[k]);
	void *img = memcpy(palloc(len), SIFT_COL_DICT_STR(v.dict, v.codes[k]), len);
	if (DatumGetBool(unary ? FunctionCall1(fn_info, PointerGetDatum(img)) : FunctionCall2(fn_info, PointerGetDatum(img), (Datum) operand)) == negate)
	sift_col_bit_clear(rows->bits, idx[k]);
	pfree(img);
	}
	pfree(idx), sift_col_sel_count(rows));
}
SiftStatus sift_cm_shape_elem_key(uint64 typid, uint64 operand, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, *result_out = shape_ekey(lookup_type_cache((Oid) typid, TYPECACHE_RANGE_INFO)->rngelemtype->type_id, (Datum) operand)); }
SiftStatus sift_cm_shape_fmgr_init(void *mcxt, int64 shape, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, FmgrInfo *fn = MemoryContextAllocZero(mcxt, sizeof(FmgrInfo)); fmgr_info_cxt(flip7_shape_fn[shape - SIFT_COLW_SHAPE_FIRST], fn, mcxt), (*result_out = fn)); }
SiftStatus sift_cm_shape_inet_info(uint64 u0, bool *out_b0, int64 *out_i1, uint64 *out_u1, SiftErrBuf *eb) { CF_TRY(eb, inet *ip = DatumGetInetPP((Datum) u0); (*out_b0 = ip_family(ip) == PGSQL_AF_INET), (*out_i1 = ip_bits(ip)), memcpy(out_u1, ip_addr(ip), *out_b0 ? 4 : 8)); }
SiftStatus sift_cm_shape_range_deser(uint64 u0, bool *out_b0, bool *out_b1, bool *out_b2, bool *out_b3, int64 *out_i3, int64 *out_i1, int64 *out_i2, SiftErrBuf *eb) {
	CF_TRY(eb, static Oid tc_type = InvalidOid;
	static TypeCacheEntry *tc = NULL;
	const RangeType *r = DatumGetRangeTypeP((Datum) u0);
	RangeBound lo, hi;
	if (tc_type != RangeTypeGetOid(r))
	(tc = lookup_type_cache(RangeTypeGetOid(r), TYPECACHE_RANGE_INFO)), (tc_type = RangeTypeGetOid(r));
	(void) (range_deserialize(tc, r, &lo, &hi, out_b0), (*out_b1 = lo.infinite), (*out_b2 = lo.inclusive), (*out_b3 = hi.infinite), (*out_i3 = hi.inclusive), (*out_i1 = !*out_b0 && !lo.infinite ? shape_ekey(tc->rngelemtype->type_id, lo.val) : 0), (*out_i2 = !*out_b0 && !hi.infinite ? shape_ekey(tc->rngelemtype->type_id, hi.val) : 0)));
}
SiftStatus sift_cm_shape_range_elem_oid(uint64 typid, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, TypeCacheEntry *tc = type_is_range((Oid) typid) ? lookup_type_cache((Oid) typid, TYPECACHE_RANGE_INFO) : NULL; *result_out = tc && tc->rngelemtype && lookup_type_cache(tc->rngelemtype->type_id, TYPECACHE_CMP_PROC)->cmp_proc == tc->rng_cmp_proc_finfo.fn_oid ? tc->rngelemtype->type_id : InvalidOid); }
SiftStatus sift_cm_types_datum_to_values(void *p0, void *p1, uint64 u0, int64 attlen, bool attbyval, SiftErrBuf *eb) {
	CF_TRY(eb, const SiftColDef *def = p0;
	SiftColValue *v = p1;
	Datum d = (Datum) u0;
	int16 al = (int16) attlen;
	if (def->type == SIFT_COLT_BYTEA || def->type == SIFT_COLT_VARLENA || (def->type != SIFT_COLT_INTERVAL && !attbyval && al == -1)) {
	struct varlena *img = pg_detoast_datum((struct varlena *) DatumGetPointer(d));
	(v->v.s = (const char *) img), (v->len = VARSIZE(img));
	if ((def->type == SIFT_COLT_BYTEA || def->type == SIFT_COLT_VARLENA) && sift_col_def_arrlen_head(def)) {
	const ArrayType *a = (const ArrayType *) img;
	(v[1].v.i = ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a))), (v[2].v.i = ARR_NDIM(a) > 0 && v[1].v.i > 0 ? ARR_DIMS(a)[0] : 0), (v[2].isnull = v[2].v.i == 0), (v->isnull |= (def->flags & SIFT_COLD_NOIMAGE) && (ARR_NDIM(a) == 0 || (ARR_NDIM(a) == 1 && ARR_LBOUND(a)[0] == 1)));
	}
	} else if (def->type == SIFT_COLT_INTERVAL)
	sift_col_interval_lanes(DatumGetIntervalP(d), &v[0].v.i, &v[1].v.i, &v[2].v.i);
	else if (attbyval) {
	char *buf = palloc(al);
	store_att_byval(buf, d, al), (v->v.s = buf), (v->len = al);
	} else
	(v->v.s = al > 0 ? DatumGetPointer(d) : DatumGetCString(d)), (v->len = al > 0 ? al : (uint32) strlen(v->v.s) + 1));
}
SiftStatus sift_cm_types_format_type(uint64 typid, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = format_type_be((Oid) typid))); }
SiftStatus sift_cm_types_key_numeric(int64 key, int64 scale, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = NumericGetDatum(int64_div_fast_to_numeric(key, (int) scale)))); }
SiftStatus sift_cm_types_numeric_datum_detoast(uint64 u0, void **out_p0, uint64 *out_u1, uint64 *out_u2, SiftErrBuf *eb) { CF_TRY(eb, Datum val = (Datum) u0; Numeric n = DatumGetNumeric(val); (*out_p0 = n), (*out_u1 = VARSIZE(n)), (*out_u2 = NumericGetDatum(n))); }
SiftStatus sift_cm_types_numeric_fits(uint64 value, int64 scale, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, Datum val = (Datum) value; Numeric n = DatumGetNumeric(val); *result_out = (!numeric_is_nan(n) && !numeric_is_inf(n) && DatumGetInt32(DirectFunctionCall2(numeric_cmp, DirectFunctionCall1(numeric_abs, DirectFunctionCall2(numeric_mul, val, flip7_pow10((int) scale))), flip7_pow10(SIFT_COL_MAX_SCALE))) < 0)); }
SiftStatus sift_cm_types_numeric_image(uint64 value, bool b0, void **out_p0, int64 *out_i1, SiftErrBuf *eb) { CF_TRY(eb, Datum val = (Datum) value; ((*out_p0 = DatumGetCString(DirectFunctionCall1(numeric_out, val))), (b0 ? (*out_i1 = DatumGetInt32(DirectFunctionCall1(numeric_scale, val))) : 0))); }
SiftStatus sift_cm_types_numeric_is_nan(uint64 value, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, Datum val = (Datum) value; (*result_out = numeric_is_nan(DatumGetNumeric(val)))); }
SiftStatus sift_cm_types_numeric_is_special_or_scale(uint64 value, int64 expected_scale, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, Datum val = (Datum) value; Numeric n = DatumGetNumeric(val); *result_out = (numeric_is_nan(n) || numeric_is_inf(n) || DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(n))) != (int) expected_scale)); }
SiftStatus sift_cm_types_numeric_key_slow(uint64 value, int64 i1, int64 round, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, Datum val = (Datum) value; (*result_out = DatumGetInt64(DirectFunctionCall1(numeric_int8, flip7_num_scaled((int) i1, val, (SiftColRound) round))))); }
SiftStatus sift_cm_types_numeric_wide_key(uint64 value, int64 i1, int64 round, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, Datum val = (Datum) value; (*result_out = DatumGetCString(DirectFunctionCall1(numeric_out, flip7_num_scaled((int) i1, val, (SiftColRound) round))))); }
SiftStatus sift_cm_types_values_to_datum(void *p0, void *p1, void *cx, int64 typlen, uint64 *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, const SiftColDef *def = p0;
	const SiftColValue *v = p1;
	MemoryContext old = MemoryContextSwitchTo(cx);
	if (def->type == SIFT_COLT_NUMERIC || def->type == SIFT_COLT_INTERVAL)
	*result_out = def->type == SIFT_COLT_INTERVAL ? IntervalPGetDatum(sift_col_lanes_interval(v[0].v.i, v[1].v.i, v[2].v.i)) : v->isnull ? sift_col_numeric_exception(v->xp, v->xplen) : def->store == SIFT_COLS_STR ? sift_col_image_numeric((const uint8 *) v->v.s, v->len, (int32) v[1].v.i) : def->lanes == 2 ? sift_col_w128_numeric(sift_col_wide_join(v[0].v.i, v[1].v.i), def->scale) : sift_col_key_numeric(def->scale, v->v.i);
	else {
	int64 word = 0;
	memcpy(&word, v->v.s, (int16) typlen), (*result_out = fetch_att(&word, true, (int16) typlen));
	}
	MemoryContextSwitchTo(old));
}
SiftStatus sift_cm_types_w128_numeric(void *txt, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1)))); }

/* ---- 5. Source-Fold Leaves ---- */
typedef struct FoldBin {
	int key;
	SiftDateBin bin;
	const SiftVec *src;
	int64 *out;
	SiftVec vec;
} FoldBin;
struct SiftSrcFold {
	SiftSrcFoldArgs a;
	MemoryContext cx;
	SiftAggInput in;
	SiftAggVexpr *quals;
	List *residual;
	SiftVec vec[SIFT_AGG_MAX_COLS], tidvec;
	const SiftVec *scope_member;
	SiftVec **keyvec, **argvec, **fact;
	int nbins, nderived;
	FoldBin *bins;
	SiftAggDerived *derived;
	SiftAggBq *bq, *bq_prefix, *bq_uncast;
	SiftClause *gate_clause;
	SiftAggPipe *pipe;
	SiftBatchSel bs;
	const uint64 *tag;
	SiftAggSource *src;
	bool count_only;
	SiftAggGroup *into;
	uint64 gated_scratch[SIFT_VEC_WORDS];
	void *rs;
	SiftRsOwned *own;
};
static bool fold_reads_vatt(Node *n, void *vatt) { return n && ((IsA(n, Var) && ((const Var *) n)->varattno == *(const int *) vatt) || expression_tree_walker(n, fold_reads_vatt, vatt)); }
static bool fold_sl(const SiftAggSpec *s, SiftAggCol c) { return c.derive > 0 && sift_agg_pgexpr_sourceless(s, &s->derive[c.derive - 1]); }
static int fold_col_for(SiftSrcFold *f, SiftAggCol c, bool takes_nan, int gate) {
	if (c.derive > 0)
		c = f->a.spec->derive[c.derive - 1].src;
	SiftAggClass cls = sift_agg_col_class(&c);
	int attno = sift_agg_col_batch_attno(&c), vatt = sift_agg_col_input_attno(&c), slot = 0;
	bool is_new = false;
	SIFT_INVARIANT((c.attno > 0 || c.attno == SIFT_AGG_SCORE_ATTNO || sift_agg_attno_found(c.attno) >= 0) && cls != SAGG_C_NONE, "column %d of relation %s is not one the source fold reads", c.attno, sift_rel_label(f->a.spec->relid));
	bool reads_vatt = fold_reads_vatt((Node *) f->a.spec->vqual, &vatt);
	SIFT_RS_CALL(NULL, sift_rs_srcfold_add_col(f->rs, attno, c.jmember, (int) cls, takes_nan, gate, vatt, c.jsonb_cast, c.jint, sift_agg_vatt_raises(vatt), reads_vatt, f->in.ncols, &slot, &is_new, &_sift_eb));
	if (is_new)
		f->in.col[f->in.ncols++] = (SiftAggInCol) {.attno = attno, .typid = c.typid, .scale = c.scale, .path = c.jmember > 0 ? sift_agg_member_path(f->a.spec, c.jmember) : NIL, .numeric_match = c.jmember > 0 ? sift_agg_member_numeric_match(f->a.spec, c.jmember) : NULL, .type = cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : cls == SAGG_C_DATUM ? SVEC_DATUM : SVEC_I64, .jsonb_cast = c.jsonb_cast, .jint = c.jint};
	return slot;
}
static int fold_slot_of(SiftSrcFold *f, const SiftAggCol *c, bool tn) { return c->derive > 0 ? f->in.ncols + c->derive - 1 : c->src == SAGG_SRC_DIM ? sift_agg_pipe_dim_slot(f->pipe, c->dim, c->slot) : fold_col_for(f, *c, tn, 0); }
static const SiftVec *fold_bq_col(void *arg, const SiftAggInCol *c) {
	SiftSrcFold *f = arg;
	return &f->vec[fold_col_for(f, sift_agg_vatt_is_json(c->attno) ? sift_agg_spec_vatt_col(f->a.spec, c->attno, c->typid, c->scale) : (SiftAggCol) {.attno = c->attno, .typid = c->typid, .scale = c->scale}, false, 0)];
}
static void fold_setup_quals(SiftSrcFold *f) {
	List *source = NIL;
	ParamListInfo pli = f->a.estate ? f->a.estate->es_param_list_info : NULL;
	(void) (f->a.is_table ? (sift_agg_input_init_table(&f->in, f->a.host), 0) : (sift_agg_input_init_rel(&f->in, f->a.host), 0), f->a.estate ? (sift_agg_input_bind(&f->in, f->a.estate), 0) : 0);
	foreach_ptr(Node, cl, f->a.quals) {
		SiftAggInput sc = f->in;
		SiftAggVexpr pr;
		SiftTextQual tq;
		const Var *col;
		MemoryContext tr = AllocSetContextCreate(f->cx, "sift source fold trial", ALLOCSET_SMALL_SIZES), old = MemoryContextSwitchTo(tr);
		bool ok = !sift_text_qual_of(cl, 1, &tq, &col) && sift_agg_vexpr_quals(tr, list_make1(cl), 1, pli, &sc, &pr);
		(void) (MemoryContextSwitchTo(old), MemoryContextDelete(tr), (*(ok ? &source : &f->residual) = lappend(ok ? source : f->residual, cl)));
	}
	if (source != NIL && !sift_agg_vexpr_quals(f->cx, source, 1, pli, &f->in, f->quals = palloc0(sizeof(SiftAggVexpr))))
		SIFT_INVARIANT(false, "the quals of the aggregate scan of %s compiled when each was tried alone", sift_rel_label(f->a.spec->relid));
	for (int i = 0; i < f->a.spec->vqual_prune_n; i++) {
		SiftAggRangeSet set;
		if (!sift_agg_ranges_of(f->cx, list_nth(f->a.spec->vqual, i), 1, pli, &f->in, &set))
			continue;
		if (!f->quals)
			f->quals = palloc0(sizeof(SiftAggVexpr));
		if (f->quals->nsets == SIFT_AGG_MAX_SETS)
			return;
		(void) ((f->quals->set[f->quals->nsets++] = set), (f->a.stats->src_filters += set.periodic));
	}
}
static void fold_bind_cols(SiftSrcFold *f) {
	const SiftAggSpec *spec = f->a.spec;
	const SiftAggExt *x = spec->ext;
	int nvec = sift_agg_spec_nvec(spec);
	SiftAggCol flag;
	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].src != SAGG_SRC_DIM && !fold_sl(spec, spec->key[i]))
			f->keyvec[i] = &f->vec[fold_col_for(f, spec->key[i], sift_agg_key_takes_nan(spec, i), 0)];
	for (int v = 0; v < nvec; v++)
		if (sift_agg_vec_col(spec, v) && sift_agg_vec_col(spec, v)->src != SAGG_SRC_DIM && !fold_sl(spec, *sift_agg_vec_col(spec, v)))
			f->argvec[v] = &f->vec[fold_col_for(f, *sift_agg_vec_col(spec, v), sift_agg_vec_takes_nan(spec, v), sift_agg_vec_fclause(spec, v))];
	for (int d = 0; x && d < x->ndims; d++) {
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k) && x->dim[d].fsrc[k] == SAGG_SRC_ATTR)
				fold_col_for(f, sift_agg_xdim_key_col(&x->dim[d], k), false, 0);
		if (sift_agg_star_found_col(f->a.star, d, &flag))
			fold_col_for(f, flag, false, 0);
	}
	for (int i = 0; x && i < x->nrcol; i++)
		if (x->rcol[i].src == SAGG_SRC_ATTR && x->rcol[i].derive == 0)
			fold_col_for(f, x->rcol[i], false, 0);
	(void) (spec->scope_weights ? (f->scope_member = &f->vec[fold_col_for(f, spec->scope_weights->col, false, 0)]) : NULL, (f->derived = palloc0(Max(spec->nderive, 1) * sizeof(SiftAggDerived))), (f->nderived = spec->nderive));
	for (int k = 0; k < spec->nderive; k++) {
		SiftAggDerived *dv = &f->derived[k];
		const SiftAggDerive *sd = &spec->derive[k];
		(void) ((dv->d = sd), sift_vx_out_init(&dv->out, f->cx));
		for (int j = 0; j < k && !dv->prefix; j++)
			if (sift_vn_prefix_of(&spec->derive[j], sd))
				dv->prefix = &f->derived[j];
		if (!sift_agg_pgexpr_sourceless(spec, sd))
			dv->src = &f->vec[fold_col_for(f, sd->src, sd->kind == SVD_PG_EXPR || sift_vn_carries_nan(sd), 0)];
		for (int i = 0; i < sd->ncond; i++)
			dv->cond[i] = &f->vec[fold_col_for(f, sd->cond[i], sift_vn_carries_nan(sd), 0)];
	}
	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].derive > 0)
			f->keyvec[i] = &f->derived[spec->key[i].derive - 1].out.vec;
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].arg.derive > 0)
			f->argvec[j] = &f->derived[spec->agg[j].arg.derive - 1].out.vec;
	for (int i = 0; i < spec->nfcols; i++)
		if (spec->fcol[i].derive > 0)
			f->argvec[sift_agg_spec_fvec(spec) + i] = &f->derived[spec->fcol[i].derive - 1].out.vec;
	if (spec->vqual != NIL || f->residual != NIL) {
		SiftAggInput in;
		(void) (f->a.is_table ? (sift_agg_input_init_table(&in, f->a.host), 0) : (sift_agg_input_init_rel(&in, f->a.host), 0), f->residual != NIL ? (f->bq_prefix = sift_agg_bq_open(f->cx, f->residual, &in, fold_bq_col, f, NULL, false)) : NULL, spec->vqual != NIL ? ((f->bq = sift_agg_bq_open(f->cx, spec->vqual, &in, fold_bq_col, f, spec->exec, spec->vqual_ordered)), sift_agg_bq_limit_text_pruning(f->bq, spec->vqual_prune_n, list_length(spec->vqual)), (f->bq_uncast = sift_agg_bq_open_uncast(f->cx, spec->vqual, &in, fold_bq_col, f, spec->exec, spec->vqual_ordered))) : NULL);
	}
	for (int k = 0; k < f->nderived; k++)
		if (f->derived[k].d->kind == SVD_PG_EXPR)
			f->derived[k].pg = sift_agg_pgexpr_bind(f->cx, spec, f->derived[k].d, fold_bq_col, f, f->derived[k].pgin);
	f->bins = palloc0(Max(spec->nbins, 1) * sizeof(FoldBin));
	for (int b = 0; b < spec->nbins; b++)
		(void) ((f->bins[f->nbins] = (FoldBin) {.key = spec->bin[b].key, .bin = sift_agg_datebin(&spec->bin[b]), .src = f->keyvec[spec->bin[b].key], .out = MemoryContextAllocAligned(f->cx, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0)}), (f->keyvec[spec->bin[b].key] = &f->bins[f->nbins++].vec));
	if (sift_agg_ext_piped(x)) {
		int nbin = f->in.ncols + f->nderived, nfact = nbin + f->nbins + (f->a.rows != NULL);
		SiftVecType *type = palloc(Max(nfact, 1) * sizeof(SiftVecType));
		f->fact = palloc(Max(nfact, 1) * sizeof(SiftVec *));
		for (int i = 0; i < f->in.ncols; i++)
			(void) ((type[i] = f->in.col[i].type), (f->fact[i] = &f->vec[i]));
		for (int k = 0; k < f->nderived; k++)
			(void) ((type[f->in.ncols + k] = sift_agg_derive_vec_type(spec, f->derived[k].d)), (f->fact[f->in.ncols + k] = &f->derived[k].out.vec));
		for (int b = 0; b < f->nbins; b++)
			(void) ((type[nbin + b] = SVEC_I64), (f->fact[nbin + b] = &f->bins[b].vec));
		(void) (f->a.rows ? ((type[nfact - 1] = SVEC_I64), (f->tidvec = (SiftVec) {.type = SVEC_I64, .all_valid = true, .dense = true, .data = MemoryContextAllocAligned(f->cx, SIFT_VEC_LEN * sizeof(uint64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0)}), (f->fact[nfact - 1] = &f->tidvec)) : NULL, (f->pipe = sift_agg_pipe_new(f->cx, spec, f->a.group, f->a.rows, nfact, type)), sift_agg_pipe_take_emit(f->pipe, &f->a.emit, &f->a.emit_arg), sift_agg_star_attach(f->a.star, f->pipe));
		for (int d = 0; d < x->ndims; d++) {
			for (int k = 0; k < x->dim[d].nkeys; k++)
				if (sift_agg_xdim_key_is_col(&x->dim[d], k)) {
					SiftAggCol key = sift_agg_xdim_key_col(&x->dim[d], k);
					f->pipe->fslot[d][k] = fold_slot_of(f, &key, key.scale == SIFT_AGG_SCALE_DATUM);
				}
			f->pipe->found_slot[d] = sift_agg_star_found_col(f->a.star, d, &flag) ? fold_slot_of(f, &flag, false) : -1;
		}
		for (int i = 0; i < x->nrcol; i++)
			f->pipe->rslot[i] = fold_slot_of(f, &x->rcol[i], true);
		for (int i = 0; i < spec->nkeys; i++)
			f->pipe->key_slot[i] = fold_slot_of(f, &spec->key[i], sift_agg_key_takes_nan(spec, i));
		for (int b = 0; b < f->nbins; b++)
			f->pipe->key_slot[f->bins[b].key] = nbin + b;
		for (int v = 0; v < nvec; v++)
			f->pipe->arg_slot[v] = sift_agg_vec_col(spec, v) ? fold_slot_of(f, sift_agg_vec_col(spec, v), sift_agg_vec_takes_nan(spec, v)) : -1;
	}
}
static Var *fold_heap_var(Relation index, int att) {
	AttrNumber ha = index->rd_index->indkey.values[att - 1];
	Oid tid, coll;
	int32 tm;
	if (ha == 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" is on an expression the stored columns do not give", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
	return get_atttypetypmodcoll(index->rd_index->indrelid, ha, &tid, &tm, &coll), makeVar(1, ha, getBaseType(tid), tm, coll, 0);
}
static Node *fold_key_clause(Relation index, const ScanKeyData *k) {
	Var *var = fold_heap_var(index, k->sk_attno);
	int a = k->sk_attno - 1, base = k->sk_strategy == COL_STRAT_NE ? BTEqualStrategyNumber : k->sk_strategy == COL_STRAT_NOT_LIKE ? COL_STRAT_LIKE : k->sk_strategy;
	Oid right = OidIsValid(k->sk_subtype) ? k->sk_subtype : var->vartype;
	int16 tl;
	bool bv;
	if (k->sk_flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) {
		NullTest *nt = makeNode(NullTest);
		Var *arg = var;
		if (var->vartype == JSONBOID) {
			const SiftColSchema *sch = sift_col_rel_private(index, CurrentMemoryContext)->schema;
			arg = NULL;
			for (int c = 0; c < sch->ncols && !arg; c++)
				if (sch->cols[c].attno == k->sk_attno && sift_col_def_is_present(&sch->cols[c]))
					arg = makeVar(1, SIFT_AGG_JHELD_VATT + c, INT8OID, -1, InvalidOid, 0);
			if (!arg)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" tests a document that has no presence leaf", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
		}
		return (nt->arg = (Expr *) arg), (nt->nulltesttype = (k->sk_flags & SK_SEARCHNULL) ? IS_NULL : IS_NOT_NULL), (Node *) nt;
	}
	Oid opno = get_opfamily_member(index->rd_opfamily[a], var->vartype, right, base);
	if (!OidIsValid(opno) && index->rd_opcintype[a] != var->vartype)
		opno = get_opfamily_member(index->rd_opfamily[a], index->rd_opcintype[a], right, base);
	if (base != k->sk_strategy && OidIsValid(opno))
		opno = get_negator(opno);
	if (!OidIsValid(opno))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" is not one the stored columns decide", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
	if (k->sk_flags & SK_SEARCHARRAY) {
		ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);
		Oid arr = get_array_type(right);
		return get_typlenbyval(arr, &tl, &bv), (sa->opno = opno), (sa->opfuncid = get_opcode(opno)), (sa->useOr = true), (sa->inputcollid = k->sk_collation), (sa->args = list_make2(var, makeConst(arr, -1, InvalidOid, tl, k->sk_argument, (k->sk_flags & SK_ISNULL) != 0, bv))), (Node *) sa;
	}
	return get_typlenbyval(right, &tl, &bv), (Node *) make_opclause(opno, BOOLOID, false, (Expr *) var, (Expr *) makeConst(right, -1, k->sk_collation, tl, k->sk_argument, (k->sk_flags & SK_ISNULL) != 0, bv), InvalidOid, k->sk_collation);
}
static Node *fold_heap_vars_mut(Node *node, Relation host) {
	if (!node || IsA(node, RestrictInfo))
		return node ? fold_heap_vars_mut((Node *) ((RestrictInfo *) node)->clause, host) : NULL;
	if (IsA(node, Var) && ((Var *) node)->varno == INDEX_VAR) {
		Var *v = copyObject((Var *) node);
		return (v->varno = v->varnosyn = 1), (host->rd_index ? (v->varattno = v->varattnosyn = fold_heap_var(host, v->varattno)->varattno) : 0), (Node *) v;
	}
	return expression_tree_mutator(node, fold_heap_vars_mut, host);
}
int sift_srcfold_bounds(const SiftAggVexpr *q, SiftSrcBound *o) {
	int nb = q->nbounds;
	for (int i = 0; i < nb; i++) {
		const SiftAggBound *b = &q->bound[i];
		o[i] = (SiftSrcBound) {.slot = b->slot, .has_lo = b->has_lo, .has_hi = b->has_hi, .lo = b->lo, .hi = b->hi, .isnull = false};
	}
	for (int i = 0; i < q->ninsets; i++)
		o[nb + i] = (SiftSrcBound) {.slot = q->inset[i].slot, .has_lo = true, .lo = q->inset[i].vmin, .has_hi = true, .hi = q->inset[i].vmax, .nvals = q->inset[i].n, .vals = q->inset[i].vals};
	return nb + q->ninsets;
}
void sift_cm_fold_chunk(void *stats, void *p1) { (((SiftAggScanStats *) stats)->chunks++, (int) (((SiftAggScanStats *) stats)->bridge_tids += ((const SiftTidBridge *) p1)->ntids)); }
const SiftAggInput *sift_srcfold_input(const SiftSrcFold *f) { return &f->in; }
bool sift_srcfold_joins_none(const SiftSrcFold *f) { return f->pipe && sift_agg_star_joins_none(f->a.star); }
int sift_srcfold_nranges(const SiftAggVexpr *quals, int i0) { return ((const SiftAggVexpr *) quals)->set[i0].nranges; }
int sift_srcfold_nsets(const SiftAggVexpr *quals) { return ((const SiftAggVexpr *) quals)->nsets; }
int sift_srcfold_range(const SiftAggVexpr *quals, int set, int range, SiftSrcBound *out) {
	const SiftAggRange *r = &quals->set[set].range[range];
	for (int i = 0; i < r->nbounds; i++) {
		const SiftAggBound *b = &r->bound[i];
		out[i] = (SiftSrcBound) {.slot = b->slot, .has_lo = b->has_lo, .has_hi = b->has_hi,
			.lo = b->lo, .hi = b->hi, .isnull = b->isnull};
	}
	return r->nbounds;
}
void sift_srcfold_set_into(SiftSrcFold *f, struct SiftAggGroup *into) { f->into = into; }
const uint64 *sift_srcfold_tags(const SiftSrcFold *f) { return f->tag; }
SiftStatus sift_cm_fold_arm(void *arms, int64 i0, void *common, void *open_fn, void *open_arg, SiftErrBuf *eb) {
	CF_TRY(eb, const SiftAggScanArm *arm = &((const SiftAggScanArm *) arms)[(int) i0];
	const SiftSrcFoldArgs *cm = common;
	SiftSrcFoldArgs a = *cm;
	(a.spec = arm->spec), (a.group = arm->group), (a.stats = arm->stats), (a.gate = cm->is_table ? NULL : arm->gate), (a.star = arm->star), (cm->is_table ? (a.quals = sift_srcfold_heap_quals(cm->host, arm->spec->indexqual)) : NIL);
	SiftSrcFold *af = sift_srcfold_new(&a, sift_mem_allocset_create(CurrentMemoryContext, "sift source fold arm"));
	sift_srcfold_run(af, (SiftSrcOpen) open_fn, open_arg), sift_srcfold_finish(af), MemoryContextDelete(af->cx));
}
int64 sift_cm_fold_arm_count(void *cohort) { return ((const SiftAggFuseCohort *) cohort)->narms; }
typedef struct CmFoldBatch { void *selection; void *mask; void *state; void *vectors; uint64 rows; int64 ncols; bool count_only; bool prefix; bool qualified; bool gated; } CmFoldBatch;
CmFoldBatch sift_cm_fold_batch(void *p0, void *p1) {
	CmFoldBatch result = {0}; SiftSrcFold *f = p0; const SiftAggBatch *b = p1; (f->a.stats->batches++, (f->tag = b->tag), (result.selection = &f->bs), (result.mask = (void *) b->mask), (result.state = f->rs), (result.vectors = f->vec), (result.rows = b->n), (result.ncols = f->in.ncols), (result.count_only = f->count_only), (result.prefix = f->bq_prefix != NULL), (result.qualified = f->bq != NULL), (result.gated = f->a.gate != NULL));
	return result;
}
SiftStatus sift_cm_fold_bind(void *p0, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, SiftSrcFold *f = p0; (fold_bind_cols(f), (*result_out = f->bq != NULL))); }
SiftStatus sift_cm_fold_union_rows(SiftSrcFold *f, uint64 rows, SiftErrBuf *eb) {
	CF_TRY(eb, sift_clause_union_rows(f->gate_clause, f->argvec + sift_agg_spec_fvec(f->a.spec),
		f->bs.n_raw, f->bs.mask, rows, 0, f->gated_scratch));
}
SiftStatus sift_cm_fold_refuse_nan(SiftSrcFold *f, uint64 column, SiftErrBuf *eb) {
	CF_TRY(eb, sift_agg_refuse_nan(&f->vec[column], &f->bs));
}
SiftStatus sift_cm_fold_close(void *src, SiftErrBuf *eb) { CF_TRY(eb, ((SiftAggSource *) src)->close(src)); }
typedef struct CmFoldColumns { void *columns; void *raises; void *tags; void *scratch; bool uncast; } CmFoldColumns;
CmFoldColumns sift_cm_fold_columns(void *p0, void *p1) {
	CmFoldColumns result = {0}; SiftSrcFold *f = p0; const SiftAggBatch *b = p1; ((result.columns = (void *) b->col), (result.raises = (void *) b->raises), (result.tags = (void *) f->tag), (result.scratch = f->gated_scratch), (result.uncast = f->bq_uncast != NULL));
	return result;
}
SiftStatus sift_cm_fold_count(void *p0, uint64 u0, SiftErrBuf *eb) { CF_TRY(eb, SiftSrcFold *f = p0; sift_agg_group_add_rows(f->a.group, (uint16) u0)); }
SiftStatus sift_cm_fold_counts(void *p0, void *p1, bool has_raise, int64 rcol, uint64 rtag, void *p2, void *cur, bool *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	SiftAggSource *src = p1;
	if (has_raise)
	src->raise(src, (int) rcol, rtag);
	if ((*result_out = src->granules != NULL)) {
	SiftAggGranCounts g = {0};
	SiftAggScanStats *s = f->a.stats;
	uint64 st[10] = {s->grans, s->grans_pruned_zone, s->grans_pruned_skip, s->grans_pruned_search, s->bridge_rows, s->rows, s->heap_vet_rows, s->log_vet_rows, s->heap_reread_rows, s->point_rows};
	src->granules(src, &g);
	uint64 cu[10] = {g.read, g.pruned_zone, g.pruned_skip, g.pruned_search, g.bridge_rows, g.rows, g.vetted, g.log_vetted, g.reread, g.point_rows};
	memcpy(p2, st, sizeof(st)), memcpy(cur, cu, sizeof(cu));
	});
}
SiftStatus sift_cm_fold_create(void *args, void *p1, void *p2, void *sift_rs_srcfold_state_drop, void **out_p4, void **out_p5, bool *out_b0, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f;
	const SiftSrcFoldArgs *a = args;
	MemoryContext cx = p1, old = MemoryContextSwitchTo(cx);
	f = sift_palloc0_aligned(SiftSrcFold, 1);
	(f->a = *a), (f->cx = cx), (f->rs = p2), (f->own = sift_rs_own(cx, f->rs, (void (*)(void *)) sift_rs_srcfold_state_drop)), fold_setup_quals(f), (f->count_only = !a->gate && !a->spec->scope_weights && !a->emit && !a->spec->rows && !a->spec->ext && a->spec->vqual == NIL && f->residual == NIL && sift_agg_spec_count_only(a->spec)), (f->keyvec = palloc0(Max(a->spec->nkeys, 1) * sizeof(SiftVec *))), (f->argvec = palloc0(Max(sift_agg_spec_nvec(a->spec), 1) * sizeof(SiftVec *))), (*out_p4 = f), (*out_p5 = old), (*out_b0 = f->count_only); /* check-memory: allow bounded by unit, granule, plan, or directory size */);
}
SiftStatus sift_cm_fold_derive(void *p0, SiftErrBuf *eb) { CF_TRY(eb, SiftSrcFold *f = p0; (sift_agg_derive_batch(f->pipe ? NULL : !f->a.emit ? f->a.group : f->into, f->derived, f->nderived, &f->bs, f->argvec), (f->a.spec->affine ? (sift_vx_affine_check(f->a.spec, f->keyvec[0], &f->bs), 0) : 0))); }
SiftStatus sift_cm_fold_drain(void *p0, void *p1, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	SiftAggSource *src = p1;
	SiftAggBatch b;
	SiftErrCtx ctx;
	sift_errctx_push(&ctx, RelationGetRelid(f->a.host));
	PG_TRY();
	{
	while (src->next(src, &b))
	sift_srcfold_batch(f, &b);
	}
	PG_FINALLY();
	{
	sift_errctx_pop(&ctx);
	}
	PG_END_TRY());
}
typedef struct CmFoldDrainInfo { bool no_joins; void *state; } CmFoldDrainInfo;
CmFoldDrainInfo sift_cm_fold_drain_info(void *p0) {
	CmFoldDrainInfo result = {0}; SiftSrcFold *f = p0; ((result.no_joins = f->pipe && sift_agg_star_joins_none(f->a.star)), (result.state = f->rs));
	return result;
}
SiftStatus sift_cm_fold_emit(void *p0, uint64 b_n, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	for (int i = 0; i < f->nbins; i++) {
	FoldBin *bn = &f->bins[i];
	uint32 er;
	sift_datebin_raise(sift_datebin_batch(&bn->bin, &f->bs, bn->src, bn->out, &er)), (bn->vec = *bn->src), (bn->vec.data = bn->out);
	}
	(void) (f->a.emit && f->scope_member ? (sift_agg_scope_emit(f->a.spec->scope_weights, f->scope_member, &f->bs, f->keyvec, f->argvec, f->a.emit, f->a.emit_arg), 0) : f->a.emit ? (f->a.emit(f->a.emit_arg, &f->bs, f->keyvec, f->argvec), 0) : f->pipe ? ((f->a.rows ? (memcpy(f->tidvec.data, f->tag, (size_t) b_n * sizeof(uint64)), (f->tidvec.len = (uint16) b_n)) : 0), sift_agg_pipe_run(f->pipe, f->fact, &f->bs), 0) : f->scope_member ? (sift_agg_scope_fold(f->a.spec->scope_weights, f->scope_member, f->a.group, &f->bs, f->keyvec, f->argvec), 0) : (sift_agg_group_update(f->a.group, &f->bs, f->keyvec, f->argvec), 0)));
}
SiftStatus sift_cm_fold_filter(void *p0, SiftErrBuf *eb) { CF_TRY(eb, SiftSrcFold *f = p0; sift_agg_bq_filter(f->bq, &f->bs)); }
SiftStatus sift_cm_fold_finish(void *p0, SiftErrBuf *eb) { CF_TRY(eb, SiftSrcFold *f = p0; sift_agg_pipe_finish(f->pipe)); }
SiftStatus sift_cm_fold_gate(void *p0, void *allowed, SiftErrBuf *eb) { CF_TRY(eb, SiftSrcFold *f = p0; sift_clause_eval(f->a.gate, f->argvec + sift_agg_spec_fvec(f->a.spec), f->bs.n_raw, NULL, allowed)); }
SiftStatus sift_cm_fold_gates(void *fold, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = fold;
	f->gate_clause = palloc(sizeof(SiftClause) * f->a.spec->nfilters); /* check-memory: allow bounded by unit, granule, plan, or directory size */
	for (int g = 0; g < f->a.spec->nfilters; g++)
	if (!sift_agg_clause_bind(f->cx, list_nth(f->a.spec->filter, g), f->a.spec, &f->gate_clause[g]))
	SIFT_INVARIANT(false, "the FILTER clause %d of the aggregate scan of %s is not compiled", g, sift_rel_label(f->a.spec->relid)));
}
SiftStatus sift_cm_fold_heap_quals(void *indexqual, void *host, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, List *q = NIL; foreach_ptr(Node, n, (const List *) indexqual) q = lappend(q, fold_heap_vars_mut(n, host)); *result_out = q); }
SiftStatus sift_cm_fold_open(void *p0, void *open_fn, void *open_arg, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, SiftSrcFold *f = p0; (*result_out = f->src = ((SiftSrcOpen) open_fn)(open_arg, &f->in, f->quals, f->bq_prefix ? f->bq_prefix : f->bq))); }
SiftStatus sift_cm_fold_prefix(void *p0, SiftErrBuf *eb) { CF_TRY(eb, SiftSrcFold *f = p0; sift_agg_bq_filter(f->bq_prefix, &f->bs)); }
SiftStatus sift_cm_fold_scan_end(void *p0, SiftErrBuf *eb) { CF_TRY(eb, SiftSrcFold *f = p0; (f->pipe ? (sift_agg_star_scan_end(f->a.star, f->pipe), 0) : 0)); }
SiftStatus sift_cm_fold_scan_quals(int64 nkeys, void *keys, void *p0, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, List *q = NIL; for (int i = 0; i < (int) nkeys; i++) if (((ScanKey) keys)[i].sk_strategy != COL_STRAT_JSONB_EXISTS && ((ScanKey) keys)[i].sk_strategy != COL_STRAT_JSONB_TYPE) q = lappend(q, fold_key_clause(p0, &((ScanKey) keys)[i])); *result_out = q); }
void * sift_cm_fold_state(void *p0) { SiftSrcFold *f = p0; return f->rs; }
SiftStatus sift_cm_fold_uncast(void *p0, void *p1, SiftErrBuf *eb) { CF_TRY(eb, SiftSrcFold *f = p0; sift_agg_bq_filter(f->bq_uncast, p1)); }
void sift_cm_fold_update_stats(void *p0, void *p1) { SiftSrcFold *f = p0; const uint64 *a = p1; SiftAggScanStats *s = f->a.stats; ((s->grans = a[0]), (s->grans_pruned_zone = a[1]), (s->grans_pruned_skip = a[2]), (s->grans_pruned_search = a[3]), (s->bridge_rows = a[4]), (s->rows = a[5]), (s->heap_vet_rows = a[6]), (s->log_vet_rows = a[7]), (s->heap_reread_rows = a[8]), (int) (s->point_rows = a[9])); }
SiftStatus sift_cm_fold_vectors(void *p0, void *old_cx, SiftErrBuf *eb) { CF_TRY(eb, SiftSrcFold *f = p0; for (int i = 0; i < f->in.ncols; i++) { f->vec[i].type = f->in.col[i].type; SIFT_INVARIANT(f->in.col[i].path == NIL || f->residual == NIL, "a member of a document of %s is read for rows a qual of the fold leaves out", sift_rel_label(f->a.spec->relid)); } MemoryContextSwitchTo(old_cx)); }

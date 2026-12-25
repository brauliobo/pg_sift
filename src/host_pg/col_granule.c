/*
 * src/host_pg/col_granule.c - Thin PG/arena leaf primitives, ReadStream primitive, and F2 C-caller granule trampolines.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#include "catalog/pg_class_d.h"
#include "common/hashfn.h"
#include "common/shortest_dec.h"
#include "storage/read_stream.h"
#include "core/host.h"
#include "core/bounds.h"
#include "lib/stringinfo.h"
#include "col/fsst.h"
#include "col/granule/part/int.h"
#include "col/granule/part/write_stream.h"
#include "col/granule/part/vers_codec.h"
#include "col/granule/int.h"
#include "col/granule/part/range_zone.h"
#include "col/f2/part/agg_totals.h"
#include "col/f2/aux_budget.h"
#include "col/f2/daymask.h"
#include "col/f2/kll/kll.h"
#include "col/f2/lookup/build.h"
#include "col/f2/point_dir.h"
#include "col/f2/tid/hash.h"
#include "col/f2/marks.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/stats.h"
#include "col/f2/uniq/bloom.h"
#include "col/skip/skip.h"
#include "col/f2/meta.h"
#include "core/maint/sched.h"
#include "core/page_io.h"
#include "table/f2/row/pack.h"
#ifdef SIFT_TESTING
#include "port/atomics.h"
#include "core/shm/dsmreg.h"
#endif
#include "agg/kern/kern.h"
#include "agg/vec.h"
#include "col/cfilt_stats.h"
#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/dict_stats.h"
#include "col/f2/pred/ext.h"
#include "col/f2/pred/pred.h"
#include "col/fsst.h"
#include "col/granule/a.h"
#include "col/granule/cfilt/cc.h"
#include "col/granule/cfilt/str_simd.h"
#include "col/granule/filter.h"
#include "col/granule/granule.h"
#include "col/granule/int.h"
#include "col/granule/part/int.h"
#include "col/granule/part/range_zone.h"
#include "col/granule/part/vers_codec.h"
#include "col/granule/tstride.h"
#include "col/like/simd.h"
#include "core/f2/io_stream.h"
#include "core/maint/pacer.h"
#include "core/page_io.h"
#include "core/par/arena.h"
#include "core/par/sbuf.h"
static SiftStatus
gran_capture_err(const SiftErr *gerr, SiftErrBuf *eb) {
	SiftStatus st = SIFT_STATUS_ERR_CORRUPT_DATA;
	size_t mlen;
	switch (gerr->code) {
		case SIFT_ERR_CORRUPT:
			st = SIFT_STATUS_ERR_CORRUPT_DATA;
			break;
		case SIFT_ERR_UNSUPPORTED:
			st = SIFT_STATUS_ERR_UNSUPPORTED;
			break;
		case SIFT_ERR_RANGE:
			st = SIFT_STATUS_ERR_RANGE;
			break;
		case SIFT_ERR_INVALID_PARAM:
			st = SIFT_STATUS_ERR_INVALID_PARAM;
			break;
		case SIFT_ERR_LIMIT:
			st = SIFT_STATUS_ERR_LIMIT;
			break;
		case SIFT_ERR_ARENA_FULL:
			st = SIFT_STATUS_ERR_ARENA_FULL;
			break;
		case SIFT_ERR_SERIAL:
			st = SIFT_STATUS_ERR_SERIAL_FALLBACK;
			break;
		case SIFT_ERR_WORK_MEM:
			st = SIFT_STATUS_ERR_WORK_MEM;
			break;
		default:
			break;
	}
	eb->status = st;
	eb->arg0 = gerr->arg0;
	eb->arg1 = gerr->arg1;
	if (gerr->code == SIFT_ERR_ARENA_FULL && sift_arena_scoped() && (gerr->arg0 != 0 || gerr->arg1 != 0)) {
		sift_scope->err->arg0 = gerr->arg0;
		sift_scope->err->arg1 = gerr->arg1;
	}
	mlen = strnlen(gerr->msg, sizeof(gerr->msg));
	if (mlen >= sizeof(eb->msg))
		mlen = sizeof(eb->msg) - 1;
	memcpy(eb->msg, gerr->msg, mlen);
	eb->msg[mlen] = '\0';
	eb->msg_len = (uint32_t) mlen;
	return st;
}
static SiftErrCode
gran_status_to_arena(SiftStatus st, const SiftErrBuf *eb) {
	switch (st) {
		case SIFT_STATUS_ERR_UNSUPPORTED:
			return SIFT_ERR_UNSUPPORTED;
		case SIFT_STATUS_ERR_RANGE:
			return SIFT_ERR_RANGE;
		case SIFT_STATUS_ERR_INVALID_PARAM:
			return SIFT_ERR_INVALID_PARAM;
		case SIFT_STATUS_ERR_LIMIT:
			return SIFT_ERR_LIMIT;
		case SIFT_STATUS_ERR_ARENA_FULL:
		case SIFT_STATUS_ERR_OOM:
			return SIFT_ERR_ARENA_FULL;
		case SIFT_STATUS_ERR_SERIAL_FALLBACK:
			return SIFT_ERR_SERIAL;
		case SIFT_STATUS_ERR_WORK_MEM:
			return SIFT_ERR_WORK_MEM;
		default:
			if (eb != NULL && strstr(eb->msg, "scratch arena exhausted") != NULL)
				return SIFT_ERR_ARENA_FULL;
			return SIFT_ERR_CORRUPT;
	}
}
static void __attribute__((noreturn))
gran_raise(Relation rel, SiftFfiFrame *frame, SiftStatus st, const SiftErrBuf *eb) {
	if (sift_arena_scoped()) {
		if (eb->arg0 != 0 || eb->arg1 != 0) {
			sift_scope->err->arg0 = eb->arg0;
			sift_scope->err->arg1 = eb->arg1;
		}
		sift_throw(gran_status_to_arena(st, eb), NULL, "%s", eb->msg[0] ? eb->msg : "granule error");
	}
	if (rel == NULL && st == SIFT_STATUS_ERR_CORRUPT_INDEX)
		st = SIFT_STATUS_ERR_CORRUPT_DATA;
	sift_pg_raise_status(frame, st, eb);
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
#define GRAN_CALL(rel, expr) \
	do { \
		SiftFfiFrame _gf; \
		SiftErrBuf _sift_eb = {0}; \
		SiftStatus _gst; \
		bool _scoped = sift_arena_scoped(); \
		if (!_scoped) sift_ffi_frame_push(&_gf, (rel)); \
		_gst = (expr); \
		if (!_scoped) sift_ffi_frame_pop(&_gf); \
		if (unlikely(_gst != SIFT_STATUS_OK)) \
			gran_raise((rel), _scoped ? NULL : &_gf, _gst, &_sift_eb); \
	} while (0)
#define GRAN_RET(rel, ty, init, expr) \
	do { \
		ty _go = init; \
		GRAN_CALL((rel), (expr)); \
		return _go; \
	} while (0)
void *sift_f2d_scope_alloc(size_t bytes, bool zero, SiftErrBuf *err) {
	size_t n = bytes > 0 ? bytes : 1;
	if (sift_arena_scoped()) {
		SiftErr gerr = {0};
		SiftScope sc;
		jmp_buf jmp;
		void *p = NULL;
		sift_scope_enter(&sc, sift_scope->arena, &gerr, &jmp);
		if (_setjmp(jmp) == 0) {
			p = zero ? sift_alloc0(n) : sift_alloc(n);
			sift_scope_leave(&sc);
		}
		else {
			sift_scope_leave(&sc);
			(void) gran_capture_err(&gerr, err);
			p = NULL;
		}
		return p;
	}
	return sift_host_alloc(NULL, NULL, n, 8, zero, err);
}
void *sift_f2d_scope_alloc_huge(size_t bytes, SiftErrBuf *err) {
	size_t n = bytes > 0 ? bytes : 1;
	if (sift_arena_scoped())
		return sift_f2d_scope_alloc(n, false, err);
	{
		void *p = NULL;
		SiftStatus st;
		SIFT_HOST_TRY(err, st) {
			p = MemoryContextAllocHuge(CurrentMemoryContext, n);
		}
		SIFT_HOST_CATCH();
		return st == SIFT_STATUS_OK ? p : NULL;
	}
}
void sift_f2d_scope_free(void *ptr) {
	if (ptr != NULL)
		sift_free(ptr);
}
SiftStatus sift_f2d_gran_sb_init(StringInfo s, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_init(s)); }
SiftStatus sift_f2d_gran_sb_append(StringInfo s, const uint8 *d, size_t l, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_append(s, d, l)); }
SiftStatus sift_f2d_gran_sb_spaces(StringInfo s, int n, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_spaces(s, n)); }
SiftStatus sift_f2d_gran_sb_pad8(StringInfo s, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_pad8(s)); }
void sift_f2d_gran_part_buf_reset(SiftPartBuf *b) { sift_part_buf_reset(b); }
SiftStatus sift_f2d_gran_part_buf_zero(SiftPartBuf *b, uint64 n, SiftErrBuf *err) { GRAN_TRY(err, sift_part_buf_zero(b, n)); }
SiftStatus sift_f2d_gran_part_buf_pad8(SiftPartBuf *b, SiftErrBuf *err) { GRAN_TRY(err, sift_part_buf_pad8(b)); }
SiftStatus sift_f2d_gran_chunk_tids_head_try(const SiftChunk *c, int nr, int w, uint64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_chunk_tids_head(c, nr, w, out)); }
SiftStatus sift_f2d_gran_chunk_put_tids_try(StringInfo body, const uint64 *tids, int n, SiftChunkRef *ref, const SiftChunkOpts *opt, SiftErrBuf *err) { GRAN_TRY(err, sift_chunk_put_tids(body, tids, n, ref, opt)); }
void sift_f2d_gran_cc_min_max(const void *cc, int64 *lo, int64 *hi) {
	*lo = sift_cc_min(cc);
	*hi = sift_cc_max(cc);
}
SiftStatus sift_f2d_gran_cc_decode_try(const void *cc, int64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode(cc, out)); }
SiftStatus sift_f2d_gran_cc_decode_u32_try(const void *cc, uint32 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_u32(cc, out)); }
SiftStatus sift_f2d_gran_cc_decode_range_try(const void *cc, uint32 fr, uint32 cnt, int64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_range(cc, fr, cnt, out)); }
SiftStatus sift_f2d_gran_cc_decode_sel_try(const void *cc, const uint32 *idx, uint32 m, int64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_sel(cc, idx, m, out)); }
SiftStatus sift_f2d_gran_cc_decode_strs_dict_try(const uint8 *b, uint32 l, int cnt, uint32 **off, char **bytes, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_strs_dict(NULL, b, l, cnt, cnt, 0, off, bytes, NULL)); }
SiftStatus sift_f2d_gran_cc_strs_bytes_try(const uint8 *b, uint32 l, int cnt, uint64 *out, SiftErrBuf *err) { GRAN_TRY(err, *out = sift_cc_strs_bytes(b, l, cnt)); }
SiftStatus sift_f2d_gran_cc_decode_strs_into_try(const uint8 *b, uint32 l, int cnt, uint32 *off, char *dst, uint64 cap, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_strs_into(b, l, cnt, off, dst, cap)); }
void sift_f2d_gran_bss_encode_f8(const double *vals, uint32 cnt, uint8 *planes) { sift_cck->bss_encode_f8(vals, cnt, planes); }
void sift_f2d_gran_bss_decode_f8(const uint8 *planes, uint32 cnt, uint32 lo, uint32 n, double *out) { sift_cck->bss_decode_f8(planes, cnt, lo, n, out); }
int sift_f2d_gran_double_shortest(double v, char *out) { return double_to_shortest_decimal_bufn(v, out); }
SiftStatus sift_f2d_gran_prefix_put_head_try(StringInfo s, const SiftPromoPrefix *px, SiftErrBuf *err) { GRAN_TRY(err, sift_prefix_put_head(s, px)); }
SiftStatus sift_f2d_gran_prefix_get_head_try(const char *b, const char *end, SiftPromoPrefix *px, size_t *c, SiftErrBuf *err) { GRAN_TRY(err, *c = sift_prefix_get_head(b, end, px)); }
const void *sift_f2d_gran_part_dict_load_fn(void) { return (const void *) sift_part_dict_load; }
const SiftPartDicts *sift_f2d_gran_part_dicts_of(const SiftPart *part) { return part->dicts; }
uint64 sift_f2d_gran_xid_to_fxid(uint32 xid) {
	if (!TransactionIdIsNormal(xid))
		return FullTransactionIdFromEpochAndXid(0, FrozenTransactionId).value;
	return FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), xid).value;
}
Oid *sift_f2d_gran_range_zone_types(Relation rel, const SiftRows *rows) {
	TupleDesc desc = RelationGetDescr(rel);
	const int ncols = rows->ncol_ids;
	Oid *types;
	bool any = false;
	if (rel->rd_rel->relkind == RELKIND_INDEX || rows->col_ids == NULL)
		return NULL;
	types = palloc0_array(Oid, ncols);
	for (int c = 0; c < ncols; c++) {
		const SiftPartColIdentity *id = &rows->col_ids[c];
		Oid type;
		if (id->attnum == 0 || id->path_hash16 != 0)
			continue;
		type = TupleDescAttr(desc, id->attnum - 1)->atttypid;
		if (type != DATERANGEOID && type != TSRANGEOID && type != TSTZRANGEOID)
			continue;
		types[c] = type;
		any = true;
	}
	if (any)
		return types;
	pfree(types);
	return NULL;
}
bool sift_f2d_gran_col_range_span(const uint64 *image, int64 *lo, int64 *hi) { return sift_col_range_span(PointerGetDatum(image), lo, hi); }
void sift_f2d_gran_dict_stat_code_u32(void) { SIFT_EXEC_DICT_STAT_INC(code_u32_decodes); }
void sift_f2d_gran_cfilt_framed_begin(void) { SIFT_CFSTAT_FRAMED_BEGIN(); }
void sift_f2d_gran_cfilt_framed_end(void) { SIFT_CFSTAT_FRAMED_END(); }
void sift_f2d_gran_cfilt_blocks_skipped(void) { SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_SKIPPED, 1); }
uint32 sift_f2d_gran_part_desc_crc(const uint8 *rec, size_t hdrlen) { return sift_crc32c(rec, hdrlen); }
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
	pm->m.cx = cx;
	pm->gone = (MemoryContextCallback) {.func = r3_memo_gone, .arg = pm};
	MemoryContextRegisterResetCallback(cx, &pm->gone);
	r3_memo_active = pm;
}
SiftStrMemo *sift_cfstr_memo_active(void) { return r3_memo_active != NULL ? &r3_memo_active->m : NULL; }
#ifdef SIFT_TESTING
uint64 sift_test_granule_dir_loads = 0;
typedef struct R3CfiltShm {
	pg_atomic_uint64 v[SIFT_CFSTAT_COUNT];
} R3CfiltShm;
static R3CfiltShm *r3_cfilt_shm;
static bool r3_cfilt_shm_tried;
static void r3_cfilt_shm_init(SIFT_DSM_INIT_ARGS) {
	R3CfiltShm *s = ptr;
	for (int i = 0; i < SIFT_CFSTAT_COUNT; i++)
		pg_atomic_init_u64(&s->v[i], 0);
}
static void r3_cfilt_shm_hook(SiftCfiltStatId id, uint64 delta) {
	if (r3_cfilt_shm != NULL && (uint32) id < SIFT_CFSTAT_COUNT)
		pg_atomic_fetch_add_u64(&r3_cfilt_shm->v[id], delta);
}
void sift_cfilt_shm_ensure(void) {
	if (r3_cfilt_shm != NULL || r3_cfilt_shm_tried || sift_arena_scoped())
		return;
	r3_cfilt_shm_tried = true;
	r3_cfilt_shm = sift_dsm_try("sift_cfilt_test_1", sizeof(R3CfiltShm), r3_cfilt_shm_init);
	if (r3_cfilt_shm != NULL)
		sift_cfilt_stat_set_hook(r3_cfilt_shm_hook);
}
PG_FUNCTION_INFO_V1(sift_test_cfilt_stats);
Datum sift_test_cfilt_stats(PG_FUNCTION_ARGS) {
	bool reset = PG_GETARG_BOOL(0);
	uint64 loc[SIFT_CFSTAT_COUNT];
	Datum vals[SIFT_CFSTAT_COUNT];
	bool isnull[SIFT_CFSTAT_COUNT] = {false};
	TupleDesc tupdesc;
	sift_cfilt_shm_ensure();
	sift_cfilt_stat_read_local(loc, reset);
	for (int i = 0; i < SIFT_CFSTAT_COUNT; i++) {
		uint64 v = loc[i];
		if (r3_cfilt_shm != NULL)
			v += reset ? pg_atomic_exchange_u64(&r3_cfilt_shm->v[i], 0) : pg_atomic_read_u64(&r3_cfilt_shm->v[i]);
		vals[i] = Int64GetDatum((int64) v);
	}
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
}
#endif
bool sift_r3_arena_scoped(void) { return sift_arena_scoped(); }
void sift_r3_arena_enter(SiftScope *sc, SiftArena *a, SiftErr *err) { sift_scope_enter(sc, a, err, NULL); }
void sift_r3_arena_leave(SiftScope *sc) { sift_scope_leave(sc); }
void sift_r3_arena_fill_err(SiftErr *err, SiftStatus st, const SiftErrBuf *eb) {
	size_t n = eb->msg_len < sizeof(err->msg) - 1 ? eb->msg_len : sizeof(err->msg) - 1;
	err->code = gran_status_to_arena(st, eb);
	if (eb->arg0 != 0 || eb->arg1 != 0) {
		err->arg0 = eb->arg0;
		err->arg1 = eb->arg1;
	}
	err->hint = NULL;
	memcpy(err->msg, eb->msg, n);
	err->msg[n] = '\0';
}
SiftStatus sift_r3_sb_char(StringInfo s, char ch, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_char(s, ch)); }
SiftStatus sift_r3_part_buf_append(SiftPartBuf *b, const void *d, uint64 l, SiftErrBuf *err) { GRAN_TRY(err, sift_part_buf_append(b, d, l)); }
static SiftStatus r3_alloc_al_try(size_t b, size_t a, void **out, SiftErrBuf *err) { GRAN_TRY(err, *out = sift_alloc_aligned(b, a)); }
void *sift_r3_alloc_aligned(size_t bytes, size_t align, SiftErrBuf *err) {
	void *res = NULL;
	return r3_alloc_al_try(bytes, align, &res, err) == SIFT_STATUS_OK ? res : NULL;
}
bool sift_r3_memo_owns(const SiftStrMemo *m, const void *p) { return m->cx == NULL || GetMemoryChunkContext((void *) p) == m->cx; }
uint16 sift_r3_mask_to_sel16(uint16 *out, const uint64 *words, uint16 n) { return sift_aggk->mask_to_sel16(out, words, n); }
void sift_r3_bytes_to_bits(const uint8 *flags, uint32 n, bool invert, uint8 *out) { sift_cck->bytes_to_bits(flags, n, invert, out); }
uint32 sift_r3_count_nonzero_u8(const uint8 *flags, uint32 n) { return sift_cck->count_nonzero_u8(flags, n); }
SiftStatus sift_r3_cc_open_rows_try(const uint8 *b, size_t l, uint32 nr, void **out, SiftErrBuf *err) { GRAN_TRY(err, *out = sift_cc_open_rows(NULL, b, l, false, nr)); }
SiftStatus sift_r3_cc_decode_strs_dict_try(const uint8 *b, size_t l, uint32 n, const void *dd, uint32 **off, char **bytes, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_strs_dict(NULL, b, l, n, n, 0, off, bytes, dd)); }
SiftStatus sift_r3_granule_part_dict_try(const SiftGranuleView *v, int col, int kind, const SiftPartDict **out, SiftErrBuf *err) { GRAN_TRY(err, *out = sift_granule_part_dict(v, col, (SiftDictKind) kind)); }
SiftStatus sift_r3_ctype_is_c(Oid collid, bool *out, SiftErrBuf *err) { GRAN_TRY(err, *out = sift_ctype_is_c(collid)); }
SiftStatus sift_r3_f2_icontains_utf8_try(Oid collid, const SiftLikeNeedle *nd, const char *s, uint32 len, bool *out, SiftErrBuf *err) { GRAN_TRY(err, *out = sift_f2_icontains_utf8(collid, nd, s, len)); }
SiftStatus sift_r3_f2_str_verdict_try(const SiftColPred *p, const char *s, uint32 len, int *out, SiftErrBuf *err) { GRAN_TRY(err, *out = (int) sift_f2_str_verdict(p, s, len)); }
SiftStatus sift_r3_f2_str_pred_try(const SiftColPred *p, const char *s, uint32 len, bool *out, SiftErrBuf *err) { GRAN_TRY(err, *out = sift_f2_str_pred(p, s, len)); }
SiftStatus sift_r3_f2_iin_dict_try(const SiftColPred *p, uint32 n, const uint32 *off, const uint8 *bytes, uint64 *bits, uint64 *mb, SiftErrBuf *err) { GRAN_TRY(err, sift_f2_iin_dict(p, n, off, bytes, bits, mb)); }
SiftStatus sift_r3_ctest_make_try(const SiftColDef *def, const SiftColPred *p, SiftCTest *out, SiftErrBuf *err) { GRAN_TRY(err, sift_ctest_make(def, NULL, p, out)); }
void sift_r3_cfilt_stat_add(int id, uint64 delta) { SIFT_CFSTAT_ADD((SiftCfiltStatId) id, delta); }
void sift_r3_cfilt_shm_ensure(void) {
#ifdef SIFT_TESTING
	sift_cfilt_shm_ensure();
#endif
}
SiftStatus sift_r3_alp_put_try(StringInfo s, const StringInfoData *blob, const double *vals, const int64 *keys, int nn, uint32 np, SiftErrBuf *err) { GRAN_TRY(err, sift_alp_put(s, blob, vals, keys, nn, np)); }
SiftStatus sift_r3_fsst_put_table_try(StringInfo s, const void *t, SiftErrBuf *err) { GRAN_TRY(err, sift_fsst_put_table(s, (const SiftFsst *) t)); }
#define SIFT_TID_VISIT_RING_KB 2048
typedef struct R3VisitStreamCtx {
	const SiftBlockReq *reqs;
	uint32 nreqs, cursor;
} R3VisitStreamCtx;
static BlockNumber r3_visit_stream_cb(ReadStream *s pg_attribute_unused(), void *d, void *p) {
	R3VisitStreamCtx *st = d;
	SiftIoBufMeta *m = p;
	if (st->cursor >= st->nreqs)
		return InvalidBlockNumber;
	m->req_idx = st->cursor;
	m->blkno = st->reqs[st->cursor++].blkno;
	return m->blkno;
}
static int r3_tid_range_cmp(const void *av, const void *bv) {
	const SiftByteRange *a = av, *b = bv;
	return a->off < b->off ? -1 : a->off > b->off;
}
void *sift_r3_gp_chunk_context(const void *ptr) { return GetMemoryChunkContext((void *) ptr); }
void sift_r3_gp_phase_visit(int which) {
	if (which == 0)
		sift_phase_visit(sift_resource_id(col_dictionary_decode, str_chunks_visits, count));
	else if (which == 1)
		sift_phase_visit(sift_resource_id(col_dictionary_decode, read_str_dict_visits, count));
}
void sift_r3_gp_count_gdir_load(void) {
#ifdef SIFT_TESTING
	sift_test_granule_dir_loads++;
#endif
}
void sift_r3_gp_cache_stats_dict(bool hit) { sift_cache_stats_note(SIFT_CACHE_CLS_DICT, hit); }
SiftStatus sift_r3_gp_fsst_read_table(void *cx, const uint8 *src, uint32 len, void **out_fsst, uint32 *out_nsym, SiftErrBuf *err) {
	*out_fsst = NULL;
	CF_TRY(err,
		SiftFsst tmp;
		if (sift_fsst_read_table(&tmp, src, len) != 0) {
			SiftFsst *f = MemoryContextAlloc((MemoryContext) cx, sizeof(SiftFsst));
			memcpy(f, &tmp, sizeof(SiftFsst));
			*out_fsst = f;
			*out_nsym = f->nsym;
		}
	);
}
SiftStatus sift_r3_gp_zstd_create_ddict_try(void *cx, const char *bytes, uint64 len, void **out, SiftErrBuf *err) { CF_TRY(err, *out = (void *) sift_colz_zstd_create_ddict((MemoryContext) cx, bytes, len)); }
SiftStatus sift_r3_gp_visit_tids_cb_try(SiftGranuleTidsVisit v, void *a, uint32 g, const uint64 *t, uint16 nr, SiftErrBuf *err) { CF_TRY(err, v(a, g, t, nr)); }
SiftStatus sift_r3_gp_visit_read_ranges_try(Relation rel, const SiftPart *part, const SiftByteRange *ranges, int n, char *dst_base, int mode, SiftErrBuf *err) {
	CF_TRY(err,
#ifdef SIFT_TESTING
		const bool use_stream = sift_test_io_read_stream;
#else
		const bool use_stream = true;
#endif
		if (n <= 0)
			;
		else if ((SiftIoMode) mode != SIFT_IOS_FULL_SEQ || (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0 || part->remote != NULL || n == 1)
			sift_part_read_ranges(rel, part, ranges, n, dst_base, (SiftIoMode) mode);
		else {
			SiftByteRange *sorted = palloc((Size) n * sizeof(SiftByteRange));
			uint64 cap = 0;
			memcpy(sorted, ranges, (Size) n * sizeof(SiftByteRange));
			qsort(sorted, n, sizeof(SiftByteRange), r3_tid_range_cmp);
			for (int i = 0; i < n; i++)
				if (sorted[i].len > 0)
					cap += SIFT_PAYLOAD_PAGE(sorted[i].off + sorted[i].len - 1) - SIFT_PAYLOAD_PAGE(sorted[i].off) + 1;
			if (cap > 0) {
				SiftBlockReq *reqs = palloc((Size) cap * sizeof(SiftBlockReq));
				SiftCopySlice *slices = palloc((Size) cap * sizeof(SiftCopySlice));
				uint32 nreqs = sift_part_slice_ranges(part, sorted, n, reqs, slices);
				if (nreqs <= 1)
					sift_part_read_ranges(rel, part, ranges, n, dst_base, (SiftIoMode) mode);
				else {
					BufferAccessStrategy bas = sift_maint_ring != NULL ? sift_maint_ring : GetAccessStrategyWithSize(BAS_BULKREAD, SIFT_TID_VISIT_RING_KB);
					R3VisitStreamCtx ctx = {.reqs = reqs, .nreqs = nreqs, .cursor = 0};
					ReadStream *rs = use_stream ? read_stream_begin_relation(READ_STREAM_FULL | READ_STREAM_MAINTENANCE | READ_STREAM_SEQUENTIAL | SIFT_READ_STREAM_BATCHING, bas, rel, MAIN_FORKNUM, r3_visit_stream_cb, &ctx, sizeof(SiftIoBufMeta)) : NULL;
					for (;;) {
						Buffer buf;
						SiftIoBufMeta meta;
						const SiftBlockReq *r;
						if (rs != NULL) {
							void *per_buf = NULL;
							buf = read_stream_next_buffer(rs, &per_buf);
							if (!BufferIsValid(buf))
								break;
							meta = *(SiftIoBufMeta *) per_buf;
						}
						else {
							if (ctx.cursor >= ctx.nreqs)
								break;
							meta = (SiftIoBufMeta) {.req_idx = ctx.cursor, .blkno = ctx.reqs[ctx.cursor].blkno};
							ctx.cursor++;
							buf = ReadBufferExtended(rel, MAIN_FORKNUM, meta.blkno, RBM_NORMAL, bas);
						}
						LockBuffer(buf, BUFFER_LOCK_SHARE);
						sift_page_expect(rel, BufferGetPage(buf), meta.blkno, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id);
						r = &reqs[meta.req_idx];
						for (uint32 s = r->slice_first; s < r->slice_first + r->slice_count; s++)
							memcpy(dst_base + slices[s].dst_off, SiftPageGetData(BufferGetPage(buf)) + slices[s].page_off, slices[s].len);
						UnlockReleaseBuffer(buf);
					}
					if (rs != NULL)
						read_stream_end(rs);
					if (bas != NULL && bas != sift_maint_ring)
						FreeAccessStrategy(bas);
				}
				pfree(reqs);
				pfree(slices);
			}
			pfree(sorted);
		}
	);
}
extern SiftStatus sift_r3_chunk_open(const SiftGranuleView *v, int idx, SiftChunk *c, SiftErrBuf *err);
extern SiftStatus sift_r3_chunk_validity_len(const SiftChunkRef *ref, int nrows, uint32 *out, SiftErrBuf *err);
extern SiftStatus sift_r3_chunk_nonnull_rows(const SiftChunkRef *ref, const char *p, uint32 len, int nrows, uint16 *out, uint16 cap, uint16 *out_cnt, SiftErrBuf *err);
extern SiftStatus sift_r3_granule_nonnull_rows(const SiftGranuleView *v, int col, uint16 *out, uint16 cap, uint16 *out_cnt, SiftErrBuf *err);
extern SiftStatus sift_r3_chunk_exc_mask(const SiftChunk *c, const uint64 **out, SiftErrBuf *err);
extern SiftStatus sift_r3_cc_blob_ints(const char *p, uint32 avail, uint32 nvals, int k0, int k1, int64 *out, SiftErrBuf *err);
extern SiftStatus sift_r3_chunk_ints(const SiftChunk *c, int k0, int k1, int64 *out, SiftErrBuf *err);
extern SiftStatus sift_r3_chunk_f8(const SiftChunk *c, int k0, int k1, double *out, SiftErrBuf *err);
extern SiftStatus sift_r3_chunk_f8_sel(const SiftChunk *c, const uint32 *idx, int m, double *out, SiftErrBuf *err);
extern SiftStatus sift_r3_chunk_dict(const SiftChunk *c, SiftGranuleDict *d, const char **codes, uint32 *codes_len, SiftErrBuf *err);
extern SiftStatus sift_r3_chunk_strs_own(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len, SiftStrOwn *own, SiftErrBuf *err);
extern SiftStatus sift_r3_put_cc_ints(StringInfo s, const int64 *vals, int n, const SiftChunkOpts *opt, int *out_enc, SiftErrBuf *err);
extern SiftStatus sift_r3_chunk_put(StringInfo body, const SiftColIn *col, int n, SiftChunkRef *ref, const SiftChunkOpts *opt, SiftErrBuf *err);
extern SiftStatus sift_r3_dict_enc_build(const SiftColIn *col, int n, SiftDictEnc **out, SiftErrBuf *err);
extern SiftStatus sift_r3_dict_code(const SiftDictEnc *d, const char *s, uint32 len, uint32 *out, SiftErrBuf *err);
extern SiftStatus sift_r3_cfstr_memo_strs_in(const SiftStrMemo *m, const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out, bool *found_out, SiftErrBuf *err);
extern SiftStatus sift_r3_cfstr_bits_live_in(SiftStrMemo *m, const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense, bool *handled_out, SiftErrBuf *err);
extern SiftStatus sift_r3_cfstr_bits_live(const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dense_live, uint32 live_nn, uint64 *dense, bool *handled_out, SiftErrBuf *err);
extern SiftStatus sift_r3_dict_pred_prepare(const SiftColPred *p, uint32 n, const uint32 *off, const char *bytes, SiftDictPredCache **out, SiftErrBuf *err);
extern SiftStatus sift_r3_cfilt_compile(SiftCfiltPred *cp, const SiftColDef *def, const SiftColPred *p, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_r3_granule_filter_compressed_live(const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask, int *res_out, SiftErrBuf *err);
extern SiftStatus sift_r3_vec_cursor_open(const SiftGranuleView *v, int col, int vtype, SiftGranVecCursor *cur, SiftErrBuf *err);
extern SiftStatus sift_r3_vec_cursor_decode(SiftGranVecCursor *cur, uint32 row_off, uint16 nrows, SiftVec *dst, const SiftVariantExcStream **exc_out, SiftErrBuf *err);
extern SiftStatus sift_r3_granule_decode_vec(const SiftGranuleView *v, int col, uint16 row_off, uint16 nrows, SiftVec *dst, const SiftVariantExcStream **exc_out, SiftErrBuf *err);
extern SiftStatus sift_r3_granule_array_layout_valid(const SiftGranuleView *v, int col, SiftArrayLayout *out, uint64 *doc_valid, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_r3_array_layout_from_lengths(const int64 *len, const bool *isnull, uint32 n, SiftArrayLayout *out, SiftErrBuf *err);
extern SiftStatus sift_r3_vec_cursor_open_key_present(const SiftGranuleView *v, int col, SiftGranVecCursor *cur, SiftErrBuf *err);
extern SiftStatus sift_r3_vec_cursor_key_present(SiftGranVecCursor *cur, uint16 row_off, uint16 nrows, uint64 *out_mask, int *st_out, SiftErrBuf *err);
extern SiftStatus sift_r3_granule_decode_key_present(const SiftGranuleView *v, int col, uint16 row_off, uint16 nrows, uint64 *out_mask, int *st_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_dict_code(int64 v, const SiftGranuleDict *d, uint32 *code_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_str_codes_cap(const SiftGranuleView *v, int col, uint32 *codes, uint32 cap, bool *isnull, SiftGranuleDict *dict, bool *coded_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_str_codes_runs(const SiftGranuleView *v, int col, const uint32 (*runs)[2], int nruns, uint32 *codes, uint64 *valid, SiftGranuleDict *dict, bool *coded_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_point_str(const SiftGranuleView *v, int col, uint16 row, const char **p, uint32 *len, bool *valid_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_point_strs(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_point_str_codes(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, uint32 *codes, bool *isnull, SiftGranuleDict *dict, bool *coded_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_frame_ref(const SiftGranuleView *v, int col, uint16 row, SiftFrameRef *ref_out, bool *framed_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_frame_str(const SiftGranuleView *v, int col, uint32 frame, uint32 **off, char **bytes, int *n_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_frame_f8(const SiftGranuleView *v, int col, uint32 frame, double *out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_point_tag(const SiftGranuleView *v, int col, uint16 row, uint8 *tag_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_has_wide_str(const SiftGranuleIn *in, bool *wide_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_chunk_put_buf(SiftPartBuf *body, SiftChunkRef *ref, const SiftGranuleIn *in, int c, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_assemble_buf(SiftPartBuf *out, const SiftGranuleIn *in, const SiftPartBuf *bodies, const SiftChunkRef *refs, SiftGranuleDesc *desc_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_encode_buf(SiftPartBuf *out, const SiftGranuleIn *in, SiftGranuleDesc *desc_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_encode(StringInfo out, const SiftGranuleIn *in, SiftGranuleDesc *desc_out, SiftErrBuf *err);
extern SiftStatus sift_rs_range_zone_build(SiftPartBuf *out, uint32 g, int nrows, const SiftColIn *cols, int ncols, const Oid *types, SiftErrBuf *err);
extern SiftStatus sift_rs_range_zone_read(Relation rel, const SiftPart *part, int *n_out, const SiftRangeZone **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_rs_range_zone_join(SiftPartBuf *out, Relation rel, const SiftPart *part, uint32 goff, SiftErrBuf *err);
extern SiftStatus sift_rs_fsst_chunk_open(const SiftChunk *c, SiftFsstChunk *f, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_fsst_chunk_offsets(SiftFsstChunk *f, uint32 nn, SiftErrBuf *err);
extern SiftStatus sift_rs_fsst_chunk_range(const SiftChunk *c, int k0, int k1, const char **out, uint32 *len, void **own, SiftErrBuf *err);
extern SiftStatus sift_rs_promo_strs(const SiftChunk *c, int k0, int k1, const char **p, uint32 *len, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_open(const char *rec, uint32 len, const SiftGranuleDesc *desc, SiftGranuleView *out_view, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_open_part(Relation rel, const SiftPart *part, const char *rec, uint32 len, const SiftGranuleDesc *desc, SiftGranuleView *out_view, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_tids_head(const SiftGranuleView *v, int w, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_ints(const SiftGranuleView *v, int col, int64 *out, bool *isnull, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_point_ints(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, int64 *out, bool *isnull, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_point_f8(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, double *out, bool *isnull, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_f8(const SiftGranuleView *v, int col, double *out, bool *isnull, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_strs_range(const SiftGranuleView *v, int col, int from, int to_in, bool all_rows, SiftStrCell *out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_chunk_len(const SiftGranuleView *v, int col, int *len_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_tags(const SiftGranuleView *v, int col, uint8 *tag, int *n_out, SiftErrBuf *err);
extern SiftStatus sift_rs_exc_reader_open(const SiftGranuleView *v, int col, SiftExcReader *er, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_exc_payload_in(const SiftGranuleView *v, int col, int i, SiftExcReader *er, uint32 *len_out, const char **pay_out, SiftErrBuf *err);
extern SiftStatus sift_rs_granule_visit_wide(const SiftGranuleView *v, int c0, int c1, const bool *cols, int r0, int r1, SiftGranuleWideVisit visit, void *arg, bool *stopped_out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_dicts(Relation rel, const SiftPart *part, const SiftPartDicts **out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_dict_load(Relation rel, const SiftPart *part, int col, uint16 kind, const SiftPartDict **out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_codec_dicts(Relation rel, const SiftPart *part, const SiftPartDicts **out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_granule_dir(Relation rel, const SiftPart *part, SiftGranuleDesc **out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_read_gdesc(Relation rel, const SiftPart *part, uint32 g, SiftGranuleDesc *out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_read_granule_into(Relation rel, const SiftPart *part, uint32 g, const bool *want, const SiftGranuleDesc *d, char *rec, SiftErrBuf *err);
extern SiftStatus sift_r3_part_read_granule_cols(Relation rel, const SiftPart *part, uint32 g, const bool *want, SiftGranuleDesc *desc, char **out, SiftErrBuf *err);
extern SiftStatus sift_r3_lazy_granule_open_desc(Relation rel, const SiftPart *part, uint32 g, const SiftGranuleDesc *gd, SiftLazyGranule *lg, SiftErrBuf *err);
extern SiftStatus sift_r3_lazy_granule_load(Relation rel, SiftLazyGranule *lg, const int *chunks, int n, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_r3_lazy_granule_load_framed(Relation rel, SiftLazyGranule *lg, const int *chunks, int n, const uint16 *rows, int nrows, uint64 *sparse_decodes, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_read_vers(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g, SiftRowVer **out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_tid_ends(Relation rel, const SiftPart *part, const uint32 **out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_read_tstride(Relation rel, const SiftPart *part, uint32 g, int *n_out, SiftTimeStride **out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g, uint64 **out, SiftErrBuf *err);
extern SiftStatus sift_r3_fsst_pred_prepare(const struct SiftFsst *fsst, const SiftColPred *p, SiftFsstPredCache **out, SiftErrBuf *err);
extern SiftStatus sift_r3_granule_dict_views(const SiftGranuleDict *dict, MemoryContext cx, SiftStrView **out, SiftErrBuf *err);
extern SiftStatus sift_r3_granule_filter_compressed_live_ex(const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *live, uint64 *out_mask, uint64 *recheck_mask, bool *has_recheck, int *res_out, SiftErrBuf *err);
extern SiftStatus sift_r3_lazy_granule_open_batch(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const uint32 *granules, int n, SiftLazyGranule *batch, SiftErrBuf *err);
extern SiftStatus sift_r3_part_dict_strings(Relation rel, const SiftPart *part, uint32 **out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_dicts_verify(Relation rel, const SiftPart *part, SiftErrBuf *err);
extern SiftStatus sift_r3_part_read_nonnull_rows(Relation rel, const SiftPart *part, const SiftGranuleDesc *gdesc, int col, uint16 *out, uint16 cap, uint16 *cnt_out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_visit_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g0, uint32 n, int mode, SiftGranuleTidsVisit visit, void *arg, SiftErrBuf *err);
void sift_chunk_open(const SiftGranuleView *v, int idx, SiftChunk *c) { GRAN_CALL(NULL, sift_r3_chunk_open(v, idx, c, &_sift_eb)); }
uint32 sift_chunk_validity_len(const SiftChunkRef *ref, int nr) { GRAN_RET(NULL, uint32, 0, sift_r3_chunk_validity_len(ref, nr, &_go, &_sift_eb)); }
uint16 sift_chunk_nonnull_rows(const SiftChunkRef *ref, const char *p, uint32 l, int nr, uint16 *o, uint16 cap) { GRAN_RET(NULL, uint16, 0, sift_r3_chunk_nonnull_rows(ref, p, l, nr, o, cap, &_go, &_sift_eb)); }
uint16 sift_granule_nonnull_rows(const SiftGranuleView *v, int col, uint16 *o, uint16 cap) { GRAN_RET(NULL, uint16, 0, sift_r3_granule_nonnull_rows(v, col, o, cap, &_go, &_sift_eb)); }
const uint64 *sift_chunk_exc_mask(const SiftChunk *c) { GRAN_RET(NULL, const uint64 *, NULL, sift_r3_chunk_exc_mask(c, &_go, &_sift_eb)); }
void sift_cc_blob_ints(const char *p, uint32 av, uint32 nv, int k0, int k1, int64 *o) { GRAN_CALL(NULL, sift_r3_cc_blob_ints(p, av, nv, k0, k1, o, &_sift_eb)); }
void sift_chunk_ints(const SiftChunk *c, int k0, int k1, int64 *o) { GRAN_CALL(NULL, sift_r3_chunk_ints(c, k0, k1, o, &_sift_eb)); }
void sift_chunk_f8(const SiftChunk *c, int k0, int k1, double *o) { GRAN_CALL(NULL, sift_r3_chunk_f8(c, k0, k1, o, &_sift_eb)); }
void sift_chunk_f8_sel(const SiftChunk *c, const uint32 *idx, int m, double *o) { GRAN_CALL(NULL, sift_r3_chunk_f8_sel(c, idx, m, o, &_sift_eb)); }
void sift_chunk_dict(const SiftChunk *c, SiftGranuleDict *d, const char **co, uint32 *cl) { GRAN_CALL(NULL, sift_r3_chunk_dict(c, d, co, cl, &_sift_eb)); }
void sift_chunk_strs_own(const SiftChunk *c, int k0, int k1, const char **p, uint32 *l, SiftStrOwn *own) { GRAN_CALL(NULL, sift_r3_chunk_strs_own(c, k0, k1, p, l, own, &_sift_eb)); }
void sift_chunk_strs(const SiftChunk *c, int k0, int k1, const char **p, uint32 *l) { sift_chunk_strs_own(c, k0, k1, p, l, NULL); }
int sift_put_cc_ints(StringInfo s, const int64 *v, int n, const SiftChunkOpts *opt) { GRAN_RET(NULL, int, 0, sift_r3_put_cc_ints(s, v, n, opt, &_go, &_sift_eb)); }
void sift_chunk_put(StringInfo b, const SiftColIn *c, int n, SiftChunkRef *r, const SiftChunkOpts *o) { GRAN_CALL(NULL, sift_r3_chunk_put(b, c, n, r, o, &_sift_eb)); }
SiftDictEnc *sift_dict_enc_build(const SiftColIn *c, int n) { GRAN_RET(NULL, SiftDictEnc *, NULL, sift_r3_dict_enc_build(c, n, &_go, &_sift_eb)); }
uint32 sift_dict_code(const SiftDictEnc *d, const char *s, uint32 l) { GRAN_RET(NULL, uint32, 0, sift_r3_dict_code(d, s, l, &_go, &_sift_eb)); }
bool sift_cfstr_memo_strs_in(const SiftStrMemo *m, const SiftGranuleView *v, int c, const uint16 *r, uint16 nr, SiftStrCell *o) { GRAN_RET(NULL, bool, false, sift_r3_cfstr_memo_strs_in(m, v, c, r, nr, o, &_go, &_sift_eb)); }
bool sift_cfstr_bits_live_in(SiftStrMemo *m, const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dl, uint32 ln, uint64 *d) { GRAN_RET(NULL, bool, false, sift_r3_cfstr_bits_live_in(m, cp, c, dl, ln, d, &_go, &_sift_eb)); }
bool sift_cfstr_bits_live(const SiftCfiltPred *cp, const SiftChunk *c, const uint64 *dl, uint32 ln, uint64 *d) { GRAN_RET(NULL, bool, false, sift_r3_cfstr_bits_live(cp, c, dl, ln, d, &_go, &_sift_eb)); }
SiftDictPredCache *sift_dict_pred_prepare(const SiftColPred *p, uint32 n, const uint32 *off, const char *b) { GRAN_RET(NULL, SiftDictPredCache *, NULL, sift_r3_dict_pred_prepare(p, n, off, b, &_go, &_sift_eb)); }
bool sift_cfilt_compile(SiftCfiltPred *cp, const SiftColDef *def, const SiftColPred *p) { GRAN_RET(NULL, bool, false, sift_r3_cfilt_compile(cp, def, p, &_go, &_sift_eb)); }
SiftCfiltResult sift_granule_filter_compressed_live(const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *l, uint64 *om) { GRAN_RET(NULL, int, 0, sift_r3_granule_filter_compressed_live(v, cp, l, om, &_go, &_sift_eb)); }
SiftCfiltResult sift_granule_filter_compressed(const SiftGranuleView *v, const SiftCfiltPred *cp, uint64 *om) { return sift_granule_filter_compressed_live(v, cp, NULL, om); }
void sift_vec_cursor_open(const SiftGranuleView *v, int c, SiftVecType vt, SiftGranVecCursor *cur) { GRAN_CALL(NULL, sift_r3_vec_cursor_open(v, c, (int) vt, cur, &_sift_eb)); }
void sift_vec_cursor_decode(SiftGranVecCursor *cur, uint32 ro, uint16 nr, SiftVec *dst, const SiftVariantExcStream **exc) { GRAN_CALL(NULL, sift_r3_vec_cursor_decode(cur, ro, nr, dst, exc, &_sift_eb)); }
void sift_granule_decode_vec(const SiftGranuleView *v, int c, uint16 ro, uint16 nr, SiftVec *dst, const SiftVariantExcStream **exc) { GRAN_CALL(NULL, sift_r3_granule_decode_vec(v, c, ro, nr, dst, exc, &_sift_eb)); }
bool sift_granule_array_layout_valid(const SiftGranuleView *v, int c, SiftArrayLayout *o, uint64 *dv) { GRAN_RET(NULL, bool, false, sift_r3_granule_array_layout_valid(v, c, o, dv, &_go, &_sift_eb)); }
bool sift_granule_array_layout(const SiftGranuleView *v, int c, SiftArrayLayout *o) { return sift_granule_array_layout_valid(v, c, o, NULL); }
void sift_array_layout_from_lengths(const int64 *l, const bool *nl, uint32 n, SiftArrayLayout *o) { GRAN_CALL(NULL, sift_r3_array_layout_from_lengths(l, nl, n, o, &_sift_eb)); }
void sift_vec_cursor_open_key_present(const SiftGranuleView *v, int c, SiftGranVecCursor *cur) { GRAN_CALL(NULL, sift_r3_vec_cursor_open_key_present(v, c, cur, &_sift_eb)); }
SiftMaskState sift_vec_cursor_key_present(SiftGranVecCursor *cur, uint16 ro, uint16 nr, uint64 *om) { GRAN_RET(NULL, int, 0, sift_r3_vec_cursor_key_present(cur, ro, nr, om, &_go, &_sift_eb)); }
SiftMaskState sift_granule_decode_key_present(const SiftGranuleView *v, int c, uint16 ro, uint16 nr, uint64 *om) { GRAN_RET(NULL, int, 0, sift_r3_granule_decode_key_present(v, c, ro, nr, om, &_go, &_sift_eb)); }
uint32 sift_granule_dict_code(int64 v, const SiftGranuleDict *d) { GRAN_RET(NULL, uint32, 0, sift_rs_granule_dict_code(v, d, &_go, &_sift_eb)); }
bool sift_granule_str_codes_cap(const SiftGranuleView *v, int c, uint32 *co, uint32 cap, bool *nl, SiftGranuleDict *d) { GRAN_RET(NULL, bool, false, sift_rs_granule_str_codes_cap(v, c, co, cap, nl, d, &_go, &_sift_eb)); }
bool sift_granule_str_codes(const SiftGranuleView *v, int c, uint32 *co, bool *nl, SiftGranuleDict *d) { return sift_granule_str_codes_cap(v, c, co, 0, nl, d); }
bool sift_granule_str_codes_runs(const SiftGranuleView *v, int c, const uint32 (*runs)[2], int nr, uint32 *co, uint64 *va, SiftGranuleDict *d) { GRAN_RET(NULL, bool, false, sift_rs_granule_str_codes_runs(v, c, runs, nr, co, va, d, &_go, &_sift_eb)); }
bool sift_granule_point_str(const SiftGranuleView *v, int c, uint16 r, const char **p, uint32 *l) { GRAN_RET(NULL, bool, false, sift_rs_granule_point_str(v, c, r, p, l, &_go, &_sift_eb)); }
void sift_granule_point_strs(const SiftGranuleView *v, int c, const uint16 *r, uint16 nr, SiftStrCell *o) { GRAN_CALL(NULL, sift_rs_granule_point_strs(v, c, r, nr, o, &_sift_eb)); }
bool sift_granule_point_str_codes(const SiftGranuleView *v, int c, const uint16 *r, uint16 nr, uint32 *co, bool *nl, SiftGranuleDict *d) { GRAN_RET(NULL, bool, false, sift_rs_granule_point_str_codes(v, c, r, nr, co, nl, d, &_go, &_sift_eb)); }
bool sift_granule_frame_ref(const SiftGranuleView *v, int c, uint16 r, SiftFrameRef *ref) { GRAN_RET(NULL, bool, false, sift_rs_granule_frame_ref(v, c, r, ref, &_go, &_sift_eb)); }
int sift_granule_frame_str(const SiftGranuleView *v, int c, uint32 f, uint32 **off, char **b) { GRAN_RET(NULL, int, 0, sift_rs_granule_frame_str(v, c, f, off, b, &_go, &_sift_eb)); }
void sift_granule_frame_f8(const SiftGranuleView *v, int c, uint32 f, double *o) { GRAN_CALL(NULL, sift_rs_granule_frame_f8(v, c, f, o, &_sift_eb)); }
uint8 sift_granule_point_tag(const SiftGranuleView *v, int c, uint16 r) { GRAN_RET(NULL, uint8, 0, sift_rs_granule_point_tag(v, c, r, &_go, &_sift_eb)); }
bool sift_granule_has_wide_str(const SiftGranuleIn *in) { GRAN_RET(NULL, bool, false, sift_rs_granule_has_wide_str(in, &_go, &_sift_eb)); }
uint32 sift_granule_chunk_off(uint64 off, uint64 len) { GRAN_RET(NULL, uint32, 0, sift_rs_granule_chunk_off(off, len, &_go, &_sift_eb)); }
void sift_granule_chunk_put_buf(SiftPartBuf *b, SiftChunkRef *r, const SiftGranuleIn *in, int c) { GRAN_CALL(NULL, sift_rs_granule_chunk_put_buf(b, r, in, c, &_sift_eb)); }
SiftGranuleDesc sift_granule_assemble_buf(SiftPartBuf *o, const SiftGranuleIn *in, const SiftPartBuf *b, const SiftChunkRef *r) { GRAN_RET(NULL, SiftGranuleDesc, {0}, sift_rs_granule_assemble_buf(o, in, b, r, &_go, &_sift_eb)); }
SiftGranuleDesc sift_granule_encode_buf(SiftPartBuf *o, const SiftGranuleIn *in) { GRAN_RET(NULL, SiftGranuleDesc, {0}, sift_rs_granule_encode_buf(o, in, &_go, &_sift_eb)); }
SiftGranuleDesc sift_granule_encode(StringInfo o, const SiftGranuleIn *in) { GRAN_RET(NULL, SiftGranuleDesc, {0}, sift_rs_granule_encode(o, in, &_go, &_sift_eb)); }
void sift_range_zone_build(SiftPartBuf *o, uint32 g, int nr, const SiftColIn *c, int nc, const Oid *t) { GRAN_CALL(NULL, sift_rs_range_zone_build(o, g, nr, c, nc, t, &_sift_eb)); }
const SiftRangeZone *sift_range_zone_read(Relation rel, const SiftPart *p, int *n) { GRAN_RET(rel, const SiftRangeZone *, NULL, sift_rs_range_zone_read(rel, p, n, &_go, &_sift_eb)); }
void sift_range_zone_join(SiftPartBuf *o, Relation rel, const SiftPart *p, uint32 g) { GRAN_CALL(rel, sift_rs_range_zone_join(o, rel, p, g, &_sift_eb)); }
bool sift_fsst_chunk_open(const SiftChunk *c, SiftFsstChunk *f) { GRAN_RET(NULL, bool, false, sift_rs_fsst_chunk_open(c, f, &_go, &_sift_eb)); }
void sift_fsst_chunk_offsets(SiftFsstChunk *f, uint32 nn) { GRAN_CALL(NULL, sift_rs_fsst_chunk_offsets(f, nn, &_sift_eb)); }
void sift_fsst_chunk_range(const SiftChunk *c, int k0, int k1, const char **o, uint32 *l, void **own) { GRAN_CALL(NULL, sift_rs_fsst_chunk_range(c, k0, k1, o, l, own, &_sift_eb)); }
void sift_promo_strs(const SiftChunk *c, int k0, int k1, const char **p, uint32 *l) { GRAN_CALL(NULL, sift_rs_promo_strs(c, k0, k1, p, l, &_sift_eb)); }
SiftGranuleView sift_granule_open(Relation rel, const char *rec, uint32 l, const SiftGranuleDesc *d) { GRAN_RET(rel, SiftGranuleView, {0}, sift_rs_granule_open(rec, l, d, &_go, &_sift_eb)); }
SiftGranuleView sift_granule_open_part(Relation rel, const SiftPart *p, const char *rec, uint32 l, const SiftGranuleDesc *d) { GRAN_RET(rel, SiftGranuleView, {0}, sift_rs_granule_open_part(rel, p, rec, l, d, &_go, &_sift_eb)); }
void sift_granule_tids_head(const SiftGranuleView *v, int w, uint64 *o) { GRAN_CALL(NULL, sift_rs_granule_tids_head(v, w, o, &_sift_eb)); }
void sift_granule_tids(const SiftGranuleView *v, uint64 *o) { sift_granule_tids_head(v, v->hdr->nrows, o); }
void sift_granule_ints(const SiftGranuleView *v, int c, int64 *o, bool *nl) { GRAN_CALL(NULL, sift_rs_granule_ints(v, c, o, nl, &_sift_eb)); }
void sift_granule_point_ints(const SiftGranuleView *v, int c, const uint16 *r, uint16 nr, int64 *o, bool *nl) { GRAN_CALL(NULL, sift_rs_granule_point_ints(v, c, r, nr, o, nl, &_sift_eb)); }
void sift_granule_point_f8(const SiftGranuleView *v, int c, const uint16 *r, uint16 nr, double *o, bool *nl) { GRAN_CALL(NULL, sift_rs_granule_point_f8(v, c, r, nr, o, nl, &_sift_eb)); }
void sift_granule_f8(const SiftGranuleView *v, int c, double *o, bool *nl) { GRAN_CALL(NULL, sift_rs_granule_f8(v, c, o, nl, &_sift_eb)); }
void sift_granule_strs(const SiftGranuleView *v, int c, SiftStrCell *o) { GRAN_CALL(NULL, sift_rs_granule_strs_range(v, c, 0, 0, true, o, &_sift_eb)); }
void sift_granule_strs_range(const SiftGranuleView *v, int c, int f, int t, SiftStrCell *o) { GRAN_CALL(NULL, sift_rs_granule_strs_range(v, c, f, t, false, o, &_sift_eb)); }
int sift_granule_chunk_len(const SiftGranuleView *v, int c) { GRAN_RET(NULL, int, 0, sift_rs_granule_chunk_len(v, c, &_go, &_sift_eb)); }
int sift_granule_tags(const SiftGranuleView *v, int c, uint8 *t) { GRAN_RET(NULL, int, 0, sift_rs_granule_tags(v, c, t, &_go, &_sift_eb)); }
void sift_exc_reader_open(const SiftGranuleView *v, int c, SiftExcReader *er) { GRAN_CALL(NULL, sift_rs_exc_reader_open(v, c, er, &_sift_eb)); }
const char *sift_granule_exc_payload_in(const SiftGranuleView *v, int c, int i, SiftExcReader *er, uint32 *l) { GRAN_RET(NULL, const char *, NULL, sift_rs_granule_exc_payload_in(v, c, i, er, l, &_go, &_sift_eb)); }
const char *sift_granule_exc_payload(const SiftGranuleView *v, int c, int i, uint32 *l) {
	SiftExcReader er = {0};
	const char *p = sift_granule_exc_payload_in(v, c, i, &er, l);
	sift_exc_reader_close(&er);
	return p;
}
bool sift_granule_visit_wide(const SiftGranuleView *v, int c0, int c1, const bool *co, int r0, int r1, SiftGranuleWideVisit vi, void *a) { GRAN_RET(NULL, bool, false, sift_rs_granule_visit_wide(v, c0, c1, co, r0, r1, vi, a, &_go, &_sift_eb)); }
bool sift_promo_literal(uint32 zf, const char *s, uint32 l, int64 *v) { return sift_rs_promo_literal(zf, s, l, v); }
const SiftPartDicts *sift_part_dicts(Relation r, const SiftPart *p) { CF_RET(r, const SiftPartDicts *, NULL, sift_r3_part_dicts(r, p, &_cf_o, &_sift_eb)); }
const SiftPartDict *sift_part_dict_load(Relation r, const SiftPart *p, int c, SiftDictKind k) { CF_RET(r, const SiftPartDict *, NULL, sift_r3_part_dict_load(r, p, c, (uint16) k, &_cf_o, &_sift_eb)); }
const SiftPartDicts *sift_part_codec_dicts(Relation r, const SiftPart *p) { CF_RET(r, const SiftPartDicts *, NULL, sift_r3_part_codec_dicts(r, p, &_cf_o, &_sift_eb)); }
SiftGranuleDesc *sift_part_granule_dir(Relation r, const SiftPart *p) { CF_RET(r, SiftGranuleDesc *, NULL, sift_r3_part_granule_dir(r, p, &_cf_o, &_sift_eb)); }
SiftGranuleDesc sift_part_read_gdesc(Relation r, const SiftPart *p, uint32 g) { CF_RET(r, SiftGranuleDesc, {0}, sift_r3_part_read_gdesc(r, p, g, &_cf_o, &_sift_eb)); }
void sift_part_read_granule_into(Relation r, const SiftPart *p, uint32 g, const bool *w, const SiftGranuleDesc *d, char *rec) { CF_CALL(r, sift_r3_part_read_granule_into(r, p, g, w, d, rec, &_sift_eb)); }
char *sift_part_read_granule_cols(Relation r, const SiftPart *p, uint32 g, const bool *w, SiftGranuleDesc *d) { CF_RET(r, char *, NULL, sift_r3_part_read_granule_cols(r, p, g, w, d, &_cf_o, &_sift_eb)); }
char *sift_part_read_granule(Relation r, const SiftPart *p, uint32 g, SiftGranuleDesc *d) { return sift_part_read_granule_cols(r, p, g, NULL, d); }
void sift_lazy_granule_open_desc(Relation r, const SiftPart *p, uint32 g, const SiftGranuleDesc *gd, SiftLazyGranule *lg) { CF_CALL(r, sift_r3_lazy_granule_open_desc(r, p, g, gd, lg, &_sift_eb)); }
uint64 sift_lazy_granule_load(Relation r, SiftLazyGranule *lg, const int *ch, int n) { CF_RET(r, uint64, 0, sift_r3_lazy_granule_load(r, lg, ch, n, &_cf_o, &_sift_eb)); }
uint64 sift_lazy_granule_load_framed(Relation r, SiftLazyGranule *lg, const int *ch, int n, const uint16 *rows, int nr, uint64 *sd) { CF_RET(r, uint64, 0, sift_r3_lazy_granule_load_framed(r, lg, ch, n, rows, nr, sd, &_cf_o, &_sift_eb)); }
SiftRowVer *sift_part_read_vers(Relation r, const SiftPart *p, const SiftGranuleDesc *d, uint32 g) { CF_RET(r, SiftRowVer *, NULL, sift_r3_part_read_vers(r, p, d, g, &_cf_o, &_sift_eb)); }
const uint32 *sift_part_tid_ends(Relation r, const SiftPart *p) { CF_RET(r, const uint32 *, NULL, sift_r3_part_tid_ends(r, p, &_cf_o, &_sift_eb)); }
SiftTimeStride *sift_part_read_tstride(Relation r, const SiftPart *p, uint32 g, int *n) { CF_RET(r, SiftTimeStride *, NULL, sift_r3_part_read_tstride(r, p, g, n, &_cf_o, &_sift_eb)); }
uint64 *sift_part_read_tids(Relation r, const SiftPart *p, const SiftGranuleDesc *d, uint32 g) { CF_RET(r, uint64 *, NULL, sift_r3_part_read_tids(r, p, d, g, &_cf_o, &_sift_eb)); }
void sift_part_visit_tids(Relation r, const SiftPart *p, const SiftGranuleDesc *d, uint32 g0, uint32 n, SiftIoMode m, SiftGranuleTidsVisit v, void *a) { CF_CALL(r, sift_r3_part_visit_tids(r, p, d, g0, n, (int) m, v, a, &_sift_eb)); }
SiftFsstPredCache *sift_fsst_pred_prepare(const struct SiftFsst *fsst, const SiftColPred *p) { GRAN_RET(NULL, SiftFsstPredCache *, NULL, sift_r3_fsst_pred_prepare(fsst, p, &_go, &_sift_eb)); }
SiftStrView *sift_granule_dict_views(const SiftGranuleDict *dict, MemoryContext cx) { GRAN_RET(NULL, SiftStrView *, NULL, sift_r3_granule_dict_views(dict, cx, &_go, &_sift_eb)); }
SiftCfiltResult sift_granule_filter_compressed_live_ex(const SiftGranuleView *v, const SiftCfiltPred *cp, const uint64 *l, uint64 *om, uint64 *rm, bool *hr) { GRAN_RET(NULL, int, 0, sift_r3_granule_filter_compressed_live_ex(v, cp, l, om, rm, hr, &_go, &_sift_eb)); }
void sift_lazy_granule_open_batch(Relation r, const SiftPart *p, const SiftGranuleDesc *d, const uint32 *g, int n, SiftLazyGranule *b) { CF_CALL(r, sift_r3_lazy_granule_open_batch(r, p, d, g, n, b, &_sift_eb)); }
void sift_lazy_granule_open(Relation r, const SiftPart *p, uint32 g, SiftLazyGranule *lg) {
	SiftGranuleDesc d = sift_part_read_gdesc(r, p, g);
	sift_lazy_granule_open_desc(r, p, g, &d, lg);
}
uint32 *sift_part_dict_strings(Relation r, const SiftPart *p) { CF_RET(r, uint32 *, NULL, sift_r3_part_dict_strings(r, p, &_cf_o, &_sift_eb)); }
void sift_part_dicts_verify(Relation r, const SiftPart *p) { CF_CALL(r, sift_r3_part_dicts_verify(r, p, &_sift_eb)); }
uint16 sift_part_read_nonnull_rows(Relation r, const SiftPart *p, const SiftGranuleDesc *gd, int c, uint16 *o, uint16 cap) { CF_RET(r, uint16, 0, sift_r3_part_read_nonnull_rows(r, p, gd, c, o, cap, &_cf_o, &_sift_eb)); }
#define R3_GPW_CALL(rel, expr) \
	do { \
		SiftFfiFrame _gpf; \
		SiftErrBuf _sift_eb = {0}; \
		SiftStatus _gpst; \
		sift_ffi_frame_push(&_gpf, (rel)); \
		_gpst = (expr); \
		sift_ffi_frame_pop(&_gpf); \
		if (unlikely(_gpst != SIFT_STATUS_OK)) \
			sift_pg_raise_status(&_gpf, _gpst, &_sift_eb); \
	} while (0)
typedef void (*R3JoinFillFn)(void *, uint64, uint64, char *);
extern SiftStatus sift_r3_join_fill(void *arg, uint64 off, uint64 n, char *out, SiftErrBuf *err);
static void r3_join_fill_cb(void *arg, uint64 off, uint64 n, char *out) {
	Relation rel = *(Relation *) arg;
	R3_GPW_CALL(rel, sift_r3_join_fill(arg, off, n, out, &_sift_eb));
}
int sift_r3_gpw_f2_granule_rows(void) { return sift_f2_granule_rows(); }
uint32 sift_r3_gpw_granule_tid_end(const char *rec) { return sift_granule_tid_end(rec); }
uint32 sift_r3_gpw_part_zones_time_bounds(const SiftZone *zones, int ng, int stride, int step, const int *time_cols, int64 *tmin, int64 *tmax) {
	return sift_part_zones_time_bounds(zones, ng, stride, step, time_cols, tmin, tmax);
}
uint16 sift_r3_gpw_aux_kll_explicit_k(const SiftAuxBudget *aux, uint16 k) { return sift_aux_kll_explicit_k(aux, k); }
const char *sift_r3_gpw_tstride_check(const char *pts, uint64 len, uint32 ng) { return sift_tstride_check(pts, len, ng); }
uint64 sift_r3_gpw_xid_to_fxid(TransactionId xid) { return U64FromFullTransactionId(sift_xid_to_fxid(xid)); }
uint32 sift_r3_gpw_fsst_nsym(const void *fsst) { return ((const SiftFsst *) fsst)->nsym; }
void sift_r3_gpw_phase_visit(int which) {
	if (which == 0)
		sift_phase_visit(sift_resource_id(col_derived_lineage, write_rows_visits, count));
	else if (which == 1)
		sift_phase_visit(sift_resource_id(col_derived_lineage, source_granules_match_visits, count));
}
bool sift_r3_gpw_indexed_table(Relation rel, int ncol_ids) { return ncol_ids > 0 && rel->rd_rel->relkind != RELKIND_INDEX && rel->rd_rel->relhasindex; }
R3JoinFillFn sift_r3_gpw_join_fill_fn(void) { return r3_join_fill_cb; }
SiftStatus sift_r3_gpw_buf_append_try(SiftPartBuf *b, const void *data, uint64 len, SiftErrBuf *err) {
	CF_TRY(err, sift_part_buf_append(b, data, len));
}
SiftStatus sift_r3_gpw_buf_pad8_try(SiftPartBuf *b, SiftErrBuf *err) {
	CF_TRY(err, sift_part_buf_pad8(b));
}
SiftStatus sift_r3_gpw_buf_zero_try(SiftPartBuf *b, uint64 len, SiftErrBuf *err) {
	CF_TRY(err, sift_part_buf_zero(b, len));
}
SiftStatus sift_r3_gpw_buf_reserve_try(SiftPartBuf *b, uint64 cap, SiftErrBuf *err) {
	CF_TRY(err, sift_part_buf_reserve(b, cap));
}
void sift_r3_gpw_buf_reset(SiftPartBuf *b) { sift_part_buf_reset(b); }
SiftStatus sift_r3_gpw_encode_schema_init_try(StringInfo sb, SiftErrBuf *err) {
	CF_TRY(err, initStringInfo(sb));
}
SiftStatus sift_r3_gpw_put_str_dict_chunk_try(SiftPartBuf *sec, const SiftDictEnc *d, uint32 from, uint32 cnt, const SiftCcPolicy *pol, SiftErrBuf *err) {
	CF_TRY(err,
		uint32 *off = palloc((cnt + 1) * sizeof(uint32));
		StringInfoData bytes, blob;
		uint32 ch[2];
		initStringInfo(&bytes);
		off[0] = 0;
		for (uint32 i = 0; i < cnt; i++) {
			appendBinaryStringInfo(&bytes, d->p[from + i], d->len[from + i]);
			off[i + 1] = bytes.len;
		}
		initStringInfo(&blob);
		sift_cc_encode_strs(&blob, off, bytes.data, cnt, pol, NULL);
		ch[0] = blob.len;
		ch[1] = cnt;
		sift_part_buf_append(sec, ch, 8);
		sift_part_buf_append(sec, blob.data, blob.len);
		sift_part_buf_pad8(sec);
		pfree(off);
		pfree(bytes.data);
		pfree(blob.data);
	);
}
SiftStatus sift_r3_gpw_promo_infer_try(const SiftColIn *col, int nrows, const SiftDictEnc *dict, SiftColPromo *out, bool *matched, SiftErrBuf *err) {
	CF_TRY(err, *matched = sift_promo_infer(col, nrows, dict, out));
}
SiftStatus sift_r3_gpw_promo_zone_try(const SiftColPromo *promo, const SiftColIn *col, int cnt, SiftZone *z, SiftErrBuf *err) {
	CF_TRY(err, sift_promo_zone(promo, col, cnt, z));
}
SiftStatus sift_r3_gpw_col_stats_begin_try(uint16 nc, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_stats_begin(nc));
}
SiftStatus sift_r3_gpw_col_stats_granule_try(void *cs, int c, const SiftColIn *col, int nv, uint32 nnull, const SiftChunkRef *ref, const SiftDictEnc *dict, SiftErrBuf *err) {
	CF_TRY(err, sift_f2_col_stats_granule(cs, c, col, nv, nnull, ref, dict));
}
SiftStatus sift_r3_gpw_col_stats_finish_try(void *cs, int nc, SiftDictEnc *const *dicts, int ng, uint64 *len_out, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_f2_col_stats_finish(cs, nc, dicts, ng, len_out));
}
SiftStatus sift_r3_gpw_mstats_begin_try(uint16 nc, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_mstats_begin(nc));
}
SiftStatus sift_r3_gpw_mstats_granule_try(void *ms, const SiftColIn *gcols, int nc, int cnt, SiftErrBuf *err) {
	CF_TRY(err, sift_f2_mstats_granule(ms, gcols, nc, cnt));
}
SiftStatus sift_r3_gpw_mstats_finish_try(void *ms, SiftDictEnc *const *dicts, int nc, uint32 ng, uint64 nrows, uint64 *len_out, void **out, SiftErrBuf *err) {
	CF_TRY(err,
		for (int c = 0; dicts != NULL && c < nc; c++)
			if (dicts[c] != NULL)
				sift_mstats_set_ndv_exact(ms, c, dicts[c]->n);
		*out = sift_mstats_finish(ms, ng, nrows, len_out);
	);
}
SiftStatus sift_r3_gpw_agg_totals_begin_try(int nc, const SiftColIn *cols, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_part_agg_totals_begin(nc, cols, 0));
}
SiftStatus sift_r3_gpw_agg_totals_add_try(void *at, uint32 g, int cnt, int nc, const SiftColIn *gcols, SiftErrBuf *err) {
	CF_TRY(err, sift_part_agg_totals_add_granule(at, g, cnt, nc, gcols));
}
SiftStatus sift_r3_gpw_agg_totals_finish_try(void *at, uint32 ng, uint64 *len_out, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_part_agg_totals_finish(at, ng, len_out));
}
SiftStatus sift_r3_gpw_range_zone_types_try(Relation rel, const SiftRows *rows, const Oid **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_range_zone_types(rel, rows));
}
SiftStatus sift_r3_gpw_derived_begin_try(Relation rel, int nc, const SiftRows *rows, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_derived_list_begin(rel, nc, rows->preagg_decl, rows->derived, NULL, rows));
}
SiftStatus sift_r3_gpw_derived_add_try(void *dl, int g, const SiftColIn *gcols, int cnt, const SiftDictEnc *const *dicts, uint64 gran_len, SiftErrBuf *err) {
	CF_TRY(err, sift_derived_list_add(dl, g, gcols, cnt, dicts, gran_len, NULL));
}
SiftStatus sift_r3_gpw_derived_finish_try(void *dl, int ng, uint64 *len_out, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_derived_list_finish(dl, ng, NULL, len_out));
}
SiftStatus sift_r3_gpw_preagg_begin_for_rows_try(Relation rel, const SiftRows *rows, const SiftDictEnc *const *dicts, const int *gstart, int ng, void **out, SiftErrBuf *err) {
	SiftStatus st;
	*out = NULL;
	SIFT_HOST_TRY(err, st) {
		SiftPreaggPlan plan;
		if (sift_preagg_v2_plan(rows, dicts, gstart, ng, &plan)) {
			plan.extrema_counts = sift_col_meta_preagg_extrema(rel);
			*out = sift_preagg_v2_begin(&plan, ng, rows->preagg_share != NULL ? &rows->preagg_share->budget : NULL);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_gpw_preagg_add_try(void *pa, int g, const SiftColIn *gcols, int cnt, const SiftDictEnc *const *dicts, uint64 gran_len, bool *ok_out, SiftErrBuf *err) {
	CF_TRY(err, *ok_out = sift_preagg_v2_add_granule(pa, g, gcols, cnt, dicts, gran_len));
}
SiftStatus sift_r3_gpw_preagg_finish_try(void *pa, uint64 *len_out, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_preagg_v2_finish(pa, len_out));
}
SiftStatus sift_r3_gpw_key_marks_begin_try(const SiftColIn *cols, const uint16 *sc, const uint8 *sf, int ns, Relation rel, bool in_mem, int tcol0, void **out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftF2KeyMarksStream *m = sift_f2_key_marks_begin(cols, sc, sf, ns);
		if (m != NULL && rel != NULL && !in_mem && sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_4)
			sift_f2_key_marks_enable_subgran(m, (uint16) tcol0);
		*out = m;
	);
}
SiftStatus sift_r3_gpw_key_marks_add_try(void *m, const SiftColIn *gcols, int cnt, SiftErrBuf *err) {
	CF_TRY(err, sift_f2_key_marks_add_granule(m, gcols, cnt));
}
SiftStatus sift_r3_gpw_key_marks_finish_try(void *m, uint64 cap_bytes, int ng, uint64 *len_out, void **out, SiftErrBuf *err) {
	CF_TRY(err,
		sift_f2_key_marks_cap_subgran(m, cap_bytes);
		*out = sift_f2_key_marks_finish(m, ng, len_out);
	);
}
SiftStatus sift_r3_gpw_daymask_begin_try(Relation rel, int tcol0, void **out, SiftErrBuf *err) {
	CF_TRY(err,
		const int tcol = tcol0 - 1;
		bool is_usec = rel->rd_rel->relkind == RELKIND_INDEX
			? sift_f2_rel(rel)->time_unit[0] == 1
			: sift_f2_store_open(rel)->schema->cols[tcol].type != SIFT_COLT_DATE;
		*out = sift_daymask_begin((uint16) tcol, is_usec);
	);
}
SiftStatus sift_r3_gpw_daymask_add_try(void *dm, const SiftColIn *col, int cnt, SiftErrBuf *err) {
	CF_TRY(err, sift_daymask_add_granule(dm, col, cnt));
}
SiftStatus sift_r3_gpw_daymask_add_sec_try(SiftDaymaskBuilder **dm, SiftSecInput *secs, int *nsec, SiftErrBuf *err) {
	CF_TRY(err, sift_daymask_add_section(dm, secs, nsec));
}
SiftStatus sift_r3_gpw_meta_minor_try(Relation rel, uint16 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_meta_resolve_minor(rel));
}
SiftStatus sift_r3_gpw_allow_compact_vers_try(Relation rel, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = (rel != NULL ? sift_meta_resolve_minor(rel) : sift_format_version) >= SIFT_F2_FMT_2_4);
}
SiftStatus sift_r3_gpw_vers_maybe_compact_try(bool allow, SiftPartBuf *vers, uint32 *fmt21_flags, SiftErrBuf *err) {
	CF_TRY(err, sift_vers_v2_maybe_compact(allow, vers, fmt21_flags));
}
SiftStatus sift_r3_gpw_skip_join_try(Relation rel, SiftPart *const *src, int n, SiftAuxBudget *aux, SiftPartBuf *out_buf, bool *ok, SiftErrBuf *err) {
	CF_TRY(err, *ok = sift_skip_join(rel, src, n, aux, out_buf));
}
SiftStatus sift_r3_gpw_point_dir_build_try(const SiftRows *rows, const int *gstart, int ng, uint64 gdata_len, const void **data_out, uint64 *len_out, bool *ok, SiftErrBuf *err) {
	CF_TRY(err,
		StringInfoData s;
		initStringInfo(&s);
		*ok = sift_point_dir_build(rows, gstart, ng, gdata_len, &s);
		*data_out = s.data;
		*len_out = s.len;
	);
}
SiftStatus sift_r3_gpw_row_pack_build_try(const SiftRows *rows, uint64 gdata_len, const void **data_out, uint64 *len_out, bool *ok, SiftErrBuf *err) {
	CF_TRY(err,
		StringInfoData s;
		initStringInfo(&s);
		*ok = sift_row_pack_build(rows, gdata_len, &s);
		*data_out = s.data;
		*len_out = s.len;
	);
}
SiftStatus sift_r3_gpw_tid_hash_build_try(const SiftRows *rows, uint16 level, const int *gstart, int ng, bool has_rpack, uint64 *len_out, char **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_tid_hash_build(rows, level, gstart, ng, has_rpack, len_out));
}
SiftStatus sift_r3_gpw_tid_hash_begin_try(SiftTidHashBuild *b, uint64 nrows, uint32 ng, uint64 *len_out, SiftErrBuf *err) {
	CF_TRY(err, sift_tid_hash_build_begin(b, nrows, ng, len_out));
}
SiftStatus sift_r3_gpw_tid_hash_add_try(SiftTidHashBuild *b, const uint64 *tids, uint16 nrows, SiftErrBuf *err) {
	CF_TRY(err, sift_tid_hash_build_add(b, tids, nrows));
}
SiftStatus sift_r3_gpw_tid_hash_end_try(SiftTidHashBuild *b, const SiftGranuleDesc *dir, uint32 ng, char **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_tid_hash_build_end(b, dir, ng));
}
SiftStatus sift_r3_gpw_kll_build_sec_try(void *cx, const SiftRows *rows, uint64 seed, SiftAuxBudget *aux, SiftSecInput *secs, int *nsec, SiftErrBuf *err) {
	CF_TRY(err,
		SiftF2KllCols kcols = *rows->kll;
		SiftF2KllBuild *kll;
		int before = *nsec;
		for (int s = 0; s < kcols.n; s++)
			kcols.k[s] = (uint16) Min(kcols.k[s], sift_aux_kll_explicit_k(aux, kcols.k[s]));
		kll = sift_f2_kll_begin((MemoryContext) cx, &kcols, seed);
		for (int s = 0; s < kcols.n; s++)
			sift_f2_kll_add_col(kll, s, &rows->cols[kcols.col[s]], rows->nrows);
		sift_f2_kll_add_section(kll, secs, nsec);
		if (*nsec > before)
			(void) sift_aux_charge(aux, secs[*nsec - 1].len);
	);
}
SiftStatus sift_r3_gpw_uniq_filter_sec_try(Relation rel, const SiftRows *rows, void *cx, SiftSecInput *secs, int *nsec, SiftErrBuf *err) {
	CF_TRY(err,
		SiftUniqFilterBuild *uf = sift_uniq_filter_begin(rel, (uint64) rows->nrows, (MemoryContext) cx);
		if (uf != NULL) {
			uint64 uf_len = 0;
			void *uf_sec;
			sift_uniq_filter_add_cols(uf, rows->cols, rows->ncols, (uint32) rows->nrows);
			uf_sec = sift_uniq_filter_finish(uf, &uf_len);
			if (uf_sec != NULL && uf_len > 0)
				sift_part_add_section(secs, nsec, SEC_UNIQUE_FILTER, 0, uf_sec, uf_len, false);
		}
	);
}
extern SiftStatus sift_r3_part_put_str_dict(SiftPartBuf *sec, int c, const SiftDictEnc *d, const SiftCcPolicy *pol, SiftDictsEntry *out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_rows_writer_open(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, int tier, SiftPartRowsWriter **out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_rows_writer_append(SiftPartRowsWriter *w, const SiftRows *rows, SiftErrBuf *err);
extern SiftStatus sift_r3_part_rows_writer_finish(SiftPartRowsWriter *w, SiftPartDesc *out, SiftErrBuf *err);
extern SiftStatus sift_r3_rows_granule_len(const SiftRows *rows, int from, int *out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_add_tstride_section(SiftSecInput *secs, int *nsec, uint32 ng, uint32 *tstride_off, const SiftPartBuf *tstride, SiftErrBuf *err);
extern SiftStatus sift_r3_part_write_rows(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, int tier, const SiftRows *rows, SiftPart **memory, SiftPartDesc *out, SiftErrBuf *err);
extern SiftStatus sift_r3_parts_joinable(Relation rel, SiftPart *const *src, int n, bool freeze, bool *out, SiftErrBuf *err);
extern SiftStatus sift_r3_part_write_joined(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, SiftPart *const *src, const SiftPartDesc *sdesc, int n, bool freeze, const struct SiftPreaggDecl *preagg_decl, SiftF2KllBuild *kll, uint64 *granules, uint64 *writer_bytes, SiftPartDesc *out, SiftErrBuf *err);
int sift_rows_granule_len(const SiftRows *rows, int from) {
	int r = 0;
	R3_GPW_CALL(NULL, sift_r3_rows_granule_len(rows, from, &r, &_sift_eb));
	return r;
}
void sift_part_add_tstride_section(SiftSecInput *secs, int *nsec, uint32 ng, uint32 *tstride_off, const SiftPartBuf *tstride) {
	R3_GPW_CALL(NULL, sift_r3_part_add_tstride_section(secs, nsec, ng, tstride_off, tstride, &_sift_eb));
}
SiftPartDesc sift_part_write_rows(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, SiftCompressTier tier, const SiftRows *rows) {
	SiftPartDesc d = {0};
	R3_GPW_CALL(rel, sift_r3_part_write_rows(rel, part_id, part_gen, level, (int) tier, rows, NULL, &d, &_sift_eb));
	return d;
}
SiftDictsEntry sift_part_put_str_dict(SiftPartBuf *sec, int c, const SiftDictEnc *d, const SiftCcPolicy *pol) {
	SiftDictsEntry e = {0};
	R3_GPW_CALL(NULL, sift_r3_part_put_str_dict(sec, c, d, pol, &e, &_sift_eb));
	return e;
}
SiftPart *sift_part_rows_in_memory(Relation rel, uint32 part_id, SiftCompressTier tier, const SiftRows *rows, SiftPartDesc *d) {
	SiftPart *p = NULL;
	R3_GPW_CALL(rel, sift_r3_part_write_rows(rel, part_id, 0, 0, (int) tier, rows, &p, d, &_sift_eb));
	return p;
}
SiftPartRowsWriter *sift_part_rows_writer_open(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, SiftCompressTier tier) {
	SiftPartRowsWriter *w = NULL;
	R3_GPW_CALL(rel, sift_r3_part_rows_writer_open(rel, part_id, part_gen, level, (int) tier, &w, &_sift_eb));
	return w;
}
void sift_part_rows_writer_append(SiftPartRowsWriter *w, const SiftRows *rows) { R3_GPW_CALL(NULL, sift_r3_part_rows_writer_append(w, rows, &_sift_eb)); }
SiftPartDesc sift_part_rows_writer_finish(SiftPartRowsWriter *w) {
	SiftPartDesc d = {0};
	R3_GPW_CALL(NULL, sift_r3_part_rows_writer_finish(w, &d, &_sift_eb));
	return d;
}
SiftPartDesc sift_part_rows_writer_close(SiftPartRowsWriter *w) { return sift_part_rows_writer_finish(w); }
bool sift_parts_joinable(Relation rel, SiftPart *const *src, int n, bool freeze) {
	bool ok = false;
	R3_GPW_CALL(rel, sift_r3_parts_joinable(rel, src, n, freeze, &ok, &_sift_eb));
	return ok;
}
SiftPartDesc sift_part_write_joined(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, SiftPart *const *src, const SiftPartDesc *sdesc, int n, bool freeze, const struct SiftPreaggDecl *preagg_decl, SiftF2KllBuild *kll, uint64 *granules, uint64 *writer_bytes) {
	SiftPartDesc d = {0};
	R3_GPW_CALL(rel, sift_r3_part_write_joined(rel, part_id, part_gen, level, src, sdesc, n, freeze, preagg_decl, kll, granules, writer_bytes, &d, &_sift_eb));
	return d;
}

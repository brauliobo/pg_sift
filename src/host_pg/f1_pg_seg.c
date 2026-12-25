/*
 * src/host_pg/f1_pg_seg.c - Thin PG stream/live/buffer/cache leaf hooks and live trampolines for Format 1 segments.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#include "col/compress.h"
#include "col/f1/ktab.h"
#include "col/f1/runs.h"
#include "col/f1/seg/int.h"
#include "col/f1/setsum.h"
#include "col/keystore/keystore.h"
#include "storage/bufpage.h"
#include "utils/relcache.h"
#ifdef SIFT_TESTING
uint64 sift_col_gdead_stat[3];
uint64 sift_test_seg_flip_at = UINT64_MAX;
uint8 sift_test_seg_flip_mask;
int64 sift_col_gorder_decoded;
int64 sift_col_gorder_answered;
#endif
int64 sift_col_probe_dead;
bool (*sift_gprobe_ok)(SiftColSegment *seg, GOrdLeaf *g, int col) = NULL;
void *(*sift_gprobe_open)(SiftColSegment *seg, GOrdLeaf *g, int col) = NULL;
void (*sift_gprobe_close)(void *probe) = NULL;
bool (*sift_gprobe_key)(void *probe, uint64 addr, int64 *key) = NULL;
extern SiftStatus sift_rs_cseg_unit_room(SiftColSegment *seg, SegPriv *pv, uint32 len, SiftErrBuf *err);
extern SiftStatus sift_rs_probe_ok(SiftColSegment *seg, GOrdLeaf *g, int col, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_probe_open(SiftColSegment *seg, GOrdLeaf *g, int col, void **out, SiftErrBuf *err);
void sift_r3_sr_point(SiftColSegment *seg) {
	sift_sr_point(&seg->sr);
}
SiftStatus sift_r3_f1bm_colz_decompress(uint8 alg, const char *what, const uint8 *src, Size slen, uint8 *dst, Size dlen, bool *ok_out, SiftErrBuf *err) {
	CF_TRY(err,
		sift_colz_require(alg, what);
		*ok_out = sift_colz_decompress(alg, src, slen, dst, dlen);
	);
}
SiftStatus sift_r3_live_audit(SiftColSegment *seg, const SiftLiveUnit *units, uint32 nunits, SiftLiveAudit *a, SiftErrBuf *err) {
	CF_TRY(err, sift_live_audit(&PRIV(seg)->live, units, nunits, a));
}
SiftStatus sift_r3_live_repair(SiftColSegment *seg, const SiftLiveUnit *units, uint32 nunits, SiftLiveAudit *a, SiftErrBuf *err) {
	CF_TRY(err, sift_live_repair(&PRIV(seg)->live, units, nunits, a));
}
SiftStatus sift_r3_live_corrupt_report(SiftColSegment *seg, const char *detail, SiftErrBuf *err) {
	CF_TRY(err, SIFT_DAMAGE_INDEX(seg->index, errmsg("sift index \"%s\" segment %llu is corrupted", RelationGetRelationName(seg->index), ULL(seg->entry.gen)), errdetail("%s", detail), errhint("A VACUUM of pg_sift 4.2.1 to 4.3.5 could damage the liveness pages of a segment of more than 65,152 superblocks: SELECT * FROM sift.col_repair('%s') restores them, REINDEX rebuilds the index.", RelationGetRelationName(seg->index))));
}
void sift_r3_colk_zone_range(const int64 *mn, const int64 *mx, uint32 n, int64 lo, int64 hi, uint64 *out) {
	sift_colk->zone_range(mn, mx, n, lo, hi, out);
}
void sift_r3_colk_zone_notnull(const uint32 *nnull, const uint32 *nvals, uint32 n, uint64 *keep) {
	sift_colk->zone_notnull(nnull, nvals, n, keep);
}
void sift_r3_colk_zone_set(const uint64 (*set)[4], uint32 n, const uint64 *fold, uint64 *keep) {
	sift_colk->zone_set(set, n, fold, keep);
}
SiftStatus sift_r3_make_stringinfo(StringInfo *out, SiftErrBuf *err) {
	CF_TRY(err, *out = makeStringInfo());
}
static uint64 r3_unit_spare_oldest(void *ctx pg_attribute_unused()) {
	return sift_rs_unit_spare_oldest();
}
static bool r3_unit_spare_evict_one(void *ctx pg_attribute_unused()) {
	return sift_rs_unit_spare_evict_one();
}
static const SiftCacheKind r3_unit_spare_kind = {"col_unit_spare", r3_unit_spare_oldest, r3_unit_spare_evict_one, NULL};
SiftStatus sift_r3_unit_cache_init(MemoryContext *cx_out, SiftErrBuf *err) {
	CF_TRY(err,
		*cx_out = sift_cache_create_context("sift cache unit buffers");
		sift_cache_register(&r3_unit_spare_kind);
	);
}
static uint64 r3_dead_oldest(void *ctx pg_attribute_unused()) {
	return sift_rs_dead_oldest();
}
static bool r3_dead_evict_one(void *ctx pg_attribute_unused()) {
	return sift_rs_dead_evict_one();
}
static void r3_dead_evict_all(void *ctx pg_attribute_unused()) {
	sift_rs_dead_evict_all();
}
static const SiftCacheKind r3_dead_kind = {"col_dead_cxt", r3_dead_oldest, r3_dead_evict_one, r3_dead_evict_all};
SiftStatus sift_r3_dead_cache_init(MemoryContext *cx_out, SiftErrBuf *err) {
	CF_TRY(err,
		*cx_out = sift_cache_create_context("sift cache dead rows");
		sift_cache_register(&r3_dead_kind);
	);
}
SiftStatus sift_r3_dead_entry_alloc(MemoryContext parent, uint32 n, MemoryContext *cx_out, SiftKey **buf_out, SiftErrBuf *err) {
	CF_TRY(err,
		MemoryContext cx = AllocSetContextCreate(parent, "sift cache dead rows entry", ALLOCSET_SMALL_SIZES);
		*cx_out = cx;
		*buf_out = MemoryContextAlloc(cx, Max(n, 1) * sizeof(SiftKey));
	);
}
SiftStatus sift_r3_live_ndead(SiftColSegment *seg, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_live_ndead(&PRIV(seg)->live));
}
uint64 sift_r3_work_mem_kb(void) {
	return (uint64)work_mem;
}
void sift_r3_rel_locator(const SiftColSegment *seg, uint32 *db_out, uint32 *rel_out) {
	*db_out = seg->index->rd_locator.dbOid;
	*rel_out = seg->index->rd_locator.relNumber;
}
bool sift_r3_dv_has_unit(const SiftColSegment *seg, uint32 u) {
	return seg->dv != NULL && seg->dv->unit(seg->dv, seg, u) != NULL;
}
SiftStatus sift_r3_cseg_unit_view(SiftColSegment *seg, uint32 u, SiftCUnitView *v, bool *ok_out, SiftErrBuf *err) {
	return sift_rs_cseg_unit_view(seg, u, v, ok_out, err);
}
SiftStatus sift_r3_cunit_row_keys(const SiftCUnitView *v, uint32 sb, const uint32 *ords, uint32 n, SiftKey *out, SiftErrBuf *err) {
	CF_TRY(err, sift_cunit_row_keys(v, sb, ords, n, out));
}
SiftStatus sift_r3_probe_check_heap(Relation index, int16 attno, uint8 col_type, int16 *hatt_out, uint32 *hrel_out, bool *ok_out, SiftErrBuf *err) {
	CF_TRY(err,
		Form_pg_index ix = index->rd_index;
		Oid ty = col_type == SIFT_COLT_INT2 ? INT2OID : col_type == SIFT_COLT_INT4 ? INT4OID : col_type == SIFT_COLT_INT8 ? INT8OID : col_type == SIFT_COLT_DATE ? DATEOID : col_type == SIFT_COLT_TIMESTAMP ? TIMESTAMPOID : col_type == SIFT_COLT_TIMESTAMPTZ ? TIMESTAMPTZOID : InvalidOid;
		bool ok = false;
		*hatt_out = 0;
		*hrel_out = InvalidOid;
		if (attno >= 1 && attno <= ix->indnatts && ix->indkey.values[attno - 1] > 0 && OidIsValid(ty)) {
			Relation heap;
			*hatt_out = ix->indkey.values[attno - 1];
			*hrel_out = ix->indrelid;
			heap = sift_relation_get(*hrel_out);
			if (RelationIsValid(heap)) {
				ok = heap->rd_rel->relkind == RELKIND_RELATION && heap->rd_rel->relam == HEAP_TABLE_AM_OID && *hatt_out <= RelationGetDescr(heap)->natts && !TupleDescAttr(RelationGetDescr(heap), *hatt_out - 1)->attisdropped && TupleDescAttr(RelationGetDescr(heap), *hatt_out - 1)->atttypid == ty;
				RelationClose(heap);
			}
		}
		*ok_out = ok;
	);
}
SiftStatus sift_r3_probe_open_rel(Oid hrel, Relation *rel_out, uint32 *nblocks_out, SiftErrBuf *err) {
	CF_TRY(err,
		Relation rel = sift_relation_get(hrel);
		*rel_out = RelationIsValid(rel) ? rel : NULL;
		*nblocks_out = RelationIsValid(rel) ? RelationGetNumberOfBlocks(rel) : 0;
	);
}
SiftStatus sift_r3_probe_close_rel(Relation rel, SiftErrBuf *err) {
	CF_TRY(err, RelationClose(rel));
}
SiftStatus sift_r3_probe_read_key(Relation rel, BlockNumber blk, OffsetNumber off, AttrNumber att, bool wide, bool two, int64 *key_out, bool *ok_out, SiftErrBuf *err) {
	CF_TRY(err,
		Buffer b = ReadBuffer(rel, blk);
		Page page;
		bool ok = false;
		LockBuffer(b, BUFFER_LOCK_SHARE);
		page = BufferGetPage(b);
		if (!PageIsNew(page) && !PageIsEmpty(page)) {
			OffsetNumber maxoff = PageGetMaxOffsetNumber(page);
			for (int hop = 0; hop < 2 && off >= FirstOffsetNumber && off <= maxoff; hop++) {
				ItemId lp = PageGetItemId(page, off);
				if (ItemIdIsRedirected(lp)) {
					off = ItemIdGetRedirect(lp);
					continue;
				}
				if (ItemIdIsNormal(lp) && ItemIdGetLength(lp) >= SizeofHeapTupleHeader) {
					HeapTupleData tup;
					bool isnull;
					Datum v;
					tup.t_data = (HeapTupleHeader)PageGetItem(page, lp);
					tup.t_len = ItemIdGetLength(lp);
					v = heap_getattr(&tup, att, RelationGetDescr(rel), &isnull);
					if (!isnull) {
						*key_out = wide ? DatumGetInt64(v) : two ? (int64)DatumGetInt16(v) : (int64)DatumGetInt32(v);
						ok = true;
					}
				}
				break;
			}
		}
		UnlockReleaseBuffer(b);
		*ok_out = ok;
	);
}
SiftStatus sift_r3_sr_get_copy(SiftColSegment *seg, uint64 off, Size len, uint8 *dst, SiftErrBuf *err) {
	CF_TRY(err,
		uint8 *p = dst;
		Size rem = len;
		while (rem > 0) {
			Size n = Min(rem, SIFT_PAGE_PAYLOAD * 8);
			const void *src = sift_sr_get(&seg->sr, off, n, p);
			if (src != p)
				memcpy(p, src, n);
			p += n;
			off += n;
			rem -= n;
		}
		sift_sr_unlock(&seg->sr);
	);
}
SiftStatus sift_r3_sr_init(SiftColSegment *seg, SiftErrBuf *err) {
	CF_TRY(err, sift_sr_init(&seg->sr, seg->index, seg->hdr->extents, seg->hdr->nextents, seg->entry.gen));
}
SiftStatus sift_r3_sr_release(SiftColSegment *seg, SiftErrBuf *err) {
	CF_TRY(err, sift_sr_release(&seg->sr));
}
SiftStatus sift_r3_sr_read_ranges(SiftColSegment *seg, const SiftSrRange *r, int n, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_sr_read_ranges(&seg->sr, r, n));
}
SiftStatus sift_r3_format_error(Relation index, int fmt, SiftErrBuf *err) {
	CF_TRY(err, ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("index \"%s\" has a segment of column format 1.%d, this build reads 1.%d to 1.%d", RelationGetRelationName(index), fmt, SIFT_COL_FORMAT_MIN_READ, SIFT_COL_FORMAT_MAX_READ), errhint(fmt > SIFT_COL_FORMAT_MAX_READ ? "Use a newer pg_sift, or REINDEX." : "REINDEX; segments of a pre-release column format are not read."))));
}
SiftStatus sift_r3_seg_read_header_used(Relation index, const SiftSegEntry *entry, uint32 *used, SiftSegHeaderData **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_seg_read_header_used(index, entry, used));
}
SiftStatus sift_r3_live_init_check(SiftColSegment *seg, SiftErrBuf *err) {
	CF_TRY(err,
		SegPriv *pv = PRIV(seg);
		const SiftSegHeaderData *h = seg->hdr;
		pv->live = (SiftLive){seg->index, seg->entry.gen, h->live_first, h->live_npages, h->sb_hi - h->sb_lo + 1, h->ndocs};
		sift_live_check(&pv->live);
	);
}
SiftStatus sift_r3_release_live_pin(SiftColSegment *seg, SiftErrBuf *err) {
	CF_TRY(err,
		SegPriv *pv = PRIV(seg);
		Buffer pin = pv->live_pin;
		pv->live_pin = InvalidBuffer;
		if (BufferIsValid(pin))
			ReleaseBuffer(pin);
	);
}
static void r3_unit_view_fill(void *seg, uint32 u, uint32 off, uint32 len) {
	SEG_RS_CALL((SiftColSegment *)seg, sift_rs_cseg_unit_fill((SiftColSegment *)seg, u, off, len, &_sift_eb));
}
void sift_r3_set_unit_view_fill(SiftCUnitView *v, SiftColSegment *seg, uint32 u) {
	v->fill = r3_unit_view_fill;
	v->fill_seg = seg;
	v->fill_u = u;
}
const uint64 *sift_r3_dv_bits(const SiftColSegment *seg, uint32 u) {
	const SiftColDvUnit *dv = seg->dv ? seg->dv->unit(seg->dv, seg, u) : NULL;
	return dv ? dv->bits : NULL;
}
SiftStatus sift_r3_live_byte_kept(SiftColSegment *seg, uint32 byte_off, uint8 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_live_byte_kept(&PRIV(seg)->live, sizeof(SiftLiveHeaderData) + byte_off, &PRIV(seg)->live_pin));
}
SiftStatus sift_r3_live_dirty_scan(SiftColSegment *seg, uint32 first, uint32 n, uint64 *bits_out, bool *any_out, SiftErrBuf *err) {
	CF_TRY(err,
		Buffer buf = InvalidBuffer;
		bool any = false;
		if (bits_out != NULL)
			memset(bits_out, 0, SIFT_COL_NWORDS(n) * sizeof(uint64));
		for (uint32 u = first; u < first + n && (bits_out != NULL || !any); u++) {
			uint32 i = seg->sbdir[u].id - seg->hdr->sb_lo;
			bool d = sift_r3_dv_bits(seg, u) != NULL || ((sift_live_byte(&PRIV(seg)->live, sizeof(SiftLiveHeaderData) + i / 8, &buf) >> (i % 8)) & 1);
			if (d) {
				any = true;
				if (bits_out != NULL)
					bits_out[u / 64] |= UINT64CONST(1) << (u % 64);
			}
		}
		if (BufferIsValid(buf))
			UnlockReleaseBuffer(buf);
		*any_out = any;
	);
}
SiftStatus sift_r3_live_bits(SiftColSegment *seg, uint64 rank_base, uint32 nrows, uint64 *bits, uint32 nw, SiftErrBuf *err) {
	CF_TRY(err, sift_live_bits(&PRIV(seg)->live, rank_base, nrows, bits, nw));
}
SiftStatus sift_r3_dir_read(Relation index, int kind, const SiftKeyRange *keys, SiftDirSnapshot **out, SiftErrBuf *err) {
	CF_TRY(err, *out = kind == 0 ? sift_dir_read(index) : kind == 1 ? sift_dir_read_segs(index) : sift_dir_read_range(index, keys));
}
SiftStatus sift_r3_dir_copy(const SiftDirSnapshot *snap, SiftDirSnapshot **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_dir_copy(snap));
}
SiftSegEntry *sift_r3_dir_segs(SiftDirSnapshot *snap, int *nsegs_out) {
	*nsegs_out = snap->nsegs;
	return snap->segs;
}
void sift_r3_dir_set_nsegs(SiftDirSnapshot *snap, int nsegs) {
	snap->nsegs = nsegs;
}
static SiftCDict *r3_dict_load(SiftColSegment *seg, int col, MemoryContext mcxt) {
	SiftCDict *o = NULL;
	SEG_RS_CALL(seg, sift_rs_dict_load(seg, col, mcxt, &o, &_sift_eb));
	return o;
}
static int64 r3_look_find(const SiftCDictLook *look, const char *s, uint32 len) {
	CF_RET(((const DictLook *)look)->seg->index, int64, -1, sift_rs_look_find(look, s, len, &_cf_o, &_sift_eb));
}
static uint32 r3_look_match(const SiftCDictLook *look, SiftColOp op, const SiftColValue *c, int nvals, uint64 *lut) {
	CF_RET(((const DictLook *)look)->seg->index, uint32, 0, sift_rs_look_match(look, op, c, nvals, lut, &_cf_o, &_sift_eb));
}
static uint32 r3_look_match_blocks(const SiftCDictLook *look, SiftColOp op, const SiftColValue *c, int nvals, uint64 *lut) {
	CF_RET(((const DictLook *)look)->seg->index, uint32, 0, sift_rs_look_match_blocks(look, op, c, nvals, lut, &_cf_o, &_sift_eb));
}
static const char *r3_look_str(const SiftCDictLook *look, uint32 code, uint32 *len) {
	CF_RET(((const DictLook *)look)->seg->index, const char *, NULL, sift_rs_look_str(look, code, len, &_cf_o, &_sift_eb));
}
static const char *r3_lazy_get(const void *gctx, uint32 code, uint32 *len, char *buf) {
	CF_RET(((const DictLook *)gctx)->seg->index, const char *, NULL, sift_rs_lazy_get(gctx, code, len, buf, &_cf_o, &_sift_eb));
}
SiftStatus sift_r3_dict_cached(SiftColSegment *seg, int col, SiftCDict **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_cseg_dict_cached(seg, col, r3_dict_load));
}
void sift_r3_set_dict_look(DictLook *l, int kind) {
	l->look = (SiftCDictLook){kind <= 1 ? r3_look_find : NULL, kind == 0 || kind == 2 ? r3_look_match : kind == 1 ? r3_look_match_blocks : NULL, r3_look_str};
}
void sift_r3_set_lazy_view(DictLook *l, SiftColDict *view) {
	*view = (SiftColDict){.n = l->n, .get = r3_lazy_get, .gctx = l};
}
SiftStatus sift_r3_call_tid_cb(const void *fn_ptr, void *arg, SiftKey tid, SiftErrBuf *err) {
	CF_TRY(err, ((void (*)(void *, SiftKey))fn_ptr)(arg, tid));
}
SiftStatus sift_r3_call_freeze_cb(const void *fn_ptr, void *arg, uint32 xmin, uint32 cmin, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = ((SiftColFreezeFn)fn_ptr)(arg, xmin, cmin));
}
SiftStatus sift_r3_call_dead_cb(const void *fn_ptr, void *arg, SiftKey key, bool *out, SiftErrBuf *err) {
	CF_TRY(err,
		ItemPointerData tid;
		sift_key_to_tid(key, &tid);
		*out = ((SiftCsegDead)fn_ptr)(&tid, arg);
	);
}
SiftStatus sift_r3_call_found_cb(const void *fn_ptr, uint32 u, const uint32 *rows, const SiftKey *at, uint32 nl, void *arg, SiftErrBuf *err) {
	CF_TRY(err, ((SiftCsegFoundFn)fn_ptr)(u, rows, at, nl, arg));
}
SiftStatus sift_r3_mark_dirty_clear(SiftColSegment *seg, uint32 sbidx, const uint64 *gone, int nd, SiftErrBuf *err) {
	CF_TRY(err,
		sift_seg_mark_dirty(seg->index, &seg->entry);
		sift_live_clear(&PRIV(seg)->live, sbidx, gone, nd);
	);
}
void sift_r3_bulkdelete_stats_add(IndexBulkDeleteResult *stats, int64 num_tuples, int64 removed) {
	stats->num_index_tuples += num_tuples;
	stats->tuples_removed += removed;
}
void sift_cseg_ver_range(SiftColSegment *seg, uint32 *xmin_lo, uint32 *xmin_hi) {
	SEG_RS_CALL(seg, sift_rs_cseg_ver_range(seg, xmin_lo, xmin_hi, &_sift_eb));
}
void sift_cseg_ver_sum(SiftColSegment *seg, uint32 u, SiftColVerSum *sum) {
	SEG_RS_CALL(seg, sift_rs_cseg_ver_sum(seg, u, sum, &_sift_eb));
}
void sift_cseg_ver_unit(SiftColSegment *seg, uint32 u, uint32 *xmin, uint32 *cmin) {
	SEG_RS_CALL(seg, sift_rs_cseg_ver_unit(seg, u, xmin, cmin, &_sift_eb));
}
void sift_cseg_zone(SiftColSegment *seg, int col, uint32 u, SiftCZone *out) {
	SEG_RS_CALL(seg, sift_rs_cseg_zone(seg, col, u, out, &_sift_eb));
}
bool sift_cseg_kinds_exact(SiftColSegment *seg) {
	bool o = false;
	SEG_RS_CALL(seg, sift_rs_cseg_kinds_exact(seg, &o, &_sift_eb));
	return o;
}
void sift_cseg_leaf_stats(SiftColSegment *seg, int col, SiftColLeafStats *acc) {
	SEG_RS_CALL(seg, sift_rs_cseg_leaf_stats(seg, col, acc, &_sift_eb));
}
uint32 sift_cseg_live_dead(SiftColSegment *seg, uint32 u, uint64 *live) {
	uint32 o = 0;
	SEG_RS_CALL(seg, sift_rs_cseg_live_dead(seg, u, live, &o, &_sift_eb));
	return o;
}
bool sift_cseg_net_has(SiftColSegment *seg, uint32 u, uint32 ndead) {
	bool o = false;
	SEG_RS_CALL(seg, sift_rs_cseg_net_has(seg, u, ndead, &o, &_sift_eb));
	return o;
}
bool sift_cseg_net_due(SiftColSegment *seg) {
	bool o = false;
	SEG_RS_CALL(seg, sift_rs_cseg_net_due(seg, &o, &_sift_eb));
	return o;
}
StringInfo sift_cseg_net_build(SiftColSegment *seg) {
	StringInfo o = NULL;
	SEG_RS_CALL(seg, sift_rs_cseg_net_build(seg, &o, &_sift_eb));
	return o;
}
void sift_cseg_net_finish(StringInfo net, uint64 at) {
	SIFT_RS_CALL(NULL, sift_rs_cseg_net_finish(net, at, &_sift_eb));
}
uint32 sift_cseg_net_pages(SiftColSegment *seg, uint64 *at) {
	uint32 o = 0;
	SEG_RS_CALL(seg, sift_rs_cseg_net_pages(seg, at, &o, &_sift_eb));
	return o;
}
void sift_cseg_verify_super(SiftColSegment *seg) {
	SEG_RS_CALL(seg, sift_rs_cseg_verify_super(seg, &_sift_eb));
}
const uint8 *sift_cseg_cube(SiftColSegment *seg, uint32 u, uint32 *len) {
	const uint8 *o = NULL;
	SEG_RS_CALL(seg, sift_rs_cseg_cube(seg, u, len, &o, &_sift_eb));
	return o;
}
uint64 sift_cseg_preagg_bytes(SiftColSegment *seg) {
	uint64 o = 0;
	SEG_RS_CALL(seg, sift_rs_cseg_preagg_bytes(seg, &o, &_sift_eb));
	return o;
}
uint32 sift_cseg_sb_spans(SiftColSegment *seg, const SiftCSbSpan **spans) {
	uint32 o = 0;
	SEG_RS_CALL(seg, sift_rs_cseg_sb_spans(seg, spans, &o, &_sift_eb));
	return o;
}
void sift_cseg_unit_room(SiftColSegment *seg, SegPriv *pv, uint32 len) {
	SEG_RS_CALL(seg, sift_rs_cseg_unit_room(seg, pv, len, &_sift_eb));
}
static bool r3_probe_ok(SiftColSegment *seg, GOrdLeaf *g, int col) {
	bool o = false;
	SEG_RS_CALL(seg, sift_rs_probe_ok(seg, g, col, &o, &_sift_eb));
	return o;
}
static void *r3_probe_open(SiftColSegment *seg, GOrdLeaf *g, int col) {
	void *o = NULL;
	SEG_RS_CALL(seg, sift_rs_probe_open(seg, g, col, &o, &_sift_eb));
	return o;
}
static void r3_probe_close(void *h) {
	SIFT_RS_CALL(NULL, sift_rs_probe_close(h, &_sift_eb));
}
static bool r3_probe_key(void *h, uint64 addr, int64 *key) {
	CF_RET(NULL, bool, false, sift_rs_probe_key(h, addr, key, &_cf_o, &_sift_eb));
}
void sift_cseg_probe_init(void) {
	sift_gprobe_ok = r3_probe_ok;
	sift_gprobe_open = r3_probe_open;
	sift_gprobe_close = r3_probe_close;
	sift_gprobe_key = r3_probe_key;
}
void seg_read(SiftColSegment *seg, uint64 off, Size len, void *dst) {
	SEG_RS_CALL(seg, sift_rs_seg_read(seg, off, len, dst, &_sift_eb));
}
SiftColSegment *sift_cseg_open(Relation index, const SiftSegEntry *entry, MemoryContext mcxt) {
	SiftColSegment *o = NULL;
	SEG_GEN_RS_CALL(index, entry->gen, sift_rs_cseg_open(index, entry, mcxt, &o, &_sift_eb));
	return o;
}
void sift_cseg_close(SiftColSegment *seg) {
	SEG_RS_CALL(seg, sift_rs_cseg_close(seg, &_sift_eb));
}
bool sift_cseg_unit_view(SiftColSegment *seg, uint32 u, SiftCUnitView *v) {
	bool o = false;
	SEG_RS_CALL(seg, sift_rs_cseg_unit_view(seg, u, v, &o, &_sift_eb));
	return o;
}
SiftDirSnapshot *sift_col_dir_read(Relation index, bool scope) {
	CF_RET(index, SiftDirSnapshot *, NULL, sift_rs_col_dir_read(index, 0, scope, NULL, &_cf_o, &_sift_eb));
}
SiftDirSnapshot *sift_col_dir_read_segs(Relation index, bool scope) {
	CF_RET(index, SiftDirSnapshot *, NULL, sift_rs_col_dir_read(index, 1, scope, NULL, &_cf_o, &_sift_eb));
}
SiftDirSnapshot *sift_col_dir_read_range(Relation index, bool scope, const SiftKeyRange *keys) {
	CF_RET(index, SiftDirSnapshot *, NULL, sift_rs_col_dir_read(index, 2, scope, keys, &_cf_o, &_sift_eb));
}
void sift_col_dir_read_families(Relation index, SiftDirSnapshot **entity, SiftDirSnapshot **scope) {
	SIFT_RS_CALL(index, sift_rs_col_dir_read_families(index, entity, scope, &_sift_eb));
}
bool sift_cseg_dirty(SiftColSegment *seg, uint32 u) {
	bool o = false;
	SEG_RS_CALL(seg, sift_rs_unit_dirty(seg, u, &o, &_sift_eb));
	return o;
}
void sift_cseg_live(SiftColSegment *seg, uint32 u, uint64 *bits) {
	SEG_RS_CALL(seg, sift_rs_cseg_live(seg, u, bits, &_sift_eb));
}
uint64 sift_cseg_live_rows(SiftColSegment *seg) {
	uint64 o = 0;
	SEG_RS_CALL(seg, sift_rs_cseg_live_rows(seg, &o, &_sift_eb));
	return o;
}
bool sift_cseg_page_rows(SiftColSegment *seg, uint32 u, BlockNumber blk, uint32 *first, uint64 *offmask) {
	bool o = false;
	SEG_RS_CALL(seg, sift_rs_cseg_page_rows(seg, u, blk, first, offmask, &o, &_sift_eb));
	return o;
}
void sift_cseg_unit_keys(SiftColSegment *seg, uint32 u, SiftKey *keys) {
	SEG_RS_CALL(seg, sift_rs_cseg_unit_keys(seg, u, keys, &_sift_eb));
}
void sift_col_dict_full(const void *gctx, SiftColDict *self) {
	SIFT_RS_CALL(((const DictLook *)gctx)->seg->index, sift_rs_col_dict_full(gctx, self, &_sift_eb));
}
bool sift_cseg_gorder_strkeys(SiftColSegment *seg, int col, uint32 collid, const char *lo, uint32 lolen, bool lo_excl, const char *hi, uint32 hilen, bool hi_excl, int64 *klo, int64 *khi) {
	bool o = false;
	SEG_RS_CALL(seg, sift_rs_cseg_gorder_strkeys(seg, col, collid, lo, lolen, lo_excl, hi, hilen, hi_excl, klo, khi, &o, &_sift_eb));
	return o;
}
uint32 sift_cseg_gorder_count(SiftColSegment *seg, int col, bool str, bool group, int64 lo, int64 hi) {
	uint32 o = UINT32_MAX;
	SEG_RS_CALL(seg, sift_rs_cseg_gorder_count(seg, col, str, group, lo, hi, &o, &_sift_eb));
	return o;
}
bool sift_cseg_gorder_tids(SiftColSegment *seg, int col, bool str, int64 lo, int64 hi, uint32 limit, SiftKey **tids, uint32 *ntids) {
	bool o = false;
	SEG_RS_CALL(seg, sift_rs_cseg_gorder_tids(seg, col, str, lo, hi, limit, tids, ntids, &o, &_sift_eb));
	return o;
}
bool sift_cseg_gorder_each(SiftColSegment *seg, int col, bool str, bool group, int64 lo, int64 hi, uint32 limit, void (*fn)(void *arg, SiftKey tid), void *arg) {
	bool o = false;
	SEG_RS_CALL(seg, sift_rs_cseg_gorder_each(seg, col, str, group, lo, hi, limit, (const void *)fn, arg, &o, &_sift_eb));
	return o;
}
void sift_cseg_decode_unit(SiftColSegment *seg, uint32 u, SiftColBatch *dst) {
	SEG_RS_CALL(seg, sift_rs_cseg_decode_unit(seg, u, dst, NULL, NULL, NULL, &_sift_eb));
}
void sift_cseg_decode_unit_leaves(SiftColSegment *seg, uint32 u, const bool *want, SiftColBatch *dst) {
	SEG_RS_CALL(seg, sift_rs_cseg_decode_unit(seg, u, dst, want, NULL, NULL, &_sift_eb));
}
int64 sift_cseg_bulkdelete(SiftColSegment *seg, IndexBulkDeleteCallback cb, void *cbstate, IndexBulkDeleteResult *stats) {
	int64 o = 0;
	SEG_RS_CALL(seg, sift_rs_cseg_bulkdelete(seg, (const void *)cb, cbstate, stats, &o, &_sift_eb));
	return o;
}
int64 sift_cseg_clear_keys(SiftColSegment *seg, const SiftKey *keys, uint32 n) {
	int64 o = 0;
	SEG_RS_CALL(seg, sift_rs_cseg_clear_keys(seg, keys, n, &o, &_sift_eb));
	return o;
}
uint64 sift_cseg_verify(SiftColSegment *seg) {
	uint64 o = 0;
	SEG_RS_CALL(seg, sift_rs_cseg_verify(seg, &o, &_sift_eb));
	return o;
}

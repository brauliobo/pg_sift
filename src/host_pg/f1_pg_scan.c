/*
 * src/host_pg/f1_pg_scan.c - PostgreSQL scan host hooks for Format 1.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#include "core/f1/tomb/dv.h"
#include "common/pg_prng.h"
#include "common/hashfn.h"
#include "executor/instrument.h"
#include "port/pg_bitutils.h"
#include "storage/predicate.h"
#include "utils/acl.h"
#include "utils/rls.h"
#include "col/api/rel.h"
#include "col/f1/pagg.h"
#include "col/f1/scan/gmem.h"
#include "col/f1/scan/int.h"
#include "col/f1/wbuf.h"
#include "col/like/simd.h"
#include "core/cmp.h"
#include "core/damage.h"
#include "core/f1/lane.h"
#include "core/popcount.h"
#include "core/scan_types.h"
#include "core/tidbridge.h"
#include "common/int.h"
#if SIFT_SB_SHIFT == 8
#elif SIFT_SB_SHIFT == 3
#endif
int64		sift_col_hf_taken;
int64		sift_col_hf_asked;
int64		sift_col_segments_opened;
#ifdef SIFT_TESTING
bool		sift_test_no_heapfree = false;
bool		sift_test_hf_ignore_tombs = false;
bool		sift_test_hf_ignore_stamp = false;
int			sift_test_col_read_fail = 0;
int64		sift_col_vet_offsets = 0;
int			sift_test_col_jitter_us = 0;
int			sift_test_col_open_gate = 0;
uint64		sift_col_mem_encodes = 0;
bool		sift_test_col_paranoid = false;
bool		sift_test_col_open_all = false;
uint64		sift_col_gkept_stat[4];
bool		sift_test_col_gkept_fail = false;
void sift_col_jitter(void) {
	if (sift_test_col_jitter_us > 0)
		pg_usleep(pg_prng_uint64_range(&pg_global_prng_state, 0, sift_test_col_jitter_us));
}
#endif
void r3_c_hf_taken_add(int64 delta) { sift_col_hf_taken += delta; }
bool r3_c_hf_ignore_tombs(void) {
#ifdef SIFT_TESTING
	return sift_test_hf_ignore_tombs;
#else
	return false;
#endif
}
void r3_c_jitter(void) { SIFT_COL_JITTER(); }
void r3_c_vis_reset_pages(void *src) { ((SiftColSource *) src)->vis.heap_pages = 0; }
int r3_c_cpu_active(void) { return (int) sift_cpu.active; }
bool r3_c_test_no_roots(void) { return sift_test_no_roots; }
uint32 r3_c_bits_count(const uint64 *bits, uint32 nw) { return (uint32) sift_colk->bits_count(bits, nw); }
uint32 r3_c_bits_to_idx(const uint64 *bits, uint32 nw, uint32 base, uint32 *idx) { return sift_colk->bits_to_idx(bits, nw, base, idx); }
void r3_c_bits_to_flags(const uint64 *nulls, uint32 n, uint8 *dst) { sift_colk->bits_to_flags(nulls, n, dst); }
MemoryContext r3_c_chunk_mcxt(const void *p) { return GetMemoryChunkContext((void *) p); }
void r3_c_gkept_stat_bump(size_t idx) {
#ifdef SIFT_TESTING
	if (idx < 4)
		sift_col_gkept_stat[idx]++;
#else
	(void) idx;
#endif
}
void r3_c_rel_locator_from_src(const void *src, RelFileLocator *loc) { *loc = ((const SiftColSource *) src)->index->rd_locator; }
bool r3_c_vis_has_heap(const void *src) { return ((const SiftColSource *) src)->vis.heap != NULL; }
bool r3_c_pred_is_bound(const SiftColPred *p) { return sift_col_pred_is_bound(p); }
bool r3_c_cbatch_dead(const SiftColBatch *b, uint32 r) { return sift_cbatch_dead(b, r); }
bool r3_c_collate_is_c(uint32 collid) { return sift_collate_is_c(collid); }
uint64 r3_c_cgord_free_cap(bool is_str) { return SIFT_CGORD_FREE_CAP(is_str); }
uint64 r3_c_cgord_mem_cap(bool non_c_str, uint64 rows) { return SIFT_CGORD_MEM_CAP(non_c_str, rows); }
MemoryContext r3_c_mcxt_parent(MemoryContext cx) { return cx->parent; }
size_t r3_c_dir_bytes(const void *dir) { return sift_dir_bytes((const SiftDirSnapshot *) dir); }
uint32 r3_c_dir_version_peek(int dirbuf) { return sift_dir_version_peek((Buffer) dirbuf); }
bool r3_c_seg_xstamp(const SiftSegEntry *e, uint32 *stamp) { return sift_seg_xstamp(e, stamp); }
bool r3_c_cseg_keyed(const SiftSegEntry *e) { return sift_cseg_keyed(e); }
uint32 r3_c_cseg_unit_sb(const void *seg, uint32 u) { return sift_cseg_unit_sb((const SiftColSegment *) seg, u); }
uint32 r3_c_cseg_unit_of_block(void *seg, uint32 blk) { return sift_cseg_unit_of_block((SiftColSegment *) seg, blk); }
void r3_c_sr_ahead_attach(void *seg, ColCursor *c) { sift_sr_ahead(&((SiftColSegment *) seg)->sr, sift_rs_cursor_ahead, c, sift_cseg_units_len((SiftColSegment *) seg)); }
static uint64 gkept_cb_oldest(void *ctx pg_attribute_unused()) { return sift_rs_gkept_oldest(); }
static bool gkept_cb_evict(void *ctx pg_attribute_unused()) {
	bool		evicted = false;
	MemoryContext cx = sift_rs_gkept_evict_pick(&evicted);
	if (cx != NULL)
		sift_cache_delete_context(cx);
	return evicted;
}
static const SiftCacheKind r3_gkept_kind = {"col_wbuf_orders", gkept_cb_oldest, gkept_cb_evict, NULL};
void r3_c_gkept_register(void) { sift_cache_register(&r3_gkept_kind); }
SiftStatus
r3_c_damage_corrupt_try(const char *msg, SiftErrBuf *err) {
	CF_TRY(err, corrupt("%s", msg));
}
SiftStatus
r3_c_damage_data_try(const char *msg, SiftErrBuf *err) {
	CF_TRY(err, SIFT_DAMAGE_DATA(NULL, errmsg("%s", msg)));
}
SiftStatus r3_c_cseg_gorder_tids_try(void *seg, int col, int64 lo, int64 hi, uint32 limit, uint64 **tids, uint32 *n, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_cseg_gorder_tids((SiftColSegment *) seg, col, false, lo, hi, limit, tids, n));
}
SiftStatus r3_c_cseg_gorder_count_try(void *seg, int col, bool is_str, int64 lo, int64 hi, uint32 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_cseg_gorder_count((SiftColSegment *) seg, col, is_str, false, lo, hi));
}
SiftStatus r3_c_cunit_chunk_try(const SiftCUnitView *v, int col, SiftCChunk *c, bool *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_cunit_chunk(v, col, c)); }
SiftStatus r3_c_cchunk_istr_codes_try(const SiftCChunk *c, MemoryContext arena, const uint32 *idx, uint32 m, SiftCDict **dict, SiftCChunk *out_chunk, SiftErrBuf *err) {
	CF_TRY(err, sift_cchunk_istr_codes(c, arena, idx, m, dict, out_chunk));
}
SiftStatus r3_c_hf_open_pg_try(void *src_p, SiftErrBuf *err) {
	CF_TRY(err,
		SiftColSource *src = (SiftColSource *) src_p;
		bool		skip = false;
		src->hflog = NULL;
		src->hf = 0;
		memset(&src->hfmemo, 0, sizeof(src->hfmemo));
#ifdef SIFT_TESTING
		skip = sift_test_no_heapfree;
#endif
		if (!skip && !(src->flags & COLO_TABLE) && !IsolationIsSerializable() &&
			src->snap->snapshot_type == SNAPSHOT_MVCC && TransactionIdIsNormal(src->snap->xmin) &&
			sift_col_track_on(src->index)) {
			src->hflog = sift_col_log(src->index);
			if (src->hflog != NULL)
				src->hfgen = src->hflog->gen;
		}
	);
}
SiftStatus r3_c_hf_deleted_pg_try(void *src_p, uint32 first, uint32 nblocks, uint64 *mask, bool *out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftColSource *src = (SiftColSource *) src_p;
#ifdef SIFT_TESTING
		if (sift_test_hf_ignore_tombs)
			*out = false;
		else
#endif
		{
			sift_col_hf_asked += nblocks;
			*out = sift_tomb_deleted_blocks(src->hflog, src->snap, first, nblocks, mask, &src->hfmemo);
		}
	);
}
SiftStatus r3_c_hf_on_pg_try(void *src_p, bool *out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftColSource *src = (SiftColSource *) src_p;
		if (src->hflog == NULL)
			*out = false;
		else {
			if (src->hf == 0) {
				src->hf = sift_col_track_ok(src->index, src->heap, src->snap) ? 1 : -1;
				if (src->hf < 0)
					sift_col_track_ask(src->index, src->heap);
			}
			*out = src->hf > 0 && src->hflog->gen == src->hfgen;
		}
	);
}
bool r3_c_hf_stamped_pg(const void *src_p, uint32 stamp) {
	const SiftColSource *src = (const SiftColSource *) src_p;
	if (src->hflog == NULL)
		return false;
#ifdef SIFT_TESTING
	if (sift_test_hf_ignore_stamp)
		return true;
#endif
	return TransactionIdIsNormal(stamp) && TransactionIdPrecedesOrEquals(stamp, src->snap->xmin);
}
SiftStatus r3_c_vis_sb_mask_try(const SiftColVisibility *vis, uint32 sb, uint64 *mask, SiftErrBuf *err) { CF_TRY(err, vis->sb_mask(vis->arg, sb, mask)); }
SiftStatus r3_c_tomb_deleted_in_try(void *src_p, uint32 first, uint32 nblocks, const uint64 *lacking, bool *out, SiftErrBuf *err) {
	SiftColSource *src = (SiftColSource *) src_p;
	CF_TRY(err, *out = sift_tomb_deleted_in(src->hflog, src->snap, first, nblocks, lacking, &src->hfmemo));
}
SiftStatus r3_c_vis_range_av_try(void *src_p, uint32 lo, uint32 hi, bool *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_vis_range_allvisible(&((SiftColSource *) src_p)->vis, lo, hi)); }
SiftStatus r3_c_vis_blocks_av_try(void *src_p, const uint32 *blocks, uint32 n, uint64 *bits, SiftErrBuf *err) { CF_TRY(err, sift_vis_blocks_allvisible(&((SiftColSource *) src_p)->vis, blocks, n, bits)); }
SiftStatus r3_c_cunit_keyed_load_try(const SiftCUnitView *v, SiftErrBuf *err) { CF_TRY(err, sift_cunit_keyed_load((SiftCUnitView *) v)); }
SiftStatus r3_c_cseg_gorder_strkeys_try(void *seg, int col, const SiftColRange *r, int64 *lo, int64 *hi, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_cseg_gorder_strkeys((SiftColSegment *) seg, col, r->collid, r->slo, r->slolen, r->slo_excl, r->shi, r->shilen, r->shi_excl, lo, hi));
}
typedef struct R3ExactCtx {
	SiftColSegment *seg;
	const bool *exact;
	uint64 n;
} R3ExactCtx;
static void r3_exact_cb(void *arg, SiftKey tid) {
	R3ExactCtx *e = arg;
	uint32		u = sift_cseg_unit_of_sb(e->seg, sift_block_sb(sift_key_block(tid)));
	e->n += u < e->seg->nsb && e->exact[u];
}
SiftStatus r3_c_cseg_gorder_each_exact_try(void *seg, int col, bool is_str, int64 lo, int64 hi, const bool *exact, uint64 *n_out, bool *ok_out, SiftErrBuf *err) {
	CF_TRY(err,
		R3ExactCtx	ctx = {(SiftColSegment *) seg, exact, 0};
		*ok_out = sift_cseg_gorder_each((SiftColSegment *) seg, col, is_str, false, lo, hi, PG_UINT32_MAX, r3_exact_cb, &ctx);
		*n_out = ctx.n;
	);
}
SiftStatus r3_c_bms_add_member_try(MemoryContext cx, void **bms, int m, SiftErrBuf *err) {
	CF_TRY(err,
		MemoryContext old = MemoryContextSwitchTo(cx);
		*bms = bms_add_member((Bitmapset *) *bms, m);
		MemoryContextSwitchTo(old);
	);
}
SiftStatus r3_c_read_fail_hook_try(int col, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
#ifdef SIFT_TESTING
	SIFT_HOST_TRY(err, st) {
		if (sift_test_col_read_fail > 0 && --sift_test_col_read_fail == 0)
			ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("sift test: the read of leaf %d failed", col)));
	}
	SIFT_HOST_CATCH();
#else
	(void) col;
	(void) err;
#endif
	return st;
}
SiftStatus r3_c_cchunk_strs_try(const SiftCChunk *c, MemoryContext cx, uint32 **off, char **bytes, SiftErrBuf *err) { CF_TRY(err, sift_cchunk_strs(c, cx, off, bytes)); }
SiftStatus r3_c_cchunk_decode_try(const SiftCChunk *c, const uint32 *idx, uint32 m, int64 *dst, SiftErrBuf *err) {
	CF_TRY(err,
		if (idx)
			sift_cchunk_decode_sel(c, idx, m, dst);
		else
			sift_cchunk_decode(c, dst);
	);
}
SiftStatus r3_c_cchunk_decode_lane_try(const SiftCChunk *c, int lane, uint32 ndict, void *dst, SiftErrBuf *err) {
	CF_TRY(err,
		switch ((SiftColLane) lane) {
		case SIFT_COLL_CODE:
			sift_cchunk_decode_codes(c, ndict, dst);
			break;
		case SIFT_COLL_I64:
			sift_cchunk_decode(c, dst);
			break;
		case SIFT_COLL_F64:
			sift_cchunk_decode_f8(c, dst);
			break;
		default:
			sift_cchunk_decode_u32(c, dst);
			break;
		}
	);
}
SiftStatus r3_c_ccodes_below_try(const uint32 *codes, uint32 m, uint32 limit, SiftErrBuf *err) { CF_TRY(err, sift_ccodes_below(codes, m, limit)); }
SiftStatus r3_c_cdict_match_try(SiftCDict *d, int op, const SiftColValue *c, uint64 *lut, SiftErrBuf *err) { CF_TRY(err, sift_cdict_match(d, (SiftColOp) op, c, 1, lut)); }
SiftStatus r3_c_sb_append_try(MemoryContext cx, char **buf, size_t *len, size_t *cap, const char *s, uint32 slen, SiftErrBuf *err) {
	CF_TRY(err,
		size_t		need = *len + (size_t) slen + 1;
		if (need > *cap) {
			size_t		ncap = *cap ? *cap * 2 : 256;
			while (ncap < need)
				ncap *= 2;
			*buf = *buf ? repalloc(*buf, ncap) : MemoryContextAlloc(cx, ncap);
			*cap = ncap;
		}
		if (slen > 0)
			memcpy(*buf + *len, s, slen);
		*len += slen;
		(*buf)[*len] = '\0';
	);
}
SiftStatus r3_c_cunit_keys_try(const SiftCUnitView *v, uint32 sb, uint64 *keys, SiftErrBuf *err) { CF_TRY(err, sift_cunit_keys(v, sb, keys)); }
SiftStatus r3_c_cunit_row_keys_try(const SiftCUnitView *v, uint32 sb, const uint32 *ords, uint32 n, uint64 *keys, SiftErrBuf *err) { CF_TRY(err, sift_cunit_row_keys(v, sb, ords, n, keys)); }
SiftStatus r3_c_ctest_run_try(const SiftCTest *t, const SiftCChunk *c, uint64 *bits, SiftErrBuf *err) { CF_TRY(err, sift_ctest_run(t, c, bits)); }
SiftStatus r3_c_cgord_str_order_try(const char *a, uint32 alen, const char *b, uint32 blen, uint32 collid, int *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_cgord_str_order(a, alen, b, blen, collid)); }
SiftStatus r3_c_cseg_decode_unit_leaves_try(void *seg, uint32 u, const bool *want, SiftColBatch *b, SiftErrBuf *err) { CF_TRY(err, sift_cseg_decode_unit_leaves((SiftColSegment *) seg, u, want, b)); }
SiftStatus r3_c_cache_create_in_try(MemoryContext parent, const char *name, MemoryContext *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_cache_create_context_in(parent, name)); }
SiftStatus r3_c_gkept_fail_hook_try(SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
#ifdef SIFT_TESTING
	SIFT_HOST_TRY(err, st) {
		if (sift_test_col_gkept_fail)
			elog(ERROR, "kept order of the write buffer: injected failure before the order takes its new arrays"); /* check-errors: allow */
	}
	SIFT_HOST_CATCH();
#else
	(void) err;
#endif
	return st;
}
SiftStatus r3_c_check_access_try(void *heap_p, uint32 flags, SiftErrBuf *err) {
	CF_TRY(err,
		Relation	heap = (Relation) heap_p;
		Oid			relid = RelationGetRelid(heap);
		if (!(flags & SIFT_COLO_NOACL) && pg_class_aclcheck(relid, GetUserId(), ACL_SELECT) != ACLCHECK_OK)
			aclcheck_error(ACLCHECK_NO_PRIV, OBJECT_TABLE, RelationGetRelationName(heap));
		if (check_enable_rls(relid, InvalidOid, true) == RLS_ENABLED)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
							errmsg("sift_col indexes cannot be used on table \"%s\", which has row-level security", RelationGetRelationName(heap)),
							errhint("Run the statement as the table owner or as a role with BYPASSRLS; the normal plan applies the policies.")));
	);
}
typedef struct ColDvOv {
	SiftColDv	base;
	SiftColSource *src;
	SiftMemTracker mt;
	MemoryContext cx;
	MemoryContext walk_cx;
	SiftDvRec  *rec;
	uint64	   *scratch;
	uint64		cur_gen;
	uint32		cur_unit;
	SiftColDvUnit cur_val;
	TransactionId memo_xid;
	bool		memo_deletes;
} ColDvOv;
typedef struct ScopePairs {
	SiftScopePair *p;
	uint32 n, cap, max;
	bool over;
} ScopePairs;
typedef struct PairScan {
	Relation rel;
	Oid btree;
	AttrNumber member, skey;
	SiftKeyMap *kma, *km;
	Snapshot snap;
	const int64 *keys;
	uint32 nkeys;
	ScopePairs out;
	int64 cur;
	SiftConnPred pred;
} PairScan;
static int sc_ord(const SiftScopeSpecs *sp, const char *kn) {
	for (int i = 0; sp && i < sp->n; i++)
		if (strcmp(sp->s[i]->key_name, kn) == 0)
			return i;
	return -1;
}
static int sc_ord_named(Relation idx, const char *kn) {
	int o = sc_ord(sift_scope_specs(idx), kn);
	if (o < 0)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_OBJECT), errmsg("index \"%s\" has no scope \"%s\"", RelationGetRelationName(idx), kn)));
	return o;
}
static int sc_cmp_i64(const void *a, const void *b) { return pg_cmp_s64(*(const int64 *) a, *(const int64 *) b); }
static bool sc_has(const int64 *a, uint32 n, int64 v) { return n > 0 && bsearch(&v, a, n, sizeof(int64), sc_cmp_i64) != NULL; }
static void sc_add(ScopePairs *ps, int64 m, int64 k) {
	if (ps->max > 0 && ps->n >= ps->max) {
		ps->over = true;
		return;
	}
	if (ps->n == ps->cap) {
		ps->cap = ps->cap ? ps->cap * 2 : 64;
		ps->p = ps->p ? repalloc(ps->p, ps->cap * sizeof(SiftScopePair)) : palloc(ps->cap * sizeof(SiftScopePair));
	}
	ps->p[ps->n++] = (SiftScopePair){m, k};
}
static bool sc_leads(Oid bt, AttrNumber att) {
	Relation i = index_open(bt, AccessShareLock);
	bool l = i->rd_index->indkey.values[0] == att;
	index_close(i, NoLock);
	return l;
}
static void sc_scan_pair(void *arg, int64 m, int64 k) {
	PairScan *ps = arg;
	if (ps->keys == NULL || sc_has(ps->keys, ps->nkeys, k))
		sc_add(&ps->out, m, k);
}
static bool sc_probe_key(void *arg, TupleTableSlot *sl) {
	PairScan *ps = arg;
	int64 m;
	if (sift_conn_slot_code(sl, ps->member, ps->kma, &m))
		sc_add(&ps->out, m, ps->cur);
	return true;
}
static void sc_probe_all(PairScan *ps, AttrNumber lead, const int64 *vals, uint32 n, SiftConnProbeFn each) {
	SiftConnProbe *p = sift_conn_probe_begin_on(CurrentMemoryContext, ps->rel, ps->btree, lead, ps->snap);
	SiftConnProbeScan s;
	if (lead == ps->skey && ps->km != NULL)
		sift_conn_probe_codec(p, ps->km);
	sift_conn_probe_reads(p, ps->member, ps->skey);
	sift_conn_probe_open(p, &s);
	if (ps->km != NULL)
		sift_keymap_hold(ps->km);
	for (uint32 i = 0; i < n; i++) {
		ps->cur = vals[i];
		sift_conn_probe_key(p, &s, ps->cur, each, ps);
	}
	if (ps->km != NULL)
		sift_keymap_release(ps->km);
	sift_conn_probe_close(&s);
}
static void sc_pairs_of_keys(PairScan *ps) {
	if (ps->keys != NULL && sc_leads(ps->btree, ps->skey) && (double) ps->nkeys * 3500.0 < sift_conn_rows_of(ps->rel) * 130.0)
		sc_probe_all(ps, ps->skey, ps->keys, ps->nkeys, sc_probe_key);
	else
		sift_conn_scan_pairs(ps->rel, ps->btree, ps->member, ps->kma, ps->skey, ps->km, ps->snap, sc_scan_pair, ps);
	ps->out.n = (uint32) sift_scope_pairs_distinct(ps->out.p, ps->out.n);
}
static int64 *sc_pair_vals(const ScopePairs *ps, bool key, uint32 *n) {
	int64	   *v = palloc(Max(ps->n, 1) * sizeof(int64));
	for (uint32 i = 0; i < ps->n; i++)
		v[i] = key ? ps->p[i].key : ps->p[i].member;
	*n = sift_conn_keys_sort_unique(v, ps->n);
	return v;
}
static void sc_hop(Relation heap, Relation idx, const SiftScopeSpec *s, int hop, PairScan *p, Snapshot snap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, SiftKeyMap *mm) {
	p->snap = snap;
	p->keys = keys;
	p->nkeys = nkeys;
	if (hop == 1) {
		p->btree = sift_scope_hop_index(heap, idx, s, 1, &p->rel, &p->member, &p->skey);
		p->km = km;
	} else {
		p->btree = sift_scope_hop_index(heap, idx, s, 2, &p->rel, &p->skey, &p->member);
		p->kma = mm;
	}
}
static ScopePairs sc_key_pairs(Relation heap, Relation idx, const char *kn, SiftKeyMap *km, Snapshot snap, const int64 *keys, int nkeys) {
	uint32		nk = 0;
	int64	   *sorted = NULL;
	int			ord = sc_ord_named(idx, kn);
	const SiftScopeSpec *s = sift_scope_specs(idx)->s[ord];
	PairScan	ps = {0};
	if (keys != NULL) {
		sorted = memcpy(palloc(Max(nkeys, 1) * sizeof(int64)), keys, nkeys * sizeof(int64)); /* check-memory: allow bounded by unit, granule, plan, or directory size */
		nk = sift_conn_keys_sort_unique(sorted, (uint32) nkeys);
	}
	ps.btree = sift_scope_relation_index(heap, idx, s, &ps.rel, &ps.member, &ps.skey);
	ps.km = km;
	ps.kma = sift_keymap_transient(ps.rel, ps.member);
	ps.snap = snap;
	ps.keys = sorted;
	ps.nkeys = nk;
	sc_pairs_of_keys(&ps);
	table_close(ps.rel, NoLock);
	if (s->joined != NULL) {
		PairScan	g = {0}, v = {0};
		uint32		nvia;
		int64	   *vias;
		sc_hop(heap, idx, s, 1, &g, snap, sorted, nk, km, ps.kma);
		sc_pairs_of_keys(&g);
		vias = sc_pair_vals(&g.out, false, &nvia);
		sc_hop(heap, idx, s, 2, &v, snap, vias, nvia, km, ps.kma);
		sc_pairs_of_keys(&v);
		table_close(g.rel, NoLock);
		table_close(v.rel, NoLock);
		for (uint32 i = 0; i < v.out.n; i++) {
			uint32		lo = 0, hi = g.out.n;
			SIFT_BISECT(uint32, mid, lo, hi, g.out.p[mid].member < v.out.p[i].key);
			for (uint32 j = lo; j < g.out.n && g.out.p[j].member == v.out.p[i].key; j++)
				sc_add(&ps.out, v.out.p[i].member, g.out.p[j].key);
		}
		ps.out.n = (uint32) sift_scope_pairs_distinct(ps.out.p, ps.out.n);
	}
	return ps.out;
}
SiftStatus r3_c_scope_columns_try(void *idx_p, const char *kn, int *kept, int *all, SiftErrBuf *err) {
	CF_TRY(err,
		Relation	index = (Relation) idx_p;
		int			scope = sc_ord(sift_scope_specs(index), kn), natts = RelationGetNumberOfAttributes(index);
		const SiftColRel *r = sift_col_rel(index); /* check-memory: allow no lock or catalog read before last use */
		*all = natts;
		*kept = 0;
		for (int a = 1; a <= natts; a++)
			for (int i = 0; i < r->schema->ncols; i++)
				if (r->schema->cols[i].attno == a && !(r->schema->cols[i].flags & SIFT_COLD_DERIVED) && r->scope_cols[scope][i]) {
					(*kept)++;
					break;
				}
	);
}
SiftStatus r3_c_scope_groups_try(void *hp, void *ip, int ord, void *km, void *sn, const int64 *keys, uint32 nkeys, uint32 *n, int64 **out, SiftErrBuf *err) {
	CF_TRY(err,
		PairScan	g = {0};
		sc_hop((Relation) hp, (Relation) ip, sift_scope_specs((Relation) ip)->s[ord], 1, &g, (Snapshot) sn, keys, nkeys, (SiftKeyMap *) km, NULL);
		sc_pairs_of_keys(&g);
		*out = sc_pair_vals(&g.out, false, n);
		table_close(g.rel, NoLock);
	);
}
SiftStatus r3_c_scope_members_try(void *hp, void *ip, const char *kn, void *km, void *sn, const int64 *keys, int nkeys, uint32 *n, int64 **out, SiftErrBuf *err) {
	CF_TRY(err,
		ScopePairs	pairs = sc_key_pairs((Relation) hp, (Relation) ip, kn, (SiftKeyMap *) km, (Snapshot) sn, keys, nkeys);
		*out = sc_pair_vals(&pairs, false, n);
	);
}
SiftStatus r3_c_scope_key_pairs_try(void *hp, void *ip, const char *kn, void *km, void *sn, const int64 *keys, int nkeys, uint32 *n, SiftScopePair **out, SiftErrBuf *err) {
	CF_TRY(err,
		ScopePairs	pairs = sc_key_pairs((Relation) hp, (Relation) ip, kn, (SiftKeyMap *) km, (Snapshot) sn, keys, nkeys);
		*n = pairs.n;
		*out = pairs.p;
	);
}
typedef struct ColDvOv {
	SiftColDv	base;
	SiftColSource *src;
	SiftMemTracker mt;
	MemoryContext cx;
	MemoryContext walk_cx;
	SiftDvRec  *rec;
	uint64	   *scratch;
	uint64		cur_gen;
	uint32		cur_unit;
	SiftColDvUnit cur_val;
	TransactionId memo_xid;
	bool		memo_deletes;
} ColDvOv;
static bool dv_deletes(ColDvOv *o, const SiftDvRec *r) {
	SiftTomb	head = {.xid = r->xid, .cid = r->cid, .kind = SIFT_TOMB_DELETE};
	SiftTombVerdict verdict;
	if (r->xid == o->memo_xid && !TransactionIdIsCurrentTransactionId(r->xid))
		return o->memo_deletes;
	verdict = sift_tomb_verdict(o->src->snap, &head);
	if (verdict == SIFT_TOMB_UNKNOWN)
		SIFT_DAMAGE_INDEX(o->src->index, errmsg("a deletion record of index \"%s\" names a transaction that the commit log no longer holds", RelationGetRelationName(o->src->index)),
						  errhint("VACUUM the table to fold it, or REINDEX."));
	o->memo_xid = r->xid;
	o->memo_deletes = verdict == SIFT_TOMB_DELETES;
	return o->memo_deletes;
}
static const SiftColDvUnit *dv_unit(SiftColDv *base, const SiftColSegment *seg, uint32 u) {
	ColDvOv    *o = (ColDvOv *) base;
	if (o->cur_gen != seg->entry.gen || o->cur_unit != u) {
		SiftTombLog *log = o->src->hflog;
		uint32		n = seg->sbdir[u].nrows, nw = SIFT_COL_NWORDS(n), ndead = 0;
		uint64	   *bits = o->scratch;
		SiftTombKeyWalk w;
		memset(bits, 0, nw * sizeof(uint64));
		if (log->gen != o->src->hfgen)
			o->src->hf = -1;
		else {
			sift_tomb_key_begin(&w, log, SIFT_DV_KEY(seg->entry.gen, u), o->walk_cx);
			while (sift_dv_next(&w, o->rec)) {
				if (o->rec->gen != seg->entry.gen || o->rec->desc.part != u || !dv_deletes(o, o->rec))
					continue;
				if (o->rec->desc.row_lo + o->rec->desc.span > n)
					SIFT_DAMAGE_DATA(seg->index, errmsg("sift_col: a deletion record of index \"%s\" names rows past unit %u of segment %llu", RelationGetRelationName(seg->index), u, (unsigned long long) seg->entry.gen));
				sift_dv_or_bits(o->rec, bits);
			}
			sift_tomb_key_end(&w);
			MemoryContextReset(o->walk_cx);
		}
		for (uint32 i = 0; i < nw; i++)
			ndead += sift_pc64(bits[i]);
		o->cur_gen = seg->entry.gen;
		o->cur_unit = u;
		o->cur_val = (SiftColDvUnit) {ndead, ndead > 0 ? bits : NULL};
		if (ndead > 0)
			sift_col_marks_note(o->src->index, o->src->hflog->gen, (uint64) (COL_DV_UNIT_PRICE + ndead * COL_DV_ROW_PRICE));
		sift_mem_assert_within(&o->mt);
	}
	return o->cur_val.ndead > 0 ? &o->cur_val : NULL;
}
SiftStatus r3_c_dvec_open_try(void *src_p, SiftErrBuf *err) {
	CF_TRY(err,
		SiftColSource *src = (SiftColSource *) src_p;
		bool		skip = src->hflog == NULL || src->hflog->dvecs == 0;
#ifdef SIFT_TESTING
		skip = skip || sift_test_hf_ignore_tombs;
#endif
		if (!skip) {
			if (TransactionIdIsNormal(src->hflog->dv_oldest) && sift_xid_state(src->hflog->dv_oldest) == SIFT_XID_UNKNOWN)
				src->hf = -1;
			else {
				ColDvOv    *o = MemoryContextAllocZero(src->mcxt, sizeof(ColDvOv));
				o->cx = sift_mem_allocset_create(src->mcxt, "sift_col deletion records");
				o->walk_cx = sift_mem_allocset_create(o->cx, "sift_col deletion walk");
				sift_mem_init_sub(&o->mt, "col_dv_overlay", o->cx, false, sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1));
				o->rec = MemoryContextAlloc(o->cx, sizeof(SiftDvRec));
				o->scratch = MemoryContextAlloc(o->cx, SIFT_COL_NWORDS(SIFT_COL_UNIT_MAX_ROWS) * sizeof(uint64));
				o->src = src;
				o->base.unit = dv_unit;
				for (int i = 0; i < src->nseg; i++)
					src->seg[i].seg->dv = &o->base;
				src->dvov = o;
			}
		}
	);
}
static void vis_sb_mask(void *arg, uint32 sb, uint64 *pm) { sift_vis_sb_mask(arg, sb, pm); }
static int vis_filter_page(void *arg, BlockNumber blk, uint64 *om) { return sift_vis_filter_page(arg, blk, om); }
static void vis_stream(void *arg, BlockNumber (*next) (void *), void *nextarg, bool whole) {
	if (next == NULL)
		sift_vis_stream_end(arg);
	else
		sift_vis_stream_begin(arg, next, nextarg, whole);
}
static void vis_counters(void *arg, int64 *hp) {
	SiftVis *v = arg;
	*hp = v->heap_pages;
	v->heap_pages = 0;
}
SiftStatus r3_c_vis_filter_page_try(const SiftColVisibility *v, BlockNumber blk, uint64 *om, SiftErrBuf *err) { CF_TRY(err, v->filter_page(v->arg, blk, om)); }
SiftStatus r3_c_vis_stream_try(const SiftColVisibility *v, BlockNumber (*next)(void *), void *nextarg, bool whole, SiftErrBuf *err) { CF_TRY(err, if (v->stream != NULL) v->stream(v->arg, next, nextarg, whole)); }
void r3_c_vis_counters_call(const SiftColVisibility *v, int64 *hp) { if (v->counters != NULL) v->counters(v->arg, hp); }
static SiftColSource *col_source_alloc(Relation heap, Relation store, const SiftColSchema *schema, MemoryContext mcxt, uint32 flags) {
	SiftColSource *src = MemoryContextAllocAligned(mcxt, sizeof(SiftColSource), 128, 0);
	memset(src, 0, offsetof(SiftColSource, tests));
	src->heap = heap;
	src->index = store;
	src->mcxt = mcxt;
	src->flags = flags;
	src->schema = schema;
	src->arena = AllocSetContextCreate(mcxt, "sift_col arena", ALLOCSET_START_SMALL_SIZES);
	src->scan = AllocSetContextCreate(mcxt, "sift_col scan", ALLOCSET_START_SMALL_SIZES);
	return src;
}
static bool table_seg_read(const SiftDirSnapshot *dir, const SiftColSchema *const *layouts, const SiftColSchema *schema, int i) {
	return dir->segs[i].kind == SIFT_SEG_IMMUTABLE && !(dir->segs[i].flags & SIFT_SEG_SCOPE) && layouts[i]->hash == schema->hash;
}
SiftStatus r3_c_open_table_pg_try(void *rel_p, const SiftColSchema *schema, void *dir_p, const SiftColSchema *const *layouts, const SiftColVisibility *vis, uint32 heap_sbs, MemoryContext mcxt, void **out, SiftErrBuf *err) {
	CF_TRY(err,
		Relation	rel = (Relation) rel_p;
		SiftDirSnapshot *dir = (SiftDirSnapshot *) dir_p;
		SiftColSource *src = col_source_alloc(rel, rel, schema, mcxt, SIFT_COLO_NOWBUF | SIFT_COLO_NOCHECKS | COLO_TABLE);
		MemoryContext old = MemoryContextSwitchTo(mcxt);
		int			nseg = 0;
		for (int i = 0; i < dir->nsegs; i++)
			nseg += table_seg_read(dir, layouts, schema, i);
		src->dir = dir;
		src->seg = palloc0(Max(nseg, 1) * sizeof(ColCursor));
		for (int i = 0; i < dir->nsegs; i++)
			if (table_seg_read(dir, layouts, schema, i)) {
				SiftColSegment *seg = sift_cseg_open(rel, &dir->segs[i], mcxt);
				SIFT_INVARIANT(seg->schema->hash == schema->hash, "sift_table: a segment holds another layout than its directory entry names");
				src->seg[src->nseg++].seg = seg;
			}
		sift_col_segments_opened += src->nseg;
		src->visibility = *vis;
		src->heap_sbs = heap_sbs;
		src->cnt.segments = src->nseg;
		MemoryContextSwitchTo(old);
		*out = src;
	);
}
SiftStatus r3_c_open_pg_try(void *heap_p, void *index_p, void *snap_p, MemoryContext mcxt, uint32 flags, const void *view, const SiftKeyRange *keys, void **out, SiftErrBuf *err) {
	CF_TRY(err,
		Relation	heap = (Relation) heap_p, index = (Relation) index_p;
		Snapshot	snapshot = (Snapshot) snap_p;
		MemoryContext old = MemoryContextSwitchTo(mcxt);
		SiftColSource *src = col_source_alloc(heap, index, sift_col_rel(index)->schema, mcxt, flags);
		bool		leader_end;
#ifdef SIFT_TESTING
		if (sift_test_col_open_all)
			keys = NULL;
#endif
		if (!(flags & SIFT_COLO_NOCHECKS))
			sift_col_check_access(heap, flags);
		if (IsolationIsSerializable())
			PredicateLockRelation(heap, snapshot);
		src->snap = (flags & SIFT_COLO_SNAP_HELD) ? snapshot : RegisterSnapshot(snapshot);
		leader_end = scan_view_load(src, heap, view, keys);
		segments_pin(src, flags);
		sift_quarantine_net(index, src->dir->meta.flags);
		col_hf_open(src);
		SIFT_COL_OPEN_GATE();
		if (!(src->dir->meta.flags & SIFT_COL_META_FLAG) || sift_dir_layout_differs(src->dir, src->schema->hash))
			sift_lane_layout_error(index, "column definitions");
		src->seg = palloc0(src->dir->nsegs * sizeof(ColCursor));
		for (int i = 0; i < src->dir->nsegs; i++)
			if (src->dir->segs[i].kind == SIFT_SEG_IMMUTABLE)
				src->seg[src->nseg++].seg = sift_cseg_open(index, &src->dir->segs[i], mcxt);
		sift_col_segments_opened += src->nseg;
		col_dv_open(src);
		sift_vis_begin(&src->vis, heap, snapshot, NULL, 0);
		SIFT_COL_JITTER();
		src->visibility = (SiftColVisibility) {vis_sb_mask, vis_filter_page, vis_counters, &src->vis, vis_stream};
		for (int i = 0; i < src->nseg && !leader_end; i++)
			if (sift_cseg_keyed(&src->seg[i].seg->entry))
				src->heap_sbs = Max(src->heap_sbs, src->seg[i].seg->sbdir[src->seg[i].seg->nsb - 1].id + 1);
		src->cnt.segments = src->nseg;
		MemoryContextSwitchTo(old);
		*out = src;
	);
}
SiftStatus r3_c_close_pg_try(void *src_p, SiftErrBuf *err) {
	CF_TRY(err,
		SiftColSource *src = (SiftColSource *) src_p;
		for (int i = 0; i < src->nseg; i++)
			sift_cseg_close(src->seg[i].seg);
		if (!(src->flags & COLO_TABLE)) {
			ReleaseBuffer(src->dirbuf);
			sift_vis_end(&src->vis);
			if (!(src->flags & SIFT_COLO_SNAP_HELD))
				UnregisterSnapshot(src->snap);
		}
	);
}
#ifdef SIFT_TESTING
void r3_c_paranoid_report(SiftColSource *src, const ColUnit *cu, BlockNumber blk, OffsetNumber off) {
	Buffer		buf = ReadBuffer(src->heap, blk);
	Page		page;
	ItemId		lp;
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	page = BufferGetPage(buf);
	lp = off <= PageGetMaxOffsetNumber(page) ? PageGetItemId(page, off) : NULL;
	if (lp != NULL && ItemIdIsNormal(lp)) {
		HeapTupleHeader th = (HeapTupleHeader) PageGetItem(page, lp);
		elog(LOG, "sift_col paranoid: (%u,%u) %s unit sb %u gen %llu: tuple xmin %u xmax %u infomask %x ctid (%u,%u); snapshot %u:%u; page all-visible flag %d",
			 blk, off, cu->lane ? "lane" : "stored", cu->sb, cu->seg ? (unsigned long long) cu->seg->entry.gen : 0ULL,
			 HeapTupleHeaderGetRawXmin(th), HeapTupleHeaderGetRawXmax(th), th->t_infomask,
			 ItemPointerGetBlockNumber(&th->t_ctid), ItemPointerGetOffsetNumber(&th->t_ctid), src->snap->xmin, src->snap->xmax, PageIsAllVisible(page));
	}
	else
		elog(LOG, "sift_col paranoid: (%u,%u) %s unit sb %u gen %llu: line pointer %s; snapshot %u:%u; page all-visible flag %d", blk, off,
			 cu->lane ? "lane" : "stored", cu->sb, cu->seg ? (unsigned long long) cu->seg->entry.gen : 0ULL,
			 lp == NULL ? "past the page" : ItemIdIsDead(lp) ? "dead" : ItemIdIsRedirected(lp) ? "redirect" : "unused",
			 src->snap->xmin, src->snap->xmax, PageIsAllVisible(page));
	UnlockReleaseBuffer(buf);
}
#endif

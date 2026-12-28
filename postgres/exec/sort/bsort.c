/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
#include "postgres.h"
#include <sys/mman.h>
#include "access/detoast.h"
#include "access/relation.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_operator_d.h"
#include "utils/pg_locale.h"
#include "executor/nodeSubplan.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "storage/latch.h"
#include "tcop/pquery.h"
#include "tcop/tcopprot.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/formatting.h"
#include "utils/ruleutils.h"
#include "utils/timestamp.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/par/ffi.h"
#include "agg/ext.h"
#include "agg/accumulator.h"
#include "agg/expr/pg.h"
#include "agg/two/ffi.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "core/runtime.h"
#include "postgres/ffi.h"
#include "common/hashfn.h"
#include "core/compat.h"
#include "executor/executor.h"
#include "executor/instrument.h"
#include "executor/nodeNestloop.h"
#include "core/pg.h"
#include "postgres/callbacks/exec.h"
static inline int sift_two_arm_id_attno(const TwoState *st, int a) { return a >= 0 && a < list_length(st->arm_id_attnos) ? list_nth_int(st->arm_id_attnos, a) : 0; }
#undef SIFT_OUT2
#undef SIFT_OUT4
#define SIFT_OUT2(o, a, b) ((o)[0] = (a), (void)((o)[1] = (b)))
#define SIFT_OUT4(o, a, b, c, d) ((o)[0] = (a), (o)[1] = (b), (o)[2] = (c), (void)((o)[3] = (d)))
typedef struct BsTupleCtx {
	MemoryContext cmp_cx;
	TupleDesc desc;
	int nkeys, first, maxatt;
	AttrNumber *attnos;
	SortSupportData *ssup;
	TupleTableSlot *deform;
	bool k0_byval, k0_abbrev, direct, all_byval_rest, *byval;
	uint8 *fast_key;
	uint32 cmp_ops;
} BsTupleCtx;
typedef struct FuseCtx {
	const SiftAggSpec *spec;
	const SiftAggScanSrc *sources, *fact;
	PlanState *arm;
	EState *estate;
	const Plan *arm_plan;
	int eflags;
} FuseCtx;
typedef struct BsFirstKey {
	bool i32_key;
	bool i64_key;
	bool unsigned_key;
	bool reverse;
	bool nulls_first;
	bool abbreviated;
	bool single;
} BsFirstKey;
SiftStatus sift_bsort_tuple_init(MemoryContext mcx, TupleDesc desc, int nk, const int16 *atts, const Oid *ops, const Oid *colls, const bool *nfs, void **out, BsFirstKey *key, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo(mcx);
		BsTupleCtx *tc = palloc0(sizeof(BsTupleCtx));
		tc->cmp_cx = AllocSetContextCreate(mcx, "sift block sort cmp", ALLOCSET_SMALL_SIZES);
		tc->desc = CreateTupleDescCopy(desc);
		tc->nkeys = nk;
		if (nk > 0) {
			SortSupport ss;
			tc->attnos = palloc((Size)nk * sizeof(AttrNumber));
			tc->fast_key = palloc0((Size)nk * sizeof(uint8));
			tc->ssup = palloc0((Size)nk * sizeof(SortSupportData));
			for (int k = 0; k < nk; k++) {
				tc->attnos[k] = atts[k];
				ss = &tc->ssup[k];
				ss->ssup_cxt = mcx;
				ss->ssup_collation = colls ? colls[k] : InvalidOid;
				ss->ssup_nulls_first = nfs && nfs[k];
				ss->ssup_attno = atts[k];
				ss->abbreviate = k == 0;
				PrepareSortSupportFromOrderingOp(ops[k], ss);
				if (((ops[k] == TextLessOperator || ops[k] == 666) &&
					 OidIsValid(ss->ssup_collation) && sift_collate_is_c(ss->ssup_collation)) ||
					ops[k] == ByteaLessOperator || ops[k] == 1959)
					tc->fast_key[k] = 1;
				else if (ops[k] == Float8LessOperator || ops[k] == 674)
					tc->fast_key[k] = 2;
				else if (ops[k] == 622 || ops[k] == 623)
					tc->fast_key[k] = 3;
				else if (ops[k] == 95 || ops[k] == 520)
					tc->fast_key[k] = 4;
				else if (ops[k] == 58 || ops[k] == 59)
					tc->fast_key[k] = 5;
				else if (ops[k] == TextLessOperator || ops[k] == 666)
					tc->fast_key[k] = 6;
				if (ss->ssup_reverse)
					tc->fast_key[k] |= 0x80;
			}
			ss = &tc->ssup[0];
			tc->k0_byval = TupleDescAttr(tc->desc, atts[0] - 1)->attbyval;
			tc->k0_abbrev = ss->abbrev_converter && ss->abbrev_full_comparator;
			if (tc->k0_abbrev || tc->k0_byval) {
				key->i32_key = ss->comparator == ssup_datum_int32_cmp;
				key->i64_key = ss->comparator == ssup_datum_signed_cmp;
				key->unsigned_key = ss->comparator == ssup_datum_unsigned_cmp;
				key->reverse = ss->ssup_reverse;
				key->nulls_first = ss->ssup_nulls_first;
				key->abbreviated = tc->k0_abbrev;
				key->single = nk == 1;
				tc->direct = key->i32_key || key->i64_key || key->unsigned_key;
			}
			tc->first = tc->k0_byval && !tc->k0_abbrev ? 1 : 0;
			tc->byval = palloc(nk * sizeof(bool));
			tc->all_byval_rest = !tc->k0_abbrev;
			for (int k = tc->first; k < nk; k++) {
				tc->maxatt = Max(tc->maxatt, atts[k]);
				tc->byval[k] = TupleDescAttr(tc->desc, atts[k] - 1)->attbyval;
				tc->all_byval_rest &= tc->byval[k];
				if ((tc->fast_key[k] & 0x0F) == 0 && tc->byval[k] && !(k == 0 && tc->k0_abbrev)) {
					if (tc->ssup[k].comparator == ssup_datum_int32_cmp)
						tc->fast_key[k] |= 7;
					else if (tc->ssup[k].comparator == ssup_datum_signed_cmp)
						tc->fast_key[k] |= 8;
					else if (tc->ssup[k].comparator == ssup_datum_unsigned_cmp)
						tc->fast_key[k] |= 9;
				}
			}
			if (tc->maxatt)
				tc->deform = MakeSingleTupleTableSlot(tc->desc, &TTSOpsMinimalTuple);
		}
		MemoryContextSwitchTo(old);
		*out = tc;
	); }
static MinimalTuple bsort_copy_row(BsTupleCtx *tc, TupleTableSlot *slot, uint32 *len_out)
{
	MinimalTuple mt = ExecCopySlotMinimalTuple(slot);
	*len_out = mt->t_len;
	if (tc->maxatt) {
		int n = tc->nkeys - tc->first;
		Size off = MAXALIGN(mt->t_len);
		Datum *keys;
		bool *nulls;
		*len_out = off + n * (sizeof(Datum) + sizeof(bool));
		mt = repalloc(mt, *len_out);
		memset((uint8 *)mt + mt->t_len, 0, off - mt->t_len);
		keys = (Datum *)((uint8 *)mt + off), nulls = (bool *)(keys + n);
		ExecStoreMinimalTuple(mt, tc->deform, false), slot_getsomeattrs(tc->deform, tc->maxatt);
		for (int i = 0; i < n; i++) {
			int k = tc->first + i, att = tc->attnos[k] - 1;
			nulls[i] = tc->deform->tts_isnull[att];
			keys[i] = nulls[i] ? 0 : tc->deform->tts_values[att];
			if (!nulls[i] && !tc->byval[k])
				keys[i] -= PointerGetDatum(mt);
		}
		ExecClearTuple(tc->deform);
	}
	return mt;
}
void sift_apc_bsort_tuple_free(BsTupleCtx *tc) {
	if (tc->deform)
		ExecDropSingleTupleTableSlot(tc->deform);
	FreeTupleDesc(tc->desc);
}
void sift_tgv_store_min_tuple(void *slot, const uint8 *row) { ExecStoreMinimalTuple((MinimalTuple)unconstify(uint8 *, row), (TupleTableSlot *)slot, false); }
void sift_tgv_clear_slot(void *slot) { ExecClearTuple((TupleTableSlot *)slot); }
bool sift_tgv_gpu_built(void) {
#ifdef SIFT_VULKAN
	return true;
#else
	return false;
#endif
}
static inline int bsort_cmp_byval_fast(uint8 kind, Datum x, Datum y)
{
	if (kind == 2) {
		float8 fx = DatumGetFloat8(x), fy = DatumGetFloat8(y);
		if (isnan(fx))
			return isnan(fy) ? 0 : 1;
		if (isnan(fy))
			return -1;
		return (fx > fy) - (fx < fy);
	}
	if (kind == 3) {
		float8 fx = sift_f4_datum_wide(x), fy = sift_f4_datum_wide(y);
		if (isnan(fx))
			return isnan(fy) ? 0 : 1;
		if (isnan(fy))
			return -1;
		return (fx > fy) - (fx < fy);
	}
	if (kind == 4)
		return (DatumGetInt16(x) > DatumGetInt16(y)) - (DatumGetInt16(x) < DatumGetInt16(y));
	return (DatumGetBool(x) > DatumGetBool(y)) - (DatumGetBool(x) < DatumGetBool(y));
}
static inline bool bsort_inline_varlena(const char *p, const char **data, int *len)
{
	if (VARATT_IS_SHORT(p)) {
		*len = VARSIZE_SHORT(p) - VARHDRSZ_SHORT;
		*data = VARDATA_SHORT(p);
		return true;
	}
	if (likely(!VARATT_IS_EXTERNAL(p) && !VARATT_IS_COMPRESSED(p))) {
		*len = VARSIZE_4B(p) - VARHDRSZ;
		*data = VARDATA_4B(p);
		return true;
	}
	return false;
}
static int bsort_tuple_cmp_inner(BsTupleCtx *tc, const uint8 *a, uint64 ak0, bool anull, const uint8 *b, uint64 bk0, bool bnull)
{
	const Datum *ka, *kb;
	const bool *na_vec, *nb_vec;
	int start = tc->direct && (anull || !tc->k0_abbrev) ? 1 : 0;
	int c = 0;
	MemoryContext old = NULL;
	if (tc->nkeys == 0)
		return 0;
	if (start == 0 && tc->k0_byval && !tc->k0_abbrev && !tc->direct) {
		uint8 fk0 = tc->fast_key[0] & 0x0F;
		if (fk0 >= 2 && fk0 <= 5) {
			if (anull || bnull)
				c = ApplySortComparator(0, anull, 0, bnull, &tc->ssup[0]);
			else {
				c = bsort_cmp_byval_fast(fk0, (Datum)ak0, (Datum)bk0);
				if (tc->fast_key[0] & 0x80)
					c = -c;
			}
			if (c != 0)
				return c;
			start = 1;
			if (tc->nkeys == 1)
				return 0;
		}
	}
	ka = (const Datum *)(a + MAXALIGN(((MinimalTuple)a)->t_len));
	kb = (const Datum *)(b + MAXALIGN(((MinimalTuple)b)->t_len));
	na_vec = (const bool *)(ka + (tc->nkeys - tc->first));
	nb_vec = (const bool *)(kb + (tc->nkeys - tc->first));
	if (start == 1 || (tc->direct && tc->k0_abbrev) || (!tc->k0_byval && !tc->k0_abbrev)) {
		for (; start < tc->nkeys; start++) {
			int i = start - tc->first;
			if (unlikely(na_vec[i] || nb_vec[i]))
				c = ApplySortComparator(0, na_vec[i], 0, nb_vec[i], &tc->ssup[start]);
			else {
				Datum x = ka[i], y = kb[i];
				uint8 fraw = tc->fast_key[start];
				uint8 fk = fraw & 0x0F;

				switch (fk) {
					case 1:
					case 6: {
						const char *pa, *pb;
						int nx, ny;
						if (unlikely(!bsort_inline_varlena((const char *)a + x, &pa, &nx) ||
									 !bsort_inline_varlena((const char *)b + y, &pb, &ny)))
							goto slow_path;
						if (fk == 6) {
							if (nx == ny && (nx == 0 || (pa[0] == pb[0] && memcmp(pa, pb, nx) == 0)))
								c = 0;
							else
								goto slow_path;
						} else {
							if (nx > 0 && ny > 0 && (unsigned char)pa[0] != (unsigned char)pb[0])
								c = (int)(unsigned char)pa[0] - (int)(unsigned char)pb[0];
							else {
								int m = Min(nx, ny);
								c = m > 0 ? memcmp(pa, pb, m) : 0;
								if (c == 0)
									c = nx - ny;
							}
						}
						break;
					}
					case 7:
						c = (DatumGetInt32(x) > DatumGetInt32(y)) - (DatumGetInt32(x) < DatumGetInt32(y));
						break;
					case 8:
						c = (DatumGetInt64(x) > DatumGetInt64(y)) - (DatumGetInt64(x) < DatumGetInt64(y));
						break;
					case 9:
						c = (x > y) - (x < y);
						break;
					case 2:
					case 3:
					case 4:
					case 5:
						c = bsort_cmp_byval_fast(fk, x, y);
						break;
					default:
						goto slow_path;
				}
				if (fraw & 0x80)
					c = -c;
			}
			if (c != 0)
				return c;
		}
		return 0;
	}
slow_path:
	if (!tc->direct && (tc->k0_byval || tc->k0_abbrev)) {
		c = ApplySortComparator((Datum)ak0, anull, (Datum)bk0, bnull, &tc->ssup[0]);
		if (c != 0 || (tc->nkeys == 1 && (anull || !tc->k0_abbrev)))
			return c;
		start = anull || !tc->k0_abbrev ? 1 : 0;
	}
	if (!tc->all_byval_rest) {
		if (++tc->cmp_ops % 64 == 0)
			MemoryContextReset(tc->cmp_cx);
		old = MemoryContextSwitchTo(tc->cmp_cx);
	}
	for (int k = start; k < tc->nkeys; k++) {
		int i = k - tc->first;
		bool na = na_vec[i], nb = nb_vec[i];
		Datum da = ka[i], db = kb[i];
		if (!tc->byval[k]) {
			da = PointerGetDatum(a + da);
			db = PointerGetDatum(b + db);
		}
		c = (k == 0 && tc->k0_abbrev) ? ApplySortAbbrevFullComparator(da, na, db, nb, &tc->ssup[0])
									  : ApplySortComparator(da, na, db, nb, &tc->ssup[k]);
		if (c != 0)
			break;
	}
	if (old != NULL)
		MemoryContextSwitchTo(old);
	return c;
}
typedef struct BsSortEntry {
	uint64 k0;
	uint64 off;
	uint32 len_flags;
	uint32 pad;
} BsSortEntry;
typedef struct BsSortCtx {
	BsTupleCtx *tc;
	const uint8 *arena;
	const BsFirstKey *key;
	uint64 cmp_count;
} BsSortCtx;
static inline int bsort_sort_entry_cmp(const BsSortEntry *a, const BsSortEntry *b, BsSortCtx *ctx)
{
	const BsFirstKey *key = ctx->key;
	bool anull = (a->len_flags & UINT32_C(0x80000000)) != 0;
	bool bnull = (b->len_flags & UINT32_C(0x80000000)) != 0;
	int c = 0;
	ctx->cmp_count++;
	if (key->i32_key || key->i64_key || key->unsigned_key) {
		if (anull || bnull) {
			int af = anull ^ key->nulls_first, bf = bnull ^ key->nulls_first;
			c = (af > bf) - (af < bf);
		} else {
			if (key->i32_key)
				c = ((int32)a->k0 > (int32)b->k0) - ((int32)a->k0 < (int32)b->k0);
			else if (key->i64_key)
				c = ((int64)a->k0 > (int64)b->k0) - ((int64)a->k0 < (int64)b->k0);
			else
				c = (a->k0 > b->k0) - (a->k0 < b->k0);
			if (key->reverse)
				c = -c;
		}
		if (c != 0)
			return c;
		if (key->single && (anull || !key->abbreviated))
			return (a->off > b->off) - (a->off < b->off);
	}
	c = bsort_tuple_cmp_inner(ctx->tc, ctx->arena + a->off, a->k0, anull, ctx->arena + b->off, b->k0, bnull);
	return c != 0 ? c : (a->off > b->off) - (a->off < b->off);
}
#define ST_SORT bsort_qsort_tuple_entries
#define ST_ELEMENT_TYPE BsSortEntry
#define ST_COMPARE(a, b, arg) bsort_sort_entry_cmp((a), (b), (arg))
#define ST_COMPARE_ARG_TYPE BsSortCtx
#define ST_CHECK_FOR_INTERRUPTS
#define ST_SCOPE static
#define ST_DEFINE
#include "lib/sort_template.h"
SiftStatus sift_tgv_bsort_tuple_sort(void *tuple_ctx, const uint8 *arena, void *entries, uint64 nrows, const BsFirstKey *key, uint64 *run_comparisons_io, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;
	BsSortCtx ctx = { (BsTupleCtx *)tuple_ctx, arena, key, *run_comparisons_io };
	SIFT_HOST_TRY(err, st) {
		bsort_qsort_tuple_entries((BsSortEntry *)entries, (size_t)nrows, &ctx);
	}
	SIFT_HOST_CATCH();
	*run_comparisons_io = ctx.cmp_count;
	return st;
}
SiftStatus sift_tgv_bsort_tuple_cmp(void *tuple_ctx, const uint8 *a, uint64 ak0, bool anull, const uint8 *b, uint64 bk0, bool bnull, int *cmp_out, SiftErrBuf *err)
{
	SiftStatus st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		*cmp_out = bsort_tuple_cmp_inner((BsTupleCtx *)tuple_ctx, a, ak0, anull, b, bk0, bnull);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_tgv_bsort_put_slot_extract(void *tuple_ctx, void *cx, void *slot_p, uint64 *k0_out, uint32 *flags_out, uint8 **mt_out, uint32 *len_out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		BsTupleCtx *tc = (BsTupleCtx *)tuple_ctx;
		TupleTableSlot *slot = (TupleTableSlot *)slot_p;
		uint64 k0 = 0;
		uint32 flags = 0;
		MemoryContext old;
		MinimalTuple mt;
		if (tc->nkeys > 0 && (tc->k0_byval || tc->k0_abbrev)) {
			bool isnull;
			Datum d = slot_getattr(slot, tc->attnos[0], &isnull);
			if (isnull)
				flags = UINT32_C(0x80000000);
			else if (tc->k0_abbrev) {
				if (++tc->cmp_ops % 64 == 0)
					MemoryContextReset(tc->cmp_cx);
				old = MemoryContextSwitchTo(tc->cmp_cx),
				k0 = (uint64)tc->ssup[0].abbrev_converter(d, &tc->ssup[0]), MemoryContextSwitchTo(old);
			} else
				k0 = (uint64)d;
		}
		old = MemoryContextSwitchTo((MemoryContext)cx);
		mt = bsort_copy_row(tc, slot, len_out);
		MemoryContextSwitchTo(old);
		*k0_out = k0, *flags_out = flags, *mt_out = (uint8 *)mt;
	); }
static Bitmapset * tgv_ints_to_bms(const int *v, int n)
{
	Bitmapset *b = NULL;
	for (int i = 0; i < n; i++)
		b = bms_add_member(b, v[i]);
	return b;
}
static bool tgv_gen_agg_raises(PlannerInfo *r, const Aggref *a, bool rv) {
	const bool bad = rv ? (sift_agg_fuse_expr_may_raise(r, (const Node *)a->args) ||
						   sift_agg_fuse_expr_may_raise(r, (const Node *)a->aggdirectargs) ||
						   sift_agg_fuse_expr_may_raise(r, (const Node *)a->aggfilter))
						: (sift_agg_fuse_virtual_expr_may_raise(r, (const Node *)a->args) ||
						   sift_agg_fuse_virtual_expr_may_raise(r, (const Node *)a->aggdirectargs) ||
						   sift_agg_fuse_virtual_expr_may_raise(r, (const Node *)a->aggfilter));
	if (bad || agg_sort_raises(a->aggorder, a->args) || agg_sort_raises(a->aggdistinct, a->args))
		return true;
	if (a->aggfnoid == F_STRING_AGG_TEXT_TEXT || a->aggfnoid == F_STRING_AGG_BYTEA_BYTEA)
		return false;
	if ((a->aggfnoid == F_PERCENTILE_CONT_FLOAT8_FLOAT8 || a->aggfnoid == F_PERCENTILE_DISC_FLOAT8_ANYELEMENT) && a->aggkind == AGGKIND_ORDERED_SET && list_length(a->aggdirectargs) == 1) {
		const Const *c = linitial(a->aggdirectargs);
		if (IsA(c, Const) && !c->constisnull && c->consttype == FLOAT8OID && !isnan(DatumGetFloat8(c->constvalue)) && DatumGetFloat8(c->constvalue) >= 0.0 && DatumGetFloat8(c->constvalue) <= 1.0)
			return false;
	}
	return agg_aggref_raises(a);
}
SiftStatus sift_fuse_raises(const void **out_p, int64 *out_i, bool *out_b, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PlannerInfo *r = (PlannerInfo *)unconstify(void *, out_p[0]);
		const Node *nd = (const Node *)out_p[1];
		bool bad = false, dr = false;
		if (out_i[0] == 0)
			bad = sift_agg_fuse_expr_may_raise(r, nd);
		else if (out_i[0] == 1)
			bad = sift_agg_fuse_virtual_expr_may_raise(r, nd);
		else if (out_i[0] == 3)
			foreach_node (Aggref, a, (const List *)nd)
				bad |= tgv_gen_agg_raises(r, a, out_b[0]);
		else if (out_i[0] == 4)
			foreach_ptr (List, tq, (const List *)nd) {
				bad |= sift_agg_fuse_expr_may_raise(r, (const Node *)lsecond(tq));
				foreach_ptr (List, ql, (const List *)linitial(tq))
					foreach_ptr (Node, q, ql)
						bad |=
							sift_agg_fuse_virtual_expr_may_raise(r, IsA(q, List) ? linitial((List *)q) : q);
				foreach_ptr (List, al, (const List *)lthird(tq))
					foreach_ptr (Node, q, al)
						bad |=
							sift_agg_fuse_virtual_expr_may_raise(r, IsA(q, List) ? linitial((List *)q) : q);
			} else if (out_i[0] == 5)
			foreach_ptr (Node, q, (const List *)nd)
				bad |= sift_agg_fuse_virtual_expr_may_raise(r, IsA(q, List) ? linitial((List *)q) : q);
		else if (out_i[0] == 6)
			foreach_ptr (List, it, (const List *)nd) {
				if (linitial(it) && agg_planned_virtual_expr_may_raise_opt(r, linitial(it), true))
					bad = true;
				else if (sift_agg_fuse_virtual_expr_may_raise(r, linitial(it)))
					dr = true;
			}
		SIFT_OUT2(out_b, bad, dr);
	); }
SiftStatus sift_fuse_ordering(const void **out_p, int64 *out_i, bool *out_b, uint32 *out_u, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const List *oe = (const List *)out_p[0];
		const Node *ex = out_i[0] < list_length(oe) ? (const Node *)list_nth(oe, (int)out_i[0]) : NULL;
		const Oid ty = ex ? exprType(ex) : (Oid)out_u[1];
		SIFT_OUT2(out_u + 1, OidIsValid(out_u[0]) ? get_opcode(out_u[0]) : InvalidOid, ty);
		out_b[0] = OidIsValid(ty) && agg_type_user_compared(ty);
	); }
SiftStatus sift_fuse_arm(const FuseCtx *cx, bool *out_b, uint32 *out_u, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftAggSpec *s = cx->spec;
		const SiftAggExt *x = s ? s->ext : NULL;
		out_b[0] = OidIsValid(s->relid) && sift_store_ops_for_oid(s->relid, s->is_table) != NULL;
		if (cx->arm) {
			PlanRaiseWalk w = {.estate = cx->arm->state,
							   .planned = cx->arm->state ? cx->arm->state->es_plannedstmt : NULL};
			out_b[1] = sift_agg_fuse_session_dependent(cx->arm);
			out_b[2] = false;
			if (!out_b[1] && !s->may_raise && IsA(cx->arm->plan, CustomScan) && x)
				foreach_ptr (Plan, cp, ((const CustomScan *)cx->arm->plan)->custom_plans)
					out_b[2] |= sift_agg_fuse_plan_may_raise(&w, cp, 0);
			out_b[3] = w.planned != NULL;
			out_u[0] = sift_agg_fuse_cursor_exec(cx->arm->state, cx->eflags) ? 1U : 0U;
		}
	); }
SiftStatus sift_fuse_derived(const FuseCtx *cx, const void **out_p, int64 *out_i, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		const SiftAggSpec *s = cx->spec;
		SiftAggPgItem it;
		SiftAggCol *dst = (SiftAggCol *)unconstify(void *, out_p[0]);
		int n = 0;
		sift_agg_pgexpr_item(s, &s->derive[out_i[0]], &it);
		for (int c = 0; c < it.nin && n < out_i[1]; c++)
			if (it.col[c].src == SAGG_SRC_ATTR && sift_agg_vatt_is_json(it.col[c].attno))
				dst[n++] = sift_agg_spec_vatt_col(s, it.col[c].attno, it.col[c].typid, it.col[c].scale);
		out_i[0] = n;
	); }
SiftStatus sift_fuse_paths(const FuseCtx *cx, const void **out_p, int64 *out_i, bool *out_b, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		const SiftAggSpec *s = cx->spec;
		const int si = (int)out_i[0];
		const SiftStoreOps *ops =
			si < 0 ? sift_store_ops_for_oid(s->relid, s->is_table) : cx->sources[si].ops;
		const bool is_tbl = si < 0 ? s->is_table : (cx->sources[si].index == NULL);
		Relation host = si < 0 ? relation_open(s->relid, AccessShareLock)
							   : (cx->sources[si].index ? cx->sources[si].index : cx->sources[si].heap);
		Bitmapset *f8b = tgv_ints_to_bms((const int *)out_p[0], (int)out_i[1]),
				  *exb = tgv_ints_to_bms((const int *)out_p[1], (int)out_i[2]);
		const bool not_cheap = si < 0 && ops->jsonb && ops->jsonb->paths_plan_cheap &&
							   !ops->jsonb->paths_plan_cheap(host, is_tbl);
		const bool has_f8 = ops->jsonb && ops->jsonb->float8_paths_bounded;
		volatile bool f8_ok = true, ex_ok = true;
		if (!not_cheap) {
			const bool cp = sift_col_plan_begin();
			PG_TRY();
			{
				if (f8b && has_f8)
					f8_ok = ops->jsonb->float8_paths_bounded(host, is_tbl, f8b, 0x1p400);
				if (exb && (!f8b || (has_f8 && f8_ok)))
					ex_ok =
						ops->jsonb && ops->jsonb->paths_exact && ops->jsonb->paths_exact(host, is_tbl, exb);
			}
			PG_FINALLY();
			{
				sift_col_plan_end(cp);
			}
			PG_END_TRY();
		}
		if (si < 0)
			relation_close(host, AccessShareLock);
		bms_free(f8b);
		bms_free(exb);
		SIFT_OUT4(out_b, not_cheap, has_f8, f8_ok, ex_ok);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_fuse_unconditional(const FuseCtx *cx, bool *out_b, uint32 *out_u, SiftErrBuf *err) { SIFT_LEAF_TRY(
		EState *es = cx->arm ? cx->arm->state : cx->estate;
		PlanRaiseWalk w = {
			.estate = es, .planned = es ? es->es_plannedstmt : NULL, .target_mask = (uint8)out_u[0]};
		out_b[0] = w.planned && sift_agg_fuse_plan_exec_unconditional(&w, w.planned->planTree,
																	  cx->arm ? cx->arm->plan : cx->arm_plan,
																	  (uint8)out_u[0], out_b[0]);
	); }
SiftStatus sift_fuse_compatible(const FuseCtx *cx, bool *out_b, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftAggSpec *s = cx->spec;
		const SiftAggExt *x = s ? s->ext : NULL;
		out_b[0] = s->relid == RelationGetRelid(cx->fact->index ? cx->fact->index : cx->fact->heap) &&
				   s->is_table == (cx->fact->index == NULL) && cx->fact->ops->jsonb->recordset_exact &&
				   equal(x->elem_names, cx->fact->spec->ext->elem_names);
	); }
SiftStatus sift_fuse_exact(const FuseCtx *cx, const void **out_p, int64 *out_i, bool *out_b, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftAggSpec *s = cx->spec;
		const SiftAggExt *x = s ? s->ext : NULL;
		Bitmapset *paths = tgv_ints_to_bms((const int *)out_p[0], (int)out_i[0]);
		out_b[0] = cx->fact->ops->jsonb->recordset_exact(cx->fact->index ? cx->fact->index : cx->fact->heap,
														 s->is_table, x->elem.group_leaf, paths);
		bms_free(paths);
	); }
SiftStatus sift_fuse_root(const FuseCtx *cx, const void **out_p) {
	SIFT_OUT2(out_p, cx->estate->es_plannedstmt->planTree, cx->arm_plan->extParam);
	return SIFT_STATUS_OK;
}
SiftStatus sift_fuse_children(const void **out_p, int64 *out_i) {
	const Plan *p = (const Plan *)out_p[0];
	const List *kids = IsA(p, Append)		 ? ((const Append *)p)->appendplans
					   : IsA(p, MergeAppend) ? ((const MergeAppend *)p)->mergeplans
					   : IsA(p, CustomScan)	 ? ((const CustomScan *)p)->custom_plans
											 : NIL;
	SIFT_OUT4(out_p, IsA(p, SubqueryScan) ? ((const SubqueryScan *)p)->subplan : p->lefttree,
			  IsA(p, SubqueryScan) ? p->lefttree
			  : IsA(p, NestLoop)   ? NULL
								   : p->righttree,
			  kids, p->initPlan);
	SIFT_OUT2(out_i, list_length(p->initPlan), list_length(kids));
	return SIFT_STATUS_OK;
}
SiftStatus sift_fuse_params(const void **out_p, int64 *out_i, bool *out_b)
{
	uint32 *dst = (uint32 *)unconstify(void *, out_p[1]);
	int skip = (int)out_i[0], cap = (int)out_i[1], got = 0, seen = 0, m = -1;
	if (out_b[0]) {
		foreach_int(pid, (const List *)out_p[0]) if (seen++ >= skip && got < cap) dst[got++] = (uint32)pid;
	} else
		while ((m = bms_next_member((const Bitmapset *)out_p[0], m)) >= 0)
			if (seen++ >= skip && got < cap)
				dst[got++] = (uint32)m;
	out_b[0] = seen > skip + got;
	out_i[0] = got;
	return SIFT_STATUS_OK;
}
SiftStatus sift_fuse_subplan(const FuseCtx *cx, const void **out_p, int64 *out_i, bool *out_b) {
	const SubPlan *sp = list_nth_node(SubPlan, (const List *)out_p[0], (int)out_i[0]);
	const PlannedStmt *pl = cx->estate->es_plannedstmt;
	const Plan *sub =
		!sp->parParam && !sp->args && sp->plan_id >= 1 && sp->plan_id <= list_length(pl->subplans)
			? list_nth(pl->subplans, sp->plan_id - 1)
			: NULL;
	out_b[0] = sub != NULL;
	SIFT_OUT2(out_p, sub ? sub->extParam : NULL, sub ? sp->setParam : NIL);
	return SIFT_STATUS_OK;
}
SiftStatus sift_fuse_source(const void **out_p) {
	out_p[0] = ((const SiftAggScanSrc *)out_p[0])->spec;
	return SIFT_STATUS_OK;
}
SiftStatus sift_fuse_flags(const FuseCtx *cx, bool *out_b) {
	SIFT_OUT2(out_b, cx->arm_plan && cx->arm_plan->extParam, cx->estate && cx->estate->es_plannedstmt);
	return SIFT_STATUS_OK;
}
SiftStatus sift_fuse_item(const void **out_p, int64 *out_i) {
	out_p[0] = list_nth((const List *)out_p[0], (int)out_i[0]);
	return SIFT_STATUS_OK;
}
typedef struct CohortPrepReq {
	TwoState *st;
	SiftTwoSharedArm *sarms;
	TwoFold *fold;
	TwoHash *hash;
	SiftTwoCoverage *cov;
	SiftTwoExtPlan *plans;
	SiftAggState *ist0, *ist_a;
	CustomScanState *css_a;
	int arm, idx, pair_a0, pair_a1;
	bool disj, cohort_stream_ok, has_pair, share_star, fold_was_null;
} CohortPrepReq;
void sift_cohort_bind(const TwoState *ts, int arm, TwoHash *hash, SiftTwoExtPlan *plan) {
	plan->spine_hash = hash;
	plan->arm_desc = ExecGetResultType(list_nth(ts->arms, arm));
}
const SiftTwoExtPlan * sift_cohort_plan(const SiftTwoExtPlan *plans, int arm) { return &plans[arm]; }
int sift_cohort_dead_dim(const SiftTwoExtPlan *plan, bool *lookup) {
	*lookup = OidIsValid(plan->dead_lookup.plan.lookup_relid);
	return plan->dead_left_dim;
}
bool sift_cohort_skip(const SiftAggState *state, int dim) { return agg_lookup_skip_unsafe(list_nth(state->css.custom_ps, dim), state->spec->ext->dim[dim].probed, NULL); }
bool sift_cohort_distinct(const SiftAggState *lead, const SiftAggState *state, const SiftTwoExtPlan *plan) { return state->sources[0].ops->jsonb->two_lookup_distinct_ok(lead->star, plan); }
bool sift_cohort_append(TwoState *ts, int index, List **arms, List **ids) {
	PlanState *arm = list_nth(ts->arms, index);
	int id = sift_two_arm_id_attno(ts, index);
	if (id <= 0 || sift_two_fold_arm_projection_raises(arm))
		return false;
	if (*arms && !sift_two_stream_can_add(*arms, *ids, arm, id, ts->gcx))
		return false;
	*arms = lappend(*arms, arm);
	*ids = lappend_int(*ids, id);
	return true;
}
TwoFold * sift_cohort_prepare(CohortPrepReq *r, MemoryContext *inner, uint64 *grans) {
	TwoState *ts = r->st;
	SiftAggSpec *os =
		r->disj ? sift_two_fold_outer_spec(ts->spec, &r->plans[r->arm],
										   ts->ndims == 1 && ts->dim_kind[0] == TWO_DIM_SPINE_LEFT, ts->gcx)
				: ts->spec;
	TwoFold *af;
	MemoryContext icx;
	if (r->hash)
		sift_cohort_bind(ts, r->arm, r->hash, &r->plans[r->arm]);
	if (r->disj)
		af = sift_two_fold_new(os, ts->inputs, ts->fold_cx, ts->gcx,
							   ts->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
	else {
		if (!r->fold)
			r->fold = sift_two_open_fold(ts);
		if (r->cohort_stream_ok && r->plans[r->arm].base.rewrite_dist_id != 0)
			sift_two_fold_add_dist_pieces(r->fold, r->plans[r->arm].base.rewrite_dist_id);
		else if (r->has_pair && (r->arm == r->pair_a0 || r->arm == r->pair_a1))
			sift_two_fold_add_dist_pieces(r->fold, r->plans[r->pair_a0].base.rewrite_dist_id |
													   r->plans[r->pair_a1].base.rewrite_dist_id);
		af = r->fold;
	}
	icx = sift_mem_allocset_create(ts->gcx, "sift agg two shared inner");
	r->sarms[r->idx] = (SiftTwoSharedArm){
		.outer_spec = os,
		.outer_group = sift_two_fold_group(af),
		.plan = &r->plans[r->arm].base,
		.inner_spec = r->ist_a->sources[0].spec,
		.inner_group = sift_agg_group_new(r->ist_a->sources[0].spec, icx, r->css_a->ss.ss_ScanTupleSlot->tts_tupleDescriptor),
		.stats = &r->ist_a->stats,
		.star = r->share_star ? r->ist0->star : r->ist_a->star,
		.cov = r->cov,
		.allow_bail = r->fold_was_null,
		.allow_partial = r->cohort_stream_ok};
	*inner = icx;
	*grans = r->ist_a->stats.grans_preagg;
	return af;
}
TwoFold * sift_cohort_stream(TwoState *ts, List *arms, List *ids, TwoHash *hash, TwoFold *fold, const SiftTwoCoverage *cov) {
	return sift_two_stream_cov(
		ts->spec, ts->inputs, arms, ids, hash ? linitial(ts->dims) : NIL, NULL, ts->fold_cx, ts->hash_cx,
		ts->gcx, ts->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, hash, fold, cov, &ts->streamed);
}
static const struct config_enum_entry gpu_mode_options[] = {
	{"off", SIFT_GPU_OFF, false}, {"auto", SIFT_GPU_AUTO, false}, {"on", SIFT_GPU_ON, false},
	{"true", SIFT_GPU_ON, true},  {"false", SIFT_GPU_OFF, true},  {NULL, 0, false}};
int sift_gpu_mode = SIFT_GPU_OFF, sift_gpu_min_rows = 1000000, sift_gpu_cache_mb = 256;
char *sift_gpu_device = NULL;
void sift_agg_define_gucs(void) {
	DefineCustomBoolVariable(
		"sift.enable_agg", "Enables aggregate pushdown into sift_col column indexes (Custom Scan (SiftAgg)).",
		NULL, &sift_enable_agg, true, PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.agg_exact_float",
							 "Adds float8 values in the order of the rows, in one process, instead of the "
							 "order of the vector kernels, so that a sum repeats to the last bit.",
							 NULL, &sift_agg_exact_float, false, PGC_USERSET, 0, NULL, NULL, NULL);
#ifdef SIFT_TESTING
	DefineCustomBoolVariable("sift.enable_dim_cache",
							 "Caches journal-validated aggregate lookup dimensions across statements.", NULL,
							 &sift_enable_dim_cache, true, PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.agg_force",
							 "A diagnostic: takes the aggregate scan wherever one is possible, whatever the "
							 "plans cost (an arm that is refused for its shape stays refused).",
							 "The scan is priced at a millionth of its cost (the paths with workers and "
							 "without keep their order) and the inline plan of a shared CTE is kept when it "
							 "has a scan, to time the plan the cost model refused.",
							 &sift_agg_force, false, PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
#endif
}
void sift_gpu_agg_init_gucs(void) {
	DefineCustomEnumVariable(
		"sift.gpu",
		"Runs aggregates and top-N scans on a Vulkan device: off, auto (when it is cheaper) or on.",
		"A build without Vulkan (make VULKAN=1) runs on the CPU.", &sift_gpu_mode, SIFT_GPU_OFF,
		gpu_mode_options, PGC_SUSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable(
		"sift.gpu_min_rows",
		"Rows below which sift.gpu = auto runs on the CPU without asking what the device would cost.", NULL,
		&sift_gpu_min_rows, 1000000, 0, INT_MAX, PGC_SUSET, 0, NULL, NULL, NULL);
	DefineCustomStringVariable("sift.gpu_device",
							   "The Vulkan device sift.gpu uses: its index, a PCI bus and device (BB:DD), or "
							   "a part of its name. Empty: the best one.",
							   NULL, &sift_gpu_device, "", PGC_SUSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.gpu_cache_mb",
							"Device memory, in MB, for the decoded column chunks that stay on the Vulkan "
							"device between queries (shared by the server).",
							NULL, &sift_gpu_cache_mb, 256, 16, 1 << 20, PGC_SUSET, GUC_UNIT_MB, NULL, NULL,
							NULL);
}
typedef struct KeyedDimShm {
	dsa_handle area_handle;
	int tranche;
	pg_atomic_uint64 next_gen, expr_epoch, type_epoch, scope_tick;
	LWLock scope_lock;
	uint64 scopes_raw[(64U * 8U * 144U) / sizeof(uint64)];
	SiftShmDHashCtrl probes;
} KeyedDimShm;
static KeyedDimShm *keyed_shm_ctrl = NULL;
static SiftShmDHashLocal keyed_probes_loc;
static void keyed_init(SIFT_DSM_INIT_ARGS) {
	KeyedDimShm *s = (KeyedDimShm *)TYPEALIGN(PG_CACHE_LINE_SIZE, ptr);
	memset(s, 0, sizeof(*s));
	s->area_handle = DSA_HANDLE_INVALID;
	s->tranche = sift_tranche_new("SiftKeyedDim");
	pg_atomic_init_u64(&s->expr_epoch, 1);
	pg_atomic_init_u64(&s->type_epoch, 1);
	LWLockInitialize(&s->scope_lock, s->tranche);
	sift_shm_dhash_ctrl_init(&s->probes, s->tranche, 32U, 520U);
}
static bool keyed_attach(bool create)
{
	bool fresh;
	if (!keyed_shm_ctrl) {
		void *raw =
			sift_dsm_try_warm("sift_keyed_dim_1", sizeof(KeyedDimShm) + PG_CACHE_LINE_SIZE, keyed_init, true);
		if (!raw)
			return false;
		keyed_shm_ctrl = (KeyedDimShm *)TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
		sift_tranche_register(keyed_shm_ctrl->tranche, "SiftKeyedDim");
	}
	fresh = !keyed_probes_loc.area;
	if (!sift_shm_dhash_attach(&keyed_probes_loc, &keyed_shm_ctrl->probes, create, "sift cache keyed dim probes"))
		return false;
	if (fresh) {
		LWLockAcquire(&keyed_shm_ctrl->probes.dsa.lock, LW_EXCLUSIVE);
		if (keyed_shm_ctrl->area_handle == DSA_HANDLE_INVALID)
			keyed_shm_ctrl->area_handle = keyed_shm_ctrl->probes.dsa.handle;
		LWLockRelease(&keyed_shm_ctrl->probes.dsa.lock);
	}
	return true;
}
SiftStatus sift_keyed_attach(bool create, bool *attached, SiftErrBuf *err) { SIFT_LEAF_TRY(*attached = keyed_attach(create)); }
SiftShmDHashLocal * sift_keyed_probes(void) { return &keyed_probes_loc; }
SiftStatus sift_keyed_size(uint64 *bytes, SiftErrBuf *err) { SIFT_LEAF_TRY(*bytes = keyed_probes_loc.area ? dsa_get_total_size(keyed_probes_loc.area) : 0); }
bool sift_keyed_epochs(uint64 *expr, uint64 *type) {
	if (!keyed_shm_ctrl || !keyed_probes_loc.area)
		return false;
	*expr = pg_atomic_read_u64(&keyed_shm_ctrl->expr_epoch);
	*type = pg_atomic_read_u64(&keyed_shm_ctrl->type_epoch);
	return true;
}
void sift_keyed_bump_expr(void) {
	if (keyed_shm_ctrl)
		pg_atomic_fetch_add_u64(&keyed_shm_ctrl->expr_epoch, 1);
}
void sift_keyed_bump_type(void) {
	if (keyed_shm_ctrl)
		pg_atomic_fetch_add_u64(&keyed_shm_ctrl->type_epoch, 1);
}
SiftStatus sift_keyed_scope_lock(uint32 set, bool exclusive, void **ways, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		LWLockAcquire(&keyed_shm_ctrl->scope_lock, exclusive ? LW_EXCLUSIVE : LW_SHARED);
		*ways = (char *)keyed_shm_ctrl->scopes_raw + (Size)set * 8 * 144;
	); }
void sift_keyed_scope_unlock(void) { LWLockRelease(&keyed_shm_ctrl->scope_lock); }
void sift_keyed_generation(uint64 *generation, uint64 *tick) {
	*generation = pg_atomic_add_fetch_u64(&keyed_shm_ctrl->next_gen, 1);
	*tick = pg_atomic_add_fetch_u64(&keyed_shm_ctrl->scope_tick, 1);
}
SiftStatus sift_keyed_start(PlanState *ps, PlanState *const *wrappers, Size count, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		for (Size i = 0; i < count; i++)
			if (wrappers[i]->instrument)
				InstrStartNode(wrappers[i]->instrument);
		if (ps->instrument)
			InstrStartNode(ps->instrument);
	); }
SiftStatus sift_keyed_outer(PlanState *ps, TupleTableSlot *hit, TupleTableSlot **outer, TupleTableSlot **empty, SiftErrBuf *err) { SIFT_LEAF_TRY(
		CHECK_FOR_INTERRUPTS();
		ResetExprContext(ps->ps_ExprContext);
		ExecClearTuple(hit);
		*outer = ExecProcNode(outerPlanState(ps));
		ps->ps_ExprContext->ecxt_outertuple = *outer;
		*empty = ((NestLoopState *)ps)->nl_NullInnerTupleSlot;
	); }
SiftStatus sift_keyed_project(PlanState *loop, PlanState *const *wrappers, Size count, TupleTableSlot **slot, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		for (Size i = 0; i <= count; i++) {
			PlanState *ps = i == 0 ? loop : wrappers[i - 1];
			if (i != 0)
				ResetExprContext(ps->ps_ExprContext);
			if (!TupIsNull(*slot)) {
				if (i == 0)
					ps->ps_ExprContext->ecxt_innertuple = *slot;
				else
					ps->ps_ExprContext->ecxt_scantuple = *slot;
				if (ps->ps_ProjInfo)
					*slot = ExecProject(ps->ps_ProjInfo);
			}
			if (ps->instrument)
				InstrStopNode(ps->instrument, TupIsNull(*slot) ? 0.0 : 1.0);
		}
	); }
typedef struct KeyedProbe {
	MinimalTuple key, row;
} KeyedProbe;
static uint32 keyed_hash(const void *k, Size sz)
{
	return hash_bytes((const unsigned char *)*(MinimalTuple const *)k, (*(MinimalTuple const *)k)->t_len);
}
static int keyed_cmp(const void *a, const void *b, Size sz)
{
	const MinimalTuple l = *(MinimalTuple const *)a, r = *(MinimalTuple const *)b;
	return l->t_len != r->t_len || memcmp(l, r, l->t_len) != 0;
}
static MinimalTuple keyed_tuple(TupleTableSlot *s)
{
	TupleDesc d = s->tts_tupleDescriptor;
	Datum *v = palloc_array(Datum, d->natts);
	for (int i = 0; i < d->natts; i++)
		v[i] = !s->tts_isnull[i] && TupleDescAttr(d, i)->attlen == -1
				   ? PointerGetDatum(PG_DETOAST_DATUM(s->tts_values[i]))
				   : s->tts_values[i];
	return sift_form_minimal_tuple(d, v, s->tts_isnull);
}
SiftStatus sift_keyed_slots(List *params, PlanState *inner, TupleTableSlot **key, TupleTableSlot **hit, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool fixed;
		const TupleTableSlotOps *ops = ExecGetResultSlotOps(inner, &fixed);
		TupleDesc desc = CreateTemplateTupleDesc(list_length(params));
		int i = 0;
		*hit = MakeSingleTupleTableSlot(CreateTupleDescCopy(ExecGetResultType(inner)),
										ops ? ops : &TTSOpsVirtual);
		foreach_node(NestLoopParam, param, params) {
			Var *v = param->paramval;
			TupleDescInitEntry(desc, ++i, NULL, v->vartype, v->vartypmod, 0);
		}
		sift_tupdesc_finalize(desc);
		*key = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	); }
SiftStatus sift_keyed_table(MemoryContext ctx, HTAB **table, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		HASHCTL ctl = {.keysize = sizeof(MinimalTuple),
					   .entrysize = sizeof(KeyedProbe),
					   .hash = keyed_hash,
					   .match = keyed_cmp,
					   .hcxt = ctx};
		*table = hash_create("sift keyed dimension probes", 32, &ctl,
							 HASH_ELEM | HASH_FUNCTION | HASH_COMPARE | HASH_CONTEXT);
	); }
SiftStatus sift_keyed_find(HTAB *table, const uint8 *bytes, TupleTableSlot *slot, bool *found, TupleTableSlot **result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MinimalTuple key = (MinimalTuple)bytes;
		KeyedProbe *probe = hash_search(table, &key, HASH_FIND, NULL);
		*found = probe != NULL;
		*result = NULL;
		if (probe && probe->row) {
			ExecForceStoreMinimalTuple(probe->row, slot, false);
			*result = slot;
		}
	); }
SiftStatus sift_keyed_insert(HTAB *table, MemoryContext ctx, const uint8 *bytes, uint32 len, const uint8 *row, uint32 size, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		MinimalTuple key = (MinimalTuple)bytes;
		KeyedProbe *probe = hash_search(table, &key, HASH_ENTER, NULL);
		probe->key = memcpy(MemoryContextAlloc(ctx, len), bytes, len);
		probe->row = row ? memcpy(MemoryContextAlloc(ctx, size), row, size) : NULL;
	); }
SiftStatus sift_keyed_build(PlanState *loop, TupleTableSlot *outer, TupleTableSlot *key, MemoryContext scratch, const uint8 **bytes, uint32 *len, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const NestLoop *plan = (const NestLoop *)loop->plan;
		int i = 0;
		MemoryContext old;
		MinimalTuple tuple;
		MemoryContextReset(scratch);
		foreach_node(NestLoopParam, param, plan->nestParams) {
			key->tts_values[i] = slot_getattr(outer, param->paramval->varattno, &key->tts_isnull[i]);
			i++;
		}
		old = MemoryContextSwitchTo(scratch);
		tuple = keyed_tuple(key);
		MemoryContextSwitchTo(old);
		*bytes = (const uint8 *)tuple;
		*len = tuple->t_len;
	); }
SiftStatus sift_keyed_restore(MemoryContext scratch, const uint8 *bytes, uint32 len, TupleTableSlot *slot, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(ExecForceStoreMinimalTuple(memcpy(MemoryContextAlloc(scratch, len), bytes, len), slot, false));
}
SiftStatus sift_keyed_rescan(PlanState *loop, PlanState *inner, TupleTableSlot *key, TupleTableSlot **result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const NestLoop *plan = (const NestLoop *)loop->plan;
		int i = 0;
		foreach_node(NestLoopParam, param, plan->nestParams) {
			int id = param->paramno;
			inner->state->es_param_exec_vals[id] =
				(ParamExecData){.value = key->tts_values[i], .isnull = key->tts_isnull[i]};
			inner->chgParam = bms_add_member(inner->chgParam, id);
			i++;
		}
		ExecReScan(inner);
		*result = ExecProcNode(inner);
	); }
SiftStatus sift_keyed_flatten(TupleTableSlot *slot, MemoryContext scratch, const uint8 **bytes, uint32 *len, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo(scratch);
		MinimalTuple tuple;
		slot_getallattrs(slot);
		tuple = keyed_tuple(slot);
		MemoryContextSwitchTo(old);
		*bytes = (const uint8 *)tuple;
		*len = tuple->t_len;
	); }

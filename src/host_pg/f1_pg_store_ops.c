/*
 * src/host_pg/f1_pg_store_ops.c - PostgreSQL store_ops host hooks for Format 1.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "catalog/pg_class_d.h"
#include "common/int.h"
#include "utils/float.h"
#include "agg/agg.h"
#include "agg/batch_source.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/star/run.h"
#include "agg/unnest/unnest.h"
#include "col/am/preds.h"
#include "col/arr_img.h"
#include "col/col.h"
#include "col/source_fold.h"
#include "col/f1/reader.h"
#include "col/f1/store_ops.h"
#include "col/f1/store_src.h"
#include "core/opclass.h"
#include "core/store/ops.h"
#include "table/f1/rel.h"
#include "col/f1/setsum.h"
#include "core/maint/maint.h"
#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "core/worker.h"
#include "utils/timestamp.h"
#include "datatype/timestamp.h"
#include "postmaster/bgworker.h"
#include "storage/ipc.h"
#include "storage/spin.h"
#include "tcop/tcopprot.h"
typedef struct F1ParScan {
	const struct SiftAggSpec *spec;
	Relation heap;
	Relation index;
	ScanKey keys;
	int nkeys;
	const struct SiftStoreQuals *quals;
	Snapshot snap;
	struct SiftAggScanStats *stats;
	struct SiftAggStarRun *star;
	void (*emit)(void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
	void *emit_arg;
	MemoryContext cx;
	const void *view;
	SiftSrcFold *fold;
	SiftAggSource *src;
	SiftF1Scan key_scan;
	SiftF1UnitSink *cube;
} F1ParScan;
typedef struct F1Morsel {
	const F1ParScan *s;
	SiftF1Range range;
	const SiftF1UnitSink *cube;
} F1Morsel;
typedef struct F1Open {
	MemoryContext cx;
	Snapshot snap;
	const SiftF1Scan *scan;
	const SiftF1UnitSink *cube;
} F1Open;
typedef struct SrcKeys {
	const SiftF1Src *s;
	const SiftSrcBound *bound;
	int nbound;
} SrcKeys;
extern SiftStatus sift_rs_f1_schema(Oid relid, bool is_table, SiftStoreSchema *out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_stats(Oid relid, bool is_table, SiftStoreStats *out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_next(SiftAggSource *base, SiftAggBatch *out, bool *got_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_granules(SiftAggSource *base, SiftAggGranCounts *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_close(SiftAggSource *base, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted, SiftAggSource **out, SiftErrBuf *err);
extern void sift_f1_source_range(SiftAggSource *base, const SiftF1Range *range, const SiftF1UnitSink *cube);
extern bool sift_f1_src_fetch(SiftAggSource *base, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull);
extern SiftAggSource *sift_f1_source_open(MemoryContext parent, Snapshot snap, const SiftAggInput *in, const SiftAggVexpr *quals, const SiftF1Scan *scan);
extern const SiftStoreParOps sift_f1_par_ops;
extern const SiftZoneOps sift_f1_zone_ops;
static const SiftStoreOps f1_store_ops;
static bool f1_next_tramp(SiftAggSource *base, SiftAggBatch *out);
static void f1_granules_tramp(SiftAggSource *base, SiftAggGranCounts *out);
static void f1_close_tramp(SiftAggSource *base);
static SiftAggSource *open_morsel_cb(void *arg, const SiftAggInput *in, const SiftAggVexpr *quals, const struct SiftAggBq *texts) {
	const F1Morsel *m = arg;
	SiftF1Scan scan = m->s->key_scan;
	scan.range = &m->range;
	scan.texts = texts;
	scan.cube = m->cube;
	scan = sift_f1_spec_scan(&scan, m->s->spec);
	return sift_f1_source_open(m->s->cx, m->s->snap, in, quals, &scan);
}
static SiftAggSource *open_zone_cb(void *arg, const SiftAggInput *in, const SiftAggVexpr *quals, const struct SiftAggBq *texts) {
	const F1Open *o = arg;
	SiftF1Scan scan = o->scan != NULL ? *o->scan : (SiftF1Scan){0};
	scan.cube = o->cube;
	scan.texts = texts;
	return sift_f1_source_open(o->cx, o->snap, in, quals, &scan);
}
static int cmp_i64(const void *a, const void *b) {
	return pg_cmp_s64(*(const int64 *) a, *(const int64 *) b);
}
static bool lane_entry_pg(const SiftColPred *p, SiftSrcPrune *out) {
	const int64 v = p->nvals > 0 ? p->vals[0].v.i : 0;
	*out = (SiftSrcPrune){.leaf = p->col, .lo = PG_INT64_MIN, .hi = PG_INT64_MAX};
	switch (p->op) {
	case SIFT_COLOP_LE:
		out->hi = v;
		return true;
	case SIFT_COLOP_GE:
		out->lo = v;
		return true;
	case SIFT_COLOP_LT:
		return !pg_sub_s64_overflow(v, 1, &out->hi);
	case SIFT_COLOP_GT:
		return !pg_add_s64_overflow(v, 1, &out->lo);
	case SIFT_COLOP_EQ:
		out->lo = out->hi = v;
		return true;
	case SIFT_COLOP_IN: {
		int64 *set = palloc(p->nvals * sizeof(int64)); /* check-memory: allow bounded by unit, granule, plan, or directory size */
		for (int i = 0; i < p->nvals; i++)
			set[i] = p->vals[i].v.i;
		qsort(set, p->nvals, sizeof(int64), cmp_i64);
		*out = (SiftSrcPrune){.leaf = p->col, .lo = set[0], .hi = set[p->nvals - 1], .nvals = p->nvals, .vals = set};
		return p->nvals > 0;
	}
	default:
		return false;
	}
}
static bool shape_ways_pg(Relation index, const SiftSrcLayout *lay, const Node *q, List **ways) {
	const SiftSrcLeaf *l;
	const SiftColDef *def;
	const Var *v;
	Datum *vals;
	Oid opno;
	int nvals, col = -1, shop;
	if (is_orclause(q)) {
		foreach_ptr (Node, arm, ((const BoolExpr *) q)->args)
			if (!shape_ways_pg(index, lay, arm, ways))
				return false;
		return true;
	}
	if ((v = sift_col_or_consts(q, &opno, &vals, &nvals)) == NULL || nvals == 0)
		return false;
	for (int i = 0; i < index->rd_index->indnatts; i++)
		if (index->rd_index->indkey.values[i] == v->varattno) {
			col = i;
			break;
		}
	if (col < 0 || (l = sift_f1_att_leaf(lay, col + 1)) == NULL || l->shape == 0)
		return false;
	def = &sift_col_index_defs(index)->cols[l->id];
	if ((shop = sift_col_shape_op(def, get_op_opfamily_strategy(opno, index->rd_opfamily[col]))) == 0)
		return false;
	for (int i = 0; i < nvals; i++) {
		const SiftColPred *alt[2];
		SiftColWTest t;
		int npred[2];
		sift_col_shape_test(def, v->vartype, shop, vals[i], CurrentMemoryContext, &t);
		for (int a = 0, nalt = sift_colw_alts(&t, alt, npred); a < nalt; a++) {
			SiftSrcPrune *ands = palloc(npred[a] * sizeof(SiftSrcPrune)), *way = palloc_object(SiftSrcPrune);
			int k = 0;
			for (int j = 0; j < npred[a]; j++)
				k += lane_entry_pg(&alt[a][j], &ands[k]);
			*way = k == 1 ? ands[0] : (SiftSrcPrune){.nkids = k, .kids = ands};
			*ways = lappend(*ways, way);
			if (k == 0)
				return false;
		}
	}
	return true;
}
static bool bound_keys_cb(int leaf, const void *arg, int64 *lo, int64 *hi, bool *null) {
	const SrcKeys *k = arg;
	bool found = false;
	*lo = PG_INT64_MIN;
	*hi = PG_INT64_MAX;
	*null = false;
	for (int i = 0; i < k->nbound; i++) {
		const SiftSrcLeaf *l = k->s->col_leaf[k->bound[i].slot];
		if (l == NULL || l->id != leaf || l->wide || (l->vtype != SCV_I32 && l->vtype != SCV_I64))
			continue;
		*lo = k->bound[i].has_lo ? Max(*lo, k->bound[i].lo) : *lo;
		*hi = k->bound[i].has_hi ? Min(*hi, k->bound[i].hi) : *hi;
		found = true;
	}
	return found;
}
SiftStatus r3_a_srcfold_bounds_try(const SiftAggVexpr *quals, SiftSrcBound *bound, int *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_srcfold_bounds(quals, bound));
}
SiftStatus r3_a_srcfold_range_try(const SiftAggVexpr *quals, int set, int idx, SiftSrcBound *bd, int *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_srcfold_range(quals, set, idx, bd));
}
SiftStatus r3_a_rd_nsb_try(const SiftF1ReaderOps *rd, void *src, uint32 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = rd->nsb(src));
}
SiftStatus r3_a_rd_begin_try(const SiftF1ReaderOps *rd, void *src, uint32 sb_lo, uint32 sb_hi, const SiftSrcPrune *prune, int nprune, SiftErrBuf *err) {
	CF_TRY(err, rd->begin(src, sb_lo, sb_hi, prune, nprune));
}
SiftStatus r3_a_rd_filter_types_try(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, int leaf, uint32 types, uint64 *bits, bool *known, SiftErrBuf *err) {
	CF_TRY(err, rd->filter_types(src, unit, leaf, types, bits, known));
}
int r3_a_list_length(const List *l) {
	return list_length(l);
}
void *r3_a_list_nth(const List *l, int i) {
	return list_nth(l, i);
}
SiftStatus r3_a_list_path_prefix_eq_try(const List *path, const List *lpath, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = equal(list_copy_head(path, list_length(path) - 1), lpath));
}
const char *r3_a_list_last_str(const List *path) {
	return strVal(llast(path));
}
Datum r3_a_const_val(const Const *c) {
	return c->constvalue;
}
int r3_a_agg_json_float_int(Oid typid, double f, Datum *d) {
	return (int) sift_agg_json_float_int(typid, f, d);
}
bool r3_a_f8_exact_int(double f) {
	return sift_f8_exact_int(f);
}
SiftStatus r3_a_member_payload_try(Datum doc, const List *path, MemoryContext cx, const char **pay, uint32 *plen, bool *out, SiftErrBuf *err) {
	CF_TRY(err,
		Jsonb *jb = DatumGetJsonbP(doc);
		*out = sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), path, cx, pay, plen);
	);
}
SiftStatus r3_a_agg_json_exc_read_try(Oid typid, bool jsonb_cast, const char *pay, uint32 plen, MemoryContext cx, SiftAggJsonValue *v, int *out, SiftErrBuf *err) {
	CF_TRY(err, *out = (int) sift_agg_json_exception_read(typid, jsonb_cast, pay, plen, cx, v));
}
SiftStatus r3_a_agg_json_exc_raise_try(Oid typid, bool jsonb_cast, const char *pay, uint32 plen, MemoryContext cx, SiftErrBuf *err) {
	CF_TRY(err, sift_agg_json_exception_raise(typid, jsonb_cast, pay, plen, cx));
}
const SiftF1ReaderOps *r3_a_f1_idx_reader_ptr(void) {
	return &sift_f1_idx_reader;
}
const SiftF1ReaderOps *r3_a_f1_tbl_reader_ptr(void) {
	return &sift_f1_tbl_reader;
}
SiftStatus r3_a_rd_open_try(const SiftF1ReaderOps *rd, Relation heap, Relation index, Snapshot snap, MemoryContext cx, const void *view, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = rd->open(heap, index, snap, cx, view));
}
Size r3_a_rd_view_size(const SiftF1ReaderOps *rd, void *src) {
	return rd->view_size(src);
}
SiftStatus r3_a_rd_view_export_try(const SiftF1ReaderOps *rd, void *src, void *buf, SiftErrBuf *err) {
	CF_TRY(err, rd->view_export(src, buf));
}
SiftStatus r3_a_rd_close_try(const SiftF1ReaderOps *rd, void *src, SiftErrBuf *err) {
	CF_TRY(err, rd->close(src));
}
bool r3_a_rd_has_zone(const SiftF1ReaderOps *rd) {
	return rd->zone != NULL;
}
SiftStatus r3_a_rd_next_try(const SiftF1ReaderOps *rd, void *src, SiftSrcUnit *unit, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = rd->next(src, unit));
}
SiftStatus r3_a_rd_zone_try(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, int leaf, SiftSrcZone *z, SiftErrBuf *err) {
	CF_TRY(err, rd->zone(src, unit, leaf, z));
}
SiftStatus r3_a_rd_layout_try(const SiftF1ReaderOps *rd, Relation rel, const SiftSrcLayout **out, SiftErrBuf *err) {
	CF_TRY(err, *out = rd->layout(rel));
}
SiftStatus r3_a_rd_stats_try(const SiftF1ReaderOps *rd, Relation rel, SiftSrcStats *st_out, SiftErrBuf *err) {
	CF_TRY(err, rd->stats(rel, st_out));
}
SiftStatus r3_a_rd_pruned_try(const SiftF1ReaderOps *rd, void *src, SiftAggGranCounts *out, SiftErrBuf *err) {
	CF_TRY(err, rd->pruned(src, out));
}
void r3_a_rd_super(const SiftF1ReaderOps *rd, void *src, bool on) {
	if (rd->super != NULL)
		rd->super(src, on);
}
SiftStatus r3_a_rd_split_try(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, SiftErrBuf *err) {
	CF_TRY(err, rd->split(src, unit));
}
SiftStatus r3_a_rd_vet_needed_try(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = rd->vet_needed(src, unit));
}
SiftStatus r3_a_rd_read_try(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, int leaf, SiftSrcVec *vec, SiftErrBuf *err) {
	CF_TRY(err, rd->read(src, unit, leaf, vec));
}
SiftStatus r3_a_rd_tids_try(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, const uint32 *ords, int n, ItemPointerData *tids, SiftErrBuf *err) {
	CF_TRY(err, rd->tids(src, unit, ords, n, tids));
}
void r3_a_rd_select(const SiftF1ReaderOps *rd, void *src, const SiftFilter *keep) {
	rd->select(src, keep);
}
void r3_a_rd_elems(const SiftF1ReaderOps *rd, void *src, const SiftColPrune *elems) {
	if (rd->elems != NULL)
		rd->elems(src, elems);
}
int r3_a_col_rel_first_att(Relation index, AttrNumber attno) {
	return sift_col_rel(index)->first[attno];
}
SiftStatus r3_a_par_morsel_begin_try(F1ParScan *s, const uint64 *view, uint32 nview, SiftErrBuf *err) {
	CF_TRY(err,
		const bool is_table = s->index == NULL;
		SiftSrcFoldArgs a = {.spec = s->spec, .stats = s->stats, .star = s->star, .emit = s->emit, .emit_arg = s->emit_arg, .host = is_table ? s->heap : s->index, .is_table = is_table, .quals = is_table ? s->quals->clauses : sift_srcfold_scankey_quals(s->index, s->keys, s->nkeys), .estate = is_table ? s->quals->estate : NULL};
		const SiftF1Scan ks = sift_f1_spec_scan(&s->key_scan, s->spec);
		s->view = nview > 0 ? view : NULL;
		s->fold = sift_srcfold_new(&a, sift_mem_allocset_create(s->cx, "sift f1 parallel fold"));
		s->cube = s->star != NULL ? NULL : sift_f1_cube_begin(&(SiftSrcFoldArgs){.spec = a.spec, .stats = a.stats, .host = a.host, .is_table = is_table, .quals = a.quals, .estate = a.estate}, &ks, s->cx);
	);
}
SiftStatus r3_a_par_morsel_try(F1ParScan *s, struct SiftAggGroup *into, uint32 first, uint32 n, SiftErrBuf *err) {
	CF_TRY(err,
		F1Morsel m = {.s = s, .range = {.view = s->view, .sb_lo = first, .sb_hi = first + n}, .cube = into != NULL ? s->cube : NULL};
		if (!sift_srcfold_joins_none(s->fold)) {
			if (m.cube != NULL)
				sift_f1_cube_set_group(s->cube, into);
			sift_srcfold_set_into(s->fold, into);
			if (s->src == NULL)
				s->src = sift_srcfold_open(s->fold, open_morsel_cb, &m);
			else
				sift_f1_source_range(s->src, &m.range, m.cube);
			sift_srcfold_drain(s->fold, s->src);
		}
	);
}
SiftStatus r3_a_par_unmatched_try(F1ParScan *s, SiftErrBuf *err) {
	CF_TRY(err, sift_srcfold_unmatched(s->fold));
}
SiftStatus r3_a_par_end_try(F1ParScan *s, SiftErrBuf *err) {
	CF_TRY(err,
		if (s->src != NULL)
			s->src->close(s->src);
		MemoryContextDelete(s->cx);
	);
}
SiftStatus r3_a_zone_compile_quals_try(Relation heap, List *indexqual, MemoryContext cx, struct SiftStoreQuals **out, SiftErrBuf *err) {
	CF_TRY(err,
		MemoryContext old = MemoryContextSwitchTo(cx);
		struct SiftStoreQuals *q = palloc0(sizeof(struct SiftStoreQuals));
		q->clauses = sift_srcfold_heap_quals(heap, indexqual);
		MemoryContextSwitchTo(old);
		*out = q;
	);
}
void r3_a_zone_bind_quals(struct SiftStoreQuals *q, ExprContext *econtext) {
	q->estate = econtext->ecxt_estate;
}
SiftStatus r3_a_zone_fold_run_try(const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation host, bool is_table, List *quals_list, EState *estate, struct SiftAggScanStats *stats, struct SiftAggStarRun *star, Snapshot snap, const SiftF1Scan *keys, bool (*next_chunk)(void *, const struct SiftTidBridge **), void *chunk_arg, SiftErrBuf *err) {
	CF_TRY(err,
		SiftSrcFoldArgs a = {.spec = spec, .group = g, .stats = stats, .star = star, .host = host, .is_table = is_table, .quals = quals_list, .estate = estate};
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 zone scan");
		SiftF1Scan scan = sift_f1_spec_scan(keys, spec);
		F1Open o = {.cx = cx, .snap = snap, .scan = &scan, .cube = next_chunk == NULL ? sift_f1_range_count_begin(&a, &scan, cx, sift_f1_dict_count_begin(&a, &scan, cx, sift_f1_ktab_begin(&a, cx, sift_f1_cube_begin(&a, &scan, cx)))) : NULL};
		SiftSrcFold *f = sift_srcfold_new(&a, sift_mem_allocset_create(cx, "sift f1 zone fold"));
		const struct SiftTidBridge *bridge = NULL;
		if (next_chunk == NULL)
			sift_srcfold_run(f, open_zone_cb, &o);
		while (next_chunk != NULL && next_chunk(chunk_arg, &bridge)) {
			sift_srcfold_count_chunk(stats, bridge);
			scan.bridge = bridge;
			sift_srcfold_run(f, open_zone_cb, &o);
		}
		sift_srcfold_finish(f);
		MemoryContextDelete(cx);
	);
}
SiftStatus r3_a_zone_scankey_quals_try(Relation index, ScanKey keys, int nkeys, List **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_srcfold_scankey_quals(index, keys, nkeys));
}
void r3_a_zone_table_quals(const struct SiftStoreQuals *q, List **clauses_out, EState **estate_out) {
	*clauses_out = q->clauses;
	*estate_out = q->estate;
}
SiftStatus r3_a_zone_scan_arms_try(struct SiftAggFuseCohort *cohort, const struct SiftAggScanArm *arms, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const SiftF1Scan *scan, SiftErrBuf *err) {
	CF_TRY(err,
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 zone arms");
		F1Open o = {.cx = cx, .snap = snap, .scan = scan};
		sift_srcfold_arms(cohort, arms, &(SiftSrcFoldArgs){.host = index != NULL ? index : heap, .is_table = index == NULL, .quals = index != NULL ? sift_srcfold_scankey_quals(index, keys, nkeys) : NIL}, open_zone_cb, &o);
		MemoryContextDelete(cx);
	);
}
SiftStatus r3_a_collation_is_det_try(Oid collid, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = get_collation_isdeterministic(collid));
}
SiftStatus r3_a_deconstruct_text_array_try(Datum arg, Datum **vals, bool **nulls, int *n, SiftErrBuf *err) {
	CF_TRY(err, deconstruct_array_builtin(DatumGetArrayTypeP(arg), TEXTOID, vals, nulls, n));
}
SiftStatus r3_a_text_datum_slice_try(Datum d, const char **ptr_out, uint32 *len_out, SiftErrBuf *err) {
	CF_TRY(err,
		const text *t = DatumGetTextPP(d);
		*ptr_out = VARDATA_ANY(t);
		*len_out = VARSIZE_ANY_EXHDR(t);
	);
}
SiftStatus r3_a_text_datum_cstring_try(Datum d, char **out, SiftErrBuf *err) {
	CF_TRY(err, *out = TextDatumGetCString(d));
}
SiftStatus r3_a_jsonb_key_leaf_try(Oid indexoid, AttrNumber attno, char *name, int *out, SiftErrBuf *err) {
	CF_TRY(err, *out = f1_jsonb_ops.key_leaf(indexoid, false, attno, list_make1(makeString(name))));
}
SiftStatus r3_a_shape_qual_try(Relation index, const SiftSrcLayout *lay, const Node *q, SiftSrcPrune *out, bool *ok, SiftErrBuf *err) {
	CF_TRY(err,
		List *ways = NIL;
		if (!shape_ways_pg(index, lay, q, &ways) || ways == NIL) {
			*ok = false;
		} else {
			SiftSrcPrune *kids = palloc(list_length(ways) * sizeof(SiftSrcPrune));
			foreach_ptr (SiftSrcPrune, w, ways)
				kids[foreach_current_index(w)] = *w;
			*out = list_length(ways) == 1 ? kids[0] : (SiftSrcPrune){.any = true, .nkids = list_length(ways), .kids = kids};
			*ok = true;
		}
	);
}
SiftStatus r3_a_star_attr_pushes_try(const SiftAggStarRun *star, int *att, SiftStarPush *push, int *out, SiftErrBuf *err) {
	CF_TRY(err,
		int key[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
		const SiftAggXDim *xdim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
		const SiftStarDim *dim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
		*out = sift_agg_star_attr_pushes(star, att, xdim, dim, key, push);
	);
}
SiftStatus r3_a_expr_type_try(const Node *e, Oid *base_out, int32 *typmod_out, SiftErrBuf *err) {
	CF_TRY(err,
		*base_out = getBaseType(exprType(e));
		*typmod_out = exprTypmod(e);
	);
}
AttrNumber r3_a_expr_var_attno(const Node *e) {
	return e != NULL && IsA(e, Var) ? ((const Var *) e)->varattno : 0;
}
SiftStatus r3_a_get_base_type_try(Oid typid, Oid *out, SiftErrBuf *err) {
	CF_TRY(err, *out = getBaseType(typid));
}
SiftStatus r3_a_get_typtype_try(Oid typid, char *out, SiftErrBuf *err) {
	CF_TRY(err, *out = get_typtype(typid));
}
SiftStatus r3_a_get_typlenbyval_try(Oid typid, int16 *typlen, bool *typbyval, SiftErrBuf *err) {
	CF_TRY(err, get_typlenbyval(typid, typlen, typbyval));
}
SiftStatus r3_a_get_attname_try(Oid relid, AttrNumber attno, char **out, SiftErrBuf *err) {
	CF_TRY(err, *out = get_attname(relid, attno, false));
}
SiftStatus r3_a_att_opfamily_try(Oid typid, Oid *out, SiftErrBuf *err) {
	CF_TRY(err,
		Oid opc = OidIsValid(typid) ? sift_default_btree_opclass(typid) : InvalidOid;
		*out = OidIsValid(opc) ? get_opclass_family(opc) : InvalidOid;
	);
}
SiftStatus r3_a_delta_open_try(SiftF1Src *s, const SiftF1Range *range, SiftErrBuf *err) {
	CF_TRY(err, f1_store_ops.delta->open(&s->delta, range));
}
SiftStatus r3_a_delta_next_try(SiftF1Src *s, bool *has_next, SiftErrBuf *err) {
	CF_TRY(err, *has_next = f1_store_ops.delta->next(&s->delta) != NULL);
}
SiftStatus r3_a_delta_changes_try(SiftF1Src *s, uint32 sb, uint64 **out, SiftErrBuf *err) {
	CF_TRY(err, *out = (uint64 *) f1_store_ops.delta->changes(s, sb));
}
SiftStatus r3_a_delta_close_try(SiftF1Src *s, SiftErrBuf *err) {
	CF_TRY(err, f1_store_ops.delta->close(&s->delta));
}
SiftStatus r3_a_open_reader_key_range_try(Relation index, const SiftSrcBound *bounds, int nbound, const SiftF1Src *s, SiftKeyRange *keys_out, bool *has_out, SiftErrBuf *err) {
	CF_TRY(err,
		SrcKeys k = {.s = s, .bound = bounds, .nbound = nbound};
		*has_out = sift_col_key_range_by(index, bound_keys_cb, &k, keys_out);
	);
}
void r3_a_f1_init_source_base(SiftF1Src *s) {
	s->base = (SiftAggSource){.next = f1_next_tramp, .fetch = sift_f1_src_fetch, .close = f1_close_tramp, .granules = f1_granules_tramp, .raise = sift_f1_src_raise};
}
void r3_a_store_ops_register(void) {
	sift_store_ops_register(&f1_store_ops);
}
static bool f1_next_tramp(SiftAggSource *base, SiftAggBatch *out) {
	SiftF1Src *s = (SiftF1Src *) base;
	SiftErrCtx ctx;
	bool got = false;
	sift_errctx_push(&ctx, s->in.indexoid);
	SIFT_RS_CALL(NULL, sift_rs_f1_next(base, out, &got, &_sift_eb));
	sift_errctx_pop(&ctx);
	return got;
}
static void f1_granules_tramp(SiftAggSource *base, SiftAggGranCounts *out) { CF_CALL(NULL, sift_rs_f1_granules(base, out, &_sift_eb)); }
static void f1_close_tramp(SiftAggSource *base) { CF_CALL(NULL, sift_rs_f1_close(base, &_sift_eb)); }
static bool f1_owns_rel_tramp(Oid relid, bool is_table) {
	CF_RET(NULL, bool, false, sift_rs_f1_owns_rel(relid, is_table,&_cf_o, &_sift_eb));
}
static bool f1_schema_tramp(Oid relid, bool is_table, SiftStoreSchema *out) {
	CF_RET(NULL, bool, false, sift_rs_f1_schema(relid, is_table, out,&_cf_o, &_sift_eb));
}
static bool f1_stats_tramp(Oid relid, bool is_table, SiftStoreStats *out) {
	CF_RET(NULL, bool, false, sift_rs_f1_stats(relid, is_table, out,&_cf_o, &_sift_eb));
}
static bool f1_leaf_holds_tramp(Oid relid, bool is_table, int att, int cls) {
	CF_RET(NULL, bool, false, sift_rs_f1_leaf_holds(relid, is_table, att, cls,&_cf_o, &_sift_eb));
}
static SiftAggSource *f1_open_tramp(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted) {
	SiftAggSource *r = NULL;
	SiftErrCtx ctx;
	sift_errctx_push(&ctx, in->indexoid);
	SIFT_RS_CALL(NULL, sift_rs_f1_open(estate, in, quals, sorted, &r, &_sift_eb));
	sift_errctx_pop(&ctx);
	return r;
}
const SiftDictOps sift_f1_dict_ops = {.has_dict32 = sift_rs_f1_dict_has_dict32};
static const SiftStoreOps f1_store_ops = {.delta = &sift_f1_delta_ops, .name = "f1", .owns_rel = f1_owns_rel_tramp, .schema = f1_schema_tramp, .stats = f1_stats_tramp, .card_view = sift_f1_card_view, .card_leaf = sift_f1_card_leaf, .open = f1_open_tramp, .leaf_holds = f1_leaf_holds_tramp, .zone = &sift_f1_zone_ops, .dict = &sift_f1_dict_ops, .par = &sift_f1_par_ops, .order = &f1_order_ops, .preagg = &f1_preagg_ops, .jsonb = &f1_jsonb_ops, .hybrid = &f1_hybrid_ops, .conn = &sift_f1_conn_ops, .scope = &sift_f1_scope_ops};
#define ROLLUP_QUEUE 64
#define ROLLUP_DONE 256
#define ROLLUP_WORKERS 8
#ifdef SIFT_TESTING
int sift_test_col_rollup_panic = 0;
int sift_test_col_refresh_sleep_ms = 0;
#endif
typedef struct RollupReq {
	Oid db;
	Oid index;
	uint64 gen;
	uint32 hash;
	uint32 units;
	bool busy;
	TimestampTz at;
} RollupReq;
typedef struct RollupDone {
	Oid index;
	uint64 gen;
	uint32 hash;
} RollupDone;
typedef struct RollupShared {
	slock_t lock;
	int nreq;
	int ndone;
	int donepos;
	int nworkers;
	Oid worker_db[ROLLUP_WORKERS];
	TimestampTz last_launch[ROLLUP_WORKERS];
	int64 requested;
	int64 refreshed;
	int64 skipped;
	int64 dropped;
	RollupReq req[ROLLUP_QUEUE];
	RollupDone done[ROLLUP_DONE];
} RollupShared;
extern bool sift_rs_col_rollup_is_done(const RollupDone *done, int ndone, Oid index, uint64 gen, uint32 hash);
extern int sift_rs_col_rollup_find_pop(const RollupReq *reqs, int nreq, Oid db, Oid index);
extern int sift_rs_col_rollup_find_finish(const RollupReq *reqs, int nreq, Oid db, Oid index, uint64 gen);
extern void sift_rs_col_rollup_count_db(const RollupReq *reqs, int nreq, Oid db, int *waiting_out, int *busy_out);
extern int64 sift_rs_col_rollup_drop_busy(RollupReq *reqs, int *nreq_io, Oid db);
extern SiftStatus sift_rs_rollup_tx_body(const RollupReq *req, const char **name_slot, void *rcx, uint64 *gen_out, bool *ok_out, SiftErrBuf *eb);
static RollupShared *rollup_shared;
static void rollup_init(SIFT_DSM_INIT_ARGS) {
	RollupShared *sh = ptr;
	memset(sh, 0, sizeof(*sh));
	SpinLockInit(&sh->lock);
}
static RollupShared *try_shared(void) {
	if (rollup_shared == NULL)
		rollup_shared = sift_dsm_try("pg_sift_col_rollup", sizeof(RollupShared), rollup_init);
	return rollup_shared;
}
static RollupShared *shared(void) {
	if (rollup_shared == NULL)
		rollup_shared = sift_dsm_join("pg_sift_col_rollup", sizeof(RollupShared), rollup_init);
	return rollup_shared;
}
static void remember_done(Oid index, uint64 gen, uint32 hash) {
	RollupShared *sh = shared();
	SpinLockAcquire(&sh->lock);
	sh->done[sh->donepos] = (RollupDone){index, gen, hash};
	sh->donepos = (sh->donepos + 1) % ROLLUP_DONE;
	sh->ndone = Min(sh->ndone + 1, ROLLUP_DONE);
	SpinLockRelease(&sh->lock);
}
static void worker_exit(int code, Datum arg) {
	RollupShared *sh = try_shared();
	Oid db = DatumGetObjectId(arg);
	(void)code;
	if (sh == NULL)
		return;
	SpinLockAcquire(&sh->lock);
	sh->skipped += sift_rs_col_rollup_drop_busy(sh->req, &sh->nreq, db);
	sift_rs_col_rollup_release_worker(sh->worker_db, sh->last_launch, &sh->nworkers, (int)sift_limit(rollup_workers, ROLLUP_WORKERS), db);
	SpinLockRelease(&sh->lock);
}
static bool rollup_is_done_cb(Relation index, uint64 gen, uint32 hash) {
	RollupShared *sh = shared();
	bool done;
	SpinLockAcquire(&sh->lock);
	done = sift_rs_col_rollup_is_done(sh->done, sh->ndone, RelationGetRelid(index), gen, hash);
	SpinLockRelease(&sh->lock);
	return done;
}
static const char *leaf_label(Relation index, const SiftColDef *d) {
	return d->path[0] ? d->path : NameStr(TupleDescAttr(RelationGetDescr(index), d->attno - 1)->attname);
}
SiftStatus sift_cpg_rollup_op(int32 op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
		case 0:
			sift_shm_register_before_exit(worker_exit, ObjectIdGetDatum(MyDatabaseId));
			c->u[0] = MyDatabaseId;
			c->b[0] = try_shared() != NULL;
			if (!c->b[0])
				ereport(LOG, (errmsg("sift: the rollup refresh worker has no queue to serve: %s", sift_dsm_why())));
			break;
		case 1: {
			RollupShared *sh = shared();
			int idx;
			SpinLockAcquire(&sh->lock);
			idx = sift_rs_col_rollup_find_pop(sh->req, sh->nreq, (Oid)c->u[0], (Oid)c->u[1]);
			if (idx >= 0) {
				sh->req[idx].busy = true;
				*(RollupReq *)c->p[0] = sh->req[idx];
			}
			SpinLockRelease(&sh->lock);
			c->b[0] = idx >= 0;
			break;
		}
		case 2: {
			const RollupReq *r = c->p[0];
			RollupShared *sh = shared();
			int idx;
			SpinLockAcquire(&sh->lock);
			idx = sift_rs_col_rollup_find_finish(sh->req, sh->nreq, r->db, r->index, r->gen);
			if (idx >= 0) {
				if (c->b[0])
					sh->refreshed += sh->req[idx].units;
				else
					sh->skipped += sh->req[idx].units;
				sh->req[idx] = sh->req[--sh->nreq];
			}
			SpinLockRelease(&sh->lock);
			if (c->b[0] && c->u[0] != 0)
				remember_done(r->index, c->u[0], r->hash);
			break;
		}
		case 3:
			remember_done((Oid)c->u[0], c->u[1], (uint32)c->u[2]);
			break;
		case 4: {
			const RollupReq *r = c->p[0];
			MemoryContext cx = CurrentMemoryContext;
			MemoryContext rcx = AllocSetContextCreate(cx, "sift rollup request", ALLOCSET_SMALL_SIZES);
			char oid[16];
			const char *volatile name;
			uint64 gen = 0;
			bool ok = false;
			bool failed = false;
			snprintf(oid, sizeof(oid), "%u", r->index);
			name = MemoryContextStrdup(rcx, oid);
			PG_TRY();
			{
				const char *nm = name;
				SIFT_RS_CALL(NULL, sift_rs_rollup_tx_body(r, &nm, rcx, &gen, &ok, &_sift_eb));
				name = nm;
			}
			PG_CATCH();
			{
				sift_maint_worker_failed("sift_col", r->index, name, rcx);
				failed = true;
			}
			PG_END_TRY();
			MemoryContextSwitchTo(cx);
			MemoryContextDelete(rcx);
			c->b[0] = ok;
			c->b[1] = failed;
			c->u[0] = gen;
			break;
		}
		case 5: {
			Relation index;
			SetCurrentStatementStartTimestamp();
			StartTransactionCommand();
			index = sift_try_open_index((Oid)c->u[0], RowExclusiveLock);
			c->p[2] = index;
			c->b[0] = index != NULL && sift_col_is_index(index) && !sift_index_quarantined(index) && sift_meta_peek_format(index).major == SIFT_FORMAT_MAJOR && !RecoveryInProgress() && sift_col_pagg_hash(index) == (uint32)c->u[1] && sift_col_format_minor >= SIFT_COL_FORMAT_TAGS;
			if (c->b[0]) {
				c->i[0] = GetCurrentTimestamp();
				*(const char **)c->p[0] = MemoryContextStrdup(c->p[1], RelationGetRelationName(index));
			}
			break;
		}
		case 6: {
			Relation index = c->p[0];
			if (c->b[0])
				sift_worker_ok(index, SIFT_JOB_ROLLUP, (TimestampTz)c->i[0]);
			if (index != NULL)
				index_close(index, RowExclusiveLock);
			CommitTransactionCommand();
			break;
		}
		case 7: {
			Relation index = c->p[0];
			const SiftColRel *rel;
			SiftDirSnapshot *snap;
			sift_maint_lock(index, true);
			rel = sift_col_rel_private(index, CurrentMemoryContext);
			snap = sift_dir_read(index);
			c->p[1] = (void *)rel->schema;
			c->p[2] = (void *)rel->f1->policy;
			c->p[3] = (void *)&rel->f1->pagg;
			c->p[4] = snap;
			c->p[5] = snap->segs;
			c->i[0] = snap->nsegs;
			c->i[1] = sift_col_format_minor;
			break;
		}
		case 8: {
			Relation index = c->p[0];
			const SiftDirSnapshot *before = c->p[5];
			SiftDirSnapshot *after;
#ifdef SIFT_TESTING
			sift_test_col_rollup_panic_armed = sift_test_col_rollup_panic;
			sift_test_col_refresh_sleep_armed = sift_test_col_refresh_sleep_ms;
#endif
			sift_col_merge_segments(index, c->p[1], c->p[2], c->p[3], c->p[4], 1, (int)c->i[0], NULL, NULL);
#ifdef SIFT_TESTING
			sift_test_col_refresh_sleep_armed = 0;
#endif
			after = sift_dir_read(index);
			c->u[0] = sift_rs_col_rollup_new_gen(before->segs, before->nsegs, after->segs, after->nsegs);
			sift_dir_free(after);
			break;
		}
		case 9:
			sift_maint_unlock(c->p[0]);
			sift_dir_free(c->p[1]);
			break;
		case 10: {
			Relation index;
			sift_require_writable(c->p[0]);
			if (c->b[0] && c->i[0] < 0)
				ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("max_segments must not be negative")));
			index = sift_col_open_index((Oid)c->u[0], RowExclusiveLock);
			sift_check_maintain(RelationGetRelid(index));
			c->p[1] = index;
			c->u[1] = MyDatabaseId;
			c->u[2] = sift_col_pagg_hash(index);
			c->u[3] = RelationGetRelid(index);
			break;
		}
		case 11:
			if (c->b[0])
				sift_col_choices_say(NULL, c->p[0], SIFT_CHOICE_CAP, false);
			index_close(c->p[0], RowExclusiveLock);
			break;
		case 12: {
			Relation index = c->p[0];
			const SiftColRel *rel = c->b[0] ? sift_col_rel_private(index, CurrentMemoryContext) : sift_col_rel(index);
			SiftDirSnapshot *snap = sift_dir_read(index);
			c->p[1] = snap;
			c->p[2] = snap->segs;
			c->i[0] = snap->nsegs;
			c->p[3] = (void *)rel->schema;
			c->p[4] = (void *)&rel->f1->pagg;
			c->i[1] = sift_col_format_minor;
			break;
		}
		case 13:
			sift_dir_free(c->p[0]);
			break;
		case 14:
			CHECK_FOR_INTERRUPTS();
			break;
		case 15:
			c->u[0] = sift_col_pagg_hash(c->p[0]);
			break;
		default:
			break;
		}
	);
}
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_rollup_worker);
Datum sift_test_col_rollup_worker(PG_FUNCTION_ARGS) {
	PG_RETURN_BOOL(sift_worker_register(SIFT_WK_COL_ROLLUP, sift_worker_subject_db(), (Datum)0));
}
#endif
void sift_col_rollup_worker_main(Datum main_arg) {
	(void)main_arg;
	CF_CALL(NULL, sift_rs_col_rollup_worker_main(&_sift_eb));
}
void sift_col_caps(Relation index, SiftChoiceFn add, void *ctx) {
	CF_CALL(index, sift_rs_col_caps_entry(index, leaf_label, add, ctx, &_sift_eb));
}
PG_FUNCTION_INFO_V1(sift_col_rollup_refresh);
Datum sift_col_rollup_refresh(PG_FUNCTION_ARGS) {
	int n = 0;
	CF_CALL(NULL, sift_rs_col_rollup_refresh(PG_GETARG_OID(0), &n, &_sift_eb));
	PG_RETURN_INT32(n);
}
Datum sift_col_f1_refresh(PG_FUNCTION_ARGS) {
	int done = 0;
	int left = 0;
	Datum v[2];
	bool nulls[2] = {false};
	CF_CALL(NULL, sift_rs_col_f1_refresh(PG_GETARG_OID(0), PG_ARGISNULL(1) ? PG_INT32_MAX : PG_GETARG_INT32(1), rollup_is_done_cb, &done, &left, &_sift_eb));
	v[0] = Int32GetDatum(done);
	v[1] = Int32GetDatum(left);
	PG_RETURN_DATUM(sift_result_row(fcinfo, v, nulls));
}
PG_FUNCTION_INFO_V1(sift_col_rollup_counters);
Datum sift_col_rollup_counters(PG_FUNCTION_ARGS) {
	RollupShared *sh = shared();
	Datum v[6];
	bool nulls[6] = {false};
	int waiting = 0;
	int busy = 0;
	SpinLockAcquire(&sh->lock);
	sift_rs_col_rollup_count_db(sh->req, sh->nreq, MyDatabaseId, &waiting, &busy);
	v[0] = Int64GetDatum(sh->requested);
	v[1] = Int64GetDatum(sh->refreshed);
	v[2] = Int64GetDatum(sh->skipped);
	v[3] = Int64GetDatum(sh->dropped);
	v[4] = Int32GetDatum(waiting);
	v[5] = Int32GetDatum(busy);
	SpinLockRelease(&sh->lock);
	PG_RETURN_DATUM(sift_result_row(fcinfo, v, nulls));
}
PG_FUNCTION_INFO_V1(sift_col_rollup_queue);
Datum sift_col_rollup_queue(PG_FUNCTION_ARGS) {
	ReturnSetInfo *rsi = (ReturnSetInfo *)fcinfo->resultinfo;
	RollupShared *sh = shared();
	int lim = (int)sift_limit(rollup_queue, ROLLUP_QUEUE);
	RollupReq *copy = palloc((Size)lim * sizeof(RollupReq));
	int n = 0;
	InitMaterializedSRF(fcinfo, 0);
	SpinLockAcquire(&sh->lock);
	for (int i = 0; i < sh->nreq && n < lim; i++)
		if (sh->req[i].db == MyDatabaseId)
			copy[n++] = sh->req[i];
	SpinLockRelease(&sh->lock);
	for (int i = 0; i < n; i++) {
		Datum v[5] = {ObjectIdGetDatum(copy[i].index), Int64GetDatum(copy[i].gen), Int32GetDatum(copy[i].units), TimestampTzGetDatum(copy[i].at), CStringGetTextDatum(copy[i].busy ? "refreshing" : "queued")};
		bool nulls[5] = {false};
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	return (Datum)0;
}

/*
 * src/host_pg/f1_pg_eng_gorder.c - Thin PG AST/Slot/TypeOutput leaf shims for Format 1 gorder,
 * range-count, and unit pagg SQL entrypoints (orchestration in f1_engine/{gorder,gorder_exec,pagg_sql}.rs).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/host.h"
#include "core/int_key.h"
#include "access/nbtree.h"
#include "access/sysattr.h"
#include "common/int.h"
#include "lib/stringinfo.h"
#include "nodes/bitmapset.h"
#include "nodes/primnodes.h"
#include "utils/date.h"
#include "utils/datum.h"
#include "utils/typcache.h"
#include "agg/agg.h"
#include "agg/cube.h"
#include "agg/engine.h"
#include "agg/group/int.h"
#include "agg/topn/rows.h"
#include "agg/topn/topn.h"
#include "agg/vexpr.h"
#include "agg/vexpr/str.h"
#include "col/col.h"
#include "col/source_fold.h"
#include "col/f1/ktab.h"
#include "col/f1/pagg.h"
#include "col/f1/preagg/preagg.h"
#include "col/f1/reader.h"
#include "col/f1/runs.h"
#include "col/f1/store_ops.h"
#include "col/f1_engine/gorder_cursor.h"
#include "col/f1_engine/gorder_walk.h"
#include "col/f1_engine/store_ops_cal.h"
#include "col/f1_engine/store_ops_preagg_ext.h"
#include "col/f1_engine/store_ops_preagg_pred.h"
#include "col/f1_engine/store_ops_rollup.h"
#include "core/cmp.h"
#include "core/damage.h"
#include "core/store/ops.h"
#include "table/f1/rel.h"
extern const SiftSrcLeaf *sift_f1_heap_att_leaf(Relation index, const SiftSrcLayout *lay, int att);
extern const SiftF1ReaderOps *sift_f1_count_only_reader(const SiftSrcFoldArgs *a, const SiftF1Scan *scan);
typedef struct GWalkRunSpec {
	MemoryContext cx;
	void *colsource;
	int leaf;
	uint32 rows;
	uint64 skip;
	bool desc, nulls_first, ties, is_text;
	Oid collid;
	int nkeys;
	uint64 budget;
	const SiftOrdBound *bound;
	bool has_clauses, ukeys;
	int nucol;
	const int *ucol_leaf;
	const SiftColZoneTest *zone;
	int nzone;
	double relpages, vis, corr;
} GWalkRunSpec;
typedef struct GWalkWinnersOut {
	uint32 n, room;
	uint64 skipped;
	Datum *val;
	bool *nul;
	uint64 *tid;
	uint64 examined, fetched;
} GWalkWinnersOut;
typedef struct GWalkHostCbs {
	SiftStatus (*prepare_quals)(void *host, int grouped, bool *has_quals, bool *uquals, int *nucol, SiftErrBuf *eb);
	SiftStatus (*fetch_confirm)(void *host, const ItemPointerData *tid, bool isnull, int64 key, bool check, const char *str_p, uint32 slen, bool *fetched, bool *ok, SiftErrBuf *eb);
	SiftStatus (*fetch_exact_slot)(void *host, const ItemPointerData *tid, bool *fetched, void **slot_out, SiftErrBuf *eb);
	SiftStatus (*eval_cur_slot_qual)(void *host, void *slot, bool *pass_out, SiftErrBuf *eb);
	void (*fill_unit_slot)(void *host, bool lead_isnull, int64 lead_key, const uint8 *lead_str, uint32 lead_slen, const int64 *uv, const uint8 *ust, uint32 m, uint32 kk, void **slot_out);
	SiftStatus (*extract_keys)(void *host, void *slot, Datum *val_out, bool *nul_out, SiftErrBuf *eb);
	SiftStatus (*lead_datum)(void *host, bool isnull, int64 key, const uint8 *str_p, uint32 slen, Datum *val_out, SiftErrBuf *eb);
} GWalkHostCbs;
typedef struct PaggSqlCbs {
	SiftStatus (*key_text)(void *index, const SiftColDef *def, int64 key, Datum *out, SiftErrBuf *err);
	SiftStatus (*w128_numeric)(uint64 lo, int64 hi, int scale, Datum *out, SiftErrBuf *err);
} PaggSqlCbs;
extern SiftStatus sift_rs_f1_gwalk_exec(MemoryContext cx, const SiftF1GWalkShape *sh, Relation heap, Relation index, Snapshot snap, SiftF1GOrdKeep *keep, GWalkWinnersOut *w_out, bool *out_ok, SiftErrBuf *eb);
extern SiftStatus sift_rs_f1_order_scan_rows(const SiftAggSpec *spec, SiftAggRows *rows, SiftAggGroup *totals, struct SiftAggStarRun *star, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap, SiftAggScanStats *stats, const void *next_chunk, void *chunk_arg, SiftRowsKeep *keep, SiftErrBuf *eb);
extern SiftStatus sift_rs_col_unit_pagg_sql(FunctionCallInfo fcinfo, bool is_hist, const PaggSqlCbs *cbs, SiftErrBuf *err);
struct SiftF1GOrdKeep {
	MemoryContext cx;
	void *reader;
	Oid index;
	Snapshot snapshot;
};
typedef struct UCol {
	AttrNumber att;
	int leaf;
	Oid typid;
} UCol;
#define GORD_ZONE_TESTS 8
#define GORD_SCAN_MIN 4096
#define GORD_SCAN_MULT 64
typedef struct WalkHost {
	const SiftF1GWalkShape *sh;
	const SiftSrcLayout *lay;
	Relation heap, index;
	Snapshot snapshot;
	int leaf;
	AttrNumber heap_att;
	Oid typid, collid;
	SiftOrdBound bound;
	List *bounded, *pinned;
	SiftColZoneTest zone[GORD_ZONE_TESTS];
	int nzone;
	AttrNumber att[SIFT_AGG_MAX_KEYS];
	bool byval[SIFT_AGG_MAX_KEYS];
	int16 typlen[SIFT_AGG_MAX_KEYS];
	int nucol;
	UCol *ucol;
	int *ucol_leaf;
	bool ukeys, uquals;
	ExprState *quals;
	ExprContext *econtext;
	TupleTableSlot *uslot, *slot, *xslot;
	IndexFetchTableData *fetch;
	BlockNumber nblocks;
} WalkHost;
static bool int_key_type(Oid t) { return sift_oid_is_int(t) || t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID; }
static int64 key_of(Oid t, Datum d) { return t == INT2OID ? DatumGetInt16(d) : t == INT4OID || t == DATEOID ? DatumGetInt32(d) : DatumGetInt64(d); }
static Datum key_datum(Oid t, int64 k) { return t == INT2OID ? Int16GetDatum((int16) k) : t == INT4OID || t == DATEOID ? Int32GetDatum((int32) k) : Int64GetDatum(k); }
static int int_leaf(const SiftSrcLayout *lay, Relation index, AttrNumber att) {
	for (int c = 0; c < index->rd_index->indnatts; c++)
		if (index->rd_index->indkey.values[c] == att) {
			const SiftSrcLeaf *leaf = sift_f1_att_leaf(lay, c + 1);
			return leaf != NULL && int_key_type(leaf->typid) ? (int) (leaf - lay->leaf) : -1;
		}
	return -1;
}
static bool not_heap_row(Node *n, void *arg) {
	const Index relid = *(Index *) arg;
	if (n == NULL)
		return false;
	if (IsA(n, Var))
		return ((Var *) n)->varno != (int) relid || ((Var *) n)->varlevelsup != 0 || ((Var *) n)->varattno <= 0;
	if (IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan))
		return true;
	return expression_tree_walker(n, not_heap_row, arg);
}
static int btree_strategy(Oid opno, Oid typid) { return get_op_opfamily_strategy(opno, lookup_type_cache(typid, TYPECACHE_BTREE_OPFAMILY)->btree_opf); }
static int cmp_clause(const Node *n, Index relid, AttrNumber *att, int64 *val) {
	const OpExpr *op = (const OpExpr *) n;
	if (!IsA(n, OpExpr) || list_length(op->args) != 2)
		return 0;
	bool swap = IsA(linitial(op->args), Const);
	const Var *v = swap ? lsecond(op->args) : linitial(op->args);
	const Const *c = swap ? linitial(op->args) : lsecond(op->args);
	if (!IsA(v, Var) || !IsA(c, Const) || v->varno != (int) relid || v->varlevelsup != 0 || c->constisnull || !int_key_type(v->vartype) ||
		!(c->consttype == v->vartype || (sift_oid_is_int(c->consttype) && sift_oid_is_int(v->vartype))))
		return 0;
	int strat = btree_strategy(op->opno, v->vartype);
	*att = v->varattno;
	*val = key_of(c->consttype, c->constvalue);
	return strat != 0 && swap ? BTCommuteStrategyNumber(strat) : strat;
}
static int pin_values(const Node *n, Index relid, int strat, AttrNumber *att, int64 *vals, int room) {
	const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) n;
	Datum *elems;
	bool *nulls;
	int nel;
	int16 len;
	bool byval;
	char align;
	if (!IsA(n, ScalarArrayOpExpr))
		return strat == BTEqualStrategyNumber && room > 0;
	const Var *v = linitial(sa->args);
	const Const *c = lsecond(sa->args);
	if (!sa->useOr || !IsA(v, Var) || !IsA(c, Const) || v->varno != (int) relid || v->varlevelsup != 0 || c->constisnull || !int_key_type(v->vartype) ||
		get_element_type(c->consttype) != v->vartype || btree_strategy(sa->opno, v->vartype) != BTEqualStrategyNumber)
		return 0;
	get_typlenbyvalalign(v->vartype, &len, &byval, &align);
	deconstruct_array(DatumGetArrayTypeP(c->constvalue), v->vartype, len, byval, align, &elems, &nulls, &nel);
	if (nel == 0 || nel > room)
		return 0;
	for (int i = 0; i < nel; i++)
		if (nulls[i])
			return 0;
	for (int i = 0; i < nel; i++)
		vals[i] = key_of(v->vartype, elems[i]);
	*att = v->varattno;
	return nel;
}
static bool ucol_add(WalkHost *p, AttrNumber att) {
	const int leaf = int_leaf(p->lay, p->index, att);
	for (int c = 0; c < p->nucol; c++)
		if (p->ucol[c].att == att)
			return true;
	if (leaf < 0)
		return false;
	p->ucol[p->nucol] = (UCol) {.att = att, .leaf = leaf, .typid = TupleDescAttr(RelationGetDescr(p->heap), att - 1)->atttypid};
	p->ucol_leaf[p->nucol++] = leaf;
	return true;
}
static bool walk_shape_init(const SiftF1GWalkShape *sh, Relation heap, Relation index, const SiftSrcLayout **lay, int *leaf_out, AttrNumber *hatt_out, Oid *coll_out) {
	const SiftAggCol *lead = &sh->key[sh->lead];
	const bool text = lead->typid == TEXTOID && OidIsValid(sh->collid);
	Index relid = sh->relid;
	if (sh->rows == 0 || sh->rows > SIFT_CORDER_MAX_ROWS || !(int_key_type(lead->typid) || text) || not_heap_row((Node *) sh->clauses, &relid))
		return false;
	for (int i = 0; i < sh->nkeys; i++) {
		const SiftAggCol *k = &sh->key[i];
		if (k->attno > index->rd_index->indnatts || k->jleaf != 0 || k->jmember != 0 || k->derive != 0 || index->rd_index->indkey.values[k->attno - 1] == 0)
			return false;
	}
	*lay = sift_f1_reader_of(false)->layout(index);
	const SiftSrcLeaf *leaf = sift_f1_att_leaf(*lay, lead->attno);
	if (leaf == NULL)
		return false;
	*leaf_out = (int) (leaf - (*lay)->leaf);
	*hatt_out = index->rd_index->indkey.values[lead->attno - 1];
	*coll_out = text ? sh->collid : InvalidOid;
	return true;
}
static SiftStatus gw_prepare_quals(void *hp, int grouped, bool *has_quals, bool *uquals, int *nucol, SiftErrBuf *eb) {
	CF_TRY(eb,
		WalkHost *p = hp;
		List *rest = NIL;
		foreach_ptr(Node, q, p->sh->clauses) {
			bool said = list_member_ptr(p->bounded, q);
			for (int i = 0; !said && i < p->bound.npin; i++)
				said = p->bound.pinleaf[i] == grouped && list_nth(p->pinned, i) == q;
			if (!said)
				rest = lappend(rest, q);
		}
		if (rest != NIL) {
			Bitmapset *atts = NULL;
			int a = -1;
			pull_varattnos((Node *) rest, p->sh->relid, &atts);
			while ((a = bms_next_member(atts, a)) >= 0) {
				const AttrNumber att = (AttrNumber) (a + FirstLowInvalidHeapAttributeNumber);
				if (att != p->heap_att)
					p->uquals &= ucol_add(p, att);
			}
			fix_opfuncids((Node *) rest);
			p->quals = ExecInitQual(rest, NULL);
			p->econtext = CreateStandaloneExprContext();
		}
		*has_quals = p->quals != NULL;
		*uquals = p->uquals;
		*nucol = p->nucol;
	);
}
static SiftStatus gw_fetch_confirm(void *hp, const ItemPointerData *entry, bool isnull, int64 key, bool check, const char *str, uint32 slen, bool *fetched, bool *ok, SiftErrBuf *eb) {
	CF_TRY(eb,
		WalkHost *p = hp;
		ItemPointerData tid = *entry;
		bool call_again = false, all_dead = false, hnull = false;
		bool found = ItemPointerGetBlockNumber(&tid) < p->nblocks && table_index_fetch_tuple(p->fetch, &tid, p->snapshot, p->slot, &call_again, &all_dead);
		*fetched = found;
		if (!found)
			*ok = false;
		else {
			Datum d = slot_getattr(p->slot, p->heap_att, &hnull);
			if (hnull != isnull || hnull)
				*ok = (hnull == isnull);
			else if (OidIsValid(p->collid)) {
				struct varlena *v = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));
				*ok = (VARSIZE_ANY_EXHDR(v) == slen && memcmp(VARDATA_ANY(v), str, slen) == 0);
			} else
				*ok = (!check || sift_int_key(p->typid, d) == key);
		}
	);
}
static SiftStatus gw_fetch_exact(void *hp, const ItemPointerData *entry, bool *fetched, void **slot_out, SiftErrBuf *eb) {
	CF_TRY(eb,
		WalkHost *p = hp;
		ItemPointerData tid = *entry;
		bool call_again = false, all_dead = false;
		bool found = ItemPointerGetBlockNumber(&tid) < p->nblocks && table_index_fetch_tuple(p->fetch, &tid, p->snapshot, p->xslot, &call_again, &all_dead);
		*fetched = found;
		SIFT_INVARIANT(found, "the heap holds no row at the address (%u,%u) of an exact entry of index %u", ItemPointerGetBlockNumber(&tid), ItemPointerGetOffsetNumber(&tid), RelationGetRelid(p->index));
		*slot_out = p->xslot;
	);
}
static SiftStatus gw_eval_qual(void *hp, void *sp, bool *pass, SiftErrBuf *eb) {
	CF_TRY(eb,
		WalkHost *p = hp;
		p->econtext->ecxt_scantuple = sp != NULL ? (TupleTableSlot *) sp : p->slot;
		ResetExprContext(p->econtext);
		*pass = ExecQual(p->quals, p->econtext);
	);
}
static void gw_fill_unit(void *hp, bool lead_isnull, int64 lead_key, const uint8 *lead_str, uint32 lead_slen, const int64 *uv, const uint8 *ust, uint32 m, uint32 kk, void **slot_out) {
	WalkHost *p = hp;
	TupleTableSlot *s = p->uslot;
	ExecClearTuple(s);
	memset(s->tts_isnull, true, s->tts_tupleDescriptor->natts * sizeof(bool));
	s->tts_isnull[p->heap_att - 1] = lead_isnull;
	s->tts_values[p->heap_att - 1] = lead_isnull ? (Datum) 0 : OidIsValid(p->collid) ? PointerGetDatum(cstring_to_text_with_len((const char *) lead_str, lead_slen)) : key_datum(p->typid, lead_key);
	for (int c = 0; c < p->nucol; c++) {
		const size_t at = (size_t) c * m + kk;
		s->tts_isnull[p->ucol[c].att - 1] = ust[at] == 2;
		s->tts_values[p->ucol[c].att - 1] = ust[at] == 2 ? (Datum) 0 : key_datum(p->ucol[c].typid, uv[at]);
	}
	*slot_out = ExecStoreVirtualTuple(s);
}
static SiftStatus gw_extract_keys(void *hp, void *sp, Datum *val, bool *nul, SiftErrBuf *eb) {
	CF_TRY(eb,
		WalkHost *p = hp;
		TupleTableSlot *slot = sp != NULL ? (TupleTableSlot *) sp : p->slot;
		for (int j = 0; j < p->sh->nkeys; j++) {
			val[j] = slot_getattr(slot, p->att[j], &nul[j]);
			val[j] = nul[j] ? (Datum) 0 : datumCopy(val[j], p->byval[j], p->typlen[j]);
		}
	);
}
static SiftStatus gw_lead_datum(void *hp, bool isnull, int64 key, const uint8 *str, uint32 slen, Datum *val, SiftErrBuf *eb) {
	CF_TRY(eb,
		WalkHost *p = hp;
		*val = isnull ? (Datum) 0 : OidIsValid(p->collid) ? PointerGetDatum(cstring_to_text_with_len((const char *) str, slen)) : key_datum(p->typid, key);
	);
}
static const GWalkHostCbs gw_cbs = {gw_prepare_quals, gw_fetch_confirm, gw_fetch_exact, gw_eval_qual, gw_fill_unit, gw_extract_keys, gw_lead_datum};
static void *keep_reader(SiftF1GOrdKeep *k, Relation heap, Relation index, Snapshot snap) {
	if (k->reader != NULL && k->index == RelationGetRelid(index) && k->snapshot == snap && sift_col_rescan(sift_f1_idx_colsource(k->reader)))
		return k->reader;
	if (k->reader != NULL)
		sift_f1_idx_reader.close(k->reader);
	MemoryContextReset(k->cx);
	k->index = RelationGetRelid(index);
	k->snapshot = snap;
	return k->reader = sift_f1_idx_reader.open(heap, index, snap, k->cx, NULL);
}
typedef struct RowsFold {
	SiftAggRows *rows;
	SiftAggGroup *totals;
	const SiftSrcFold *fold;
} RowsFold;
typedef struct RowsOpen {
	MemoryContext cx;
	Snapshot snap;
	SiftF1Scan scan;
} RowsOpen;
typedef struct HeadSink {
	SiftF1UnitSink sink;
	SiftAggRows *rows;
	SiftAggScanStats *stats;
	int leaf;
	bool desc;
	uint32 want;
} HeadSink;
typedef struct TopNSrc {
	MemoryContext cx;
	Relation heap;
	Snapshot snapshot;
	int nkeys;
	Oid typid[SIFT_TOURN_MAX_KEYS];
	AttrNumber att[SIFT_TOURN_MAX_KEYS];
	SiftF1GWinners w;
	uint64 fetched;
	IndexFetchTableData *fetch;
	TupleTableSlot *slot;
} TopNSrc;
static bool sort_desc(const SiftAggTopKItem *item) {
	Oid opf, opc;
	SiftCmpStrategy ct;
	get_ordering_op_properties(item->sortop, &opf, &opc, &ct);
	return ct == SIFT_CMP_GT;
}
static SiftF1GWalkShape rows_shape(const SiftAggSpec *spec) {
	const SiftAggTopKItem *item = &spec->topk_item[0];
	return (SiftF1GWalkShape) {.nkeys = spec->nkeys, .key = spec->key, .lead = item->pos, .collid = item->collid, .desc = sort_desc(item), .nulls_first = item->nulls_first, .ties = spec->nkeys > 1 || spec->topk_ties, .rows = spec->topk, .skip = spec->skip_rows, .relid = 1};
}
static void rows_emit(void *arg, const SiftBatchSel *bs, SiftVec *const *kv, SiftVec *const *av) {
	const RowsFold *f = arg;
	sift_agg_rows_update(f->rows, bs, kv, sift_srcfold_tags(f->fold));
	if (f->totals != NULL)
		sift_agg_group_update(f->totals, bs, kv, av);
}
static SiftAggSource *rows_open(void *arg, const SiftAggInput *in, const SiftAggVexpr *quals, const struct SiftAggBq *texts) {
	const RowsOpen *o = arg;
	SiftF1Scan scan = o->scan;
	scan.texts = texts;
	return sift_f1_source_open(o->cx, o->snap, in, quals, &scan);
}
static bool head_offer(void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit) {
	HeadSink *h = arg;
	SiftCHeadEnt e[SIFT_CRUN_HEAD_MAX];
	const bool isnull = false;
	if (!rd->unit_head(src, unit, h->leaf, h->desc, h->want, e))
		return false;
	for (uint32 i = 0; i < h->want; i++)
		sift_agg_rows_put_raw(h->rows, &e[i].key, NULL, NULL, &isnull, e[i].addr);
	h->stats->run_heads++;
	return true;
}
static const SiftF1UnitSink *head_sink(MemoryContext cx, const SiftAggSpec *spec, SiftAggRows *rows, Relation host, bool is_table, bool filtered, SiftAggScanStats *stats) {
	const SiftAggCol *k = &spec->key[spec->topk_item[0].pos];
	const SiftSrcLayout *lay = sift_f1_reader_of(is_table)->layout(host);
	const SiftSrcLeaf *leaf = spec->nkeys == 1 && k->jleaf == 0 && int_key_type(k->typid) ? sift_f1_att_leaf(lay, k->attno) : NULL;
	if (filtered || leaf == NULL || spec->nderive > 0 || spec->vqual != NIL || spec->topk == 0 || spec->topk > SIFT_CRUN_HEAD_MAX)
		return NULL;
	HeadSink *h = MemoryContextAllocZero(cx, sizeof(HeadSink));
	*h = (HeadSink) {.sink = {.offer = head_offer, .arg = h}, .rows = rows, .stats = stats, .leaf = leaf - lay->leaf, .desc = sort_desc(&spec->topk_item[0]), .want = spec->topk};
	return &h->sink;
}
SiftStatus sift_cpg_gord_op(int op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		if (op == 1) {
			const SiftF1GWalkShape *sh = c->p[0];
			Relation heap = c->p[1], index = c->p[2];
			Snapshot snap = c->p[3];
			SiftF1GOrdKeep *keep = c->p[4];
			GWalkRunSpec *rs = c->p[5];
			WalkHost *p = palloc0(sizeof(WalkHost));
			p->sh = sh;
			p->heap = heap;
			p->index = index;
			p->snapshot = snap;
			p->typid = sh->key[sh->lead].typid;
			p->ukeys = true;
			p->uquals = true;
			c->b[0] = walk_shape_init(sh, heap, index, &p->lay, &p->leaf, &p->heap_att, &p->collid);
			if (c->b[0]) {
				int cap = SIFT_AGG_MAX_KEYS + RelationGetNumberOfAttributes(heap);
				p->ucol = palloc(cap * sizeof(UCol));
				p->ucol_leaf = palloc(cap * sizeof(int));
				for (int i = 0; i < sh->nkeys; i++) {
					const SiftAggCol *k = &sh->key[i];
					p->att[i] = index->rd_index->indkey.values[k->attno - 1];
					get_typlenbyval(k->typid, &p->typlen[i], &p->byval[i]);
					if (i != sh->lead)
						p->ukeys &= int_key_type(k->typid) && ucol_add(p, p->att[i]);
				}
				foreach_ptr(Node, q, sh->clauses) {
					AttrNumber att = InvalidAttrNumber;
					int64 vals[SIFT_GORD_PIN_MAX];
					const int strat = cmp_clause(q, sh->relid, &att, &vals[0]);
					const int n = pin_values(q, sh->relid, strat, &att, vals, SIFT_GORD_PIN_MAX);
					const int leaf = strat != 0 || n > 0 ? int_leaf(p->lay, index, att) : -1;
					if (leaf >= 0 && p->nzone < GORD_ZONE_TESTS) {
						SiftColZoneTest *t = &p->zone[p->nzone];
						*t = (SiftColZoneTest) {.col = leaf, .lo = PG_INT64_MIN, .hi = PG_INT64_MAX};
						if (strat == 0) {
							memcpy(t->vals, vals, n * sizeof(int64));
							t->nvals = n;
							p->nzone++;
						} else if (sift_rs_eng_strat_range(strat, vals[0], &t->lo, &t->hi))
							p->nzone++;
					}
					if (strat != 0 && att == p->heap_att) {
						sift_rs_eng_int_bound_narrow(strat, vals[0], &p->bound.has_lo, &p->bound.lo, &p->bound.has_hi, &p->bound.hi);
						p->bounded = lappend(p->bounded, q);
					} else if (leaf >= 0 && !OidIsValid(p->collid) && n > 0 && n <= SIFT_GORD_PIN_MAX - p->bound.npin) {
						bool dup = false;
						for (int i = 0; i < p->bound.npin; i++)
							if (p->bound.pinleaf[i] == leaf)
								dup = true;
						if (!dup)
							for (int i = 0; i < n; i++) {
								p->bound.pinleaf[p->bound.npin] = leaf;
								p->bound.pinval[p->bound.npin++] = vals[i];
								p->pinned = lappend(p->pinned, q);
							}
					}
				}
				p->uslot = MakeSingleTupleTableSlot(CreateTupleDescCopy(RelationGetDescr(heap)), &TTSOpsVirtual);
				p->slot = table_slot_create(heap, NULL);
				p->xslot = table_slot_create(heap, NULL);
				p->fetch = sift_table_index_fetch_begin(heap);
				p->nblocks = RelationGetNumberOfBlocks(heap);
				void *reader = keep == NULL ? sift_f1_idx_reader.open(heap, index, snap, CurrentMemoryContext, NULL) : keep_reader(keep, heap, index, snap);
				const Form_pg_class rel = heap->rd_rel;
				double nd = 0, corr = 0;
				int32 width = 0;
				*rs = (GWalkRunSpec) {
					.cx = CurrentMemoryContext, .colsource = sift_f1_idx_colsource(reader), .leaf = p->leaf, .rows = (uint32) sh->rows, .skip = sh->skip,
					.desc = sh->desc, .nulls_first = sh->nulls_first, .ties = sh->ties, .is_text = OidIsValid(p->collid), .collid = p->collid,
					.nkeys = sh->nkeys, .budget = Max(GORD_SCAN_MIN, (uint64) GORD_SCAN_MULT * sh->rows),
					.bound = (p->bound.has_lo || p->bound.has_hi || p->bound.npin > 0) ? &p->bound : NULL,
					.has_clauses = sh->clauses != NIL, .ukeys = p->ukeys, .nucol = p->nucol, .ucol_leaf = p->ucol_leaf,
					.zone = p->zone, .nzone = p->nzone, .relpages = (double) rel->relpages,
					.vis = rel->relpages > 0 ? Min(1.0, (double) rel->relallvisible / rel->relpages) : 0.0,
					.corr = keycols_col_stats(heap, p->heap_att, &nd, &corr, &width) ? corr : 0.0,
				};
				c->p[0] = p;
				c->p[1] = (void *) &gw_cbs;
				c->p[2] = reader;
			}
		} else if (op == 2) {
			WalkHost *p = c->p[0];
			if (c->b[0])
				sift_f1_idx_reader.close(c->p[1]);
			table_index_fetch_end(p->fetch);
			ExecDropSingleTupleTableSlot(p->slot);
			ExecDropSingleTupleTableSlot(p->xslot);
			ExecDropSingleTupleTableSlot(p->uslot);
			if (p->econtext != NULL)
				FreeExprContext(p->econtext, true);
		} else if (op == 3) {
			const SiftAggSpec *spec = c->p[0];
			ScanKey keys = c->p[2];
			int nkeys = (int) c->i[0];
			bool ok = c->b[0] && c->p[1] != NULL && spec->nderive == 0 && !(spec->rows_unbounded && spec->vqual != NIL);
			for (int i = 0; i < nkeys && ok; i++)
				ok = !(keys[i].sk_strategy == COL_STRAT_JSONB_EXISTS || keys[i].sk_strategy == COL_STRAT_JSONB_TYPE);
			c->b[1] = ok;
		} else if (op == 4) {
			MemoryContext cx = c->p[0], old = MemoryContextSwitchTo(cx);
			SiftF1GWalkShape *sh = palloc(sizeof(SiftF1GWalkShape));
			*sh = rows_shape(c->p[1]);
			sh->clauses = list_concat(sift_srcfold_scankey_quals(c->p[2], c->p[3], (int) c->i[0]), list_copy(((const SiftAggSpec *) c->p[1])->vqual));
			MemoryContextSwitchTo(old);
			SiftRowsKeep *keep = c->p[4];
			if (keep != NULL && keep->state == NULL) {
				SiftF1GOrdKeep *k = MemoryContextAllocZero(keep->cx, sizeof(SiftF1GOrdKeep));
				k->cx = sift_mem_allocset_create(keep->cx, "sift f1 gorder kept reader");
				keep->state = k;
			}
			c->p[0] = sh;
			c->p[1] = keep != NULL ? keep->state : NULL;
		} else if (op == 5) {
			SiftAggRows *rows = c->p[0];
			SiftAggScanStats *stats = c->p[1];
			const GWalkWinnersOut *w = c->p[2];
			int nkeys = ((const SiftAggSpec *) c->p[3])->nkeys;
			for (uint32 i = 0; c->b[0] && i < w->n; i++)
				sift_agg_rows_put(rows, w->val + (size_t) i * nkeys, w->nul + (size_t) i * nkeys, w->tid[i]);
			stats->batches += c->b[0];
			stats->rows += w->examined;
			stats->global_order_reads += c->b[0];
			stats->global_order_fetches += c->b[0] ? w->fetched : 0;
			stats->rows_skipped = c->b[0] ? w->skipped : 0;
			GORD_ANSWERED(c->b[0]);
		} else if (op == 6) {
			MemoryContext cx = c->p[0];
			const SiftAggSpec *spec = c->p[1];
			SiftAggRows *rows = c->p[2];
			SiftAggGroup *totals = c->p[3];
			struct SiftAggStarRun *star = c->p[4];
			Relation heap = c->p[5], index = (Relation) (uintptr_t) c->u[0];
			ScanKey keys = (ScanKey) (uintptr_t) c->u[1];
			const struct SiftStoreQuals *quals = (const struct SiftStoreQuals *) (uintptr_t) c->u[2];
			Snapshot snap = (Snapshot) (uintptr_t) c->u[3];
			SiftAggScanStats *stats = (SiftAggScanStats *) (uintptr_t) c->u[4];
			SiftAggChunkFn next_chunk = (SiftAggChunkFn) (uintptr_t) c->u[5];
			int nkeys = (int) c->i[0];
			void *chunk_arg = (void *) (uintptr_t) c->i[1];
			const bool is_table = index == NULL;
			RowsOpen o = {.cx = cx, .snap = snap, .scan = is_table ? (SiftF1Scan) {0} : sift_f1_key_scan(index, keys, nkeys, spec)};
			RowsFold emit = {.rows = rows, .totals = totals};
			SiftSrcFoldArgs a = {.spec = spec, .stats = stats, .host = is_table ? heap : index, .is_table = is_table, .quals = is_table ? quals->clauses : sift_srcfold_scankey_quals(index, keys, nkeys), .estate = is_table ? quals->estate : NULL};
			const struct SiftTidBridge *bridge;
			if (!is_table)
				sift_f1_star_prunes(index, star, &o.scan);
			if (star != NULL) {
				a.group = totals;
				a.rows = rows;
				a.star = star;
			} else {
				a.emit = rows_emit;
				a.emit_arg = &emit;
			}
			SiftSrcFold *f = sift_srcfold_new(&a, sift_mem_allocset_create(cx, "sift f1 rows fold"));
			emit.fold = f;
			if (totals == NULL && star == NULL && next_chunk == NULL)
				o.scan.cube = head_sink(cx, spec, rows, a.host, is_table, is_table ? quals->clauses != NIL : nkeys > 0, stats);
			if (!is_table && totals == NULL && star == NULL && spec->key[spec->topk_item[0].pos].jleaf == 0) {
				o.scan.bound = sift_agg_rows_bound(rows);
				o.scan.bound_att = spec->key[spec->topk_item[0].pos].attno;
			}
			if (next_chunk == NULL)
				sift_srcfold_run(f, rows_open, &o);
			while (next_chunk != NULL && next_chunk(chunk_arg, &bridge)) {
				sift_srcfold_count_chunk(stats, bridge);
				o.scan.bridge = bridge;
				sift_srcfold_run(f, rows_open, &o);
			}
			sift_srcfold_finish(f);
		}
	);
}
bool sift_f1_gwalk(MemoryContext cx, const SiftF1GWalkShape *sh, Relation heap, Relation index, Snapshot snap, SiftF1GOrdKeep *keep, SiftF1GWinners *w) {
	GWalkWinnersOut out = {0};
	bool ok = false;
	*w = (SiftF1GWinners) {.nkeys = sh->nkeys};
	CF_CALL(index, sift_rs_f1_gwalk_exec(cx, sh, heap, index, snap, keep, &out, &ok, &_sift_eb));
	w->n = out.n;
	w->room = out.room;
	w->skipped = out.skipped;
	w->val = out.val;
	w->nul = out.nul;
	w->tid = out.tid;
	w->examined = out.examined;
	w->fetched = out.fetched;
	return ok;
}
static int pinned_leaf(const SiftSrcLayout *lay, const Node *q) {
	const OpExpr *op = (const OpExpr *) q;
	if (!IsA(q, OpExpr) || list_length(op->args) != 2 || !IsA(linitial(op->args), Var) || !(IsA(lsecond(op->args), Const) || IsA(lsecond(op->args), Param)))
		return -1;
	const Var *v = linitial(op->args);
	if (!int_key_type(v->vartype) || btree_strategy(op->opno, v->vartype) != BTEqualStrategyNumber)
		return -1;
	const SiftSrcLeaf *leaf = sift_f1_att_leaf(lay, v->varattno);
	return leaf == NULL ? -1 : (int) (leaf - lay->leaf);
}
double sift_f1_gwalk_rows(const SiftF1GWalkShape *sh, Relation heap, Relation index, const List *indexqual, double sel) {
	const SiftSrcLayout *lay;
	int leaf;
	AttrNumber hatt;
	Oid coll;
	SiftSrcStats st;
	bool pinned = false;
	if (!walk_shape_init(sh, heap, index, &lay, &leaf, &hatt, &coll))
		return -1;
	sift_f1_reader_of(false)->stats(index, &st);
	int group = st.gord_group[leaf];
	foreach_ptr(Node, q, (List *) indexqual)
		pinned |= group >= 0 && pinned_leaf(lay, q) == group;
	return sift_rs_eng_walk_rows_est(pinned, st.gord_cover[leaf], group >= 0 ? st.ndistinct[group] : 0.0, sel, sh->rows, Max(GORD_SCAN_MIN, (uint64) GORD_SCAN_MULT * sh->rows));
}
static bool order_sorted_by(Oid relid, bool is_table, const int *atts, int n) { return false; }
static int order_lead_att(Oid relid, bool is_table) {
	if (is_table)
		return 0;
	SiftF1Rel r = sift_f1_rel_open(relid, false);
	const SiftF1ReaderOps *rd = sift_f1_reader_of(false);
	int leaf = rd->key_leaf(r.rel), att = leaf < 0 ? 0 : rd->layout(r.rel)->leaf[leaf].attno;
	sift_f1_rel_close(&r);
	return att;
}
static void order_rows_end(SiftRowsKeep *keep) {
	SiftF1GOrdKeep *k = keep->state;
	if (k->reader != NULL)
		sift_f1_idx_reader.close(k->reader);
	MemoryContextDelete(k->cx);
}
static void order_scan_rows(const SiftAggSpec *spec, SiftAggRows *rows, SiftAggGroup *totals, struct SiftAggStarRun *star, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap, const struct SiftScopeRouter *router, SiftAggScanStats *stats, SiftAggChunkFn next_chunk, void *chunk_arg, SiftRowsKeep *keep) {
	CF_CALL(index, sift_rs_f1_order_scan_rows(spec, rows, totals, star, heap, index, keys, nkeys, quals, snap, stats, (const void *) next_chunk, chunk_arg, keep, &_sift_eb));
}
static int sort_col(const TopNSrc *s, AttrNumber att) {
	for (int j = 0; j < s->nkeys; j++)
		if (s->att[j] == att && s->typid[j] != TEXTOID)
			return j;
	return -1;
}
static void topn_seed(void *src, SiftTournament *t) {
	const SiftTournBound u = {0};
	sift_tourn_push(t, STOK_GRANULE, 0, 0, 0, &u, NULL);
}
static void topn_unused(void *src, SiftTournament *t, const SiftTopNSchedTok *tok) { SIFT_INVARIANT(false, "the Top-N source of a Format 1 index has one unit, which is read"); }
static uint64 topn_fetches(void *src) { return ((const TopNSrc *) src)->fetched; }
static void topn_scan(void *src, SiftTournament *t, const SiftTopNSchedTok *tok) {
	const TopNSrc *s = src;
	for (uint32 i = 0; i < s->w.n; i++) {
		SiftTopNWinRow row = {.tid = s->w.tid[i]};
		for (int j = 0; j < s->w.nkeys; j++) {
			const size_t at = (size_t) i * s->w.nkeys + j;
			row.nulls |= (uint8) (s->w.nul[at] << j);
			row.key[j] = s->w.nul[at] ? 0 : sift_int_key(s->typid[j], s->w.val[at]);
		}
		sift_tourn_offer(t, &row);
	}
}
static bool topn_fetch(void *src, const SiftTopNWinRow *w, const AttrNumber *attnos, int n, Datum *values, bool *isnull) {
	TopNSrc *s = src;
	ItemPointerData tid;
	bool again = false, dead;
	int keyed = 0;
	for (int j; keyed < n && (j = sort_col(s, attnos[keyed])) >= 0; keyed++) {
		isnull[keyed] = (w->nulls >> j) & 1;
		values[keyed] = isnull[keyed] ? (Datum) 0 : sift_int_key_datum(s->typid[j], w->key[j]);
	}
	if (keyed == n)
		return true;
	sift_key_to_tid(w->tid, &tid);
	if (!table_index_fetch_tuple(s->fetch, &tid, s->snapshot, s->slot, &again, &dead))
		return false;
	s->fetched++;
	for (int i = 0; i < n; i++)
		values[i] = slot_getattr(s->slot, attnos[i], &isnull[i]);
	return true;
}
static void topn_close(void *src) {
	TopNSrc *s = src;
	table_index_fetch_end(s->fetch);
	ExecDropSingleTupleTableSlot(s->slot);
	table_close(s->heap, NoLock);
	MemoryContextDelete(s->cx);
}
static bool order_topn_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst) {
	const SiftF1GWalkShape sh = {.nkeys = spec->nkeys, .key = spec->key, .collid = spec->collation[0], .desc = spec->order[0].desc, .nulls_first = spec->order[0].nulls_first, .ties = spec->nkeys > 1 || spec->with_ties, .rows = Min(spec->rows, SIFT_CORDER_MAX_ROWS + 1), .skip = spec->skip, .clauses = clauses, .relid = spec->rti};
	MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift f1 topn");
	Relation index = index_open(spec->indexoid, AccessShareLock), heap = table_open(index->rd_index->indrelid, AccessShareLock);
	TopNSrc *s = MemoryContextAllocZero(cx, sizeof(TopNSrc));
	if (!sift_f1_gwalk(cx, &sh, heap, index, estate->es_snapshot, NULL, &s->w)) {
		table_close(heap, NoLock);
		index_close(index, NoLock);
		MemoryContextDelete(cx);
		return false;
	}
	GORD_ANSWERED(true);
	s->nkeys = spec->nkeys;
	for (int j = 0; j < spec->nkeys; j++) {
		s->typid[j] = spec->key[j].typid;
		s->att[j] = index->rd_index->indkey.values[spec->key[j].attno - 1];
	}
	s->cx = cx;
	s->heap = heap;
	s->snapshot = estate->es_snapshot;
	s->fetched = s->w.fetched;
	s->fetch = sift_table_index_fetch_begin(heap);
	s->slot = table_slot_create(heap, NULL);
	index_close(index, NoLock);
	*dst = (SiftAggTopNSource) {.ops = {.expand = topn_unused, .frontier_next = topn_unused, .scan = topn_scan}, .src = s, .seed = topn_seed, .fetch = topn_fetch, .close = topn_close, .fetches = topn_fetches, .skipped = s->w.skipped, .global_order = true};
	return true;
}
static double order_walk_rows(const SiftAggSpec *spec, double sel) {
	if (spec->is_table || (spec->rows_unbounded && spec->vqual != NIL) || spec->naggs > 0 || spec->nderive > 0 || spec->ext != NULL || OidIsValid(spec->text_indexoid) || spec->jsonqual != NIL)
		return -1;
	SiftF1GWalkShape sh = rows_shape(spec);
	sh.clauses = spec->vqual;
	SiftF1Rel r = sift_f1_rel_open(spec->relid, false);
	double walked = sift_f1_gwalk_rows(&sh, r.heap, r.rel, spec->indexqual, sel);
	sift_f1_rel_close(&r);
	return walked;
}
const SiftOrderOps f1_order_ops = {.sorted_by = order_sorted_by, .lead_att = order_lead_att, .scan_rows = order_scan_rows, .rows_end = order_rows_end, .rows_serves = SIFT_ROWS_ALL, .walk_rows = order_walk_rows, .topn_open = order_topn_open};
PG_FUNCTION_INFO_V1(sift_col_unit_aggs_sql);
PG_FUNCTION_INFO_V1(sift_col_unit_hists_sql);
void sift_col_pagg_spec(Relation index, SiftCPaggSpec *spec) {
	*spec = sift_col_rel(index)->f1->pagg;
	sift_ktab_spec(sift_col_rel(index)->schema, spec);
}
SiftStatus sift_cpg_pagg_index_info(Relation index, uint16 *major_out, const SiftColSchema **schema_out, void **desc_out, SiftErrBuf *err) {
	CF_TRY(err,
		*major_out = sift_col_format_major(index);
		if (*major_out != SIFT_FORMAT2_MAJOR) {
			*schema_out = sift_col_rel(index)->schema;
			*desc_out = RelationGetDescr(index);
		}
	);
}
const char *sift_cpg_pagg_attname(void *desc, int16 attno) { return NameStr(TupleDescAttr((TupleDesc) desc, attno - 1)->attname); }
static Datum key_text(Relation index, const SiftColDef *def, int64 key) {
	Oid typid = sift_col_def_typid(RelationGetDescr(index), def), outfn;
	bool isvar;
	Datum d;
	if (def->lane > 0 || def->lanes > 1)
		return CStringGetTextDatum(psprintf(INT64_FORMAT, key));
	switch (def->store == SIFT_COLS_INT ? def->type : def->store == SIFT_COLS_F4 ? SIFT_COLT_FLOAT4 : SIFT_COLT_FLOAT8) {
		case SIFT_COLT_BOOL:
			d = BoolGetDatum(key != 0);
			break;
		case SIFT_COLT_INT2:
			d = Int16GetDatum((int16) key);
			break;
		case SIFT_COLT_INT4:
			d = Int32GetDatum((int32) key);
			break;
		case SIFT_COLT_DATE:
			d = DateADTGetDatum((DateADT) key);
			break;
		case SIFT_COLT_NUMERIC:
			d = sift_col_key_numeric(def->scale, key);
			break;
		case SIFT_COLT_FLOAT4:
			d = sift_f4_datum(sift_col_f8_from_key(key));
			break;
		case SIFT_COLT_FLOAT8:
			d = Float8GetDatum(sift_col_f8_from_key(key));
			break;
		default:
			d = Int64GetDatum(key);
			break;
	}
	getTypeOutputInfo(typid, &outfn, &isvar);
	return CStringGetTextDatum(OidOutputFunctionCall(outfn, d));
}
static SiftStatus pagg_key_text_cb(void *index, const SiftColDef *def, int64 key, Datum *out, SiftErrBuf *eb) { CF_TRY(eb, *out = key_text((Relation) index, def, key)); }
static SiftStatus pagg_w128_num_cb(uint64 lo, int64 hi, int scale, Datum *out, SiftErrBuf *eb) { CF_TRY(eb, *out = sift_col_w128_numeric((((sift_w128) hi << 64) | (sift_w128) lo), scale)); }
static const PaggSqlCbs pagg_sql_cbs = {pagg_key_text_cb, pagg_w128_num_cb};
Datum sift_col_unit_aggs_sql(PG_FUNCTION_ARGS) {
	SIFT_ARG_REQUIRED(0, "sift.col_unit_agg", "index");
	SIFT_ARG_REQUIRED(1, "sift.col_unit_agg", "leaf");
	CF_CALL(NULL, sift_rs_col_unit_pagg_sql(fcinfo, false, &pagg_sql_cbs, &_sift_eb));
	return (Datum) 0;
}
Datum sift_col_unit_hists_sql(PG_FUNCTION_ARGS) {
	SIFT_ARG_REQUIRED(0, "sift.col_unit_hist", "index");
	SIFT_ARG_REQUIRED(1, "sift.col_unit_hist", "dim");
	CF_CALL(NULL, sift_rs_col_unit_pagg_sql(fcinfo, true, &pagg_sql_cbs, &_sift_eb));
	return (Datum) 0;
}
typedef struct SegCount {
	const void *seg;
	bool counted;
	Bitmapset *read;
} SegCount;
typedef struct RangeCount {
	SiftF1UnitSink sink;
	const SiftF1UnitSink *next;
	SiftAggGroup *group;
	SiftAggScanStats *stats;
	MemoryContext cx;
	int leaf;
	SiftColRange range;
	List *segs;
} RangeCount;
static bool rc_offer(void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit) {
	RangeCount *c = arg;
	const void *seg = unit->nsu == 0 ? rd->unit_seg(src, unit) : NULL;
	SegCount *s = NULL;
	if (seg != NULL)
		foreach_ptr(SegCount, it, c->segs)
			if (it->seg == seg) {
				s = it;
				break;
			}
	if (seg == NULL || (s == NULL && !sift_agg_group_takes_cells(c->group)))
		return c->next != NULL && c->next->offer(c->next->arg, rd, src, unit);
	if (s == NULL) {
		MemoryContext old = MemoryContextSwitchTo(c->cx);
		uint64 rows;
		s = palloc0(sizeof(SegCount));
		s->seg = seg;
		s->counted = rd->seg_range_count(src, unit, c->leaf, &c->range, c->cx, &rows, &s->read);
		c->segs = lappend(c->segs, s);
		MemoryContextSwitchTo(old);
		if (s->counted) {
			AggAcc acc = {.n = (int64) rows};
			sift_agg_group_merge_cells(c->group, NULL, &acc, 1);
		}
	}
	if (!s->counted || bms_is_member((int) unit->sb, s->read))
		return c->next != NULL && c->next->offer(c->next->arg, rd, src, unit);
	c->stats->grans_preagg++;
	return true;
}
static bool rc_str_side(const char **p, uint32 *len, bool *excl, const text *t, bool x) {
	const char *s = VARDATA_ANY(t);
	const uint32 n = VARSIZE_ANY_EXHDR(t);
	if (*p != NULL)
		return *len == n && *excl == x && memcmp(*p, s, n) == 0;
	*p = pnstrdup(s, n);
	*len = n;
	*excl = x;
	return true;
}
static bool rc_bind(RangeCount *c, Relation host, const SiftSrcLayout *lay, const Node *clause) {
	const OpExpr *op = (const OpExpr *) clause;
	if (!IsA(clause, OpExpr) || list_length(op->args) != 2 || !IsA(lsecond(op->args), Const))
		return false;
	const Node *vn = linitial(op->args);
	if (vn != NULL && IsA(vn, RelabelType))
		vn = (const Node *) ((const RelabelType *) vn)->arg;
	const Var *var = (const Var *) vn;
	if (vn == NULL || !IsA(vn, Var) || var->varno != 1 || var->varlevelsup != 0 || var->varattno <= 0)
		return false;
	const Const *k = lsecond(op->args);
	c->range.str = var->vartype == TEXTOID;
	const SiftSrcLeaf *l = sift_f1_heap_att_leaf(host, lay, var->varattno);
	if (k->constisnull || l == NULL || l->kind != SCL_SCALAR || l->parent >= 0 || l->path != NIL || l->wide || l->lossy || l->astext || l->scope ||
		l->typid != var->vartype || (c->range.str ? l->vtype != SCV_CODE : (l->vtype != SCV_I32 && l->vtype != SCV_I64)) || (c->leaf >= 0 && c->leaf != l->id))
		return false;
	c->leaf = l->id;
	int s = get_op_opfamily_strategy(op->opno, get_opclass_family(GetDefaultOpClass(var->vartype, BTREE_AM_OID)));
	if (s == 0)
		return false;
	if (c->range.str) {
		if (k->consttype != TEXTOID || !OidIsValid(op->inputcollid) || !get_collation_isdeterministic(op->inputcollid) || (c->range.collid != InvalidOid && c->range.collid != op->inputcollid))
			return false;
		c->range.collid = op->inputcollid;
		const text *t = DatumGetTextPP(k->constvalue);
		if ((s == BTLessStrategyNumber || s == BTLessEqualStrategyNumber || s == BTEqualStrategyNumber) && !rc_str_side(&c->range.shi, &c->range.shilen, &c->range.shi_excl, t, s == BTLessStrategyNumber))
			return false;
		return !(s == BTGreaterStrategyNumber || s == BTGreaterEqualStrategyNumber || s == BTEqualStrategyNumber) || rc_str_side(&c->range.slo, &c->range.slolen, &c->range.slo_excl, t, s == BTGreaterStrategyNumber);
	}
	int64 x = 0;
	if (sift_oid_is_int(var->vartype) && sift_oid_is_int(k->consttype))
		x = k->consttype == INT2OID ? DatumGetInt16(k->constvalue) : k->consttype == INT4OID ? DatumGetInt32(k->constvalue) : DatumGetInt64(k->constvalue);
	else if (k->consttype != var->vartype)
		return false;
	else if (var->vartype == DATEOID)
		x = DatumGetDateADT(k->constvalue);
	else if (var->vartype == TIMESTAMPOID || var->vartype == TIMESTAMPTZOID)
		x = DatumGetTimestamp(k->constvalue);
	else
		return false;
	sift_rs_eng_range_narrow_int(s, x, &c->range.lo, &c->range.hi);
	return true;
}
SiftStatus sift_r3_eng_range_count_begin(const void *va, const void *vscan, void *vcx, void *vnext, void **out_sink, SiftErrBuf *eb) {
	CF_TRY(eb,
		const SiftSrcFoldArgs *a = (const SiftSrcFoldArgs *) va;
		const SiftF1Scan *scan = (const SiftF1Scan *) vscan;
		MemoryContext cx = (MemoryContext) vcx;
		const SiftF1ReaderOps *rd = sift_f1_count_only_reader(a, scan);
		*out_sink = vnext;
		if (rd != NULL && rd->seg_range_count != NULL) {
			RangeCount *c = MemoryContextAllocZero(cx, sizeof(RangeCount));
			MemoryContext old = MemoryContextSwitchTo(cx);
			const SiftSrcLayout *lay = rd->layout(a->host);
			List *tests = list_concat_copy(a->spec->vqual, a->quals);
			bool bound = tests != NIL;
			c->leaf = -1;
			c->range = (SiftColRange){.lo = PG_INT64_MIN, .hi = PG_INT64_MAX};
			foreach_ptr(Node, t, tests)
				bound = bound && rc_bind(c, a->host, lay, t);
			MemoryContextSwitchTo(old);
			if (bound) {
				c->next = (SiftF1UnitSink *) vnext;
				c->group = a->group;
				c->stats = a->stats;
				c->cx = cx;
				c->sink = (SiftF1UnitSink){.offer = rc_offer, .arg = c};
				*out_sink = &c->sink;
			}
		}
	);
}

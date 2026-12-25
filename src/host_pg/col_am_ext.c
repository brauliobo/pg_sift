#pragma GCC diagnostic ignored "-Wmissing-prototypes"
/*
 * src/host_pg/col_am_ext.c - PostgreSQL predicate, connection-routing, and inspection hooks for col/am.
 */
#include "host_pg/col_f1_rs.h"
#include "common/hashfn.h"
#include "mb/pg_wchar.h"
#include "storage/sinval.h"
#include "utils/date.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "utils/varlena.h"
#include "col/am/int.h"
#include "col/am/preds.h"
#include "storage/lockdefs.h"
#include "col/am/conn_route.h"
#include "col/track_hear.h"
typedef struct CScanKeyView {
	int sk_flags;
	AttrNumber sk_attno;
	StrategyNumber sk_strategy;
	Oid sk_subtype;
	Oid sk_collation;
	Datum sk_argument;
	Oid coltype;
	Oid argtype;
	int32 typmod;
	int32 att_typmod;
	bool is_range_type;
} CScanKeyView;
extern SiftStatus sift_rs_col_key_preds(const ScanKeyData *keys, int nkeys, ColKeys *k, SiftColPred *preds, bool *out_ok, SiftErrBuf *err);
void sift_r3_rel_cache_snap_state(uint64 *inval, uint32 *cid, uint32 *xmin, uint32 *xmax, uint32 *xcnt) {
	Snapshot snap = ActiveSnapshotSet() ? GetActiveSnapshot() : NULL;
	*inval = SharedInvalidMessageCounter;
	*cid = GetCurrentCommandId(false);
	*xmin = snap != NULL ? snap->xmin : InvalidTransactionId;
	*xmax = snap != NULL ? snap->xmax : InvalidTransactionId;
	*xcnt = snap != NULL ? snap->xcnt : 0;
}
SiftStatus sift_r3_rel_private_try(Relation idx, MemoryContext cx, SiftColRel **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_rel_private(idx, cx));
}
bool sift_col_rekey(Relation idx, int attno, const char *from, const char *to) {
	CF_RET(idx, bool, false, sift_rs_col_rekey(idx, attno, from, to,&_cf_o, &_sift_eb));
}
bool sift_col_index_stale(Oid oid) {
	Relation idx = index_open(oid, AccessShareLock);
	bool s = sift_col_is_index(idx) && sift_col_rel(idx)->stale;
	index_close(idx, AccessShareLock);
	return s;
}
void sift_col_rel_file_view_close(Relation v) {
	RelationCloseSmgr(v);
	MemoryContextDelete(v->rd_indexcxt);
	pfree(v);
}
uint16 sift_col_format_major(Relation idx) { return sift_col_ops(idx)->major; }
uint16 sift_col_index_oid_format(Oid oid) {
	CF_RET(NULL, uint16, 0, sift_rs_col_oid_format(oid, false,&_cf_o, &_sift_eb));
}
uint16 sift_col_index_oid_engine(Oid oid) {
	CF_RET(NULL, uint16, 0, sift_rs_col_oid_format(oid, true,&_cf_o, &_sift_eb));
}
MemoryContext sift_col_rel_rowcxt(SiftColRel *r) {
	if (r->rowcxt == NULL)
		r->rowcxt = AllocSetContextCreate(GetMemoryChunkContext(r), "sift cache col insert", ALLOCSET_SMALL_SIZES);
	return r->rowcxt;
}
SiftColRel *sift_col_rel_private(Relation idx, MemoryContext cx) {
	SiftColRel *r = NULL;
	SIFT_RS_CALL(idx, sift_rs_col_build_rel(idx, cx, &r, &_sift_eb));
#ifdef SIFT_TESTING
	sift_col_test_inval(idx);
#endif
	return r;
}
Relation sift_col_peer_open(Oid oid) {
	Relation p = RelationIdGetRelation(oid);
	SIFT_INVARIANT(RelationIsValid(p), "sift: index %u of a locked table does not exist", oid);
	return p;
}
void sift_col_peer_close(Relation p) { RelationClose(p); }
const SiftColIndexMeta *sift_col_index_defs(Relation idx) {
	SiftColRel *r = sift_col_rel(idx); /* check-memory: allow no lock or catalog read before last use */
	r->meta.valid = idx->rd_index->indisvalid && idx->rd_index->indisready && idx->rd_index->indislive;
	r->meta.partial = !heap_attisnull(idx->rd_indextuple, Anum_pg_index_indpred, NULL);
	return &r->meta;
} /* check-memory: allow no lock or catalog read before last use */
const char *sift_col_leaf_name(Relation idx, const SiftColDef *def) {
	return def->path[0] ? def->path : NameStr(TupleDescAttr(RelationGetDescr(idx), def->attno - 1)->attname);
}
Node *sift_col_att_expr(Relation idx, int attno) {
	AttrNumber ha = idx->rd_index->indkey.values[attno - 1];
#ifdef SIFT_TESTING
	sift_col_test_inval(idx);
#endif
	if (ha != 0) {
		Form_pg_attribute a = TupleDescAttr(RelationGetDescr(idx), attno - 1);
		return (Node *) makeVar(1, ha, a->atttypid, a->atttypmod, a->attcollation, 0);
	}
	{
		List *ex = RelationGetIndexExpressions(idx);
		int k = 0;
		for (int i = 0; i < attno - 1; i++)
			if (idx->rd_index->indkey.values[i] == 0)
				k++;
		return (Node *) copyObject(list_nth(ex, k));
	}
}
void sift_col_plan_end(bool started) { SIFT_RS_CALL(NULL, sift_rs_col_plan_end(started, &_sift_eb)); }
MemoryContext sift_col_plan_memo(uint64 *plan) {
	CF_RET(NULL, MemoryContext, NULL, sift_rs_col_plan_memo(plan,&_cf_o, &_sift_eb));
}
MemoryContext sift_col_plan_cache_memo(uint64 *epoch) {
	CF_RET(NULL, MemoryContext, NULL, sift_rs_col_plan_cache_memo(epoch,&_cf_o, &_sift_eb));
}
const SiftColRel *sift_col_plan_rel(Relation idx) { CF_RET(idx, const SiftColRel *, NULL, sift_rs_col_plan_rel(idx,&_cf_o, &_sift_eb)); }
bool sift_col_is_index(Relation idx) { return idx->rd_rel->relam == sift_col_am_oid(); }
bool sift_col_is_index_oid(Oid oid) {
	Relation r = RelationIdGetRelation(oid);
	bool col;
	if (!RelationIsValid(r))
		return false;
	col = r->rd_rel->relam != sift_catalog()->am && sift_col_is_index(r);
	RelationClose(r);
	return col;
}
Oid sift_col_am_oid(void) { return sift_catalog()->col_am; }
SiftStatus sift_r3_pred_key_value_try(Oid argtype, int32 typmod, Datum d, SiftColValue *v, SiftErrBuf *err) {
	CF_TRY(err,
		*v = (SiftColValue) {.tag = SIFT_COLTAG_UNKNOWN};
		switch (argtype) {
		case INT2OID:
			v->v.i = DatumGetInt16(d);
			break;
		case INT4OID: case DATEOID:
			v->v.i = DatumGetInt32(d);
			break;
		case INT8OID: case TIMESTAMPOID: case TIMESTAMPTZOID:
			v->v.i = DatumGetInt64(d);
			break;
		case BOOLOID:
			v->v.i = DatumGetBool(d);
			break;
		case FLOAT4OID:
			v->v.f = sift_f4_datum_wide(d);
			break;
		case FLOAT8OID:
			v->v.f = DatumGetFloat8(d);
			break;
		case TEXTOID: case VARCHAROID: case BYTEAOID: {
			struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));
			v->v.s = VARDATA_ANY(t);
			v->len = VARSIZE_ANY_EXHDR(t);
			break;
		}
		case BPCHAROID: {
			struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));
			const char *s = VARDATA_ANY(t);
			int len = sift_rs_col_bpchar_trimmed_len(s, VARSIZE_ANY_EXHDR(t));
			int pad = sift_rs_col_bpchar_pad_spaces(typmod, pg_mbstrlen_with_len(s, len));
			if (pad > 0) {
				char *buf = palloc(len + pad);
				memcpy(buf, s, len);
				memset(buf + len, ' ', pad);
				s = buf;
				len += pad;
			}
			v->v.s = s;
			v->len = len;
			break;
		}
		case UUIDOID:
			v->v.s = (const char *) DatumGetUUIDP(d);
			v->len = UUID_LEN;
			break;
		default:
			SIFT_INVARIANT(false, "sift_col: no scan on a key of type %u", argtype);
		}
	);
}
SiftStatus sift_r3_pred_date_midnight_try(Oid totype, DateADT day, int64 *out_ts, SiftErrBuf *err) {
	CF_TRY(err,
		int ovf = 0;
		*out_ts = totype == TIMESTAMPOID ? sift_date_to_ts(day, &ovf) : sift_date_to_tz(day, &ovf);
	);
}
SiftStatus sift_r3_pred_tz_to_date_try(Datum d, DateADT *out_day, bool *out_valid, SiftErrBuf *err) {
	CF_TRY(err,
		DateADT day = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, d));
		*out_day = day;
		*out_valid = IS_VALID_DATE(day - 1) && IS_VALID_DATE(day + 1);
	);
}
SiftStatus sift_r3_pred_ts_to_tz_try(Datum d, int64 *out_tz, int *out_ovf, SiftErrBuf *err) {
	CF_TRY(err,
		*out_ovf = 0;
		*out_tz = sift_ts_to_tz(DatumGetTimestamp(d), out_ovf);
	);
}
bool sift_r3_pred_db_encoding_allows_like(void) { return GetDatabaseEncoding() == PG_UTF8 || pg_database_encoding_max_length() <= 1; }
uint32 sift_r3_pred_hash_bytes(const unsigned char *data, int len) { return hash_bytes(data, len); }
SiftStatus sift_r3_pred_coll_deterministic_try(Oid collid, bool *out_det, SiftErrBuf *err) {
	CF_TRY(err, *out_det = get_collation_isdeterministic(collid));
}
static const TypeCacheEntry *key_base_type_c(Oid type, int32 *typmod) {
	const TypeCacheEntry *e = lookup_type_cache(type, TYPECACHE_DOMAIN_BASE_INFO);
	if (!OidIsValid(e->domainBaseType))
		return e;
	if (typmod != NULL)
		*typmod = e->domainBaseTypmod;
	return lookup_type_cache(e->domainBaseType, 0);
}
SiftStatus sift_r3_pred_deconstruct_array_try(Datum arr_d, Oid *out_elemtype, Datum **out_el, bool **out_nl, int *out_n, SiftErrBuf *err) {
	CF_TRY(err,
		ArrayType *arr = DatumGetArrayTypeP(arr_d);
		Oid at = ARR_ELEMTYPE(arr);
		int16 len;
		bool byval;
		char align;
		*out_elemtype = key_base_type_c(at, NULL)->type_id;
		get_typlenbyvalalign(at, &len, &byval, &align);
		deconstruct_array(arr, at, len, byval, align, out_el, out_nl, out_n);
	);
}
SiftStatus sift_r3_pred_numeric_fits_try(int scale, Datum val, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_numeric_key_fits(scale, val));
}
SiftStatus sift_r3_pred_numeric_key_try(int scale, Datum val, int round, int64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_numeric_key(scale, val, (SiftColRound) round));
}
SiftStatus sift_r3_pred_shape_test_try(const SiftColDef *def, Oid coltype, int op, Datum arg, const char **out, SiftErrBuf *err) {
	CF_TRY(err,
		bool nul = false;
		SiftColWTest *t = palloc(sizeof(SiftColWTest));
		sift_colw_test(def, coltype, op, 1, &arg, &nul, CurrentMemoryContext, t);
		*out = (const char *) t;
	);
}
SiftStatus sift_r3_pred_text_datum_bytes_try(Datum d, const char **out_ptr, int *out_len, SiftErrBuf *err) {
	CF_TRY(err,
		text *name = DatumGetTextPP(d);
		*out_ptr = VARDATA_ANY(name);
		*out_len = VARSIZE_ANY_EXHDR(name);
	);
}
SiftStatus sift_r3_pred_key_leaf_try(int (*fn)(const void *, int, const char *, int), const void *arg, int attno, const char *key, int len, int *out, SiftErrBuf *err) {
	CF_TRY(err, *out = fn(arg, attno, key, len));
}
SiftStatus sift_r3_pred_extract_scankey_try(const ScanKeyData *keys, int idx, TupleDesc idesc, CScanKeyView *out, SiftErrBuf *err) {
	CF_TRY(err,
		const ScanKeyData *k = &keys[idx];
		Form_pg_attribute att = TupleDescAttr(idesc, k->sk_attno - 1);
		int32 typmod = att->atttypmod;
		const TypeCacheEntry *type = key_base_type_c(att->atttypid, &typmod);
		Oid coltype = type->type_id;
		Oid argtype = OidIsValid(k->sk_subtype) && k->sk_subtype != coltype ? key_base_type_c(k->sk_subtype, NULL)->type_id : coltype;
		*out = (CScanKeyView) {k->sk_flags, k->sk_attno, k->sk_strategy, k->sk_subtype, k->sk_collation, k->sk_argument, coltype, argtype, typmod, att->atttypmod, type->typtype == TYPTYPE_RANGE};
	);
}
SiftStatus sift_r3_pred_or_consts_try(const Node *q, Oid *opno, Datum **vals, int *nvals, const Var **out_var, SiftErrBuf *err) {
	CF_TRY(err,
		const List *args = IsA(q, OpExpr) ? ((const OpExpr *) q)->args : IsA(q, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) q)->useOr ? ((const ScalarArrayOpExpr *) q)->args : NIL;
		const bool flip = IsA(q, OpExpr) && list_length(args) == 2 && IsA(linitial(args), Const);
		const Var *v = list_length(args) == 2 ? list_nth(args, flip) : NULL;
		const Const *c = v != NULL ? list_nth(args, !flip) : NULL;
		if (v == NULL || !IsA(v, Var) || !IsA(c, Const) || c->constisnull) {
			*out_var = NULL;
		} else if (IsA(q, OpExpr)) {
			*opno = flip ? get_commutator(((const OpExpr *) q)->opno) : ((const OpExpr *) q)->opno;
			*vals = palloc_object(Datum);
			**vals = c->constvalue;
			*nvals = 1;
			*out_var = v;
		} else {
			bool *nulls;
			int16 len;
			bool byval;
			char align;
			int n = 0;
			ArrayType *at = DatumGetArrayTypeP(c->constvalue);
			*opno = ((const ScalarArrayOpExpr *) q)->opno;
			get_typlenbyvalalign(ARR_ELEMTYPE(at), &len, &byval, &align);
			deconstruct_array(at, ARR_ELEMTYPE(at), len, byval, align, vals, &nulls, nvals);
			for (int i = 0; i < *nvals; i++)
				if (!nulls[i])
					(*vals)[n++] = (*vals)[i];
			*nvals = n;
			*out_var = v;
		}
	);
}
SiftStatus sift_r3_pred_handed_sel_try(PlannerInfo *root, const IndexPath *path, bool infix, Selectivity *out_sel, SiftErrBuf *err) {
	CF_TRY(err,
		const IndexOptInfo *index = path->indexinfo;
		List *quals = NIL;
		foreach_node(IndexClause, ic, path->indexclauses) {
			foreach_node(RestrictInfo, ri, ic->indexquals) {
				const OpExpr *op = (const OpExpr *) ri->clause;
				Expr *handed = NULL;
				if (IsA(op, OpExpr) && list_length(op->args) == 2 && IsA(lsecond(op->args), Const) && !((const Const *) lsecond(op->args))->constisnull &&
					get_op_opfamily_strategy(op->opno, index->opfamily[ic->indexcol]) == COL_STRAT_LIKE) {
					const Const *c = lsecond(op->args);
					const char *pat = TextDatumGetCString(c->constvalue);
					char *hpat = NULL;
					int kind = 0;
					SIFT_RS_CALL(NULL, sift_rs_col_like_handed_pattern(pat, (int) strlen(pat), infix, &hpat, &kind, &_sift_eb));
					if (kind == 1)
						handed = make_opclause(op->opno, op->opresulttype, false, linitial(op->args), (Expr *) makeConst(c->consttype, c->consttypmod, c->constcollid, -1, CStringGetTextDatum(hpat), false, false), op->opcollid, op->inputcollid);
					else if (kind == 2) {
						NullTest *nt = makeNode(NullTest);
						nt->arg = linitial(op->args);
						nt->nulltesttype = IS_NOT_NULL;
						nt->location = -1;
						handed = (Expr *) nt;
					}
				}
				quals = lappend(quals, handed != NULL ? (Node *) handed : (Node *) ri);
			}
		}
		*out_sel = quals == NIL ? 1.0 : clauselist_selectivity(root, quals, index->rel->relid, JOIN_INNER, NULL);
	);
}
SiftStatus sift_r3_pred_eq_info_try(const OpExpr *eq, Oid *collid, Oid *basetype, int32 *typmod, Datum *val, SiftErrBuf *err) {
	CF_TRY(err,
		const Const *k = lsecond(eq->args);
		*collid = eq->inputcollid;
		*basetype = getBaseType(k->consttype);
		*typmod = k->consttypmod;
		*val = k->constvalue;
	);
}
void key_value(Oid at, int32 tm, Datum d, SiftColValue *v) { SIFT_RS_CALL(NULL, sift_rs_col_key_value(at, tm, d, v, &_sift_eb)); }
int xtime_bound(Oid ct, Oid at, Datum d, int *s, int64 *v) {
	CF_RET(NULL, int, 0, sift_rs_col_xtime_bound(ct, at, d, s, v,&_cf_o, &_sift_eb));
}
const Var *sift_col_or_consts(const Node *q, Oid *opno, Datum **vals, int *nvals) { CF_RET(NULL, const Var *, NULL, sift_rs_col_or_consts(q, opno, vals, nvals,&_cf_o, &_sift_eb)); }
Selectivity sift_col_handed_sel(PlannerInfo *root, const IndexPath *path, bool infix) {
	CF_RET(NULL, Selectivity, 1.0, sift_rs_col_handed_sel(root, path, infix,&_cf_o, &_sift_eb));
}
bool sift_col_eq_pred(int leaf, const OpExpr *eq, SiftColPred *p, SiftColValue *v) {
	CF_RET(NULL, bool, false, sift_rs_col_eq_pred(leaf, eq, p, v,&_cf_o, &_sift_eb));
}
bool sift_col_key_preds(const ScanKeyData *keys, int nkeys, ColKeys *k, SiftColPred *preds) {
	CF_RET(NULL, bool, false, sift_rs_col_key_preds(keys, nkeys, k, preds,&_cf_o, &_sift_eb));
}
bool scan_preds(IndexScanDesc scan, ColKeys *k, SiftColPred *preds) { return sift_col_key_preds(scan->keyData, scan->numberOfKeys, k, preds); }
typedef struct CServingCandInfo {
	Oid index_oid;
	bool is_sift_col;
	bool is_ready;
	bool is_valid;
	bool is_quarantined;
	const char *track_changes;
	bool tracks_key;
	bool covers_key_col;
	bool parent_track_deaf;
	bool f2_jid_uninspected_ok;
	bool f2_jid_inspected_ok;
	uint16 in_service_major;
	bool accepts_auto_key;
} CServingCandInfo;
typedef struct CJrnlCoversInfo {
	bool index_ready;
	bool indisvalid;
	bool indislive;
	bool is_col_index;
	bool is_partial;
	bool jrnl_on;
	uint16 format_major;
	bool track_ctid;
	bool key_not_null_validated;
} CJrnlCoversInfo;
extern SiftStatus sift_rs_conn_parents(Relation heap, Relation index, const SiftConnSpecs *specs, SiftConnParent *out, int *out_n, SiftErrBuf *err);
static uint16 peek_major_c(Relation idx) {
	SiftMetaPeek p = sift_meta_peek_format(idx);
	return p.status == SIFT_FMT_KNOWN ? p.major : 0;
}
static uint16 in_service_major_c(Relation idx) {
	SiftMetaPeek p;
	if (!sift_col_is_index(idx) || sift_index_quarantined(idx))
		return 0;
	p = sift_meta_peek_format(idx);
	return p.status == SIFT_FMT_KNOWN && !(p.flags & SIFT_META_QUARANTINED) ? p.major : 0;
}
static bool tracks_key_c(Relation idx, AttrNumber key) {
	const char *rk = sift_col_options_row_key(idx);
	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(idx); i++)
		if (strcmp(NameStr(TupleDescAttr(RelationGetDescr(idx), i)->attname), rk) == 0)
			return idx->rd_index->indkey.values[i] == key;
	return false;
}
SiftStatus sift_r3_conn_jrnl_covers_info_try(Relation heap, Relation index, CJrnlCoversInfo *out, SiftErrBuf *err) {
	CF_TRY(err,
		memset(out, 0, sizeof(*out));
		out->index_ready = sift_index_ready(index);
		out->indisvalid = index->rd_index->indisvalid;
		out->indislive = index->rd_index->indislive;
		out->is_col_index = sift_col_is_index(index);
		if (out->index_ready && out->indisvalid && out->indislive && out->is_col_index) {
			out->is_partial = RelationGetIndexPredicate(index) != NIL;
			if (!out->is_partial && (out->jrnl_on = sift_jrnl_on(index))) {
				out->format_major = sift_col_ops(index)->major;
				out->track_ctid = sift_col_track_ctid(index);
				if (out->format_major != SIFT_FORMAT2_MAJOR && !out->track_ctid) {
					AttrNumber key = sift_col_row_key_attno(index, heap);
					out->key_not_null_validated = key > 0 && TupleDescAttr(RelationGetDescr(heap), key - 1)->attnotnull &&
												  sift_att_notnull_validated(RelationGetRelid(heap), key);
				}
			}
		}
	);
}
SiftStatus sift_r3_conn_collect_serving_cands_try(Relation parent, AttrNumber key, CServingCandInfo **out_cands, int *out_n, SiftErrBuf *err) {
	CF_TRY(err,
		List *oids = RelationGetIndexList(parent);
		int n = list_length(oids), i = 0;
		CServingCandInfo *arr = n > 0 ? palloc0(n * sizeof(CServingCandInfo)) : NULL;
		bool deaf = sift_col_track_deaf(parent) != NULL;
		foreach_oid(ioid, oids) {
			Relation idx = index_open(ioid, AccessShareLock);
			CServingCandInfo *c = &arr[i++];
			c->index_oid = ioid;
			c->is_sift_col = sift_col_is_index(idx);
			c->is_ready = sift_index_ready(idx);
			c->is_valid = idx->rd_index->indisvalid;
			c->parent_track_deaf = deaf;
			if (c->is_sift_col && c->is_ready && c->is_valid) {
				const char *rk = sift_col_options_row_key(idx);
				bool auto_or_off = sift_rs_col_conn_rk_auto_or_off(rk);
				c->track_changes = pstrdup(rk);
				c->tracks_key = !auto_or_off && tracks_key_c(idx, key);
				c->covers_key_col = sift_conn_index_column(idx, key) != InvalidAttrNumber;
				if (auto_or_off && !deaf)
					c->f2_jid_uninspected_ok = sift_f2_journal_resolve(parent, idx, key, false).status == SIFT_JID_OK;
				if (sift_rs_col_conn_cand_wants_major(auto_or_off, c->f2_jid_uninspected_ok, rk, c->covers_key_col, c->tracks_key)) {
					uint16 maj = in_service_major_c(idx);
					c->in_service_major = maj;
					if (maj != 0) {
						c->accepts_auto_key = sift_col_ops_of_major(maj)->journal->accepts_auto_key;
						if (maj == SIFT_FORMAT2_MAJOR)
							c->f2_jid_inspected_ok = sift_f2_journal_resolve(parent, idx, key, true).status == SIFT_JID_OK;
					}
				}
			}
			index_close(idx, AccessShareLock);
		}
		list_free(oids);
		*out_cands = arr;
		*out_n = n;
	);
}
SiftStatus sift_r3_conn_resolve_parent_rel_try(Relation heap, Relation index, const SiftConnSpec *s, Relation *parent_out, AttrNumber *key_out, int *err_kind, SiftErrBuf *err) {
	CF_TRY(err,
		Oid poid = sift_conn_relation_oid(RelationGetRelid(heap), s->parent_schema, s->parent_table, AccessShareLock, false);
		AttrNumber fk = get_attnum(RelationGetRelid(heap), s->fk);
		bool fk_ok = fk != InvalidAttrNumber && sift_conn_index_column(index, fk) != InvalidAttrNumber;
		bool fk_int = fk_ok && sift_conn_integer_type(TupleDescAttr(RelationGetDescr(heap), fk - 1)->atttypid);
		bool self_ref = poid == RelationGetRelid(heap);
		int ek = sift_rs_col_conn_parent_err(fk_ok, fk_int, self_ref, true, true);
		if (ek == 0) {
			bool plain, key_ok = false;
			*parent_out = table_open(poid, AccessShareLock);
			plain = (*parent_out)->rd_rel->relkind == RELKIND_RELATION && (*parent_out)->rd_rel->relam == HEAP_TABLE_AM_OID;
			if (plain)
				key_ok = (*key_out = get_attnum(poid, s->parent_key)) != InvalidAttrNumber;
			ek = sift_rs_col_conn_parent_err(true, true, false, plain, key_ok);
		}
		*err_kind = ek;
	);
}
SiftStatus sift_r3_conn_table_close_nolock_try(Relation rel, SiftErrBuf *err) {
	CF_TRY(err, table_close(rel, NoLock));
}
SiftStatus sift_r3_conn_major_of_try(Oid oid, uint16 *out, SiftErrBuf *err) {
	CF_TRY(err,
		Relation idx = index_open(oid, AccessShareLock);
		*out = peek_major_c(idx);
		index_close(idx, AccessShareLock);
	);
}
SiftStatus sift_r3_conn_rel_name_try(Oid oid, char **out, SiftErrBuf *err) {
	CF_TRY(err, *out = get_rel_name(oid));
}
SiftStatus sift_r3_conn_format_major_try(Relation idx, uint16 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_format_major(idx));
}
SiftStatus sift_r3_conn_specs_try(Relation idx, SiftConnSpecs **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_conn_specs(idx));
}
SiftStatus sift_r3_conn_route_format1_precheck_try(Relation heap, Relation index, bool *out_f1, SiftErrBuf *err) {
	CF_TRY(err,
		bool f1 = sift_col_is_scope_journal(index);
		if (!f1) {
			Oid origin;
			List *children = sift_conn_build_children(heap, index, &origin);
			foreach_oid(child, children) {
				if (sift_col_is_index_oid(child)) {
					Relation cidx = index_open(child, AccessShareLock);
					uint16 m = peek_major_c(cidx);
					index_close(cidx, AccessShareLock);
					if (m == SIFT_FORMAT_MAJOR) {
						f1 = true;
						break;
					}
				}
			}
			if (!f1 && children != NIL) {
				List *u = sift_scope_users(origin);
				f1 = u != NIL;
				list_free(u);
			}
			list_free(children);
		}
		*out_f1 = f1;
	);
}
bool sift_jrnl_on(Relation idx) {
	CF_RET(idx, bool, false, sift_rs_jrnl_on(idx,&_cf_o, &_sift_eb));
}
bool sift_jrnl_covers_rows(Relation h, Relation idx) {
	CF_RET(idx, bool, false, sift_rs_jrnl_covers_rows(h, idx,&_cf_o, &_sift_eb));
}
SiftConnWhy sift_jrnl_take(Relation h, Relation idx, Snapshot s, SiftConnStamp *st) { CF_RET(idx, int, 0, sift_rs_jrnl_take(h, idx, s, st,&_cf_o, &_sift_eb)); }
SiftConnWhy sift_jrnl_vouches(Relation h, Relation idx, const SiftConnStamp *st, Snapshot s) { CF_RET(idx, int, 0, sift_rs_jrnl_vouches(h, idx, st, s,&_cf_o, &_sift_eb)); }
SiftConnStamp sift_scope_journal_read_stamp(Relation rel, const SiftConnStamp *st, Snapshot s) {
	CF_RET(rel, SiftConnStamp, {0}, sift_rs_scope_journal_read_stamp(rel, st, s,&_cf_o, &_sift_eb));
}
uint64 sift_jrnl_inserted_rows(Relation h, Relation idx, const SiftConnStamp *st, Snapshot s) {
	CF_RET(idx, uint64, 0, sift_rs_jrnl_inserted_rows(h, idx, st, s,&_cf_o, &_sift_eb));
}
SiftConnWhy sift_jrnl_changed(Relation h, Relation idx, const SiftConnStamp *st, Snapshot s, uint32 cap, bool hr, SiftConnKeys *out) { CF_RET(idx, int, 0, sift_rs_jrnl_changed(h, idx, st, s, cap, hr, out,&_cf_o, &_sift_eb)); }
bool sift_jrnl_unchanged(Relation h, Relation idx, const SiftConnStamp *st, Snapshot s) {
	CF_RET(idx, bool, false, sift_rs_jrnl_unchanged(h, idx, st, s,&_cf_o, &_sift_eb));
}
Oid sift_conn_serving_index(Relation p, AttrNumber k, uint16 wm) {
	CF_RET(p, Oid, InvalidOid, sift_rs_conn_serving_index(p, k, wm,&_cf_o, &_sift_eb));
}
int sift_conn_parents(Relation h, Relation idx, const SiftConnSpecs *sp, SiftConnParent *out) {
	CF_RET(idx, int, 0, sift_rs_conn_parents(h, idx, sp, out,&_cf_o, &_sift_eb));
}
Oid sift_conn_route_serving(Relation h, Relation idx, const SiftConnSpec *s, Relation *p) {
	CF_RET(idx, Oid, InvalidOid, sift_rs_conn_route_serving(h, idx, s, p,&_cf_o, &_sift_eb));
}
bool sift_conn_route_format1(Relation h, Relation idx) {
	CF_RET(idx, bool, false, sift_rs_conn_route_format1(h, idx,&_cf_o, &_sift_eb));
}
void sift_conn_route_check_parents(Relation h, Relation idx, uint16 m) { SIFT_RS_CALL(idx, sift_rs_conn_route_check_parents(h, idx, m, &_sift_eb)); }
void sift_conn_route_alter(Relation h, Relation idx) { SIFT_RS_CALL(idx, sift_rs_conn_route_alter(h, idx, &_sift_eb)); }
PG_FUNCTION_INFO_V1(sift_col_conn_state);
PG_FUNCTION_INFO_V1(sift_col_conn_fill);
PG_FUNCTION_INFO_V1(sift_col_connection_state);
PG_FUNCTION_INFO_V1(sift_col_connection_fill);
PG_FUNCTION_INFO_V1(sift_col_connection_list);
Datum sift_col_conn_state(PG_FUNCTION_ARGS) {
	Relation idx = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	uint16 major = in_service_major_c(idx);
	Relation heap = table_open(idx->rd_index->indrelid, AccessShareLock);
	SiftConnStamp st;
	SiftErrCtx ctx;
	Datum v[3];
	bool nulls[3] = {true, true, false};
	uint64 lin = 0, recs = 0;
	v[2] = CStringGetTextDatum(sift_conn_why_name(SIFT_CONN_NO_JOURNAL));
	if (major != 0) {
		const SiftColJournalOps *j = sift_col_ops_of_major(major)->journal;
		sift_errctx_push_diagnostic(&ctx, RelationGetRelid(idx));
		nulls[0] = nulls[1] = !j->state(idx, &lin, &recs);
		v[2] = CStringGetTextDatum(sift_conn_why_name(j->take(heap, idx, GetTransactionSnapshot(), &st)));
		sift_errctx_pop(&ctx);
	}
	v[0] = Int64GetDatum((int64) lin);
	v[1] = Int64GetDatum((int64) recs);
	table_close(heap, NoLock);
	index_close(idx, NoLock);
	PG_RETURN_DATUM(sift_result_row(fcinfo, v, nulls));
}
Datum sift_conn_fill_none(Relation idx, FunctionCallInfo fcinfo) {
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftConnSpecs *sp;
	InitMaterializedSRF(fcinfo, 0);
	sp = sift_conn_specs(idx);
	for (int c = 0; sp != NULL && c < sp->n; c++) {
		Datum v[3] = {Int32GetDatum(c + 1), Int64GetDatum(0), Int64GetDatum(0)};
		bool nl[3] = {false};
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nl);
	}
	return (Datum) 0;
}
Datum sift_col_conn_fill(PG_FUNCTION_ARGS) {
	Relation idx = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	uint16 major = in_service_major_c(idx);
	SiftErrCtx ctx;
	Datum res;
	if (major == 0)
		res = sift_conn_fill_none(idx, fcinfo);
	else {
		sift_errctx_push_diagnostic(&ctx, RelationGetRelid(idx));
		res = sift_col_ops_of_major(major)->journal->fill(idx, fcinfo);
		sift_errctx_pop(&ctx);
	}
	index_close(idx, NoLock);
	return res;
}
Datum sift_col_connection_state(PG_FUNCTION_ARGS) { return sift_col_conn_state(fcinfo); }
Datum sift_col_connection_fill(PG_FUNCTION_ARGS) { return sift_col_conn_fill(fcinfo); }
Datum sift_col_connection_list(PG_FUNCTION_ARGS) {
	Relation idx = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftConnSpecs *sp;
	InitMaterializedSRF(fcinfo, 0);
	sp = sift_conn_specs(idx);
	for (int c = 0; sp != NULL && c < sp->n; c++) {
		Oid poid = sift_conn_relation_oid(idx->rd_index->indrelid, sp->c[c]->parent_schema, sp->c[c]->parent_table, NoLock, true);
		Oid pidx = InvalidOid;
		Relation parent;
		AttrNumber key;
		uint16 maj = peek_major_c(idx);
		if (OidIsValid(poid) && maj != 0 && (parent = try_relation_open(poid, AccessShareLock)) != NULL) {
			if (parent->rd_rel->relkind == RELKIND_RELATION && parent->rd_rel->relam == HEAP_TABLE_AM_OID && (key = get_attnum(poid, sp->c[c]->parent_key)) != InvalidAttrNumber)
				pidx = sift_conn_serving_index(parent, key, maj);
			table_close(parent, NoLock);
		}
		{
			Datum v[5] = {Int32GetDatum(c + 1), CStringGetTextDatum(sp->c[c]->fk), CStringGetTextDatum(sift_conn_text(sp->c[c])), ObjectIdGetDatum(pidx), BoolGetDatum(sp->automatic)};
			bool nl[5] = {false, false, false, !OidIsValid(pidx), false};
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nl);
		}
	}
	index_close(idx, NoLock);
	return (Datum) 0;
}

#pragma GCC diagnostic ignored "-Wmissing-prototypes"
/*
 * src/host_pg/col_am_meta.c - PostgreSQL reloptions and relcache host hooks for col/am.
 */
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#include "access/reloptions.h"
#include "utils/varlena.h"
#include "col/am/int.h"
#include "col/api/ident.h"
#include "col/f1/build.h"
#include "col/f1/colspool.h"
#include "col/f1/conn/conn.h"
#include "col/f1/setsum.h"
#include "col/f2/compact/epoch.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/preagg/v2.h"
#include "col/hll.h"
#include "col/kll.h"
#include "col/shred/shred.h"
#include "core/maint/options.h"
typedef struct CDefPair {
	const char *name;
	const char *val;
} CDefPair;
typedef struct CReloptDesc {
	int kind;
	const char *name;
	const char *desc;
	int default_int;
	int min_int;
	int max_int;
	double default_real;
	double min_real;
	double max_real;
	bool default_bool;
	const char *default_str;
	int validator_id;
	int lockmode;
} CReloptDesc;
int sift_col_unit_rows = 0;
Oid sift_col_building = InvalidOid;
static relopt_kind col_relopt_kind;
static MemoryContextCallback plan_memo_cb = {.func = sift_rs_col_plan_memo_reset};
static relopt_enum_elt_def array_lengths_names[] = {{"auto", SIFT_COL_ARRLEN_AUTO}, {"on", SIFT_COL_ARRLEN_ON}, {"true", SIFT_COL_ARRLEN_ON}, {"off", SIFT_COL_ARRLEN_OFF}, {"false", SIFT_COL_ARRLEN_OFF}, {NULL}};
static relopt_enum_elt_def dict_lookup_names[] = {{"auto", SIFT_COL_DICT_AUTO}, {"on", SIFT_COL_DICT_ON}, {"true", SIFT_COL_DICT_ON}, {"off", SIFT_COL_DICT_OFF}, {"false", SIFT_COL_DICT_OFF}, {NULL}};
static const relopt_parse_elt col_relopt_tab[] = {
	SIFT_MAINT_RELOPTS,
	{"compact_l0_threshold", RELOPT_TYPE_INT, offsetof(SiftColOptions, compact_l0_threshold)},
	{"dead_scale_factor", RELOPT_TYPE_REAL, offsetof(SiftColOptions, dead_scale_factor)},
	{"write_buffer_limit", RELOPT_TYPE_INT, offsetof(SiftColOptions, write_buffer_limit)},
	{"dead_rewrite_pct", RELOPT_TYPE_INT, offsetof(SiftColOptions, dead_rewrite_pct)},
	{"vacuum_truncate", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, vacuum_truncate)},
	{"paths", RELOPT_TYPE_STRING, offsetof(SiftColOptions, paths)},
	{"compression", RELOPT_TYPE_STRING, offsetof(SiftColOptions, compression)},
	{"preagg", RELOPT_TYPE_STRING, offsetof(SiftColOptions, preagg)},
	{"buckets", RELOPT_TYPE_STRING, offsetof(SiftColOptions, buckets)},
	{"rollup", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup)},
	{"rollup_dims", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_dims)},
	{"rollup_leaves", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_leaves)},
	{"rollup_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_columns)},
	{"calendar_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, calendar_columns)},
	{"rollup_on_demand", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, rollup_on_demand)},
	{"cluster_advice", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, cluster_advice)},
	{"cube_minmax", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, cube_minmax)},
	{"key_table", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, key_table)},
	{"array_lengths", RELOPT_TYPE_ENUM, offsetof(SiftColOptions, array_lengths)},
	{"dict_lookup", RELOPT_TYPE_ENUM, offsetof(SiftColOptions, dict_lookup)},
	{"return_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, return_columns)},
	{"superunit", RELOPT_TYPE_INT, offsetof(SiftColOptions, superunit)},
	{"order_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_columns)},
	{"order_array_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_array_columns)},
	{"key_order", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_order)},
	{"order_layout", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_layout)},
	{"order_array_group", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_array_group)},
	{"hll_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, hll_columns)},
	{"sketches", RELOPT_TYPE_STRING, offsetof(SiftColOptions, sketches)},
	{"skip_index", RELOPT_TYPE_STRING, offsetof(SiftColOptions, skip_index)},
	{"time_slice", RELOPT_TYPE_STRING, offsetof(SiftColOptions, time_slice)},
	{"key_cut", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_cut)},
	{"key_cut_rows", RELOPT_TYPE_INT, offsetof(SiftColOptions, key_cut_rows)},
	{"key_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_columns)},
	{"point_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, point_columns)},
	{"count_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, count_columns)},
	{"point_tid_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, point_tid_columns)},
	{"track_changes", RELOPT_TYPE_STRING, offsetof(SiftColOptions, track_changes)},
	{"connect", RELOPT_TYPE_STRING, offsetof(SiftColOptions, connect)},
	{"scope", RELOPT_TYPE_STRING, offsetof(SiftColOptions, scope)},
	{"list_lookup", RELOPT_TYPE_STRING, offsetof(SiftColOptions, list_lookup)},
	{"projection", RELOPT_TYPE_STRING, offsetof(SiftColOptions, projection)},
};
#define COL_VAL_FN(fn, id) \
	void fn(const char *v) { SIFT_RS_CALL(NULL, sift_rs_col_validate_opt((id), v, &_sift_eb)); }
COL_VAL_FN(sift_col_validate_compression, 1)
static COL_VAL_FN(validate_key_columns, 2)
COL_VAL_FN(sift_col_validate_preagg, 3)
COL_VAL_FN(sift_col_validate_rollup, 4)
COL_VAL_FN(sift_col_validate_rollup_dims, 5)
COL_VAL_FN(sift_col_validate_rollup_leaves, 6)
COL_VAL_FN(sift_col_validate_rollup_columns, 7)
COL_VAL_FN(sift_col_validate_calendar_columns, 8)
COL_VAL_FN(sift_col_validate_return_columns, 9)
COL_VAL_FN(sift_col_validate_order_array_group, 10)
COL_VAL_FN(sift_col_validate_order_layout, 11)
COL_VAL_FN(sift_col_validate_order_array_columns, 12)
COL_VAL_FN(sift_col_validate_hll_columns, 13)
COL_VAL_FN(sift_col_validate_sketches, 14)
static COL_VAL_FN(validate_paths, 15)
COL_VAL_FN(sift_col_validate_time_slice, 16)
COL_VAL_FN(sift_col_validate_buckets, 17)
COL_VAL_FN(sift_col_validate_count_columns, 18)
COL_VAL_FN(sift_col_validate_point_tid_columns, 19)
COL_VAL_FN(sift_col_validate_track_changes, 20)
COL_VAL_FN(sift_col_validate_skip_index, 21)
COL_VAL_FN(sift_col_validate_connect, 22)
COL_VAL_FN(sift_col_validate_scope, 23)
COL_VAL_FN(sift_col_validate_projection, 24)
COL_VAL_FN(sift_col_validate_key_order, 25)
static validate_string_relopt validator_by_id(int id) {
	static const validate_string_relopt tbl[27] = {
		NULL, sift_col_validate_compression, validate_key_columns, sift_col_validate_preagg,
		sift_col_validate_rollup, sift_col_validate_rollup_dims, sift_col_validate_rollup_leaves,
		sift_col_validate_rollup_columns, sift_col_validate_calendar_columns,
		sift_col_validate_return_columns, sift_col_validate_order_array_group,
		sift_col_validate_order_layout, sift_col_validate_order_array_columns,
		sift_col_validate_hll_columns, sift_col_validate_sketches, validate_paths,
		sift_col_validate_time_slice, sift_col_validate_buckets, sift_col_validate_count_columns,
		sift_col_validate_point_tid_columns, sift_col_validate_track_changes,
		sift_col_validate_skip_index, sift_col_validate_connect, sift_col_validate_scope,
		sift_col_validate_projection, sift_col_validate_key_order, sift_list_lookup_validate,
	};
	return id >= 1 && id <= 26 ? tbl[id] : NULL;
}
SiftStatus sift_r3_opt_register_one_try(uint32 kind, const CReloptDesc *d, SiftErrBuf *err) {
	SiftStatus st;
	LOCKMODE lm = d->lockmode == 1 ? AccessExclusiveLock : ShareUpdateExclusiveLock;
	const char *nm = d->name;
	const char *ds = d->desc;
	SIFT_HOST_TRY(err, st) {
		switch (d->kind) {
		case 0:
			add_int_reloption(kind, nm, ds, d->default_int, d->min_int, d->max_int, lm);
			break;
		case 1:
			add_real_reloption(kind, nm, ds, d->default_real, d->min_real, d->max_real, lm);
			break;
		case 2:
			add_bool_reloption(kind, nm, ds, d->default_bool, lm);
			break;
		case 3:
			add_string_reloption(kind, nm, ds, d->default_str, validator_by_id(d->validator_id), lm);
			break;
		case 4:
			add_enum_reloption(kind, nm, ds, array_lengths_names, SIFT_COL_ARRLEN_AUTO, "Valid values are \"auto\", \"on\" and \"off\".", lm);
			break;
		case 5:
			add_enum_reloption(kind, nm, ds, dict_lookup_names, SIFT_COL_DICT_AUTO, "Valid values are \"auto\", \"on\" and \"off\".", lm);
			break;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_opt_check_syntax_try(int id, const char *v, const char **out_err, SiftErrBuf *err) {
	CF_TRY(err,
		const char *e = NULL;
		bool al, off;
		SiftPreaggDecl decl;
		switch (id) {
		case 1:
			e = sift_cc_policy_validate_list(v);
			break;
		case 2:
			e = sift_cset_keys_syntax(v);
			break;
		case 3:
			e = sift_preagg_decl_parse(v, NULL, false, &decl, &off) == NULL ? NULL : sift_cpagg_syntax(v);
			break;
		case 4: case 6:
			e = sift_cpagg_rollup_syntax(v);
			break;
		case 5: case 7:
			e = sift_cpagg_rows_syntax(v);
			break;
		case 8:
			e = sift_cpagg_calendar_syntax(v);
			break;
		case 10: case 12:
			e = sift_crun_syntax(sift_cpagg_auto_list(v, &al));
			break;
		case 11:
			e = sift_cgord_layout_parse(v, NULL, NULL, NULL);
			break;
		case 13:
			e = sift_hll_syntax(v);
			break;
		case 14:
		{
			SiftKllSpecCol cols[2 * SIFT_KLL_COLUMNS_PER_PART];
			(void) sift_col_sketch_columns(v, cols);
			break;
		}
		case 15: {
			const char *sp = strncmp(v, "auto:", 5) == 0 ? v + 5 + strspn(v + 5, " ") : v;
			char *s = sift_col_shred_strip_image_marks(sp);
			(void) sift_shred_spec_parse_one_level(s);
			pfree(s);
			break;
		}
		case 16:
			e = sift_epoch_parse(v, NULL, NULL);
			break;
		case 17:
			e = sift_preagg_buckets_parse(v, NULL, false, &(SiftPreaggDecl) {0});
			break;
		case 18: case 19:
			e = sift_cpoint_syntax(v);
			break;
		case 21:
			e = sift_skip_index_syntax(v);
			break;
		case 22:
		{
			const char *ce = NULL;
			if (!sift_conn_parse(v, &ce))
				e = ce;
			break;
		}
		case 23:
		{
			const char *se = NULL;
			if (!sift_scope_parse(v, &se))
				e = se;
			break;
		}
		default: break;
		}
		*out_err = e;
	);
}
SiftStatus sift_r3_opt_return_col_check_try(SiftColRel *r, TupleDesc desc, const char *name, int *out_status, SiftErrBuf *err) {
	CF_TRY(err,
		int a = 0;
		for (int i = 1; i <= r->natts && a == 0; i++)
			if (strcmp(NameStr(TupleDescAttr(desc, i - 1)->attname), name) == 0)
				a = i;
		if (a == 0)
			*out_status = 1;
		else if (!sift_col_returns_str(desc, a, r->nleaves[a], r->json[a]) &&
				 !(r->nleaves[a] == 1 && !r->json[a] && sift_col_type_of_oid(getBaseType(TupleDescAttr(desc, a - 1)->atttypid)) == SIFT_COLT_OTHER))
			*out_status = 2;
		else {
			r->ret[a] = true;
			*out_status = 0;
		}
	);
}
SiftStatus sift_r3_opt_key_order_parse_try(const char *t, SiftKeyOrderItem *items, int *n, const char **out_err, SiftErrBuf *err) {
	CF_TRY(err, *out_err = sift_key_order_parse(t, items, n, false));
}
int64 sift_r3_opt_super_fan_max(void) { return sift_limit(super_fan_max, SIFT_SUPER_MAX_FAN); }
SiftStatus sift_r3_opt_check_alter_gate_try(bool validate, SiftErrBuf *err) {
	CF_TRY(err, SIFT_TEST_GATE(validate && sift_test_alter_gate, 14));
}
SiftStatus sift_r3_opt_build_reloptions_try(Datum ro, bool validate, bytea **out, SiftErrBuf *err) {
	CF_TRY(err, *out = build_reloptions(ro, validate, col_relopt_kind, sizeof(SiftColOptions), col_relopt_tab, lengthof(col_relopt_tab)));
}
void sift_r3_opt_read_fields(SiftColOptions *o, int *cl0, double *dsf, int *su, const char **ko, char **tk) {
	*cl0 = o->compact_l0_threshold;
	*dsf = o->dead_scale_factor;
	*su = o->superunit;
	*ko = o->key_order ? (const char *) o + o->key_order : NULL;
	*tk = o->track_changes ? (char *) o + o->track_changes : NULL;
}
void sift_r3_opt_apply_aliases(SiftColOptions *o) {
	if (o->rollup && *((const char *) o + o->rollup) && !(o->rollup_leaves && *((const char *) o + o->rollup_leaves)))
		o->rollup_leaves = o->rollup;
	if (o->rollup_dims && *((const char *) o + o->rollup_dims) && !(o->rollup_columns && *((const char *) o + o->rollup_columns)))
		o->rollup_columns = o->rollup_dims;
}
SiftStatus sift_r3_opt_expand_key_order_try(SiftColOptions **op, const SiftKeyOrderItem *items, int n, bool autochosen, SiftErrBuf *err) {
	CF_TRY(err,
		SiftColOptions *o = *op;
		size_t base = VARSIZE(o), need = 0;
		char *dst;
		for (int i = 0; i < n; i++)
			need += strlen(items[i].name) + 1;
		o = repalloc(o, base + need + 1);
		dst = (char *) o + base;
		o->ko_n = n;
		for (int i = 0; i < n; i++) {
			o->ko_name[i] = dst - (char *) o;
			o->ko_flags[i] = items[i].flags;
			dst += sprintf(dst, "%s", items[i].name) + 1;
		}
		sift_rs_col_expand_ko_offsets(o->ko_name, n, autochosen, &o->ko_lead, &o->ko_last, &o->ko_group, &o->ko_key);
		o->ko_auto = autochosen;
		SET_VARSIZE(o, dst - (char *) o);
		*op = o;
		for (int i = 0; i < n; i++)
			pfree(items[i].name);
	);
}
SiftStatus sift_r3_opt_untransform_try(Datum d, CDefPair **out_pairs, int *out_n, SiftErrBuf *err) {
	CF_TRY(err,
		List *l = untransformRelOptions(d);
		int n = list_length(l), i = 0;
		CDefPair *arr = n > 0 ? palloc(n * sizeof(CDefPair)) : NULL;
		foreach_ptr(DefElem, def, l) {
			arr[i].name = def->defname;
			arr[i].val = defGetString(def);
			i++;
		}
		*out_pairs = arr;
		*out_n = n;
	);
}
SiftStatus sift_r3_opt_rel_stored_relopts_try(Relation idx, Datum *out_d, bool *out_null, SiftErrBuf *err) {
	CF_TRY(err,
		HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum(RelationGetRelid(idx)));
		Datum d;
		SIFT_INVARIANT(HeapTupleIsValid(t), "sift_col: the pg_class row of index %u exists", RelationGetRelid(idx));
		d = SysCacheGetAttr(RELOID, t, Anum_pg_class_reloptions, out_null);
		*out_d = *out_null ? (Datum) 0 : PointerGetDatum(PG_DETOAST_DATUM_COPY(d));
		ReleaseSysCache(t);
	);
}
SiftStatus sift_r3_opt_is_build_fresh_try(Relation heap, Relation idx, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = !ReindexIsProcessingIndex(RelationGetRelid(idx)) && !OidIsValid(sift_col_swap_origin(heap, idx, false)));
}
SiftStatus sift_r3_opt_alias_notice_try(const char *o, const char *n, SiftErrBuf *err) {
	CF_TRY(err, sift_relopt_alias_notice(o, n));
}
SiftStatus sift_r3_opt_removed_notice_try(const char *n, SiftErrBuf *err) {
	CF_TRY(err, sift_relopt_removed_notice(n));
}
static int gord_strcmp(const char *a, uint32 la, const char *b, uint32 lb, uint32 collid) { return varstr_cmp(a, (int) la, b, (int) lb, (Oid) collid); }
const char *am_return_walk(const char *opt, SiftColRel *r, TupleDesc desc) { CF_RET(NULL, const char *, NULL, sift_rs_col_am_return_walk(opt, r, desc,&_cf_o, &_sift_eb)); }
void sift_col_option_error(const char *opt, const char *val, const char *why) {
	SIFT_RS_CALL(NULL, sift_rs_col_option_error(opt, val, why, &_sift_eb));
	pg_unreachable();
}
void sift_col_warn_f2_deprecated_relopts(Relation idx, Datum before) { SIFT_RS_CALL(idx, sift_rs_col_warn_f2_deprecated_relopts(idx, before, &_sift_eb)); }
void sift_col_warn_f2_build_relopts(Relation h, Relation idx) { SIFT_RS_CALL(idx, sift_rs_col_warn_f2_build_relopts(h, idx, &_sift_eb)); }
bytea *am_col_amoptions(Datum ro, bool validate) { CF_RET(NULL, bytea *, NULL, sift_rs_col_amoptions(ro, validate,&_cf_o, &_sift_eb)); }
void sift_col_init(void) {
	sift_col_stmt_loaded();
	sift_col_am_init();
	sift_col_executor_init();
	DefineCustomBoolVariable("sift.enable_col_scan",
							 "Lets the planner use a sift_col index with the sift.col_*_ops operator classes as a bitmap index scan.",
							 "On by default: the planner chooses it by cost against the b-trees and the sequential scan; off keeps the aggregate scans of SiftAgg only, see docs/COL-SCAN.md.",
							 &sift_enable_col_scan, true, PGC_USERSET, 0, NULL, NULL, NULL);
	sift_col_scan_init();
	sift_cgord_strcmp = gord_strcmp;
	sift_cseg_probe_init();
#ifdef SIFT_TESTING
	DefineCustomBoolVariable("sift.agg_scope",
							 "A scan of an index with the option scope answers the rows of a scope key (a join to its scope relation, or IN, EXISTS over it, by that key) from the scope segments of the index.",
							 "Off: the planner does not recognise the scope forms, and a scan that carries one reads the entity path (the join as written).",
							 &sift_agg_scope, true, PGC_USERSET, 0, NULL, NULL, NULL);
#endif
	sift_col_build_define_gucs();
#ifdef SIFT_TESTING
	sift_col_test_gucs();
#endif
	col_relopt_kind = add_reloption_kind();
	sift_maint_register_options(col_relopt_kind);
	SIFT_RS_CALL(NULL, sift_rs_col_init_relopts(col_relopt_kind, &_sift_eb));
}
#ifdef SIFT_TESTING
extern const void *sift_col_test_reloptions(const relopt_parse_elt **tab, int *n);
const void *sift_col_test_reloptions(const relopt_parse_elt **tab, int *n) {
	*tab = col_relopt_tab;
	*n = lengthof(col_relopt_tab);
	return am_col_amoptions((Datum) 0, false);
}
#endif
COL_OPT_STR_KO(sift_col_options_order_array_group, order_array_group, ko_group)
const char *sift_col_options_order_array_columns(Relation idx) {
	const SiftColOptions *o = sift_col_options(idx);
	return o->order_array_columns ? (const char *) o + o->order_array_columns : o->ko_last ? (const char *) o + o->ko_last : NULL;
}
COL_OPT_STR(sift_col_options_order_layout, order_layout, "")
COL_OPT_STR(sift_col_options_hll_columns, hll_columns, "")
COL_OPT_STR(sift_col_options_sketches, sketches, "")
COL_OPT_STR(sift_col_options_skip_index, skip_index, "")
COL_OPT_STR(sift_col_options_return_columns, return_columns, "")
COL_OPT_STR(sift_col_options_rollup_leaves, rollup_leaves, "")
COL_OPT_STR(sift_col_options_rollup_columns, rollup_columns, "")
COL_OPT_STR(sift_col_options_calendar_columns, calendar_columns, "")
const char *sift_r3_rel_desc_attname(TupleDesc desc, int attno) { return NameStr(TupleDescAttr(desc, attno - 1)->attname); }
static SiftColRel *build_rel_with_c(Relation index, MemoryContext mcxt, uint32 present) {
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftColRel *r = palloc0(sizeof(SiftColRel));
	TupleDesc desc = RelationGetDescr(index);
	int natts = IndexRelationGetNumberOfAttributes(index);
	const SiftColFormatOps *ops = sift_col_ops_of_major(sift_meta_resolve_major(index));
	int max_leaves = ops->max_leaves(), n = 0;
	SiftColDef *defs = palloc0(max_leaves * sizeof(SiftColDef));
	char **names;
	r->hdr.ops = ops;
	r->natts = natts;
	r->nkeyatts = IndexRelationGetNumberOfKeyAttributes(index);
	r->attlen = palloc((natts + 1) * sizeof(int16));
	r->attbyval = palloc((natts + 1) * sizeof(bool));
	r->first = palloc((natts + 1) * sizeof(int));
	r->nleaves = palloc((natts + 1) * sizeof(int));
	r->json = palloc0((natts + 1) * sizeof(bool));
	r->name = palloc0((natts + 1) * sizeof(bool));
	r->shred = sift_col_shred_create(mcxt, index, present);
	for (int a = 1; a <= natts; a++) {
		Form_pg_attribute att = TupleDescAttr(desc, a - 1);
		bool isjson = att->atttypid == JSONBOID, pending = false, dropped = false;
		int kshred = r->shred ? sift_col_shred_nleaves(r->shred, a) : 0, k0 = 0, k, eval_rc;
		SiftColDef lanes[SIFT_COL_MAX_LANES];
		if (!isjson) {
			int arr_mode = sift_rs_col_att_arr_mode(sift_col_options(index)->array_lengths, kshred, r->shred && sift_col_shred_keeps_image(r->shred, a));
			k0 = sift_col_att_leaves(att, lanes, arr_mode);
			if (kshred > 0)
				sift_col_shred_set_base(r->shred, a, k0);
		}
		k = k0 + kshred;
		eval_rc = sift_rs_col_eval_att_leaves(isjson, k, ops->infer_paths, sift_col_paths_unresolved(index), n, max_leaves, n + k > max_leaves && r->shred && sift_col_shred_drop_present(r->shred, a), &k, &pending, &dropped);
		if (eval_rc == 1)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("the jsonb column \"%s\" of a sift_col index needs paths", NameStr(att->attname)), errhint("Declare them with the paths option: WITH (paths = '%s.* float4'), or REINDEX to read them from the documents.", NameStr(att->attname))));
		if (eval_rc == 2)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a sift_col index holds at most %d columns", max_leaves), errdetail("Column \"%s\" brings the index to %d columns and paths.", NameStr(att->attname), k), errhint("Leave out the columns the queries do not read, or create several indexes: the planner picks among them.")));
		r->paths_pending |= pending;
		r->first[a] = n;
		r->attlen[a] = att->attlen;
		r->attbyval[a] = att->attbyval;
		r->json[a] = isjson;
		r->name[a] = getBaseType(att->atttypid) == NAMEOID;
		r->nleaves[a] = k;
		for (int i = 0; i < k; i++) {
			SiftColDef *d = &defs[n + i];
			if (i >= k0)
				sift_col_shred_leaf(r->shred, a, i - k0, d);
			else
				*d = lanes[i];
			d->id = n + i;
			d->attno = a;
			d->name = NameStr(att->attname);
			d->parent = d->parent < 0 ? -1 : n + d->parent;
		}
		n += k;
	}
	r->derived_first = n;
	if (ops->derived_leaves != NULL)
		n = ops->derived_leaves(index, r, defs, n, max_leaves);
	r->scope_first = n;
	n = sift_scope_leaves(index, defs, n, max_leaves, r->scope_leaf, &r->nscope, r->scope_cols);
	r->ret = palloc0((natts + 1) * sizeof(bool));
	{
		const char *err = am_return_walk(sift_col_options_return_columns(index), r, desc);
		if (err)
			sift_col_option_error("return_columns", sift_col_options_return_columns(index), err);
		for (int a = 1; a <= natts; a++)
			if (r->ret[a] && index->rd_index->indkey.values[a - 1] == 0)
				sift_col_option_error("return_columns", sift_col_options_return_columns(index), psprintf("\"%s\" is an expression, not a column", NameStr(TupleDescAttr(desc, a - 1)->attname)));
	}
	if (n == 0) {
		Form_pg_attribute att = TupleDescAttr(desc, 0);
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("the jsonb column \"%s\" of a sift_col index needs paths", NameStr(att->attname)), errhint("Declare them with the paths option: WITH (paths = '%s.* float4'), or REINDEX to read them from the documents.", NameStr(att->attname))));
	}
	r->schema = sift_cschema_create(mcxt, defs, n);
	names = palloc(n * sizeof(char *));
	for (int i = 0; i < n; i++)
		names[i] = pstrdup(defs[i].path[0] ? defs[i].path : NameStr(TupleDescAttr(desc, defs[i].attno - 1)->attname));
	ops->init_rel(index, r, defs, names);
	if (sift_col_row_key_on(index)) {
		const char *rk = sift_col_options_row_key(index);
		int id = -1;
		for (int i = 0; i < n && id < 0; i++)
			if (strcmp(names[i], rk) == 0)
				id = i;
		if (id < 0)
			sift_col_option_error("track_changes", rk, psprintf("\"%s\" is not a column of the index", rk));
		for (int a = 1; a <= natts; a++)
			if (r->first[a] == id)
				r->rowkey_attno = a;
		r->rowkey = true;
	}
	r->track = r->rowkey || sift_col_track_ctid(index);
	r->meta = (SiftColIndexMeta) {.indexoid = RelationGetRelid(index), .heapoid = index->rd_index->indrelid, .natts = natts, .ncols = n, .cols = r->schema->cols};
	for (int i = 0; i < n; i++)
		pfree(names[i]);
	for (int i = r->derived_first; i < n; i++)
		pfree((char *) defs[i].path);
	pfree(names);
	pfree(defs);
	MemoryContextSwitchTo(old);
	return r;
}
SiftStatus sift_r3_rel_present_layouts_try(Relation idx, uint32 *out, SiftErrBuf *err) {
	CF_TRY(err,
		out[0] = sift_col_present_attrs(idx, SIFT_COL_PRESENT_NULLABLE);
		out[1] = 0;
		out[2] = sift_col_present_attrs(idx, SIFT_COL_PRESENT_ALL);
	);
}
SiftStatus sift_r3_rel_build_with_try(Relation idx, MemoryContext cx, uint32 present, SiftColRel **out, uint32 *out_hash, SiftErrBuf *err) {
	CF_TRY(err,
		*out = build_rel_with_c(idx, cx, present);
		*out_hash = (*out)->schema->hash;
	);
}
SiftStatus sift_r3_rel_stored_layout_try(Relation idx, SiftColRel *r, bool *stored, uint32 *hash, uint32 *flags, SiftErrBuf *err) {
	CF_TRY(err, *stored = RelationGetRelid(idx) != sift_col_building && r->hdr.ops->stored_layout(idx, hash, flags));
}
void sift_r3_rel_set_status_flags(SiftColRel *r, bool stale, bool out_flag) {
	r->stale = stale;
	r->out = out_flag;
}
SiftStatus sift_r3_rel_rekey_run_try(Relation idx, int attno, const char *from, const char *to, bool *out_rekeyed, SiftErrBuf *err) {
	CF_TRY(err,
		MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift col rekey", ALLOCSET_SMALL_SIZES);
		const SiftColFormatOps *ops = sift_col_ops_of_major(sift_meta_resolve_major(idx));
		uint32 hash, flags;
		bool rekeyed = true;
		if (ops->stored_layout(idx, &hash, &flags)) {
			uint32 layout[3] = {sift_col_present_attrs(idx, SIFT_COL_PRESENT_NULLABLE), 0, sift_col_present_attrs(idx, SIFT_COL_PRESENT_ALL)};
			const SiftColSchema *sc[3];
			for (int i = 0; i < 3; i++)
				sc[i] = build_rel_with_c(idx, cx, layout[i])->schema;
			if (!sift_rs_col_rekey_matches_any(sc[0]->hash, sc[1]->hash, sc[2]->hash, hash)) {
				MemoryContext old = MemoryContextSwitchTo(cx);
				rekeyed = false;
				for (int i = 0; i < 3 && !rekeyed; i++)
					rekeyed = ops->rekey_layout(idx, sc[i], hash, attno, from, to);
				MemoryContextSwitchTo(old);
			}
		}
		MemoryContextDelete(cx);
		CacheInvalidateRelcache(idx);
		*out_rekeyed = rekeyed;
	);
}
SiftStatus sift_r3_rel_oid_format_try(Oid oid, bool serving, uint16 *out_major, SiftErrBuf *err) {
	CF_TRY(err,
		uint16 maj = 0;
		if (sift_relid_relam(oid) != sift_col_am_oid()) {
			SIFT_NOTE_FOREIGN_PROBE();
		} else {
			Relation idx = try_relation_open(oid, AccessShareLock);
			if (idx != NULL) {
				if (!(serving && (idx->rd_rel->relkind == RELKIND_PARTITIONED_INDEX || !idx->rd_index->indisvalid || sift_index_quarantined(idx))))
					maj = sift_col_format_major(idx);
				relation_close(idx, AccessShareLock);
			}
		}
		*out_major = maj;
	);
}
SiftStatus sift_r3_rel_create_plan_memo_try(MemoryContext *out, SiftErrBuf *err) {
	CF_TRY(err,
		*out = sift_mem_allocset_create(TopTransactionContext, "sift planning memo");
		MemoryContextRegisterResetCallback(*out, &plan_memo_cb);
	);
}
SiftStatus sift_r3_rel_create_cache_memo_try(MemoryContext *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_cache_create_context("sift cache plan memo"));
}
Relation sift_col_rel_file_view(Relation idx, const RelFileLocator *loc) {
	Size osz = idx->rd_options != NULL ? VARSIZE(idx->rd_options) : 0;
	Relation v = palloc(MAXALIGN(sizeof(RelationData)) + osz);
	memcpy(v, idx, sizeof(RelationData));
	if (osz > 0) {
		v->rd_options = (bytea *) ((char *) v + MAXALIGN(sizeof(RelationData)));
		memcpy(v->rd_options, idx->rd_options, osz);
	}
	v->rd_locator = *loc;
	v->rd_refcnt = 0;
	v->rd_smgr = NULL;
	v->rd_amcache = NULL;
	v->pgstat_enabled = false;
	v->pgstat_info = NULL;
	v->rd_indexcxt = AllocSetContextCreate(CurrentMemoryContext, "sift_col replaced file", ALLOCSET_SMALL_SIZES);
	return v;
}
SiftColRel *sift_col_rel(Relation idx) {
	if (idx->rd_amcache == NULL) {
		SiftColRel *r = NULL;
		SIFT_RS_CALL(idx, sift_rs_col_build_rel(idx, idx->rd_indexcxt, &r, &_sift_eb));
		idx->rd_amcache = r;
	}
	return idx->rd_amcache;
}
const SiftColRel *sift_col_rel_built(Relation idx) { return idx->rd_amcache; }
const SiftColFormatOps *sift_col_ops(Relation idx) { return idx->rd_amcache != NULL ? ((SiftColRelHeader *) idx->rd_amcache)->ops : sift_col_ops_of_major(sift_meta_resolve_major(idx)); }
#ifdef SIFT_TESTING
void sift_col_test_inval(Relation idx) {
	if (!sift_test_col_rel_inval || idx->rd_refcnt == 0)
		return;
	sift_col_rel_poison(sift_col_rel(idx));
	if (idx->rd_options) {
		Size sz = VARSIZE(idx->rd_options);
		pfree(idx->rd_options);
		idx->rd_options = NULL;
		memset(MemoryContextAlloc(CacheMemoryContext, sz), 0x7f, sz);
	}
	RelationCacheInvalidateEntry(RelationGetRelid(idx));
}
#endif

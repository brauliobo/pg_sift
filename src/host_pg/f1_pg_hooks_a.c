/*
 * src/host_pg/f1_pg_hooks_a.c - PostgreSQL Format 1 relops and option hooks.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "catalog/pg_statistic.h"
#include "common/hashfn.h"
#include "lib/stringinfo.h"
#include "col/am/conn_route.h"
#include "col/am/int.h"
#include "col/api/ident.h"
#include "col/cluster.h"
#include "col/f1/rel_ops.h"
#include "col/f1/setsum.h"
#include "col/hll.h"
#include "core/ring.h"
#include "table/f1/table.h"
#include "access/tupdesc.h"
#include "catalog/pg_operator_d.h"
#include "utils/relcache.h"
#include "utils/tuplesort.h"
#include "col/f1/order/bound.h"
#include "core/check.h"
#include "core/cmp.h"
#include "core/f1/dirchain/dirchain.h"
typedef struct F1RelOptViewC {
	int			ncols;
	int			natts;
	int			nscope;
	int			dict_lookup;
	bool		cube_minmax;
	bool		key_table;
	uint16		superunit;
	int			ko_n;
	uint8		ko_flags[4];
	const char *ko_lead_str;
	const char *ko_last_str;
	bool		count_cols_off;
	uint8		_pad[7];
	const int  *first;
	const bool *ret;
	const SiftColSchema *schema;
	SiftCPaggSpec *pagg;
	int		   *cut;
	int		   *ncut;
} F1RelOptViewC;
SiftStatus sift_r3_acct_put_row(void *rsi_p, const char *section, const char *leaf, int64 bytes, SiftErrBuf *eb) {
	CF_TRY(eb,
		ReturnSetInfo *rsi = (ReturnSetInfo *) rsi_p;
		Datum v[3];
		bool nulls[3] = {false, leaf == NULL, false};
		v[0] = CStringGetTextDatum(section);
		v[1] = leaf ? CStringGetTextDatum(leaf) : (Datum) 0;
		v[2] = Int64GetDatum(bytes);
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	);
}
SiftStatus sift_r3_acct_leaf_name(void *rel, const void *def, const char **out_name, SiftErrBuf *eb) { CF_TRY(eb, *out_name = sift_col_leaf_name((Relation) rel, (const SiftColDef *) def)); }
SiftStatus sift_r3_acct_dir_read(void *rel, void **out_snap, const SiftSegEntry **out_segs, int *out_n, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftDirSnapshot *snap = sift_dir_read((Relation) rel);
		*out_snap = snap;
		*out_segs = snap->segs;
		*out_n = snap->nsegs;
	);
}
SiftStatus sift_r3_acct_free_and_size(void *rel_p, int64 *out_free, int64 *out_blocks, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation rel = (Relation) rel_p;
		SiftFreeStats fs = sift_store_free_stats(rel);
		*out_free = (int64) fs.blocks;
		*out_blocks = (int64) RelationGetNumberOfBlocks(rel);
	);
}
uint64 sift_r3_acct_hdr_stream_pages(const void *hdr_p) {
	const SiftSegHeaderData *h = (const SiftSegHeaderData *) hdr_p;
	uint64 sum = 0;
	for (uint32 i = 0; i < h->nextents; i++)
		sum += h->extents[i].nblocks;
	return sum;
}
SiftStatus sift_r3_clust_leaf_clustering(SiftClusterZone *za, int64 n, int64 nbad, double width, SiftLeafClust *out, SiftErrBuf *eb) {
	CF_TRY(eb, sift_col_leaf_clustering(za, n, nbad, width, out));
}
SiftStatus sift_r3_clust_emit_row(void *rsi, void *index, int c, const SiftColDef *def, int64 units, const SiftLeafClust *lc, bool scored, SiftErrBuf *eb) {
	CF_TRY(eb, sift_col_emit_clustering_row((ReturnSetInfo *) rsi, (Relation) index, c, def, units, lc, scored));
}
SiftStatus sift_r3_clust_dir_read(void *index_p, void **out_snap, const SiftSegEntry **out_segs, int *out_n, const SiftColSchema **out_schema, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		*out_schema = sift_col_rel(index)->schema;
		SiftDirSnapshot *dir = sift_col_dir_read(index, false);
		*out_snap = dir;
		*out_segs = dir->segs;
		*out_n = dir->nsegs;
	);
}
SiftStatus sift_r3_clust_stat_distinct(void *index_p, int16 attno, bool *out_found, double *out_nd, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		AttrNumber att = index->rd_index->indkey.values[attno - 1];
		HeapTuple tp = att == 0 ? NULL : SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(index->rd_index->indrelid), Int16GetDatum(att), BoolGetDatum(false));
		if (tp == NULL) {
			*out_found = false;
			*out_nd = 0;
		} else {
			*out_found = true;
			*out_nd = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
			ReleaseSysCache(tp);
		}
	);
}
static MemoryContext r3_kcut_old_cx;
SiftStatus sift_r3_clust_key_cut_setup(void *index_p, bool *out_skip, void **out_cx, const SiftColSchema **out_schema, bool *out_cand_mask, void **out_snap, const SiftSegEntry **out_segs, int *out_nsegs, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		if (!sift_col_options(index)->cluster_advice || sift_col_key_cut(sift_col_rel(index))) {
			*out_skip = true;
		} else {
			MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift_col key_cut report", ALLOCSET_DEFAULT_SIZES);
			r3_kcut_old_cx = MemoryContextSwitchTo(cx);
			const SiftColRel *rel = sift_col_rel_private(index, cx);
			SiftDirSnapshot *dir = sift_col_dir_read(index, false);
			*out_skip = false;
			*out_cx = cx;
			*out_schema = rel->schema;
			for (int c = 0; c < rel->schema->ncols; c++)
				out_cand_mask[c] = rel->f1->pagg.point_tid[c] || rel->f1->pagg.pres[c] || rel->f1->pagg.set[c];
			*out_snap = dir;
			*out_segs = dir->segs;
			*out_nsegs = dir->nsegs;
		}
	);
}
SiftStatus sift_r3_clust_key_cut_finish(void *index_p, void *cx_p, void *snap_p, int16 key_attno, char **out_name, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		char *found = NULL;
		if (key_attno > 0) {
			const char *leaf = NameStr(TupleDescAttr(RelationGetDescr(index), key_attno - 1)->attname);
			MemoryContextSwitchTo(r3_kcut_old_cx);
			found = pstrdup(leaf);
		} else
			MemoryContextSwitchTo(r3_kcut_old_cx);
		if (snap_p)
			sift_dir_free((SiftDirSnapshot *) snap_p);
		if (cx_p)
			MemoryContextDelete((MemoryContext) cx_p);
		*out_name = found;
	);
}
static char *r3_hll_sketch_columns(const char *sketches) {
	SiftKllSpecCol cols[2 * SIFT_KLL_COLUMNS_PER_PART];
	uint32 n = sift_col_sketch_columns(sketches, cols);
	StringInfoData names;
	initStringInfo(&names);
	for (uint32 i = 0; i < n; i++)
		if (!cols[i].kll)
			appendStringInfo(&names, "%s%s%.*s%s", names.len > 0 ? ", " : "", cols[i].quoted ? "\"" : "", (int) cols[i].len, cols[i].name, cols[i].quoted ? "\"" : "");
	return names.data;
}
SiftStatus sift_r3_relops_derived_leaves(void *index, void *r_p, SiftColDef *defs, int n, int max, int *out_n, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftColRel *r = (SiftColRel *) r_p;
		r->f1 = palloc0(sizeof(SiftColF1Rel));
		*out_n = sift_conn_leaves((Relation) index, defs, n, max, r->f1->conn_found, &r->f1->nconn);
	);
}
static void
r3_col_opt_err(const char *opt, const char *val, const char *err) {
	if (strncmp(err, "invalid list of column names:", 29) == 0)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("%s", err)));
	sift_col_option_error(opt, val, err);
}
static void
r3_apply_pagg_opt(Relation index, const SiftColSchema *schema, const char *const *names, SiftCPaggSpec *pagg,
				  const char *opt_name, const char *(*getter)(Relation),
				  const char *(*parser)(const char *, const SiftColSchema *, const char *const *, SiftCPaggSpec *)) {
	const char *val = getter(index);
	const char *err = parser(val, schema, names, pagg);
	if (err != NULL)
		r3_col_opt_err(opt_name, val, err);
}
SiftStatus sift_r3_relops_init_prepare(void *index_p, void *r_p, char **names, F1RelOptViewC *out, Oid *out_building, Oid *out_relid, uint32 *out_top_xid, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		SiftColRel *r = (SiftColRel *) r_p;
		SiftColF1Rel *f1 = r->f1;
		const SiftColOptions *opt = sift_col_options(index);
		f1->policy = palloc(r->schema->ncols * sizeof(SiftCcPolicy));
		sift_col_parse_compression(index, names, r->schema->ncols, f1->policy);
		r3_apply_pagg_opt(index, r->schema, (const char *const *) names, &f1->pagg, "preagg", sift_col_options_preagg, sift_cpagg_spec_parse);
		r3_apply_pagg_opt(index, r->schema, (const char *const *) names, &f1->pagg, "rollup_leaves", sift_col_options_rollup_leaves, sift_cpagg_rollup_apply);
		r3_apply_pagg_opt(index, r->schema, (const char *const *) names, &f1->pagg, "rollup_columns", sift_col_options_rollup_columns, sift_cpagg_rows_apply);
		r3_apply_pagg_opt(index, r->schema, (const char *const *) names, &f1->pagg, "calendar_columns", sift_col_options_calendar_columns, sift_cpagg_calendar_apply);
		r3_apply_pagg_opt(index, r->schema, (const char *const *) names, &f1->pagg, "key_columns", sift_col_options_key_columns, sift_cset_keys_parse);
		memset(out, 0, sizeof(*out));
		out->ncols = r->schema->ncols;
		out->natts = r->natts;
		out->nscope = r->nscope;
		out->dict_lookup = (int) opt->dict_lookup;
		out->cube_minmax = opt->cube_minmax;
		out->key_table = opt->key_table;
		out->superunit = (uint16) opt->superunit;
		out->ko_n = opt->ko_n;
		for (int i = 0; i < opt->ko_n && i < 4; i++)
			out->ko_flags[i] = opt->ko_flags[i];
		out->ko_lead_str = opt->ko_lead ? (const char *) opt + opt->ko_lead : NULL;
		out->ko_last_str = opt->ko_last ? (const char *) opt + opt->ko_last : NULL;
		out->count_cols_off = strcmp(sift_col_options_count_columns(index), "off") == 0;
		out->first = r->first;
		out->ret = r->ret;
		out->schema = r->schema;
		out->pagg = &f1->pagg;
		out->cut = f1->cut;
		out->ncut = &f1->ncut;
		*out_building = sift_col_building;
		*out_relid = RelationGetRelid(index);
		*out_top_xid = GetTopTransactionIdIfAny();
	);
}
SiftStatus sift_r3_relops_say_skipped(void *index, const char *skipped, SiftErrBuf *eb) {
	CF_TRY(eb, ereport(NOTICE, (errmsg("sift_col index \"%s\": left out of the rollups: %s", RelationGetRelationName((Relation) index), skipped))));
}
SiftStatus sift_r3_relops_ko_err(int kind, int ko_n, void *index_p, const char *col_name, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		if (kind == 0)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("key_order lists %d columns, an index of format major 1 takes at most two", ko_n), errhint("List 'group, key'.")));
		else if (kind == 1)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("key_order orders a column descending or with its NULLs first, which an index of format major 1 cannot"), errhint("Take DESC and NULLS FIRST out of key_order.")));
		else
			sift_col_option_error("key_order", sift_col_options_key_order(index), psprintf("column \"%s\" is not a column of the index", col_name));
	);
}
SiftStatus sift_r3_relops_init_specs_part2(void *index_p, void *r_p, const SiftColDef *defs, char **names, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		SiftColRel *r = (SiftColRel *) r_p;
		SiftColF1Rel *f1 = r->f1;
		const int n = r->schema->ncols;
		TupleDesc desc = RelationGetDescr(index);
		const char *err;
		if ((err = sift_cpagg_leaf_list(sift_cpagg_auto_list(sift_col_options_order_array_columns(index), &f1->pagg.gorderauto), r->schema, (const char *const *) names, f1->pagg.gorder, sift_cgord_leaf_array_ok, "not an integer, date, timestamp, numeric or text column")) != NULL)
			r3_col_opt_err("order_array_columns", sift_col_options_order_array_columns(index), err);
		for (int i = 0; i < n; i++)
			if (f1->pagg.gorder[i] && sift_cgord_leaf_text(&r->schema->cols[i]))
				f1->pagg.gorder_coll[i] = TupleDescAttr(desc, defs[i].attno - 1)->attcollation;
		if ((err = sift_cgord_layout_parse(sift_col_options_order_layout(index), r->schema, (const char *const *) names, f1->pagg.glayout)) != NULL)
			r3_col_opt_err("order_layout", sift_col_options_order_layout(index), err);
		const char *glist = sift_cpagg_auto_list(sift_col_options_order_array_group(index), &f1->pagg.gorder_group_auto);
		if (glist[0] != '\0' && strcmp(glist, "off") != 0) {
			bool grp[SIFT_COL_MAX_COLS] = {false};
			int ng = 0;
			const char *with = f1->pagg.gorder_group_auto ? strchr(glist, ';') : NULL, *only;
			if (with != NULL) {
				if ((err = sift_cpagg_leaf_list(with + 1, r->schema, (const char *const *) names, f1->pagg.gorder_with, sift_cgord_leaf_ok, "not an integer, date or timestamp column")) != NULL)
					r3_col_opt_err("order_array_group", sift_col_options_order_array_group(index), err);
				f1->pagg.gorder_listed = true;
				glist = pnstrdup(glist, with - glist);
			}
			only = f1->pagg.gorder_group_auto ? strchr(glist, ',') : NULL;
			if (only != NULL) {
				if ((err = sift_cpagg_leaf_list(only + 1, r->schema, (const char *const *) names, f1->pagg.gorder_only, sift_cgord_leaf_ok, "not an integer, date or timestamp column")) != NULL)
					r3_col_opt_err("order_array_group", sift_col_options_order_array_group(index), err);
				glist = pnstrdup(glist, only - glist);
			}
			if ((err = sift_cpagg_leaf_list(glist, r->schema, (const char *const *) names, grp, sift_cgord_leaf_ok, "not an integer, date or timestamp column")) != NULL)
				r3_col_opt_err("order_array_group", sift_col_options_order_array_group(index), err);
			for (int i = 0; i < n; i++)
				if (grp[i]) {
					if (f1->pagg.gorder[i])
						sift_col_option_error("order_array_group", sift_col_options_order_array_group(index), psprintf("column \"%s\" is in order_array_columns", names[i]));
					f1->pagg.gorder_group = i + 1;
					ng++;
				}
			if (ng != 1)
				sift_col_option_error("order_array_group", sift_col_options_order_array_group(index), psprintf("one column, not %d", ng));
		}
		if ((err = sift_hll_spec_parse(sift_col_options_hll_columns(index), r->schema, (const char *const *) names, f1->pagg.hll)) != NULL)
			r3_col_opt_err("hll_columns", sift_col_options_hll_columns(index), err);
		if ((err = sift_hll_spec_parse(r3_hll_sketch_columns(sift_col_options_sketches(index)), r->schema, (const char *const *) names, f1->pagg.hll)) != NULL)
			r3_col_opt_err("sketches", sift_col_options_sketches(index), err);
		if ((err = sift_cpoint_spec_parse(sift_col_options_point_tid_columns(index), r->schema, (const char *const *) names, f1->pagg.point_tid)) != NULL)
			r3_col_opt_err("point_tid_columns", sift_col_options_point_tid_columns(index), err);
		if ((err = sift_cpoint_spec_parse(sift_col_options_count_columns(index), r->schema, (const char *const *) names, f1->pagg.count)) != NULL)
			r3_col_opt_err("count_columns", sift_col_options_count_columns(index), err);
	);
}
SiftStatus sift_r3_relops_att_info(void *index_p, int16 attno, Oid *out_typid, bool *out_det, SiftErrBuf *eb) {
	CF_TRY(eb,
		Form_pg_attribute a = TupleDescAttr(RelationGetDescr((Relation) index_p), attno - 1);
		*out_typid = a->atttypid;
		*out_det = (a->atttypid == TEXTOID || a->atttypid == VARCHAROID) ? get_collation_isdeterministic(a->attcollation) : true;
	);
}
SiftStatus sift_r3_relops_hll_err(void *index_p, int kind, const char *name, Oid typid, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		if (kind == 0)
			sift_col_option_error("hll_columns", sift_col_options_hll_columns(index), psprintf("\"%s\" is a %s column, whose hash a unit cannot compute (char(n) and name hash differently from text)", name, format_type_be(typid)));
		else if (kind == 1)
			sift_col_option_error("hll_columns", sift_col_options_hll_columns(index), psprintf("\"%s\" has a nondeterministic collation, whose hash is not that of its bytes", name));
		else
			sift_col_option_error("hll_columns", sift_col_options_hll_columns(index), psprintf("\"%s\" is in key_columns, which keeps its distinct keys exactly", name));
	);
}
SiftStatus sift_r3_relops_count_not_text_err(void *index_p, const char *name, SiftErrBuf *eb) {
	CF_TRY(eb, sift_col_option_error("count_columns", sift_col_options_count_columns((Relation) index_p), psprintf("\"%s\" is not a text column", name)));
}
SiftStatus sift_r3_relops_parse_key_cut(void *index_p, const SiftColSchema *sc, char **names, int n, int *cut, int *ncut, int max_cut, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		for (const char *p = sift_col_options_key_cut(index); *p != '\0'; p += *p == ',') {
			char *tok = sift_ident_take(&p, ",");
			int id = -1;
			for (int i = 0; i < n && id < 0; i++)
				if (strcmp(names[i], tok) == 0)
					id = i;
			if (id < 0 || *ncut == max_cut || !(sift_crun_leaf_ok(sc, &sc->cols[id]) || sift_col_def_shape_start(sc->cols, id)))
				sift_col_option_error("key_cut", sift_col_options_key_cut(index), psprintf("\"%s\" is not an integer, date, timestamp, numeric or float column of the index (at most %d)", tok, max_cut));
			cut[(*ncut)++] = id;
			pfree(tok);
		}
	);
}
SiftStatus sift_r3_relops_stored_layout(void *index, uint32 *hash, uint32 *flags, bool *out_ok, SiftErrBuf *eb) { CF_TRY(eb, *out_ok = sift_store_meta_peek((Relation) index, hash, flags)); }
SiftStatus sift_r3_relops_same_leaves(const SiftColSchema *old, const SiftColSchema *cur, void *index, bool *out_same, SiftErrBuf *eb) {
	CF_TRY(eb, *out_same = sift_cschema_same_leaves(old, cur, RelationGetDescr((Relation) index)));
}
SiftStatus sift_r3_relops_rekey_store(void *index, uint32 hash, SiftErrBuf *eb) { CF_TRY(eb, sift_store_rekey_layout((Relation) index, hash)); }
SiftStatus sift_r3_relops_alter_check(void *index_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		if (sift_col_paths_redecide(index)) {
			SiftDirSnapshot *snap = sift_dir_read(index);
			if (sift_segs_have_layout(snap->segs, snap->nsegs))
				sift_lane_alter_refuse(index, "column definitions");
			sift_dir_free(snap);
		} else {
			sift_col_alter_reconcile(index);
			sift_list_lookup_format1(index);
		}
	);
}
SiftStatus sift_r3_relops_check_build_features(void *heap_p, void *index_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation heap = (Relation) heap_p, index = (Relation) index_p;
		if (index->rd_index->indisunique || IndexRelationGetNumberOfAttributes(index) != IndexRelationGetNumberOfKeyAttributes(index))
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a sift_col index of format major 1 has no %s", index->rd_index->indisunique ? "UNIQUE" : "INCLUDE columns"),
							errhint("Leave out the connections to indexes of format major 1: the index is then built in format major 2.")));
		if (sift_scope_stamp_key(index))
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a sift_col index of format major 1 has no scope keyed by a date or a timestamp"),
							errhint("Leave out the connections to indexes of format major 1: the index is then built in format major 2.")));
		if (heap != NULL)
			sift_conn_route_check_parents(heap, index, SIFT_FORMAT_MAJOR);
	);
}
SiftStatus sift_r3_relops_pagg_hash(void *index_p, uint32 *out_h, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		const char *a = sift_col_options_preagg(index), *b = sift_col_options_rollup_leaves(index),
			*c = sift_col_options_rollup_columns(index), *d = sift_col_options_calendar_columns(index);
		*out_h = hash_bytes((const unsigned char *) a, strlen(a)) ^ (hash_bytes((const unsigned char *) b, strlen(b)) * 31) ^
			(hash_bytes((const unsigned char *) c, strlen(c)) * 17) ^ (hash_bytes((const unsigned char *) d, strlen(d)) * 13) ^
			(sift_col_options(index)->cube_minmax ? 0x9e3779b9 : 0) ^ (sift_col_options(index)->key_table ? 0x7f4a7c15 : 0) ^ ((uint32) sift_col_format_minor * 0x85ebca6b);
	);
}
static Datum r3_sections(FunctionCallInfo fcinfo, int64 only_gen) {
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	Relation rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	if (!(rel->rd_rel->relkind == RELKIND_INDEX ? sift_col_is_index(rel) : rel->rd_rel->relkind == RELKIND_RELATION && sift_tbl_is_table(rel)))
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a sift_col index or a sift_table", RelationGetRelationName(rel))));
	if (rel->rd_rel->relkind == RELKIND_INDEX)
		sift_inspect_require_ready(rel);
	sift_check_inspect(RelationGetRelid(rel));
	InitMaterializedSRF(fcinfo, 0);
	if (RelationGetNumberOfBlocks(rel) != 0)
		SIFT_RS_CALL(NULL, (sift_rs_col_f1_sections(rel, rsi, CurrentMemoryContext, only_gen, &_sift_eb)));
	relation_close(rel, AccessShareLock);
	return (Datum) 0;
}
Datum sift_col_f1_sections(PG_FUNCTION_ARGS) { return r3_sections(fcinfo, 0); }
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_sections);
Datum sift_test_col_sections(PG_FUNCTION_ARGS) { return r3_sections(fcinfo, PG_GETARG_INT64(1)); }
#endif
bool sift_col_zone_point(SiftColSegment **seg, int nseg, int c, int64 units, double *point) {
	CF_RET(NULL, bool, false, sift_rs_col_zone_point(seg, nseg, c, units, point,&_cf_o, &_sift_eb));
}
Datum sift_col_f1_clustering(PG_FUNCTION_ARGS) {
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	Relation index = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	double width_pct = PG_GETARG_FLOAT8(1);
	if (width_pct / 100.0 < 0 || width_pct / 100.0 > 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("width_pct must be between 0 and 100")));
	InitMaterializedSRF(fcinfo, 0);
	SIFT_RS_CALL(NULL, (sift_rs_col_f1_clustering(index, rsi, CurrentMemoryContext, width_pct, &_sift_eb)));
	index_close(index, AccessShareLock);
	return (Datum) 0;
}
char *sift_col_key_cut_note(Relation index) {
	CF_RET(NULL, char *, NULL, sift_rs_col_key_cut_note(index,&_cf_o, &_sift_eb));
}
int sift_f1_max_leaves(void) { return sift_rs_f1_max_leaves(); }
int sift_f1_derived_leaves(Relation index, SiftColRel *r, SiftColDef *defs, int n, int max) { CF_RET(NULL, int, 0, sift_rs_f1_derived_leaves(index, r, defs, n, max,&_cf_o, &_sift_eb)); }
void sift_f1_init_rel(Relation index, SiftColRel *r, const SiftColDef *defs, char **names) {
	CF_CALL(NULL, sift_rs_f1_init_rel(index, r, defs, names, &_sift_eb));
}
bool sift_f1_stored_layout(Relation index, uint32 *hash, uint32 *flags) { CF_RET(NULL, bool, false, sift_rs_f1_stored_layout(index, hash, flags,&_cf_o, &_sift_eb)); }
bool sift_f1_rekey_layout(Relation index, const SiftColSchema *schema, uint32 hash, int attno, const char *from, const char *to) {
	bool ok = false;
	(void) hash;
	(void) attno;
	(void) from;
	(void) to;
	SIFT_RS_CALL(NULL, (sift_rs_f1_rekey_layout(index, schema, CurrentMemoryContext, &ok, &_sift_eb)));
	return ok;
}
void sift_f1_alter_check(Relation index, Datum before) {
	(void) before;
	SIFT_RS_CALL(NULL, (sift_rs_f1_alter_check(index, &_sift_eb)));
}
void sift_f1_check_build_features(Relation heap, Relation index) { SIFT_RS_CALL(NULL, (sift_rs_f1_check_build_features(heap, index, &_sift_eb))); }
uint32 sift_col_pagg_hash(Relation index) {
	CF_RET(NULL, uint32, 0, sift_rs_col_pagg_hash(index,&_cf_o, &_sift_eb));
}
#ifdef SIFT_TESTING
void sift_col_rel_poison(SiftColRel *r) {
	if (r->f1)
		memset(r->f1, 0x7f, sizeof(*r->f1));
	memset(r, 0x7f, sizeof(*r));
}
#endif
static SiftRing made_ring;
uint32_t
sift_r3_f1_made_ring_slot(void) {
	return SIFT_RING_SLOT(made_ring, 8);
}
int64_t
sift_r3_f1_limit(const char *name, int64_t def) {
#ifdef SIFT_TESTING
	if (name != NULL) {
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) \
		if (strcmp(name, #id) == 0) return sift_limit_eff[SIFT_LIM_##id];
		SIFT_LIMITS(X)
#undef X
	}
#else
	(void) name;
#endif
	return def;
}
void
sift_r3_f1_log_string_overflow(int id, int attno, const char *path, int64_t budget) {
	ereport(NOTICE,
			(errmsg("sift_col: leaf %d (attribute %d%s%s) holds strings over %lld bytes; the rest stay in the heap",
					id, attno, (path != NULL && path[0] != '\0') ? " path " : "", path != NULL ? path : "", (long long) budget),
			 errhint("Index an expression that keeps the part of the value that is used, such as left(column, 255).")));
}
#define corrupt SIFT_CORRUPT
typedef struct RowHash {
	SiftKey		key;
	uint64		hash;
	uint64		rest;
	uint64		tags;
	bool		known;
	bool		strovf;
	uint64		khash[SIFT_SCOPE_MAX];
	uint64		krest[SIFT_SCOPE_MAX];
	uint8		kovf;
	int			sleaf;
	int64		skey;
} RowHash;
typedef struct VfyHostCbs {
	SiftStatus (*put_key)(void *cv, uint64 key, SiftErrBuf *err);
	SiftStatus (*put_row)(void *cv, const RowHash *rh, SiftErrBuf *err);
	SiftStatus (*next_row)(void *cv, RowHash *rh, bool *more, SiftErrBuf *err);
	SiftStatus (*check_shape_wide)(void *index, const SiftColDef *def, const SiftColRow *row, int col, SiftErrBuf *err);
	void (*check_interval_wide)(int64 hi, int64 lo, int64 months, bool *ok_out);
	SiftStatus (*rows_within)(SiftColSegment *seg, const SiftBound *lo, const SiftBound *hi, bool *ok_out, SiftErrBuf *err);
	bool (*def_arrlen_head)(const SiftColDef *def);
	bool (*def_is_shape)(const SiftColDef *def);
} VfyHostCbs;
extern void sift_rs_vfy_row_hash(const SiftColSchema *sc, const void *row, uint64 key, const bool *kept, RowHash *out_rh);
extern SiftStatus sift_rs_vfy_step_part_bounds(const SiftDirPart *parts, int nparts, int ncut, SiftErrBuf *eb);
extern SiftStatus sift_rs_vfy_step_segment(void *cv, void *index, const SiftColSchema *sc, int nscope, const int *scope_leaf, const bool *const *scope_cols, MemoryContext segcx, SiftColBatch *batch, const SiftSegEntry *e, int seg_at, const SiftDirPart *parts, int nparts, bool hashes, uint64 *ndocs_io, uint64 *nscope_io, const VfyHostCbs *cbs, SiftErrBuf *eb);
extern SiftStatus sift_rs_vfy_step_scope(void *cv, const SiftColSchema *sc, int nscope, const int *scope_leaf, const bool *const *scope_cols, const VfyHostCbs *cbs, SiftErrBuf *eb);
extern SiftStatus sift_rs_vfy_collect_all_keys(void *cv, void *index, const SiftColSchema *sc, MemoryContext segcx, SiftColBatch *batch, const SiftSegEntry *segs, int nsegs, const VfyHostCbs *cbs, SiftErrBuf *eb);
uint64 sift_r3_vfy_f8_key(double f) { return (uint64) sift_col_f8_key(f); }
void sift_r3_vfy_row_val_info(const void *row_p, int col, int64 elem_idx, bool *isnull, bool *ovf, uint8 *tag, int64 *iv, double *fv, const uint8 **sp, int *slen) {
	const SiftColRow *row = (const SiftColRow *) row_p;
	const SiftColValue *v = elem_idx < 0 ? &row->val[col] : &row->elem[col][elem_idx];
	*isnull = v->isnull;
	*ovf = v->overflow;
	*tag = v->tag;
	*iv = v->v.i;
	*fv = v->v.f;
	*sp = (const uint8 *) v->v.s;
	*slen = (int) v->len;
}
typedef struct ColVerify {
	SiftErrCtx errctx;
	Snapshot snapshot;
	ResourceOwner owner;
	Relation index;
	SiftColRel *r;
	MemoryContext cxt, segcx;
	SiftDirSnapshot *snap;
	SiftDirPart *parts;
	int nparts;
	SiftColBatch *batch;
	Tuplesortstate *keys, *rows;
	TupleTableSlot *put, *get;
	bytea *img;
	uint64 nscope, ndocs;
	const SiftSegEntry *seg;
	bool hashes, scoped, heapallindexed, sorted;
} ColVerify;
static int rh_cmp(const void *a, const void *b) { return SIFT_CMP3(((const RowHash *) a)->key, ((const RowHash *) b)->key); }
static SiftStatus vfy_cb_put_key(void *cv_p, uint64 k, SiftErrBuf *eb) {
	CF_TRY(eb, {
		ColVerify *cv = cv_p;
		ResourceOwner s = CurrentResourceOwner;
		CurrentResourceOwner = cv->owner;
		tuplesort_putdatum(cv->keys, Int64GetDatum((int64) k), false);
		CurrentResourceOwner = s;
	});
}
static SiftStatus vfy_cb_put_row(void *cv_p, const RowHash *rh, SiftErrBuf *eb) {
	CF_TRY(eb, {
		ColVerify *cv = cv_p;
		ResourceOwner s = CurrentResourceOwner;
		memcpy(VARDATA(cv->img), rh, sizeof(RowHash));
		ExecClearTuple(cv->put);
		cv->put->tts_values[0] = Int64GetDatum((int64) rh->key);
		cv->put->tts_values[1] = Int32GetDatum(rh->sleaf);
		cv->put->tts_values[2] = Int64GetDatum(rh->skey);
		cv->put->tts_values[3] = PointerGetDatum(cv->img);
		memset(cv->put->tts_isnull, false, 4);
		ExecStoreVirtualTuple(cv->put);
		CurrentResourceOwner = cv->owner;
		tuplesort_puttupleslot(cv->rows, cv->put);
		CurrentResourceOwner = s;
	});
}
static bool next_row_raw(ColVerify *cv, RowHash *rh) {
	ResourceOwner s = CurrentResourceOwner;
	bool more, isnull;
	CurrentResourceOwner = cv->owner;
	more = tuplesort_gettupleslot(cv->rows, true, false, cv->get, NULL);
	CurrentResourceOwner = s;
	if (more)
		memcpy(rh, VARDATA_ANY(DatumGetByteaPP(slot_getattr(cv->get, 4, &isnull))), sizeof(RowHash));
	return more;
}
static SiftStatus vfy_cb_next_row(void *cv_p, RowHash *rh, bool *more, SiftErrBuf *eb) {
	CF_TRY(eb, *more = next_row_raw((ColVerify *) cv_p, rh));
}
static SiftStatus vfy_cb_check_shape_wide(void *idx_p, const SiftColDef *def, const SiftColRow *row, int col, SiftErrBuf *eb) {
	CF_TRY(eb, {
		Relation index = (Relation) idx_p;
		const SiftColValue *v = &row->val[col];
		SiftColValue lane[SIFT_COL_MAX_LANES] = {{{0}}};
		if (!v->isnull) {
			void *copy = memcpy(palloc(v->len), v->v.s, v->len);
			sift_col_shape_values(def, PointerGetDatum(copy), lane);
			pfree(copy);
			for (int k = 1; k < def->lanes; k++)
				if (row->val[col + k].isnull != lane[k].isnull || row->val[col + k].overflow != lane[k].overflow || (!lane[k].isnull && row->val[col + k].v.i != lane[k].v.i))
					corrupt(index, "Lane %d of leaf %d is not what the value gives.", k, col);
		} else
			for (int k = 1; k < def->lanes; k++)
				if (!row->val[col + k].isnull)
					corrupt(index, "Lane %d of leaf %d holds a value for a NULL.", k, col);
	});
}
static void vfy_cb_check_interval_wide(int64 hi, int64 lo, int64 months, bool *ok_out) {
	sift_w128 total = sift_col_wide_join(hi, lo);
	int64 t;
	int32 d, m;
	sift_col_interval_raw(total, months, &t, &d, &m);
	*ok_out = (sift_col_interval_total(t, d, m) == total);
}
static SiftStatus vfy_cb_rows_within(SiftColSegment *seg, const SiftBound *lo, const SiftBound *hi, bool *ok_out, SiftErrBuf *eb) {
	CF_TRY(eb, *ok_out = sift_colk_rows_within(seg, lo, hi));
}
static bool vfy_cb_arrlen_head(const SiftColDef *def) { return sift_col_def_arrlen_head(def); }
static bool vfy_cb_is_shape(const SiftColDef *def) { return sift_col_def_shape(def); }
static const VfyHostCbs vfy_cbs = {
	.put_key = vfy_cb_put_key, .put_row = vfy_cb_put_row, .next_row = vfy_cb_next_row,
	.check_shape_wide = vfy_cb_check_shape_wide, .check_interval_wide = vfy_cb_check_interval_wide,
	.rows_within = vfy_cb_rows_within, .def_arrlen_head = vfy_cb_arrlen_head, .def_is_shape = vfy_cb_is_shape,
};
static Tuplesortstate *rows_begin(ColVerify *cv) {
	AttrNumber att[] = {1, 2, 3};
	Oid ops[] = {Int8LessOperator, Int4LessOperator, Int8LessOperator}, coll[] = {InvalidOid, InvalidOid, InvalidOid};
	bool nf[] = {false, false, false};
	TupleDesc desc = CreateTemplateTupleDesc(4);
	TupleDescInitEntry(desc, 1, "key", INT8OID, -1, 0);
	TupleDescInitEntry(desc, 2, "sleaf", INT4OID, -1, 0);
	TupleDescInitEntry(desc, 3, "skey", INT8OID, -1, 0);
	TupleDescInitEntry(desc, 4, "hashes", BYTEAOID, -1, 0);
	sift_tupdesc_finalize(desc);
	cv->put = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	cv->get = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	cv->img = palloc(VARHDRSZ + sizeof(RowHash));
	SET_VARSIZE(cv->img, VARHDRSZ + sizeof(RowHash));
	return tuplesort_begin_heap(desc, 3, att, ops, coll, nf, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, cv->heapallindexed && cv->scoped ? TUPLESORT_RANDOMACCESS : TUPLESORT_NONE);
}
static void sort_rows(ColVerify *cv) {
	if (!cv->sorted) {
		ResourceOwner s = CurrentResourceOwner;
		CurrentResourceOwner = cv->owner;
		tuplesort_performsort(cv->rows);
		CurrentResourceOwner = s;
		cv->sorted = true;
	}
}
static void keys_begin(ColVerify *cv) {
	ResourceOwner s = CurrentResourceOwner;
	CurrentResourceOwner = cv->owner;
	cv->keys = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, TUPLESORT_NONE);
	CurrentResourceOwner = s;
}
static void keys_end(ColVerify *cv) {
	ResourceOwner s = CurrentResourceOwner;
	CurrentResourceOwner = cv->owner;
	tuplesort_end(cv->keys);
	cv->keys = NULL;
	CurrentResourceOwner = s;
}
static bool dup_key(ColVerify *cv, int64 *dup) {
	Datum k, prev = 0;
	bool isnull, first = true;
	ResourceOwner s = CurrentResourceOwner;
	CurrentResourceOwner = cv->owner;
	tuplesort_performsort(cv->keys);
	while (tuplesort_getdatum(cv->keys, true, false, &k, &isnull, NULL)) {
		if (!first && k == prev) {
			*dup = DatumGetInt64(k);
			CurrentResourceOwner = s;
			return true;
		}
		prev = k;
		first = false;
	}
	CurrentResourceOwner = s;
	return false;
}
typedef struct HeapCheck {
	Relation index;
	SiftColRel *r;
	ColVerify *cv;
	MemoryContext tmp;
	int64 checked;
	BlockNumber winblk;
	RowHash *win;
	int nwin, capwin;
	RowHash ahead;
	bool have_ahead, eof;
} HeapCheck;
static void heap_window(HeapCheck *hc, BlockNumber blk) {
	hc->nwin = 0;
	hc->winblk = blk;
	while (!hc->eof) {
		if (!hc->have_ahead) {
			hc->eof = !next_row_raw(hc->cv, &hc->ahead);
			if (hc->eof)
				break;
			hc->have_ahead = true;
		}
		if (sift_key_block(hc->ahead.key) > blk)
			break;
		hc->have_ahead = false;
		if (sift_key_block(hc->ahead.key) < blk || hc->ahead.sleaf >= 0)
			continue;
		if (hc->nwin == hc->capwin) {
			hc->capwin = Max(64, hc->capwin * 2);
			hc->win = hc->win ? repalloc(hc->win, hc->capwin * sizeof(RowHash)) : MemoryContextAlloc(hc->cv->cxt, hc->capwin * sizeof(RowHash));
		}
		hc->win[hc->nwin++] = hc->ahead;
	}
}
static void heap_cb(Relation index, ItemPointer tid, Datum *values, bool *isnull, bool alive, void *state) {
	HeapCheck *hc = state;
	SiftColRow row;
	RowHash key = {.key = sift_key_from_tid(tid)}, heap;
	const RowHash *found;
	BlockNumber blk = ItemPointerGetBlockNumber(tid);
	(void) index;
	if (!alive)
		return;
#ifdef SIFT_TESTING
	if (sift_test_col_verify_inval) {
		sift_col_rel_poison(sift_col_rel(hc->index));
		RelationCacheInvalidateEntry(RelationGetRelid(hc->index));
	}
#endif
	if (blk != hc->winblk) {
		SIFT_INVARIANT(!BlockNumberIsValid(hc->winblk) || blk > hc->winblk, "sift_col: the heap scan of a verification went back from block %u to %u", hc->winblk, blk);
		heap_window(hc, blk);
	}
	found = bsearch(&key, hc->win, hc->nwin, sizeof(RowHash), rh_cmp);
	if (found == NULL)
		corrupt(hc->index, "Heap tuple (%u,%u) is not in the index.", blk, ItemPointerGetOffsetNumber(tid));
	sift_col_make_row(hc->r, tid, values, isnull, &row, hc->tmp);
	sift_rs_vfy_row_hash(hc->r->schema, &row, key.key, NULL, &heap);
	if (found->strovf ? found->rest != heap.rest : found->hash != heap.hash)
		corrupt(hc->index, "The values of heap tuple (%u,%u) differ from the index's.", blk, ItemPointerGetOffsetNumber(tid));
	if (found->known && found->tags != heap.tags)
		corrupt(hc->index, "The types of the overflow values of heap tuple (%u,%u) differ from the index's.", blk, ItemPointerGetOffsetNumber(tid));
	hc->checked++;
	MemoryContextReset(hc->tmp);
}
static void step_part_bounds(void *arg) {
	ColVerify *cv = arg;
	CF_CALL(cv->index, sift_rs_vfy_step_part_bounds(cv->parts, cv->nparts, sift_col_rel(cv->index)->f1->ncut, &_sift_eb));
}
static void step_store(void *arg) {
	ColVerify *cv = arg;
	cv->r = sift_col_rel_private(cv->index, cv->cxt);
	cv->batch = sift_cbatch_create(cv->cxt, cv->r->schema);
	sift_store_verify(cv->index);
	cv->snap = sift_dir_read(cv->index);
	if (!(cv->snap->meta.flags & SIFT_COL_META_FLAG) || sift_dir_layout_differs(cv->snap, cv->r->schema->hash))
		corrupt(cv->index, "The metapage does not describe this column layout.");
	if (cv->snap->nchain > 0) {
		SiftSegEntry *segs;
		SiftDirChain ch;
		(void) sift_dirchain_read(cv->index, cv->snap->chain[0], cv->snap->version, 0, &segs, &ch);
		cv->nparts = sift_dirchain_parts(&ch, &cv->parts);
	}
}
static void step_segment(void *arg) {
	ColVerify *cv = arg;
	const bool *scols[SIFT_SCOPE_MAX];
	for (int s = 0; s < cv->r->nscope; s++)
		scols[s] = cv->r->scope_cols[s];
	CF_CALL(cv->index, sift_rs_vfy_step_segment(cv, cv->index, cv->r->schema, cv->r->nscope, cv->r->scope_leaf, scols, cv->segcx, cv->batch, cv->seg, (int) (cv->seg - cv->snap->segs), cv->parts, cv->nparts, cv->hashes, &cv->ndocs, &cv->nscope, &vfy_cbs, &_sift_eb));
}
static void step_totals(void *arg) {
	ColVerify *cv = arg;
	if (cv->ndocs != cv->snap->meta.ndocs)
		corrupt(cv->index, "Metapage totals %llu rows, segments %llu.", (unsigned long long) cv->snap->meta.ndocs, (unsigned long long) cv->ndocs);
}
static void step_duplicates(void *arg) {
	ColVerify *cv = arg;
	int64 dup;
	if (!dup_key(cv, &dup))
		return;
	keys_end(cv);
	keys_begin(cv);
	LockPage(cv->index, SIFT_MAINT_LOCK_BLKNO, ShareLock);
	SiftDirSnapshot *view = sift_dir_read(cv->index);
	CF_CALL(cv->index, sift_rs_vfy_collect_all_keys(cv, cv->index, cv->r->schema, cv->segcx, cv->batch, view->segs, view->nsegs, &vfy_cbs, &_sift_eb));
	UnlockPage(cv->index, SIFT_MAINT_LOCK_BLKNO, ShareLock);
	sift_dir_free(view);
	if (dup_key(cv, &dup))
		corrupt(cv->index, "Row (%u,%u) is live in the index twice.", sift_key_block(dup), (uint32) (dup & 0xFFFF));
}
static void step_scope(void *arg) {
	ColVerify *cv = arg;
	const bool *scols[SIFT_SCOPE_MAX];
	for (int s = 0; s < cv->r->nscope; s++)
		scols[s] = cv->r->scope_cols[s];
	sort_rows(cv);
	CF_CALL(cv->index, sift_rs_vfy_step_scope(cv, cv->r->schema, cv->r->nscope, cv->r->scope_leaf, scols, &vfy_cbs, &_sift_eb));
}
static void step_heap(void *arg) {
	ColVerify *cv = arg;
	Relation heap = table_open(cv->index->rd_index->indrelid, AccessShareLock);
	IndexInfo *info = BuildIndexInfo(cv->index);
	HeapCheck hc = {.index = cv->index, .r = cv->r, .cv = cv, .winblk = InvalidBlockNumber, .tmp = AllocSetContextCreate(cv->cxt, "sift_col verify tuple", ALLOCSET_DEFAULT_SIZES)};
	sort_rows(cv);
	if (cv->nscope > 0) {
		ResourceOwner s = CurrentResourceOwner;
		CurrentResourceOwner = cv->owner;
		tuplesort_rescan(cv->rows);
		CurrentResourceOwner = s;
	}
	info->ii_Concurrent = true;
	table_index_build_scan(heap, cv->index, info, true, false, heap_cb, &hc, table_beginscan_strat(heap, cv->snapshot, 0, NULL, true, false));
	table_close(heap, AccessShareLock);
}
static void after_store(void *arg) {
	ColVerify *cv = arg;
	cv->segcx = sift_mem_allocset_create(cv->cxt, "sift_col verify segment");
	for (int i = 0; i < cv->snap->nsegs; i++)
		if (sift_seg_is_scope(&cv->snap->segs[i])) {
			cv->scoped = true;
			break;
		}
	cv->hashes = cv->heapallindexed || cv->scoped;
	keys_begin(cv);
	if (cv->hashes)
		cv->rows = rows_begin(cv);
}
static bool verify_extra(SiftCheck *ck, void *arg) {
	ColVerify *cv = arg;
	bool ok = sift_check_step(ck, SIFT_CHECK_WHOLE, step_part_bounds, cv);
	if (ok)
		ok = sift_check_step(ck, SIFT_CHECK_WHOLE, step_duplicates, cv);
	if (ok && cv->nscope > 0)
		ok = sift_check_step(ck, SIFT_CHECK_WHOLE, step_scope, cv);
	return ok;
}
static void verify_cleanup(void *arg) {
	ColVerify *cv = arg;
	if (cv->keys)
		keys_end(cv);
	if (cv->rows)
		tuplesort_end(cv->rows);
}
static const SiftF1VerifyOps r3_verify_ops = {
	.tracker_name = "col_verify", .cxt_name = "sift_col verify", .step_store = step_store, .after_store = after_store,
	.step_segment = step_segment, .step_totals = step_totals, .step_extra = verify_extra, .step_heap = step_heap, .cleanup = verify_cleanup, .seg_test_gate = 18
};
SiftStatus sift_r3_vfy_run_verify(void *ck, void *index_p, bool heapallindexed, SiftErrBuf *eb) {
	CF_TRY(eb, {
		ColVerify *cv = palloc0(sizeof(ColVerify));
		cv->owner = CurrentResourceOwner;
		cv->index = (Relation) index_p;
		cv->heapallindexed = heapallindexed;
		sift_f1_verify_run((SiftCheck *) ck, cv->index, heapallindexed, &r3_verify_ops, cv, &cv->snap, &cv->seg, &cv->cxt, &cv->snapshot, &cv->errctx);
	});
}
Datum sift_col_f1_verify(PG_FUNCTION_ARGS) {
	Relation index = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	sift_check_maintain(RelationGetRelid(index));
	CF_CALL(NULL, sift_rs_col_f1_verify(NULL, index, PG_GETARG_BOOL(1), &_sift_eb));
	index_close(index, AccessShareLock);
	PG_RETURN_VOID();
}
void sift_col_f1_check(SiftCheck *ck, Oid indexoid, bool heapallindexed) {
	Relation index = sift_col_open_inspect(indexoid, NULL);
	sift_check_maintain(RelationGetRelid(index));
	CF_CALL(NULL, sift_rs_col_f1_verify(ck, index, heapallindexed, &_sift_eb));
	index_close(index, AccessShareLock);
}

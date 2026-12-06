/*
 * col/f2/store/ops_ext.c - SiftOrderOps, SiftPreaggOps, SiftDictOps and SiftJsonbOps of format major 2: the order of the parts and the row Top-N scan, the integer cube the parts keep
 * (SEC_PREAGG), the leaves a scan reads as the codes of a dictionary, and the shredded keys and paths of a jsonb document (jsonb_member.c) and the scan of an array column (UNNEST).
 */
#include "postgres.h"

#include "access/genam.h"
#include "utils/rel.h"

#include "col/f2/f2.h"
#include "col/f2/store/store.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/agg/scan.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/unnest/run.h"

static int
order_lead_att(Oid relid, bool is_table)
{
	const SiftF2Store *st = sift_f2_store_from_oid(relid);

	return st->nkey >= 1 ? st->schema->cols[st->key_cols[0]].attno : 0;
}

const SiftOrderOps sift_f2_order_ops = {
	.sorted_by = sift_f2_ops_sorted_by,
	.lead_att = order_lead_att,
	.scan_rows = sift_agg_scan_rows,
	.rows_serves = SIFT_ROWS_ALL | SIFT_ROWS_MORSELS,
	.topn_open = sift_f2_agg_topn_open
};

static bool
preagg_keeps_cubes(Oid relid, bool is_table)
{
	return sift_f2_store_from_oid(relid)->spec.preagg;
}

const SiftPreaggOps sift_f2_preagg_ops = {
	.keeps_cubes = preagg_keeps_cubes
};

static bool
dict_has_dict32(Oid relid, bool is_table, int att)
{
	return !is_table && sift_f2_ops_leaf_holds(relid, is_table, att, SAGG_C_TEXT);
}

const SiftDictOps sift_f2_dict_ops = {
	.has_dict32 = dict_has_dict32
};

/* a top-level key is the leaf whose chunks keep its presence; a deeper path the scalar leaf the paths option declares at it */
static int
jsonb_key_leaf(Oid relid, bool is_table pg_attribute_unused(), int att, const List *path)
{
	const SiftF2Store *st;
	const char *k;

	if (list_length(path) > 1)
		return sift_f2_jsonb_path_leaf(relid, att, path);
	st = sift_f2_store_from_oid(relid);
	k = strVal(linitial(path));
	return st->host->key_leaf != NULL ? st->host->key_leaf(st, att, k, strlen(k)) : -1;
}

const SiftJsonbOps sift_f2_jsonb_ops = {
	.key_leaf = jsonb_key_leaf,
	.member_leaf = sift_f2_jsonb_member_leaf,
	.path_declared = sift_f2_jsonb_path_declared,
	.key_exists = true,
	.key_presence = true,
	.exact_values = true,
	.array_length = true,
	.unnest_keys = true,
	.paths_exact = sift_f2_jsonb_paths_exact,
	.float8_paths_bounded = sift_f2_jsonb_float8_paths_bounded,
	.int_casts = true,
	.path_casts = true,
	.doc_presence = true,
	.row_quals = true,
	.raise_after_quals = true,
	.raise_after_filter = true,
	.raise_in_groups = true,
	.unnest_raise_rows = true,
	.tests_raise_in_groups = true,
	.streams = true,
	.where_flags = true,
	.table_elems = true,
	.unnest_run = sift_agg_unnest_run,
	.unnest_arms = sift_agg_unnest_run_arms,
	.unnest_two_level = sift_agg_unnest_two_level,
	.unnest_par = &sift_f2_unnest_par_ops
};

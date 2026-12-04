#include "postgres.h"

#include "access/xact.h"
#include "common/hashfn.h"
#include "lib/stringinfo.h"
#include "utils/lsyscache.h"

#include "col/am/conn_route.h"
#include "col/am/int.h"
#include "col/f1/rel_ops.h"
#include "col/api/ident.h"
#include "col/hll.h"
#include "col/f1/am.h"
#include "col/f1/gorder/gorder.h"
#include "col/f1/point.h"
#include "col/f1/setsum.h"
#include "core/errctx.h"
#include "core/limits.h"

int
sift_f1_max_leaves(void)
{
	return (int) sift_limit(col_leaves, SIFT_COL_MAX_COLS);
}

int
sift_f1_derived_leaves(Relation index, SiftColRel *r, SiftColDef *defs, int n, int max)
{
	r->f1 = palloc0(sizeof(SiftColF1Rel));
	return sift_conn_leaves(index, defs, n, max, r->f1->conn_found, &r->f1->nconn);
}

/* The leaves the rollup options left out, said once by the statement that builds the index (its state is made again at every step of the build) */
static void
say_rollup_skips(Relation index, const SiftCPaggSpec *pagg)
{
	static struct
	{
		Oid			relid;
		TransactionId xid;
	}			said;
	TransactionId xid;

	if (pagg->skipped == NULL || RelationGetRelid(index) != sift_col_building)
		return;
	xid = GetTopTransactionIdIfAny();
	if (said.relid == sift_col_building && said.xid == xid)
		return;
	said.relid = sift_col_building;
	said.xid = xid;
	ereport(NOTICE, (errmsg("sift_col index \"%s\": left out of the rollups: %s", RelationGetRelationName(index), pagg->skipped)));
}

static void
parse_rollups(Relation index, const SiftColRel *r, char **names, SiftCPaggSpec *spec)
{
	const char *err = sift_cpagg_spec_parse(sift_col_options_preagg(index), r->schema, (const char *const *) names, spec);

	if (err)
		sift_col_option_error("preagg", sift_col_options_preagg(index), err);
	if ((err = sift_cpagg_rollup_apply(sift_col_options_rollup_leaves(index), r->schema, (const char *const *) names, spec)) != NULL)
		sift_col_option_error("rollup_leaves", sift_col_options_rollup_leaves(index), err);
	if ((err = sift_cpagg_rows_apply(sift_col_options_rollup_columns(index), r->schema, (const char *const *) names, spec)) != NULL)
		sift_col_option_error("rollup_columns", sift_col_options_rollup_columns(index), err);
}

void
sift_col_validate_rollups(Relation index, const SiftColRel *r, char **names)
{
	SiftCPaggSpec scratch = {0};

	parse_rollups(index, r, names, &scratch);
}

static char *
hll_sketch_columns(const char *sketches)
{
	SiftKllSpecCol cols[2 * SIFT_KLL_COLUMNS_PER_PART];
	uint32		n = sift_col_sketch_columns(sketches, cols);
	StringInfoData names;

	initStringInfo(&names);
	for (uint32 i = 0; i < n; i++)
		if (!cols[i].kll)
			appendStringInfo(&names, "%s%s%.*s%s", names.len > 0 ? ", " : "", cols[i].quoted ? "\"" : "", (int) cols[i].len, cols[i].name, cols[i].quoted ? "\"" : "");
	return names.data;
}

/* The options of the pre-aggregates, orders and key cuts of format major 1; an index of format major 2 has none of them */
void
sift_f1_init_rel(Relation index, SiftColRel *r, const SiftColDef *defs, char **names)
{
	SiftColF1Rel *f1 = r->f1;
	const int n = r->schema->ncols;
	TupleDesc desc = RelationGetDescr(index);
	const char *err;

	f1->policy = palloc(n * sizeof(SiftCcPolicy));
	sift_col_parse_compression(index, names, n, f1->policy);
	parse_rollups(index, r, names, &f1->pagg);
	say_rollup_skips(index, &f1->pagg);
	if ((err = sift_cpagg_calendar_apply(sift_col_options_calendar_columns(index), r->schema, (const char *const *) names, &f1->pagg)) != NULL)
		sift_col_option_error("calendar_columns", sift_col_options_calendar_columns(index), err);
	f1->pagg.minmax = sift_col_options(index)->cube_minmax;
	f1->pagg.key_table = sift_col_options(index)->key_table;
	if ((err = sift_cset_keys_parse(sift_col_options_key_columns(index), r->schema, (const char *const *) names, &f1->pagg)) != NULL)
		sift_col_option_error("key_columns", sift_col_options_key_columns(index), err);
	f1->pagg.super = sift_col_options(index)->superunit;
	for (int d = 0; r->nscope > 0 && f1->pagg.super >= SIFT_SUPER_MIN_FAN && d < f1->pagg.ndims; d++)
		f1->pagg.dsets[f1->pagg.dim[d].leaf] = !f1->pagg.dim[d].cal && sift_cdsets_leaf_ok(r->schema, f1->pagg.dim[d].leaf);
	if (sift_col_options(index)->ko_n > 2)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("key_order lists %d columns, an index of format major 1 takes at most two", sift_col_options(index)->ko_n),
						errhint("List 'group, key'.")));
	for (int i = 0; i < sift_col_options(index)->ko_n; i++)
		if (sift_col_options(index)->ko_flags[i] != 0)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("key_order orders a column descending or with its NULLs first, which an index of format major 1 cannot"),
							errhint("Take DESC and NULLS FIRST out of key_order.")));
	for (int k = 0; k < 2 && sift_col_options(index)->ko_lead; k++)
	{
		const SiftColOptions *ko = sift_col_options(index);
		const char *c = (const char *) ko + (k ? ko->ko_last : ko->ko_lead);
		int			i = 0;

		while (i < n && strcmp(names[i], c) != 0)
			i++;
		if (i == n)
			sift_col_option_error("key_order", sift_col_options_key_order(index), psprintf("column \"%s\" is not a column of the index", c));
	}
	if ((err = sift_cpagg_leaf_list(sift_cpagg_auto_list(sift_col_options_order_array_columns(index), &f1->pagg.gorderauto), r->schema, (const char *const *) names, f1->pagg.gorder, sift_cgord_leaf_array_ok,
									"not an integer, date, timestamp, numeric or text column")) != NULL)
		sift_col_option_error("order_array_columns", sift_col_options_order_array_columns(index), err);
	for (int i = 0; i < n; i++)
		if (f1->pagg.gorder[i] && sift_cgord_leaf_text(&r->schema->cols[i]))
			f1->pagg.gorder_coll[i] = TupleDescAttr(desc, defs[i].attno - 1)->attcollation;	/* deterministic: the operator class of a text leaf demands it */
	if ((err = sift_cgord_layout_parse(sift_col_options_order_layout(index), r->schema, (const char *const *) names, f1->pagg.glayout)) != NULL)
		sift_col_option_error("order_layout", sift_col_options_order_layout(index), err);
	const char *glist = sift_cpagg_auto_list(sift_col_options_order_array_group(index), &f1->pagg.gorder_group_auto);
	if (glist[0] != '\0' && strcmp(glist, "off") != 0)
	{
		bool		grp[SIFT_COL_MAX_COLS] = {false};
		int			ng = 0;
		const char *with = f1->pagg.gorder_group_auto ? strchr(glist, ';') : NULL;
		const char *only;

		/* 'auto: g, a, b; c, d': the arrays that are grouped beside their plain order, after the ';' */
		if (with != NULL)
		{
			if ((err = sift_cpagg_leaf_list(with + 1, r->schema, (const char *const *) names, f1->pagg.gorder_with, sift_cgord_leaf_ok, "not an integer, date or timestamp column")) != NULL)
				sift_col_option_error("order_array_group", sift_col_options_order_array_group(index), err);
			f1->pagg.gorder_listed = true;
			glist = pnstrdup(glist, with - glist);
		}
		only = f1->pagg.gorder_group_auto ? strchr(glist, ',') : NULL;

		/* 'auto: g, a, b': the arrays after the group keep the ends of the plain order beside the second order */
		if (only != NULL)
		{
			if ((err = sift_cpagg_leaf_list(only + 1, r->schema, (const char *const *) names, f1->pagg.gorder_only, sift_cgord_leaf_ok, "not an integer, date or timestamp column")) != NULL)
				sift_col_option_error("order_array_group", sift_col_options_order_array_group(index), err);
			glist = pnstrdup(glist, only - glist);
		}
		if ((err = sift_cpagg_leaf_list(glist, r->schema, (const char *const *) names, grp, sift_cgord_leaf_ok,
										"not an integer, date or timestamp column")) != NULL)
			sift_col_option_error("order_array_group", sift_col_options_order_array_group(index), err);
		for (int i = 0; i < n; i++)
			if (grp[i])
			{
				if (f1->pagg.gorder[i])
					sift_col_option_error("order_array_group", sift_col_options_order_array_group(index), psprintf("column \"%s\" is in order_array_columns", names[i]));
				f1->pagg.gorder_group = i + 1;
				ng++;
			}
		if (ng != 1)
			sift_col_option_error("order_array_group", sift_col_options_order_array_group(index), psprintf("one column, not %d", ng));
	}
	/* the second order of the second key column grouped by the first is what an ordered index-only scan of (g, k) reads group after group, and it gives exact keys (amscan/ordered.c): whole chunks unless order_layout says otherwise */
	if (f1->pagg.gorder_group > 0 && defs[f1->pagg.gorder_group - 1].attno == 1)
		for (int i = 0; i < n; i++)
			if (defs[i].attno == 2 && f1->pagg.glayout[i] == SIFT_CGORD_OL_AUTO)
				f1->pagg.glayout[i] = SIFT_CGORD_OL_WHOLE;
	if ((err = sift_hll_spec_parse(sift_col_options_hll_columns(index), r->schema, (const char *const *) names, f1->pagg.hll)) != NULL)
		sift_col_option_error("hll_columns", sift_col_options_hll_columns(index), err);
	if ((err = sift_hll_spec_parse(hll_sketch_columns(sift_col_options_sketches(index)), r->schema, (const char *const *) names, f1->pagg.hll)) != NULL)
		sift_col_option_error("sketches", sift_col_options_sketches(index), err);
	for (int i = 0; i < n; i++)
		if (f1->pagg.hll[i])
		{
			Oid			t = TupleDescAttr(desc, defs[i].attno - 1)->atttypid;

			if (t != INT2OID && t != INT4OID && t != INT8OID && t != DATEOID && t != TIMESTAMPOID && t != TIMESTAMPTZOID && t != TEXTOID && t != VARCHAROID && t != UUIDOID)
				sift_col_option_error("hll_columns", sift_col_options_hll_columns(index), psprintf("\"%s\" is a %s column, whose hash a unit cannot compute (char(n) and name hash differently from text)", names[i], format_type_be(t)));
			if ((t == TEXTOID || t == VARCHAROID) && !get_collation_isdeterministic(TupleDescAttr(desc, defs[i].attno - 1)->attcollation))
				sift_col_option_error("hll_columns", sift_col_options_hll_columns(index), psprintf("\"%s\" has a nondeterministic collation, whose hash is not that of its bytes", names[i]));
			/* a column the build chose for its key list (key_columns 'auto') gives it up: a leaf has one blob a unit in the set section, and the user asked for the sketch */
			if (f1->pagg.set[i] && f1->pagg.keyauto)
				f1->pagg.set[i] = f1->pagg.pres[i] = false;
			else if (f1->pagg.set[i])
				sift_col_option_error("hll_columns", sift_col_options_hll_columns(index), psprintf("\"%s\" is in key_columns, which keeps its distinct keys exactly", names[i]));
		}
	if ((err = sift_cpoint_spec_parse(sift_col_options_point_tid_columns(index), r->schema, (const char *const *) names, f1->pagg.point_tid)) != NULL)
		sift_col_option_error("point_tid_columns", sift_col_options_point_tid_columns(index), err);
	if ((err = sift_cpoint_spec_parse(sift_col_options_count_columns(index), r->schema, (const char *const *) names, f1->pagg.count)) != NULL)
		sift_col_option_error("count_columns", sift_col_options_count_columns(index), err);
	for (int i = 0; i < n; i++)
		if (f1->pagg.count[i] && r->schema->cols[i].store != SIFT_COLS_STR)
			sift_col_option_error("count_columns", sift_col_options_count_columns(index), psprintf("\"%s\" is not a text column", names[i]));
	f1->pagg.dict_hash = sift_col_options(index)->dict_lookup != SIFT_COL_DICT_OFF;
	for (int i = 0; i < n; i++)
		f1->pagg.lookup[i] = sift_col_options(index)->dict_lookup == SIFT_COL_DICT_ON || f1->pagg.count[i] ||
			(sift_col_options(index)->dict_lookup == SIFT_COL_DICT_AUTO && (f1->pagg.set[i] || f1->pagg.point_tid[i]));
	for (int a = 1; a <= r->natts; a++)
		if (r->ret[a] && sift_col_options(index)->dict_lookup == SIFT_COL_DICT_AUTO)
			f1->pagg.lookup[r->first[a]] = true;
	/* a text leaf whose dictionary is read in place (and would have its order, whatever it holds) also counts the rows of each string, unless the option says off */
	if (strcmp(sift_col_options_count_columns(index), "off") != 0)
		for (int i = 0; i < n; i++)
			if (r->schema->cols[i].store == SIFT_COLS_STR && r->schema->cols[i].type == SIFT_COLT_TEXT && f1->pagg.lookup[i])
				f1->pagg.count[i] = true;
	{
		for (const char *p = sift_col_options_key_cut(index); *p != '\0'; p += *p == ',')
		{
			char	   *tok = sift_ident_take(&p, ",");
			int			id = -1;

			for (int i = 0; i < n && id < 0; i++)
				if (strcmp(names[i], tok) == 0)
					id = i;
			if (id < 0 || f1->ncut == SIFT_COL_CUT_MAX || !(sift_crun_leaf_ok(r->schema, &r->schema->cols[id]) || sift_col_def_shape_start(r->schema->cols, id)))
				sift_col_option_error("key_cut", sift_col_options_key_cut(index),
									  psprintf("\"%s\" is not an integer, date, timestamp, numeric or float column of the index (at most %d)", tok, SIFT_COL_CUT_MAX));
			f1->cut[f1->ncut++] = id;
			pfree(tok);
		}
	}
}

bool
sift_f1_stored_layout(Relation index, uint32 *hash, uint32 *flags)
{
	return sift_store_meta_peek(index, hash, flags) && (*flags & SIFT_COL_META_FLAG);
}

/*
 * Do all the immutable segments of the index have the leaves of the schema s, whatever the columns were called when they were written (sift_cschema_same_leaves)? The schema of a
 * segment is its own, in its header.
 */
static bool
segments_have_leaves(Relation index, const SiftColSchema *s)
{
	SiftDirSnapshot *dir;
	bool		same = true;

	dir = sift_dir_read(index);
	for (int i = 0; i < dir->nsegs && same; i++)
		if (dir->segs[i].kind == SIFT_SEG_IMMUTABLE)
		{
			SiftColSegment *seg = sift_cseg_open(index, &dir->segs[i], CurrentMemoryContext);

			same = sift_cschema_same_leaves(seg->schema, s, RelationGetDescr(index));
			sift_cseg_close(seg);
		}
	sift_dir_free(dir);
	return same;
}

bool
sift_f1_rekey_layout(Relation index, const SiftColSchema *schema, uint32 hash, int attno, const char *from, const char *to)
{
	if (!segments_have_leaves(index, schema))
		return false;
	sift_store_rekey_layout(index, schema->hash);
	return true;
}

void
sift_f1_alter_check(Relation index, Datum before)
{
	if (sift_col_paths_redecide(index))
	{
		SiftDirSnapshot *snap;

		snap = sift_dir_read(index);
		if (sift_segs_have_layout(snap->segs, snap->nsegs))
			sift_lane_alter_refuse(index, "column definitions");
		sift_dir_free(snap);
		return;
	}
	sift_col_alter_reconcile(index);
}

void
sift_f1_check_build_features(Relation heap, Relation index)
{
	if (index->rd_index->indisunique || IndexRelationGetNumberOfAttributes(index) != IndexRelationGetNumberOfKeyAttributes(index))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a sift_col index of format major 1 has no %s", index->rd_index->indisunique ? "UNIQUE" : "INCLUDE columns"),
						errhint("Leave out the connections to indexes of format major 1: the index is then built in format major 2.")));
	if (sift_scope_stamp_key(index))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a sift_col index of format major 1 has no scope keyed by a date or a timestamp"),
						errhint("Leave out the connections to indexes of format major 1: the index is then built in format major 2.")));
	if (heap != NULL)
		sift_conn_route_check_parents(heap, index, SIFT_FORMAT_MAJOR);
}

/* Are the units of the sift_col index cut by the order key? (the planner keeps a ctid range, which selects units by heap superblock, on the normal plan for such an index) */
bool
sift_col_index_keyed(Oid indexoid)
{
	Relation	index = index_open(indexoid, AccessShareLock);
	SiftColRel *r = sift_col_is_index(index) ? sift_col_rel(index) : NULL;
	bool		keyed = r && r->f1 && r->f1->ncut > 0;

	index_close(index, AccessShareLock);
	return keyed;
}

uint32
sift_col_pagg_hash(Relation index)
{
	const char *a = sift_col_options_preagg(index),
			   *b = sift_col_options_rollup_leaves(index),
			   *c = sift_col_options_rollup_columns(index),
			   *d = sift_col_options_calendar_columns(index);

	return hash_bytes((const unsigned char *) a, strlen(a)) ^ (hash_bytes((const unsigned char *) b, strlen(b)) * 31) ^
		(hash_bytes((const unsigned char *) c, strlen(c)) * 17) ^ (hash_bytes((const unsigned char *) d, strlen(d)) * 13) ^
		(sift_col_options(index)->cube_minmax ? 0x9e3779b9 : 0) ^ (sift_col_options(index)->key_table ? 0x7f4a7c15 : 0) ^ ((uint32) sift_col_format_minor * 0x85ebca6b);
}

#ifdef SIFT_TESTING
void
sift_col_rel_poison(SiftColRel *r)
{
	if (r->f1)
		memset(r->f1, 0x7f, sizeof(*r->f1));
	memset(r, 0x7f, sizeof(*r));
}
#endif

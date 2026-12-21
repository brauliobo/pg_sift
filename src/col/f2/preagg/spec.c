#include "postgres.h"
#include "core/bounds.h"

#include <ctype.h>

#include "table/f2/col_delta/col_delta.h"

#include "access/sysattr.h"
#include "access/xact.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc_d.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "parser/parser.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/varlena.h"

#include "agg/plan/rewrite.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/path.h"
#include "col/f2/store/schema.h"
#include "col/kll.h"

typedef struct PreaggDeclaration
{
	SiftPreaggPathSpec paths;
	SiftPreaggPathMeasure measures[SIFT_PREAGG_MAX_MEAS];
	Node       *filter_expr[SIFT_PREAGG_MAX_MEAS];
	const char *dims[SIFT_PREAGG_MAX_DIMS];
	List       *filters;
} PreaggDeclaration;

static List *
option_items(const char *value)
{
	List       *raw;
	SelectStmt *select;

	if (value == NULL)
		return NIL;
	raw = raw_parser(psprintf("SELECT %s", value), RAW_PARSE_DEFAULT);
	if (list_length(raw) == 1 && IsA(linitial_node(RawStmt, raw)->stmt, SelectStmt))
	{
		select = castNode(SelectStmt, linitial_node(RawStmt, raw)->stmt);
		if (select->targetList != NIL && select->op == SETOP_NONE && select->fromClause == NIL &&
			select->whereClause == NULL && select->limitCount == NULL && select->limitOffset == NULL &&
			select->groupClause == NIL && select->havingClause == NULL && select->sortClause == NIL &&
			select->intoClause == NULL && select->withClause == NULL && select->lockingClause == NIL &&
			select->distinctClause == NIL && select->windowClause == NIL)
			return select->targetList;
	}
	ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("expected a list of preaggregate declarations")));
	return NIL;
}

static const char *
column_name(Node *node)
{
	const ColumnRef *col = IsA(node, ColumnRef) ? (const ColumnRef *) node : NULL;

	return col != NULL && list_length(col->fields) == 1 && IsA(linitial(col->fields), String) ?
		strVal(linitial(col->fields)) : NULL;
}

static const char *
call_name(const FuncCall *call)
{
	return list_length(call->funcname) == 1 ? strVal(linitial(call->funcname)) : "";
}

static bool
filter_columns(Node *node, void *arg)
{
	List      **names = arg;
	const char *name;

	if (node == NULL)
		return false;
	if (!IsA(node, ColumnRef))
		return raw_expression_tree_walker(node, filter_columns, arg);
	name = column_name(node);
	if (name == NULL)
		return true;
	foreach_ptr(const char, old, *names)
		if (strcmp(name, old) == 0)
			return false;
	*names = lappend(*names, (void *) name);
	return false;
}

static bool
read_cut(Node *node, double *cut)
{
	A_Const	   *literal = IsA(node, A_Const) ? (A_Const *) node : NULL;

	if (literal == NULL || literal->isnull)
		return false;
	if (IsA(&literal->val, Integer))
		*cut = intVal(&literal->val);
	else if (IsA(&literal->val, Float))
		*cut = floatVal(&literal->val);
	else
		return false;
	return true;
}

static bool
read_buckets(PreaggDeclaration *d, const FuncCall *f)
{
	const char *leaf = list_length(f->args) == 3 ? column_name(linitial(f->args)) : NULL;

	if (leaf == NULL || d->paths.bucket != NULL || f->agg_filter != NULL || f->agg_distinct ||
		!read_cut(lsecond(f->args), &d->paths.cuts[0]) || !read_cut(lthird(f->args), &d->paths.cuts[1]))
		return false;
	d->paths.bucket = leaf;
	return true;
}

static bool
read_measure(PreaggDeclaration *d, Node *node)
{
	static const char *const names[] = {"count", "count", "sum", "avg", "min", "max", "count"};
	const char *name;
	const char *leaf;
	const FuncCall *f;
	int         fn;
	bool        fact = false;

	if (IsA(node, ColumnRef) && (name = column_name(node)) != NULL && strcmp(name, "per_fact") == 0)
	{
		d->paths.per_fact = true;
		return true;
	}
	if (!IsA(node, FuncCall) || d->paths.nmeasures == lengthof(d->measures))
		return false;
	f = castNode(FuncCall, node);
	name = call_name(f);
	if (f->over != NULL || f->agg_order != NIL || f->func_variadic || f->agg_within_group)
		return false;
	if (f->agg_filter != NULL)
	{
		List	   *tmp = NIL;

		if (filter_columns(f->agg_filter, &tmp))
			return false;
	}
	if (strcmp(name, "buckets") == 0)
		return read_buckets(d, f);
	if (f->agg_star)
	{
		leaf = NULL;
		fn = SPM_COUNT_STAR;
	}
	else
	{
		const ColumnRef *col;

		if (list_length(f->args) != 1 || !IsA(linitial(f->args), ColumnRef))
			return false;
		col = linitial_node(ColumnRef, f->args);
		leaf = column_name((Node *) col);
		if (f->agg_distinct && list_length(col->fields) == 2 && IsA(linitial(col->fields), String) &&
			strcmp(strVal(linitial(col->fields)), "fact") == 0 && IsA(lsecond(col->fields), String))
		{
			fact = true;
			leaf = strVal(lsecond(col->fields));
		}
		if (leaf == NULL)
			return false;
		fn = f->agg_distinct ? SPM_COUNT_DISTINCT : SPM_COUNT;
		while (!f->agg_distinct && fn < SPM_COUNT_DISTINCT && strcmp(name, names[fn]) != 0)
			fn++;
		if (!f->agg_distinct && fn == SPM_COUNT_DISTINCT)
			return false;
	}
	if (strcmp(names[fn], name) != 0)
		return false;
	d->filter_expr[d->paths.nmeasures] = f->agg_filter;
	d->measures[d->paths.nmeasures++] = (SiftPreaggPathMeasure) {.name = leaf,.fn = fn,.fact = fact};
	return true;
}

static List *
dimension_names(const char *value)
{
	List *names = NIL;

	if (value != NULL && (!SplitIdentifierString(pstrdup(value), ',', &names) || list_length(names) > SIFT_PREAGG_MAX_DIMS))
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid preaggregate dimension list")));
	return names;
}

static bool
read_measures(PreaggDeclaration *decl, const char *value)
{
	foreach_node(ResTarget, item, option_items(value))
		if (item->name != NULL || !read_measure(decl, item->val))
			return false;
	return true;
}

void
sift_preagg_validate_measures(const char *value)
{
	PreaggDeclaration decl = {0};

	if (!read_measures(&decl, value))
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid preaggregate measures"),
						errdetail("Expected count, sum, avg, min, max, count(DISTINCT ...), buckets, or per_fact.")));
}

void
sift_preagg_validate_dims(const char *value)
{
	(void) dimension_names(value);
}

void
sift_preagg_validate_unnest(const char *value)
{
	if (value != NULL && value[strspn(value, " \t\n\r\f\v")] == '\0')
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("empty preaggregate unnest path")));
}

typedef struct GroupingSetSpec
{
	const char *dims[SIFT_PREAGG_MAX_DIMS];
	int			ndims;
} GroupingSetSpec;

typedef struct GroupingSetsDecl
{
	GroupingSetSpec sets[SIFT_PREAGG_MAX_CUBES];
	int			nsets;
} GroupingSetsDecl;

static const char *
parse_grouping_ident(const char **pp, const char **name_out)
{
	const char *p = *pp;
	StringInfoData buf;

	initStringInfo(&buf);
	if (*p == '"')
	{
		for (p++; *p != '\0'; p++)
		{
			if (*p == '"')
			{
				if (p[1] == '"')
				{
					appendStringInfoChar(&buf, '"');
					p++;
					continue;
				}
				p++;
				if (buf.len == 0)
					return "empty quoted dimension name in grouping_sets";
				*pp = p;
				*name_out = buf.data;
				return NULL;
			}
			appendStringInfoChar(&buf, *p);
		}
		return "unterminated quoted dimension name in grouping_sets";
	}
	if (!(isalpha((unsigned char) *p) || *p == '_'))
		return "expected dimension name in grouping_sets";
	while (isalnum((unsigned char) *p) || *p == '_' || *p == '$')
		appendStringInfoChar(&buf, (char) pg_tolower((unsigned char) *p++));
	*pp = p;
	*name_out = buf.data;
	return NULL;
}

static const char *
skip_ws_opt_comma(const char **pp, char end_ch, const char *trailing_err, bool *saw_comma)
{
	const char *p = *pp;

	while (isspace((unsigned char) *p)) p++;
	*saw_comma = (*p == ',');
	if (*saw_comma)
	{
		for (p++; isspace((unsigned char) *p); p++) {}
		if (*p == end_ch) return trailing_err;
	}
	*pp = p;
	return NULL;
}

static const char *
parse_grouping_sets(const char *value, GroupingSetsDecl *out)
{
	const char *p = value;

	while (isspace((unsigned char) *p))
		p++;
	if (*p == '\0')
		return "empty grouping_sets option";
	while (*p != '\0')
	{
		GroupingSetSpec *set;

		if (*p != '(')
			return "expected '(' to start a grouping set";
		if (out->nsets >= SIFT_PREAGG_MAX_CUBES)
			return psprintf("grouping_sets exceeds maximum of %d cubes", SIFT_PREAGG_MAX_CUBES);
		set = &out->sets[out->nsets++];
		p++;
		while (isspace((unsigned char) *p))
			p++;
		if (*p != ')')
		{
			while (set->ndims <= SIFT_PREAGG_MAX_DIMS)
			{
				const char *name = NULL;
				const char *why = parse_grouping_ident(&p, &name);

				if (why != NULL)
					return why;
				for (int j = 0; j < set->ndims; j++)
					if (strcmp(set->dims[j], name) == 0)
						return psprintf("duplicate dimension \"%s\" in grouping set", name);
				if (set->ndims >= SIFT_PREAGG_MAX_DIMS)
					return psprintf("grouping set exceeds maximum of %d dimensions", SIFT_PREAGG_MAX_DIMS);
				set->dims[set->ndims++] = name;
				{
					bool		comma = false;
					const char *err = skip_ws_opt_comma(&p, ')', "trailing comma in grouping set", &comma);

					if (err != NULL) return err;
					if (comma) continue;
				}
				break;
			}
		}
		if (*p != ')') return "expected ')' or ',' in grouping set";
		p++;
		{
			bool		comma = false;
			const char *err = skip_ws_opt_comma(&p, '\0', "trailing comma in grouping_sets", &comma);

			if (err != NULL) return err;
			if (!comma && *p != '\0') return "expected ',' between grouping sets";
		}
	}
	return NULL;
}

void
sift_preagg_validate_grouping_sets(const char *value)
{
	GroupingSetsDecl *gs;
	const char *why;

	if (value == NULL)
		return;
	gs = palloc0_object(GroupingSetsDecl);
	why = parse_grouping_sets(value, gs);
	pfree(gs);
	if (why != NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid preaggregate grouping_sets"),
						errdetail("%s", why)));
}

static const char *
read_decl(const SiftPreaggIndexOptions *opt, PreaggDeclaration *d)
{
	const char *dims = opt != NULL ? GET_STRING_RELOPTION(opt, dims) : NULL;
	const char *measures = opt != NULL ? GET_STRING_RELOPTION(opt, measures) : NULL;
	const char *lookup = opt != NULL ? GET_STRING_RELOPTION(opt, list_lookup) : NULL;
	List       *names = dimension_names(dims);

	d->paths.unnest = opt != NULL ? GET_STRING_RELOPTION(opt, unnest) : NULL;
	d->paths.element_enum = opt != NULL ? GET_STRING_RELOPTION(opt, element_enum) : NULL;
	d->paths.measures = d->measures;
	d->paths.dims = d->dims;
	if (lookup != NULL)
		d->paths.list_lookup = sift_list_lookup_parse(lookup, d->paths.unnest);
	foreach_ptr(const char, name, names)
		d->dims[d->paths.ndims++] = name;
	if (!read_measures(d, measures))
		return "Expected count, sum, avg, min, max, count(DISTINCT ...), buckets, or per_fact in measures.";
	return NULL;
}

static void
note_dict_leaf(SiftPreaggIndexSpec *s, int leaf, SiftPreaggDimKind kind)
{
	if (sift_preagg_dict_dim(kind)) s->dict_leaves = bms_add_member(s->dict_leaves, leaf);
	if (kind == SIFT_PDIM_IMAGE32) s->image_leaves = bms_add_member(s->image_leaves, leaf);
}

static bool
add_dim(SiftPreaggIndexSpec *s, int leaf, SiftPreaggDimKind kind)
{
	SiftPreaggCubeDesc *c = &s->plan.cube[0];

	for (int d = 0; d < c->ndims; d++)
		if (c->dim_leaf[d] == leaf && c->dim_kind[d] == kind)
			return true;
	if (c->ndims == SIFT_PREAGG_MAX_DIMS || kind == 0)
		return false;
	c->dim_leaf[c->ndims] = leaf;
	c->dim_kind[c->ndims++] = kind;
	note_dict_leaf(s, leaf, kind);
	return true;
}

static SiftPreaggMeasKind
measure_kind(const SiftColDef *d)
{
	if (sift_col_def_is_wide(d) || (d->flags & SIFT_COLD_LOSSY))
		return 0;
	switch (d->store)
	{
		case SIFT_COLS_F4:
			return SIFT_PMEAS_F4;
		case SIFT_COLS_F8:
			return SIFT_PMEAS_F8;
		case SIFT_COLS_INT:
			return d->type == SIFT_COLT_NUMERIC ? SIFT_PMEAS_NUM64 : SIFT_PMEAS_INT64;
		default:
			return 0;
	}
}

static bool
add_measure(SiftPreaggIndexSpec *s, int leaf, SiftPreaggMeasKind kind, uint32 extra_caps)
{
	SiftPreaggCubeDesc *c = &s->plan.cube[0];
	const uint32 base_caps = kind >= SIFT_PMEAS_F4 ? SIFT_PSTREAM_MERGE_ONLY : SIFT_PSTREAM_ADDITIVE;

	for (int m = 0; m < c->nmeasures; m++)
		if (c->meas_leaf[m] == leaf)
		{
			s->stream_caps.meas_flags[m] |= base_caps | extra_caps;
			s->stream_caps.summary_flags |= s->stream_caps.meas_flags[m];
			return true;
		}
	if (c->nmeasures == SIFT_PREAGG_MAX_MEAS || kind == 0)
		return false;
	c->meas_leaf[c->nmeasures] = leaf;
	c->meas_kind[c->nmeasures] = kind;
	s->stream_caps.meas_flags[c->nmeasures] = base_caps | extra_caps;
	s->stream_caps.summary_flags |= s->stream_caps.meas_flags[c->nmeasures];
	c->nmeasures++;
	return true;
}

static bool
add_cube_distinct(SiftPreaggCubeDesc *c, const SiftColSchema *schema, int leaf)
{
	const SiftPreaggDimKind kind = sift_preagg_dimension_kind(&schema->cols[leaf]);

	for (int d = 0; d < c->ndims; d++)
		if (c->dim_leaf[d] == leaf && c->dim_kind[d] == kind)
			return true;
	for (int d = 0; d < c->ndistinct; d++)
		if (c->dist_leaf[d] == leaf)
			return true;
	if (c->ndistinct == SIFT_PREAGG_MAX_DIST || kind == 0)
		return false;
	c->dist_leaf[c->ndistinct++] = leaf;
	return true;
}

static bool
add_distinct(SiftPreaggIndexSpec *s, const SiftColSchema *schema, int leaf)
{
	const SiftPreaggDimKind kind = sift_preagg_dimension_kind(&schema->cols[leaf]);

	if (!add_cube_distinct(&s->plan.cube[0], schema, leaf))
		return false;
	note_dict_leaf(s, leaf, kind);
	return true;
}

static SiftPreaggDimKind
date_bin_dimension(const Node *expr, AttrNumber *att)
{
	const FuncExpr *f = IsA(expr, FuncExpr) ? (const FuncExpr *) expr : NULL;
	const Const *stride_c,
			   *origin_c;
	const Var  *var;
	const Interval *iv;
	int64		stride,
				origin;

	char	   *fname;

	if (f == NULL || list_length(f->args) != 3 || get_func_namespace(f->funcid) != PG_CATALOG_NAMESPACE)
		return 0;
	fname = get_func_name(f->funcid);
	if (fname == NULL || strcmp(fname, "date_bin") != 0)
		return 0;
	if (!IsA(linitial(f->args), Const) || !IsA(lsecond(f->args), Var) || !IsA(lthird(f->args), Const))
		return 0;
	stride_c = (const Const *) linitial(f->args);
	var = (const Var *) lsecond(f->args);
	origin_c = (const Const *) lthird(f->args);
	if (stride_c->constisnull || origin_c->constisnull || var->varattno <= 0)
		return 0;
	iv = DatumGetIntervalP(stride_c->constvalue);
	if (iv->month != 0)
		return 0;
	stride = iv->time + (int64) iv->day * SIFT_DATEBIN_DAY;
	origin = DatumGetInt64(origin_c->constvalue);
	if (stride <= 0 || origin % stride != 0)
		return 0;
	*att = var->varattno;
	for (int kind = SIFT_PDIM_TS_DAY; kind <= SIFT_PDIM_TS_YEAR; kind++)
		if (sift_preagg_trunc_stride(kind) == stride)
			return kind + (var->vartype == DATEOID ? SIFT_PDIM_DATE_DAY - SIFT_PDIM_TS_DAY : 0);
	return 0;
}

static SiftPreaggDimKind
expression_dimension(const Node *expr, AttrNumber *att)
{
	int64 stride;
	const Expr *source = sift_agg_date_trunc_source((const Expr *) expr, &stride);
	const Var *var = source != NULL && IsA(source, Var) ? (const Var *) source : NULL;

	if (var == NULL || var->varattno <= 0)
		return date_bin_dimension(expr, att);
	*att = var->varattno;
	for (int kind = SIFT_PDIM_TS_DAY; kind <= SIFT_PDIM_TS_YEAR; kind++)
		if (sift_preagg_trunc_stride(kind) == stride)
			return kind + (var->vartype == DATEOID ? SIFT_PDIM_DATE_DAY - SIFT_PDIM_TS_DAY : 0);
	return 0;
}

static const char *
add_key_dims(SiftPreaggIndexSpec *s, Relation index, const SiftDerivedBase *base)
{
	const SiftColSchema *schema = base->store->schema;
	int         keys = IndexRelationGetNumberOfKeyAttributes(index);
	List       *expressions = RelationGetIndexExpressions(index);
	int         expr = 0;

	for (int i = 0; i < keys; i++)
	{
		AttrNumber  att = index->rd_index->indkey.values[i];
		SiftPreaggDimKind kind = att > 0 ? sift_preagg_dimension_kind(&schema->cols[base->leaf[att]]) :
			expression_dimension(list_nth(expressions, expr++), &att);

		if (att <= 0 || !add_dim(s, base->leaf[att], kind))
			return "Index keys must be supported scalar dimensions or date_trunc of a timestamp.";
	}
	return NULL;
}

static const char *
add_declared_measures(SiftPreaggIndexSpec *s, const SiftColSchema *schema,
					  const PreaggDeclaration *d, const SiftPreaggPaths *paths)
{
	for (int m = 0; m < d->paths.nmeasures; m++)
	{
		const SiftPreaggMeasureFn fn = d->measures[m].fn;
		const int leaf = paths->measure[m];
		SiftPreaggMeasKind kind;

		if (fn == SPM_COUNT_STAR)
			continue;
		if (fn == SPM_COUNT_DISTINCT)
		{
			if (!add_distinct(s, schema, leaf))
				return "Unsupported distinct measure or too many distinct measures.";
			s->stream_caps.distinct_flags |= SIFT_PSTREAM_MERGE_ONLY;
			s->stream_caps.summary_flags |= SIFT_PSTREAM_MERGE_ONLY;
			continue;
		}
		kind = measure_kind(&schema->cols[leaf]);
		if (fn == SPM_COUNT && kind == 0 && add_dim(s, leaf, SIFT_PDIM_NULLFLAG))
			continue;
		if (!add_measure(s, leaf, kind, (fn == SPM_MIN || fn == SPM_MAX) ? SIFT_PSTREAM_EXTREMA : 0))
			return "Unsupported measure or too many measures.";
	}
	return NULL;
}

static const char *
sketch_leaf(const ResTarget *item, bool *kll)
{
	const FuncCall *f = IsA(item->val, FuncCall) ? castNode(FuncCall, item->val) : NULL;
	const char *name;

	if (f == NULL)
		return NULL;
	name = call_name(f);
	*kll = strcmp(name, "kll") == 0;
	if ((!*kll && strcmp(name, "hll") != 0) || list_length(f->args) != 1 ||
		f->agg_filter != NULL || f->agg_distinct || f->agg_order != NIL || f->over != NULL || item->name != NULL)
		return NULL;
	return column_name(linitial(f->args));
}

void
sift_preagg_validate_sketches(const char *value)
{
	List *items = option_items(value);

	foreach_node(ResTarget, item, items)
	{
		bool kll;

		if (sketch_leaf(item, &kll) == NULL || list_length(items) > SIFT_PREAGG_MAX_SKETCHES)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid preaggregate sketches"),
							errdetail("Expected hll(column) or kll(column).")));
	}
}

static const char *
add_sketches(SiftPreaggIndexSpec *s, const SiftColSchema *schema, int group, const char *text)
{
	SiftPreaggCubeDesc *c = &s->plan.cube[0];

	foreach_node(ResTarget, item, option_items(text))
	{
		bool kll;
		const char *leaf = sketch_leaf(item, &kll);
		const char *why;

		if (leaf == NULL || c->nsketches == SIFT_PREAGG_MAX_SKETCHES)
			return "Expected hll(column) or kll(column) in sketches.";
		why = sift_preagg_sketch_path(schema, group, leaf, kll, SIFT_KLL_K_DEFAULT, &s->plan.sketches[0][c->nsketches]);
		if (why != NULL)
			return why;
		c->nsketches++;
		s->stream_caps.sketch_flags |= SIFT_PSTREAM_MERGE_ONLY;
		s->stream_caps.summary_flags |= SIFT_PSTREAM_MERGE_ONLY;
	}
	return NULL;
}

static void
per_fact_rollups(SiftPreaggPlan *plan, const int *elem_dims, int nelem)
{
	const SiftPreaggCubeDesc *full = &plan->cube[0];

	for (int k = 1; k <= nelem && plan->ncubes < SIFT_PREAGG_MAX_CUBES; k++)
	{
		SiftPreaggCubeDesc *c = &plan->cube[plan->ncubes];
		const int	drop_from = nelem - k;

		*c = *full;
		c->ndims = 0;
		for (int d = 0; d < full->ndims; d++)
		{
			bool		drop = false;

			for (int j = drop_from; j < nelem; j++)
				if (full->dim_leaf[d] == elem_dims[j])
				{
					drop = true;
					break;
				}
			if (!drop)
			{
				c->dim_leaf[c->ndims] = full->dim_leaf[d];
				c->dim_kind[c->ndims++] = full->dim_kind[d];
			}
		}
		memcpy(plan->sketches[plan->ncubes], plan->sketches[0], sizeof(plan->sketches[plan->ncubes]));
		plan->ncubes++;
	}
}

static bool
same_dim_set(const SiftPreaggCubeDesc *a, const SiftPreaggCubeDesc *b)
{
	if (a->ndims != b->ndims)
		return false;
	for (int i = 0; i < a->ndims; i++)
	{
		bool		found = false;

		for (int j = 0; j < b->ndims; j++)
			if (a->dim_leaf[i] == b->dim_leaf[j] && a->dim_kind[i] == b->dim_kind[j])
			{
				found = true;
				break;
			}
		if (!found)
			return false;
	}
	return true;
}

static bool
add_cube_dim(SiftPreaggCubeDesc *c, int leaf, SiftPreaggDimKind kind)
{
	for (int d = 0; d < c->ndims; d++)
		if (c->dim_leaf[d] == leaf && c->dim_kind[d] == kind)
			return true;
	if (c->ndims == SIFT_PREAGG_MAX_DIMS || kind == 0)
		return false;
	c->dim_leaf[c->ndims] = leaf;
	c->dim_kind[c->ndims++] = kind;
	return true;
}

static const char *
apply_grouping_sets(SiftPreaggIndexSpec *s, Relation heap, const SiftDerivedBase *base,
					const SiftColSchema *schema, const PreaggDeclaration *d, const SiftPreaggPaths *paths,
					int nbase_dims, const char *grouping_sets)
{
	GroupingSetsDecl *gs;
	const char *why;
	const SiftPreaggCubeDesc tmpl = s->plan.cube[0];
	SiftPreaggSketchSpec tmpl_sketches[SIFT_PREAGG_MAX_SKETCHES];

	if (d->paths.unnest != NULL || d->paths.list_lookup != NULL || d->paths.element_enum != NULL)
		return "grouping_sets is not supported with unnest, list_lookup, or element_enum.";
	gs = palloc0_object(GroupingSetsDecl);
	why = parse_grouping_sets(grouping_sets, gs);
	if (why != NULL)
		return why;
	memcpy(tmpl_sketches, s->plan.sketches[0], sizeof(tmpl_sketches));
	s->plan.ncubes = gs->nsets;
	s->dict_leaves = NULL;
	s->image_leaves = NULL;
	for (int k = 0; k < gs->nsets; k++)
	{
		SiftPreaggCubeDesc *ck = &s->plan.cube[k];

		*ck = tmpl;
		ck->ndims = 0;
		ck->ndistinct = 0;
		memcpy(s->plan.sketches[k], tmpl_sketches, sizeof(tmpl_sketches));
		for (int j = 0; j < gs->sets[k].ndims; j++)
		{
			const char *name = gs->sets[k].dims[j];
			AttrNumber	att = get_attnum(RelationGetRelid(heap), name);
			int			leaf = att > 0 ? base->leaf[att] : -1;
			int			at = -1;

			for (int idx = 0; leaf >= 0 && idx < nbase_dims; idx++)
				if (tmpl.dim_leaf[idx] == leaf)
				{
					at = idx;
					break;
				}
			if (at < 0)
				return psprintf("grouping_sets dimension \"%s\" is not an index key or dims column.", name);
			if (!add_cube_dim(ck, tmpl.dim_leaf[at], tmpl.dim_kind[at]))
				return "Too many dimensions in grouping set.";
		}
		for (int idx = nbase_dims; idx < tmpl.ndims; idx++)
			if (!add_cube_dim(ck, tmpl.dim_leaf[idx], tmpl.dim_kind[idx]))
				return "Too many dimensions in grouping set.";
		for (int prev = 0; prev < k; prev++)
			if (same_dim_set(ck, &s->plan.cube[prev]))
				return "Duplicate grouping set in grouping_sets.";
		for (int m = 0; m < d->paths.nmeasures; m++)
			if (d->measures[m].fn == SPM_COUNT_DISTINCT && !add_cube_distinct(ck, schema, paths->measure[m]))
				return "Unsupported distinct measure or too many distinct measures.";
		for (int j = 0; j < ck->ndims; j++)
		{
			if (sift_preagg_dict_dim(ck->dim_kind[j]))
				s->dict_leaves = bms_add_member(s->dict_leaves, ck->dim_leaf[j]);
			if (ck->dim_kind[j] == SIFT_PDIM_IMAGE32)
				s->image_leaves = bms_add_member(s->image_leaves, ck->dim_leaf[j]);
		}
		for (int j = 0; j < ck->ndistinct; j++)
		{
			const SiftPreaggDimKind kind = sift_preagg_dimension_kind(&schema->cols[ck->dist_leaf[j]]);

			if (sift_preagg_dict_dim(kind))
				s->dict_leaves = bms_add_member(s->dict_leaves, ck->dist_leaf[j]);
			if (kind == SIFT_PDIM_IMAGE32)
				s->image_leaves = bms_add_member(s->image_leaves, ck->dist_leaf[j]);
		}
	}
	return NULL;
}

static const char *
preagg_spec(Relation heap, Relation index, const SiftDerivedBase *base, SiftPreaggIndexSpec *s)
{
	const SiftPreaggIndexOptions *opt = (const SiftPreaggIndexOptions *) index->rd_options;
	const char *measures = opt != NULL ? GET_STRING_RELOPTION(opt, measures) : NULL;
	const char *sketches = opt != NULL ? GET_STRING_RELOPTION(opt, sketches) : NULL;
	const char *grouping_sets = opt != NULL ? GET_STRING_RELOPTION(opt, grouping_sets) : NULL;
	SiftColSchema physical_schema = *base->store->schema;
	const SiftColSchema *schema = &physical_schema;
	SiftPreaggCubeDesc *c = &s->plan.cube[0];
	PreaggDeclaration d = {0};
	SiftPreaggPaths paths;
	const char *why = read_decl(opt, &d);
	const SiftListLookupDecl *lookup = d.paths.list_lookup;
	int			nbase_dims;
	if (why != NULL)
		return why;
	physical_schema.ncols = base->store->ncols;
	if (!sift_derived_predicate_ok(RelationGetIndexPredicate(index), true))
		return "A preaggregate predicate must use immutable, leakproof built-in functions.";
	if ((why = sift_preagg_paths_validate(schema, &d.paths, &paths)) != NULL)
		return why;
	if ((why = add_key_dims(s, index, base)) != NULL)
		return why;
	for (int i = 0; i < d.paths.ndims; i++)
	{
		const int leaf = paths.dim[i];
		const SiftPreaggDimKind kind = leaf < schema->ncols ? sift_preagg_dimension_kind(&schema->cols[leaf]) : SIFT_PDIM_DICT32;

		if (!add_dim(s, leaf, kind))
			return "Too many dimensions.";
	}
	nbase_dims = c->ndims;
	for (int m = 0; m < d.paths.nmeasures; m++)
	{
		SiftPreaggCondPred cp;
		const SiftPreaggMeasureFn fn = d.measures[m].fn;
		const int	mleaf = fn == SPM_COUNT_STAR ? SIFT_PREAGG_COND_COUNT_STAR : paths.measure[m];
		const SiftPreaggMeasKind mkind = fn == SPM_COUNT_STAR ? 0 : measure_kind(&schema->cols[mleaf]);

		if (d.filter_expr[m] == NULL)
			continue;
		if (paths.group < 0 && fn != SPM_COUNT_DISTINCT &&
			(fn == SPM_COUNT_STAR || mkind != 0) &&
			sift_preagg_cond_parse_raw(d.filter_expr[m], heap, base->leaf, schema, &cp))
		{
			if (sift_preagg_cond_find_stream(s->cond_streams, s->ncond_streams, &cp, mleaf, fn == SPM_COUNT_STAR) < 0 &&
				s->ncond_streams < SIFT_PREAGG_COND_MAX_STREAMS)
			{
				s->cond_streams[s->ncond_streams++] = (SiftPreaggCondStreamDesc) {
					.pred = cp, .meas_leaf = (uint16) mleaf, .meas_kind = (uint8) mkind
				};
				for (uint8 t = 0; t < cp.nterms; t++)
					s->input_leaves = bms_add_member(s->input_leaves, cp.terms[t].leaf);
				if (fn != SPM_COUNT_STAR)
					s->input_leaves = bms_add_member(s->input_leaves, mleaf);
				continue;
			}
			if (sift_preagg_cond_find_stream(s->cond_streams, s->ncond_streams, &cp, mleaf, fn == SPM_COUNT_STAR) >= 0)
				continue;
		}
		(void) filter_columns(d.filter_expr[m], &d.filters);
	}
	foreach_ptr(const char, name, d.filters)
	{
		AttrNumber  att = get_attnum(RelationGetRelid(heap), name);
		int         leaf = att > 0 ? base->leaf[att] : -1;

		if (leaf < 0 || !add_dim(s, leaf, sift_preagg_filter_kind(&schema->cols[leaf])))
			return "FILTER must read supported base columns that fit in the index dimensions.";
	}
	if ((why = add_declared_measures(s, schema, &d, &paths)) != NULL ||
		(why = add_sketches(s, schema, paths.group, sketches)) != NULL)
		return why;
	if (measures == NULL)
		for (int i = IndexRelationGetNumberOfKeyAttributes(index); i < IndexRelationGetNumberOfAttributes(index); i++)
		{
			int         leaf = base->leaf[index->rd_index->indkey.values[i]];

			if (!add_measure(s, leaf, measure_kind(&schema->cols[leaf]), 0))
				return "INCLUDE columns must be supported numeric measures.";
		}
	if (paths.bucket >= 0)
	{
		if (!add_measure(s, paths.bucket, measure_kind(&schema->cols[paths.bucket]), 0))
			return "Too many measures to add the bucketed measure.";
		for (int m = 0; m < c->nmeasures; m++)
			if (c->meas_leaf[m] == paths.bucket)
				c->bin_meas = m + 1;
		memcpy(c->bin_cut, d.paths.cuts, sizeof(c->bin_cut));
		s->stream_caps.bins_flags |= SIFT_PSTREAM_ADDITIVE;
		s->stream_caps.summary_flags |= SIFT_PSTREAM_ADDITIVE;
	}
	s->plan.ncubes = 1;
	if (paths.enum_leaf >= 0)
	{
		c->enum_leaf = paths.enum_leaf;
		s->input_leaves = bms_add_member(s->input_leaves, paths.enum_leaf);
		s->dict_leaves = bms_add_member(s->dict_leaves, paths.enum_leaf);
	}
	s->group_leaf = paths.group;
	if (paths.group >= 0)
	{
		for (int leaf = 0; base->store->spec.map_key != NULL && leaf < schema->ncols; leaf++)
			if (schema->cols[leaf].parent == paths.group && base->store->spec.map_key[leaf] &&
				!add_dim(s, leaf, SIFT_PDIM_DICT32))
				return "Too many dimensions to add the map key.";
		if (d.paths.ndims == 0 && c->nmeasures == 0 && c->ndims == IndexRelationGetNumberOfKeyAttributes(index))
			return "UNNEST requires an element dimension or measure.";
		c->flags = SIFT_PCUBE_ELEMENTS;
		if (lookup != NULL || !base->store->spec.map_key || c->ndims == 0 || !base->store->spec.map_key[c->dim_leaf[c->ndims - 1]])
			c->flags |= SIFT_PCUBE_LIST;
		if ((c->flags & SIFT_PCUBE_LIST) && (d.paths.per_fact || lookup != NULL))
			c->flags |= SIFT_PCUBE_PER_FACT;
		if (paths.enum_leaf >= 0)
			c->flags |= SIFT_PCUBE_ELEM_ENUM | (c->bin_meas > 0 ? SIFT_PCUBE_ELEM_ENUM_NN : 0);
		s->input_leaves = bms_add_member(s->input_leaves, paths.group);
		if (c->flags & SIFT_PCUBE_LIST)
			for (int leaf = 0; leaf < schema->ncols; leaf++)
			{
				const SiftColDef *col = &schema->cols[leaf];

				if (col->parent == paths.group && col->type != SIFT_COLT_TEXT && col->type != SIFT_COLT_JSONB)
					s->input_leaves = bms_add_member(s->input_leaves, leaf);
			}
	}
	if (lookup != NULL)
	{
		s->lookup = (SiftListLookupSource) {.index = index,.base = base->rel,.schema = base->store->schema,.decl = lookup};
		s->input_leaves = bms_add_member(s->input_leaves, paths.fk);
		for (int i = 0; i < lengthof(paths.raw); i++)
			if (paths.raw[i] >= 0)
				s->input_leaves = bms_add_member(s->input_leaves, paths.raw[i]);
		if (paths.bypass >= 0)
			s->input_leaves = bms_add_member(s->input_leaves, paths.bypass);
		s->dict_leaves = bms_del_member(s->dict_leaves, schema->ncols);
		s->dict_leaves = bms_del_member(s->dict_leaves, schema->ncols + 1);
		if (d.paths.per_fact && d.paths.ndims == 2 &&
			paths.dim[0] == schema->ncols && paths.dim[1] == schema->ncols + 1)
		{
			if (c->nmeasures == 0 || schema->cols[c->meas_leaf[0]].parent != paths.group)
				return "Mapped per_fact rollups require an element measure.";
		}
	}
	if ((c->flags & SIFT_PCUBE_PER_FACT) && d.paths.per_fact && d.paths.ndims >= 1 &&
		c->nmeasures > 0 && schema->cols[c->meas_leaf[0]].parent == paths.group)
		per_fact_rollups(&s->plan, paths.dim, d.paths.ndims);
	if (grouping_sets != NULL &&
		(why = apply_grouping_sets(s, heap, base, schema, &d, &paths, nbase_dims, grouping_sets)) != NULL)
		return why;
	return NULL;
}

const char *
sift_preagg_index_base_error(Relation heap, Relation index, const SiftDerivedBase *base)
{
	SiftPreaggIndexSpec spec = {0};

	return preagg_spec(heap, index, base, &spec);
}

static void
mark_inputs(SiftPreaggIndexSpec *s, const SiftDerivedBase *base)
{
	sift_phase_visit(sift_resource_id(col_derived_inputs, mark_inputs_visits, count));
	for (int k = 0; k < s->plan.ncubes; k++)
	{
		const SiftPreaggCubeDesc *c = &s->plan.cube[k];

		for (int i = 0; i < c->ndims; i++)
			if (c->dim_leaf[i] < s->plan.ncols)
				s->input_leaves = bms_add_member(s->input_leaves, c->dim_leaf[i]);
		for (int i = 0; i < c->nmeasures; i++) s->input_leaves = bms_add_member(s->input_leaves, c->meas_leaf[i]);
		for (int i = 0; i < c->ndistinct; i++) s->input_leaves = bms_add_member(s->input_leaves, c->dist_leaf[i]);
		for (int i = 0; i < c->nsketches; i++) s->input_leaves = bms_add_member(s->input_leaves, s->plan.sketches[k][i].leaf);
	}
	for (int bit = -1; (bit = bms_next_member(base->required, bit)) >= 0;)
	{
		const int first = base->leaf[bit + FirstLowInvalidHeapAttributeNumber];
		const int n = sift_f2_store_attr_leaves(base->store, base->store->leaf_attno[first]);
		s->input_leaves = bms_add_range(s->input_leaves, first, first + n - 1);
	}
	for (int leaf = -1; (leaf = bms_next_member(s->input_leaves, leaf)) >= 0;)
	{
		const int parent = base->store->schema->cols[leaf].parent;
		if (parent >= 0) s->input_leaves = bms_add_member(s->input_leaves, parent);
	}
}

void *
sift_preagg_index_prepare(Relation heap, Relation index, const SiftDerivedBase *base, bool creating)
{
	SiftPreaggIndexSpec *s = palloc0(sizeof(*s));
	const char *why = preagg_spec(heap, index, base, s);

	if (why != NULL)
	{
		if (creating)
			ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION), errmsg("unsupported sift_preagg index definition"),
							errdetail("%s", why)));
		return NULL;
	}
	if (creating && !IsInParallelMode())
		sift_list_lookup_ddl(&s->lookup);
	s->granularity = sift_preagg_index_granularity(index);
	s->predicate = RelationGetIndexPredicate(index);
	s->plan.ncols = base->store->ncols;
	s->plan.exempt = (UINT64_C(1) << s->plan.ncubes) - 1;
	if (s->lookup.decl != NULL)
		s->plan.keep_rollups = (UINT64_C(1) << s->plan.ncubes) - 1;
	s->plan.packed_distinct = true;
	s->plan.extrema_counts = true;
	for (int k = 0; k < s->plan.ncubes; k++)
		s->plan.cube[k].max_groups_per_gran = UINT32_MAX;
	mark_inputs(s, base);
	for (int leaf = -1; (leaf = bms_next_member(s->input_leaves, leaf)) >= 0;)
		s->att_bloom |= sift_cd_att_bit(sift_f2_delta_attnum(base->store, leaf));
	return s;
}

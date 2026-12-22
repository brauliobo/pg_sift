#include "col/f2/preagg/path.h"
#include "col/f2/preagg/sketch.h"

static bool
suffix(const char *name, const char *end)
{
	const size_t n = strlen(name),
				 len = strlen(end);

	return n >= len && strcmp(name + n - len, end) == 0;
}

int
sift_preagg_find_group(const SiftColSchema *base, const char *name)
{
	const size_t len = strlen(name);
	const size_t wildcard_prefix = suffix(name, ".*") ? len - 2 : 0;
	int array = -1;

	for (int i = 0; i < base->ncols; i++)
	{
		const SiftColDef *leaf = &base->cols[i];

		if (leaf->kind != SIFT_COLK_GROUP || !sift_col_def_has_path(leaf))
			continue;
		if (strcmp(leaf->path, name) == 0 ||
			(strncmp(leaf->path, name, len) == 0 && strcmp(leaf->path + len, "[]") == 0))
			return i;
		if (wildcard_prefix > 0 && strncmp(leaf->path, name, wildcard_prefix) == 0 &&
			strcmp(leaf->path + wildcard_prefix, "[]") == 0)
			array = i;
	}
	return array;
}

static bool
path_matches(const SiftColDef *leaf, const char *group, const char *name)
{
	const char *path = leaf->path;

	if (path == NULL || *path == '\0')
		return group == NULL && leaf->name != NULL && strcmp(leaf->name, name) == 0;
	if (strcmp(path, name) == 0)
		return true;
	if (group != NULL)
	{
		const size_t len = strlen(group);

		if (strncmp(path, group, len) != 0)
			return false;
		if (path[len] == '.' && strcmp(path + len + 1, name) == 0)
			return true;
		return suffix(group, ".*") &&
			((path[len] == '\0' && strcmp(name, "value") == 0) || (strcmp(path + len, "#key") == 0 && strcmp(name, "key") == 0));
	}
	return false;
}

static int
find_leaf(const SiftColSchema *base, int parent, const char *name)
{
	const char *group = parent >= 0 ? base->cols[parent].path : NULL;

	if (name == NULL || *name == '\0')
		return -1;
	for (int i = 0; i < base->ncols; i++)
	{
		const SiftColDef *leaf = &base->cols[i];

		if (leaf->parent == parent && leaf->kind == SIFT_COLK_SCALAR && leaf->lane == 0 && !(leaf->flags & SIFT_COLD_DERIVED) &&
			path_matches(leaf, group, name))
			return i;
	}
	return -1;
}

SiftPreaggDimKind
sift_preagg_dimension_kind(const SiftColDef *d)
{
	if (sift_col_def_is_wide(d) || (d->flags & SIFT_COLD_LOSSY))
		return 0;
	if (d->store == SIFT_COLS_INT)
		return SIFT_PDIM_INT64;
	if (d->store != SIFT_COLS_STR)
		return 0;
	if (d->type == SIFT_COLT_TEXT)
		return SIFT_PDIM_DICT32;
	return d->type == SIFT_COLT_UUID || d->type == SIFT_COLT_BYTEA ? SIFT_PDIM_IMAGE32 : 0;
}

SiftPreaggDimKind
sift_preagg_filter_kind(const SiftColDef *d)
{
	const SiftPreaggDimKind kind = sift_preagg_dimension_kind(d);

	return kind == SIFT_PDIM_DICT32 || (kind == SIFT_PDIM_INT64 && d->type != SIFT_COLT_NUMERIC) ? kind : 0;
}

static int
measure_leaf(const SiftColSchema *base, int group, const SiftPreaggPathMeasure *m)
{
	const int leaf = m->fact ? -1 : find_leaf(base, group, m->name);
	int fact;

	if (leaf >= 0 || m->fn != SPM_COUNT_DISTINCT)
		return leaf;
	fact = find_leaf(base, -1, m->name);
	return fact >= 0 && !sift_col_def_has_path(&base->cols[fact]) ? fact : -1;
}

static bool
numeric_leaf(const SiftColDef *leaf)
{
	return !sift_col_def_is_wide(leaf) &&
		(leaf->type == SIFT_COLT_INT2 || leaf->type == SIFT_COLT_INT4 || leaf->type == SIFT_COLT_INT8 ||
		 leaf->type == SIFT_COLT_FLOAT4 || leaf->type == SIFT_COLT_FLOAT8 ||
		 (leaf->type == SIFT_COLT_NUMERIC && leaf->store == SIFT_COLS_INT));
}

static const char *
lookup_paths(const SiftColSchema *base, const SiftListLookupDecl *decl, SiftPreaggPaths *out)
{
	const bool list = out->group >= 0 && suffix(base->cols[out->group].path, "[]");

	if (!list || (decl->list_path != NULL && sift_preagg_find_group(base, decl->list_path) != out->group))
		return "list_lookup must name the shredded list selected by unnest";
	out->fk = find_leaf(base, -1, decl->fk);
	if (out->fk < 0 || sift_col_def_has_path(&base->cols[out->fk]) ||
		(base->cols[out->fk].type != SIFT_COLT_INT2 && base->cols[out->fk].type != SIFT_COLT_INT4 && base->cols[out->fk].type != SIFT_COLT_INT8))
		return psprintf("list_lookup foreign key \"%s\" is not an indexed integer column", decl->fk);
	for (int i = 0; i < lengthof(decl->raw); i++)
		if (decl->raw[i] != NULL)
		{
			out->raw[i] = find_leaf(base, out->group, decl->raw[i]);
			if (out->raw[i] < 0 || base->cols[out->raw[i]].type != SIFT_COLT_TEXT)
				return psprintf("list_lookup key \"%s\" is not a shredded text leaf of unnest", decl->raw[i]);
		}
	if (decl->bypass != NULL)
	{
		out->bypass = find_leaf(base, -1, decl->bypass);
		if (out->bypass < 0 || (decl->out[1] != NULL && out->raw[1] < 0))
			return "list_lookup bypass requires an indexed row leaf and a raw key for each output";
	}
	return NULL;
}

const char *
sift_preagg_paths_validate(const SiftColSchema *base, const SiftPreaggPathSpec *spec, SiftPreaggPaths *out)
{
	SiftPreaggPaths paths = {.group = -1,.bucket = -1,.enum_leaf = -1,.fk = -1,.raw = {-1, -1},.bypass = -1};
	const char *bad;

	if (spec->unnest != NULL)
	{
		paths.group = sift_preagg_find_group(base, spec->unnest);
		if (paths.group < 0)
			return psprintf("unnest path \"%s\" is not a group in the base paths", spec->unnest);
	}
	if (spec->per_fact && paths.group < 0)
		return "per_fact requires a shredded unnest group";
	if (spec->ndims > SIFT_PREAGG_MAX_DIMS)
		return "too many preagg dimensions";
	for (int i = 0; i < spec->ndims; i++)
	{
		const char *name = spec->dims[i];
		int leaf = find_leaf(base, paths.group, name);

		for (int out = 0; spec->list_lookup != NULL && out < lengthof(spec->list_lookup->out); out++)
			if (spec->list_lookup->out[out] != NULL && strcmp(name, spec->list_lookup->out[out]) == 0)
				leaf = base->ncols + out;
		if (leaf < 0 && paths.group >= 0)
		{
			const int fact = find_leaf(base, -1, name);

			if (fact >= 0 && sift_col_def_has_path(&base->cols[fact]))
				leaf = fact;
		}
		if (leaf < 0)
			return psprintf("dimension \"%s\" is not in the selected base paths", name);
		if (leaf < base->ncols && sift_preagg_dimension_kind(&base->cols[leaf]) == 0)
			return psprintf("dimension \"%s\" cannot be grouped in preagg cells", name);
		for (int d = 0; d < i; d++)
			if (paths.dim[d] == leaf)
				return psprintf("dimension \"%s\" is listed more than once", spec->dims[i]);
		paths.dim[i] = leaf;
	}
	if (spec->nmeasures < 0 || spec->nmeasures > SIFT_PREAGG_MAX_MEAS)
		return "invalid number of preagg measures";
	if (spec->nmeasures > 0)
		paths.measure = palloc0_array(int, spec->nmeasures);
	for (int i = 0; i < spec->nmeasures; i++)
	{
		const SiftPreaggPathMeasure *m = &spec->measures[i];
		const int leaf = measure_leaf(base, paths.group, m);

		if (m->fn == SPM_COUNT_STAR)
		{
			if (m->name != NULL)
				return "count(*) takes no base leaf";
			paths.measure[i] = -1;
			continue;
		}
		if (leaf < 0)
			return psprintf("measure \"%s\" is not in the selected base paths", m->name != NULL ? m->name : "");
		if (m->fn != SPM_COUNT && m->fn != SPM_COUNT_DISTINCT && !numeric_leaf(&base->cols[leaf]))
			return psprintf("measure \"%s\" requires a numeric base leaf", m->name);
		paths.measure[i] = leaf;
	}
	if (spec->bucket != NULL)
	{
		paths.bucket = find_leaf(base, paths.group, spec->bucket);
		if (paths.bucket < 0 || !numeric_leaf(&base->cols[paths.bucket]))
			return psprintf("bucket \"%s\" is not a numeric leaf of the selected base paths", spec->bucket);
		bad = sift_preagg_bucket_check(&base->cols[paths.bucket], spec->bucket, spec->cuts);
		if (bad != NULL)
			return bad;
	}
	if (spec->list_lookup != NULL && (bad = lookup_paths(base, spec->list_lookup, &paths)) != NULL)
		return bad;
	if (spec->element_enum != NULL)
	{
		paths.enum_leaf = find_leaf(base, paths.group, spec->element_enum);
		if (!spec->per_fact || paths.group < 0 || !suffix(base->cols[paths.group].path, "[]") ||
			paths.enum_leaf < 0 || sift_preagg_dimension_kind(&base->cols[paths.enum_leaf]) != SIFT_PDIM_DICT32)
			return "element_enum requires a shredded text leaf of a per_fact list.";
	}
	*out = paths;
	return NULL;
}

const char *
sift_preagg_sketch_path(const SiftColSchema *base, int group, const char *name, bool kll, uint16 k, SiftPreaggSketchSpec *out)
{
	const int	leaf = find_leaf(base, group, name);
	const SiftColDef *d = leaf < 0 ? NULL : &base->cols[leaf];
	SiftPreaggSketchSpec spec = {.leaf = leaf,.k = kll ? k : 0};

	if (d == NULL || sift_col_def_is_wide(d))
		return psprintf("sketch \"%s\" is not a supported leaf of the selected base paths", name);
	if (kll)
	{
		if (d->type == SIFT_COLT_DATE)
			spec.kind = SIFT_PSK_KLL_DATE;
		else if (d->type == SIFT_COLT_TIMESTAMP || d->type == SIFT_COLT_TIMESTAMPTZ)
			spec.kind = SIFT_PSK_KLL_TIMESTAMP;
		else if (numeric_leaf(d))
			spec.kind = SIFT_PSK_KLL;
	}
	else if (d->store == SIFT_COLS_STR && (d->type == SIFT_COLT_TEXT || d->type == SIFT_COLT_UUID))
		spec.kind = SIFT_PSK_HLL_BYTES;
	else if (d->type == SIFT_COLT_INT2 || d->type == SIFT_COLT_INT4 || d->type == SIFT_COLT_DATE)
		spec.kind = SIFT_PSK_HLL32;
	else if (d->type == SIFT_COLT_INT8 || d->type == SIFT_COLT_TIMESTAMP || d->type == SIFT_COLT_TIMESTAMPTZ)
		spec.kind = SIFT_PSK_HLL64;
	if (!sift_preagg_sketch_spec_ok(&spec, base->ncols))
		return psprintf("sketch \"%s\" has an unsupported type or parameter", name);
	*out = spec;
	return NULL;
}

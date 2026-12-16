/*
 * col/f2/rel.c - what an index of format major 2 derives from its leaves: the kinds and hints of the columns of a part, the leaves its key_order names, and the cells and the key of a row.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/xact.h"
#include "catalog/pg_type_d.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"
#ifdef SIFT_TESTING
#include "funcapi.h"
#include "core/sql/sql.h"
#endif

#include "col/api/ident.h"
#include "col/f2/f2.h"
#include "col/f2/key_sig.h"
#include "col/f2/l0/stage.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/preagg/v2.h"
#include "col/pg.h"
#include "col/scope/scope.h"
#include "col/shred/shred.h"
#include "col/skip/skip.h"
#include "core/dispatch.h"

SiftCellKind
sift_f2_def_kind(const SiftColDef *d)
{
	return d->store == SIFT_COLS_INT ? SIFT_CELL_INT : (d->store == SIFT_COLS_F4 || d->store == SIFT_COLS_F8) ? SIFT_CELL_F8 : SIFT_CELL_STR;
}

uint8
sift_f2_def_hint(const SiftColDef *d)
{
	if (d->store == SIFT_COLS_INT && d->type == SIFT_COLT_NUMERIC && d->lanes < 2)
		return SIFT_CHINT_NUM64;
	if (d->store == SIFT_COLS_INT && d->type == SIFT_COLT_BOOL)
		return sift_col_def_has_kinds(d) && sift_col_def_is_present(d) ? SIFT_CHINT_DOC_PRESENT : SIFT_CHINT_BOOL;
	if (d->store == SIFT_COLS_F4)
		return SIFT_CHINT_F4;
	if (d->store == SIFT_COLS_STR && d->type == SIFT_COLT_UUID)
		return SIFT_CHINT_UUID;
	if (d->store == SIFT_COLS_STR && (d->flags & SIFT_COLD_ASTEXT))
		return SIFT_CHINT_AUTO | SIFT_CHINT_ASTEXT;
	return SIFT_CHINT_AUTO;
}

/* Whether the leaf holds a value the rows can be sorted by: an integer, a date, a timestamp, a boolean, an exact number held as a scaled integer, a text or a uuid (a text of the bytes of the leaf, which is the order a part keeps whatever the collation; a char(n) and a name are not) */
static bool
key_type(Relation index, const SiftColDef *d)
{
	Oid			type;

	if (d->lanes > 1 || d->kind != SIFT_COLK_SCALAR)
		return false;
	if (d->store == SIFT_COLS_INT)
		return true;
	if (d->store != SIFT_COLS_STR || d->lane > 0 || d->parent >= 0 || (d->flags & (SIFT_COLD_ASTEXT | SIFT_COLD_DERIVED | SIFT_COLD_LOSSY)))
		return false;
	type = TupleDescAttr(RelationGetDescr(index), d->attno - 1)->atttypid;
	return type == TEXTOID || type == VARCHAROID || type == UUIDOID;
}

/* The leaf a column named by key_order is */
static int
key_leaf(Relation index, const SiftColSchema *s, const char *name)
{
	for (int i = 0; i < s->ncols; i++)
	{
		const SiftColDef *d = &s->cols[i];

		if (d->path[0] == '\0' && d->name != NULL && strcmp(d->name, name) == 0)
		{
			if (!key_type(index, d))
				ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("key_order column \"%s\" of index \"%s\" is not an integer, date, timestamp, boolean, text, uuid or numeric(p <= 18, s) column", name, RelationGetRelationName(index))));
			return i;
		}
	}
	ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid key_order option \"%s\": column \"%s\" is not a column of the index", name, name)));
	pg_unreachable();
}

const char *
sift_f2_scope_key_order(Relation index, const SiftColRel *r)
{
	const SiftColDef *defs = r->schema->cols;
	const SiftColDef *member;
	int			att,
				time;
	const char *lead;

	if (r->nscope == 0)
		return NULL;
	att = defs[r->scope_leaf[0]].attno;
	if (index->rd_index->indkey.values[att - 1] <= 0 || r->nleaves[att] == 0)
		return NULL;
	member = &defs[r->first[att]];
	if (member->path[0] != '\0' || !key_type(index, member))
		return NULL;
	lead = quote_identifier(member->name);
	time = sift_scope_time_leaf(defs, r->scope_first);
	if (time >= 0 && time != member->id && defs[time].path[0] == '\0')
		return psprintf("%s, %s", lead, quote_identifier(defs[time].name));
	return lead;
}

/* The key a leaf holds the values of at the top of its jsonb document: a path of the column's name, a dot and a plain key, with the [] of a list of objects */
bool
sift_f2_def_top_key(const SiftColDef *d, const char **key, int *len)
{
	size_t		nl;
	int			k;

	if (d->parent >= 0 || d->lane > 0 || d->path == NULL || d->path[0] == '\0' || d->name == NULL || (d->flags & SIFT_COLD_DERIVED))
		return false;
	nl = strlen(d->name);
	if (strncmp(d->path, d->name, nl) != 0 || d->path[nl] != '.')
		return false;
	*key = d->path + nl + 1;
	for (k = 0; sift_shred_bare_char((unsigned char) (*key)[k]); k++)
		;
	*len = k;
	return k > 0 && ((*key)[k] == '\0' || strcmp(*key + k, "[]") == 0);
}

/* The leaf of the keys of a map: the text child of its group, named `<map>#key` */
bool
sift_f2_def_map_key(const SiftColDef *d)
{
	const size_t n = d->path != NULL ? strlen(d->path) : 0;

	return d->parent >= 0 && n > 4 && strcmp(d->path + n - 4, "#key") == 0;
}

static bool
is_time_leaf(const SiftColDef *d)
{
	return d->path[0] == '\0' && d->store == SIFT_COLS_INT && d->lanes < 2 && d->lane == 0 && d->kind == SIFT_COLK_SCALAR && d->parent < 0 && !(d->flags & SIFT_COLD_LOSSY) &&
		(d->type == SIFT_COLT_DATE || d->type == SIFT_COLT_TIMESTAMP || d->type == SIFT_COLT_TIMESTAMPTZ);
}

/* The time columns of the manifest: the date and timestamp columns of the table, those of key_order first, then in the order of the table; at most SIFT_MANIFEST_TIME_COLS of them */
static void
time_leaves(SiftF2Rel *f, const SiftColSchema *schema)
{
	int			n = 0;

	for (int pass = 0; pass < 2; pass++)
		for (int i = 0; i < (pass == 0 ? f->nkey : schema->ncols) && n < SIFT_MANIFEST_TIME_COLS; i++)
		{
			int			c = pass == 0 ? f->key_cols[i] : i;
			bool		taken = false;

			for (int k = 0; k < n; k++)
				taken |= f->spec.time_cols[k] == c + 1;
			if (taken || !is_time_leaf(&schema->cols[c]))
				continue;
			f->spec.time_cols[n] = c + 1;
			f->time_unit[n] = schema->cols[c].type == SIFT_COLT_DATE ? USECS_PER_DAY : 1;
			n++;
		}
}

/* The cubes the preagg and buckets options declare; basic counts use the granule directory. */
static const SiftPreaggDecl *
sift_f2_preagg_decl(Relation index, const SiftColSchema *schema, bool *on)
{
	SiftPreaggDecl *decl = palloc0(sizeof(SiftPreaggDecl));
	bool		off;
	bool		declared;
	const char *preagg = sift_col_options_preagg(index);
	const char *bad = sift_preagg_decl_parse(preagg, schema, false, decl, &off);

	if (bad != NULL)
		sift_col_option_error("preagg", preagg, bad);
	if ((bad = sift_preagg_buckets_parse(sift_col_options_buckets(index), schema, false, decl)) != NULL)
		sift_col_option_error("buckets", sift_col_options_buckets(index), bad);
	declared = sift_preagg_decl_any(decl);
	*on = !off && (declared || sift_list_lookup_option(index) != NULL);
	return declared ? decl : NULL;
}

/* Per-leaf SIFT_SKIP_DECL_* bitmask parsed from the sift_col skip_index option (NULL when none). */
static const uint8 *
sift_f2_skip_decl(Relation index, const SiftColSchema *schema, int n)
{
	const char *p = sift_col_options_skip_index(index);
	uint8	   *decl = NULL;
	bool		any = false;

	if (p == NULL || p[0] == '\0')
		return NULL;
	decl = palloc0(Max(n, 1));
	while (*p != '\0')
	{
		char	   *name;
		uint8		flag;

		while (isspace((unsigned char) *p) || *p == ',')
			p++;
		if (*p == '\0')
			break;
		name = sift_ident_take(&p, ":,");
		flag = sift_skip_decl_take(&p);
		for (int i = 0; flag != 0 && name[0] != '\0' && i < n; i++)
		{
			const SiftColDef *d = &schema->cols[i];

			if (d->path[0] == '\0' && d->lane == 0 && d->name != NULL && strcmp(d->name, name) == 0)
			{
				decl[i] |= flag;
				any = true;
				break;
			}
		}
		pfree(name);
	}
	if (!any)
	{
		pfree(decl);
		return NULL;
	}
	return decl;
}

/* The options the declarations of the index name, read before its state: what they look up can take a lock that reloads the entry, which frees the cached state and the options (not the leaves) */
static void
f2_declared(Relation index, const SiftPreaggDecl **decl, bool *preagg, SiftF2KllCols *kll)
{
	*decl = sift_f2_preagg_decl(index, sift_col_rel(index)->schema, preagg);
	sift_f2_kll_columns(index, sift_col_rel(index), sift_col_options_sketches(index), kll);
}

SiftF2Rel *
sift_f2_rel(Relation index)
{
	MemoryContext old;
	const SiftPreaggDecl *decl;
	const SiftColOptions *o;
	SiftColRel *r;
	SiftF2KllCols kll;
	SiftF2Rel  *f;
	int			n,
				klen;
	bool		preagg;
	bool	   *map_key = NULL;

	if (sift_col_rel(index)->f2 != NULL)
		return sift_col_rel(index)->f2;
	old = MemoryContextSwitchTo(index->rd_indexcxt);
	f2_declared(index, &decl, &preagg, &kll);
#ifdef SIFT_TESTING
	sift_col_test_inval(index);	/* the lookups of the declarations can take a lock that reloads the entry */
#endif
	/* check-memory: allow key_leaf reads the entry, no catalog */
	r = sift_col_rel(index);
	o = sift_col_options(index);
	n = r->nscope > 0 ? r->scope_first : r->schema->ncols;
	f = palloc0(sizeof(SiftF2Rel));
	f->ncols = n;
	f->kinds = palloc(n * sizeof(SiftCellKind));
	f->hints = palloc(n);
	f->scales = palloc(n);
	f->parent = palloc(n * sizeof(int16));
	f->key_leaf = palloc0(n * sizeof(bool));
	f->key = palloc0(n * sizeof(char *));
	f->key_len = palloc0(n * sizeof(uint16));
	f->key_attno = palloc0(n * sizeof(int16));
	for (int i = 0; i < n; i++)
	{
		const SiftColDef *d = &r->schema->cols[i];

		f->parent[i] = d->parent;
		f->has_groups |= d->kind == SIFT_COLK_GROUP;

		if (r->json[d->attno] && sift_f2_def_top_key(d, &f->key[i], &klen))
		{
			f->key_leaf[i] = true;
			f->key_len[i] = klen;
			f->key_attno[i] = d->attno;
			f->has_keys = true;
		}
		if (sift_f2_def_map_key(d))
		{
			map_key = map_key != NULL ? map_key : palloc0(n * sizeof(bool));
			map_key[i] = true;
		}
		f->kinds[i] = sift_f2_def_kind(d);
		f->hints[i] = sift_f2_def_hint(d);
		f->scales[i] = d->scale;
	}
	for (int k = 0; k < o->ko_n; k++)
		f->key_cols[f->nkey++] = key_leaf(index, r->schema, (const char *) o + o->ko_name[k]);
	if (r->shred != NULL)
		sift_col_shred_keep_payloads(r->shred);
	f->spec = (SiftPartSpec) {.ncols = n,.kinds = f->kinds,.nsort = f->nkey,.sort_cols = f->key_cols,.hints = f->hints,.scales = f->scales,.key_leaf = f->has_keys ? f->key_leaf : NULL,
	.parent = f->has_groups ? f->parent : NULL,.preagg = preagg,.preagg_decl = decl,.map_key = map_key};
	memcpy(f->spec.sort_flags, o->ko_flags, sizeof(f->spec.sort_flags));
	f->kll = kll.n > 0 ? memcpy(palloc(sizeof(kll)), &kll, sizeof(kll)) : NULL;
	f->spec.kll = f->kll;
	f->spec.skip_decl = sift_f2_skip_decl(index, r->schema, n);
	time_leaves(f, r->schema);
	if (r->nscope > 0 && sift_scope_time_leaf(r->schema->cols, n) >= 0)
		f->spec.time_col = sift_scope_time_leaf(r->schema->cols, n) + 1;
	sift_part_spec_stamp(&f->spec);
	{
		const char *ts = sift_col_options_time_slice(index);
		const char *terr = sift_epoch_parse(ts, &f->epoch_kind, &f->epoch_mult);

		if (terr != NULL)
			sift_col_option_error("time_slice", ts, terr);
	}
	MemoryContextSwitchTo(old);
	r->f2 = f;
	return f;
}

static void *
copy_spec_option(MemoryContext cx, const void *src, Size len)
{
	return src != NULL ? memcpy(MemoryContextAlloc(cx, len), src, len) : NULL;
}

SiftPartSpec
sift_part_spec_clone_options(const SiftPartSpec *src, MemoryContext cx)
{
	SiftPartSpec spec = *src;

	spec.preagg_decl = copy_spec_option(cx, src->preagg_decl, sizeof(*src->preagg_decl));
	spec.map_key     = copy_spec_option(cx, src->map_key, src->ncols * sizeof(*src->map_key));
	spec.kll         = copy_spec_option(cx, src->kll, sizeof(*src->kll));
	spec.skip_decl   = copy_spec_option(cx, src->skip_decl, src->ncols * sizeof(*src->skip_decl));
	spec.col_ids     = copy_spec_option(cx, src->col_ids, src->ncol_ids * sizeof(*src->col_ids));
	spec.defaults    = copy_spec_option(cx, src->defaults, src->defaults_len);
	return spec;
}

int
sift_f2_key_leaf(const SiftF2Rel *f, int attno, const char *key, int len)
{
	for (int c = 0; c < f->ncols; c++)
		if (f->key_leaf[c] && f->key_attno[c] == attno && f->key_len[c] == len && memcmp(f->key[c], key, len) == 0)
			return c;
	return -1;
}

static uint8
cell_tag(const SiftColValue *v)
{
	if (!v->isnull)
		return v->tag;
	if (v->overflow)
		return v->tag == SIFT_COLTAG_UNKNOWN ? SIFT_COLTAG_UNSURE : v->tag;
	return v->tag == SIFT_COLTAG_JNULL ? SIFT_COLTAG_JNULL : 0;
}

SiftCell
sift_f2_value_cell(SiftCellKind kind, const SiftColValue *v)
{
	SiftCell	cell = {.isnull = v->isnull,.tag = cell_tag(v)};

	if (v->isnull)
	{
		cell.xp = v->xp;
		cell.xplen = v->xplen;
		return cell;
	}
	if (kind == SIFT_CELL_INT)
		cell.i = v->v.i;
	else if (kind == SIFT_CELL_F8)
		cell.f = v->v.f;
	else
	{
		cell.s = v->v.s;
		cell.slen = v->len;
	}
	return cell;
}

void
sift_f2_key_of(const SiftColRel *r, const SiftF2Rel *f, SiftCell *cells, const ItemPointerData *tid, const Datum *values, const bool *isnull, uint8 *key)
{
	for (int k = 0; k < f->nkey; k++)
	{
		const SiftColDef *d = &r->schema->cols[f->key_cols[k]];
		SiftColValue v = {.isnull = isnull[d->attno - 1]};

		if (!v.isnull)
			sift_col_datum_values(d, values[d->attno - 1], r->name[d->attno], &v);
		cells[f->key_cols[k]] = sift_f2_value_cell(f->kinds[f->key_cols[k]], &v);
	}
	sift_row_key(&f->spec, cells, sift_f2_tid(tid), key);
}

/* A column whose value the leaf cannot hold keeps the datum as its payload; the leaves of a path got theirs from the shredder */
static void
keep_datums(const SiftColRel *r, const Datum *values, const bool *isnull, SiftColRow *row)
{
	for (int a = 1; a <= r->natts; a++)
	{
		SiftColValue *v = &row->val[r->first[a]];

		if (r->json[a] || isnull[a - 1] || !v->overflow || r->attlen[a] != -1)
			continue;
		v->xp = DatumGetPointer(values[a - 1]);
		v->xplen = VARSIZE_ANY(v->xp);
	}
}

/*
 * jsonb_exists is true of an array that holds the key as a string and of a string that is the key, which the shredder, that finds the keys of objects, leaves null with the tag
 * SIFT_COLTAG_NONE (no value where an object was declared): such a row of the leaf of the key has the tag SIFT_COLTAG_ROOTKEY instead, and the leaf no longer says the key is missing
 */
static void
tag_root_keys(const SiftF2Rel *f, int natts, MemoryContext rowcxt, const Datum *values, const bool *isnull, SiftCell *cells)
{
	MemoryContext old = MemoryContextSwitchTo(rowcxt);
	Jsonb	  **docs = NULL;

	for (int c = 0; c < f->ncols; c++)
	{
		int			a = f->key_attno[c] - 1;
		JsonbValue	key;

		if (!f->key_leaf[c] || !cells[c].isnull ||
			(cells[c].tag != SIFT_COLTAG_NONE && (!sift_test_no_roots || cells[c].tag != 0)) ||
			isnull[a])
			continue;
		if (docs == NULL)
			docs = palloc0(natts * sizeof(Jsonb *));
		if (docs[a] == NULL)
			docs[a] = DatumGetJsonbP(values[a]);
		if (JB_ROOT_IS_OBJECT(docs[a]))
			continue;
		key = (JsonbValue) {.type = jbvString,.val.string = {.len = f->key_len[c],.val = unconstify(char *, f->key[c])}};
		if (findJsonbValueFromContainer(&docs[a]->root, JB_FOBJECT | JB_FARRAY, &key) != NULL)
			cells[c].tag = SIFT_COLTAG_ROOTKEY;
	}
	MemoryContextSwitchTo(old);
}

void
sift_f2_overflow_large_groups(const SiftColSchema *schema, int ncols, SiftCell *cells)
{
	for (int g = 0; g < ncols; g++)
	{
		if (cells[g].isnull || schema->cols[g].kind != SIFT_COLK_GROUP || cells[g].i <= SIFT_GRANULE_ROWS)
			continue;
		cells[g].isnull = true;
		cells[g].i = 0;
		cells[g].tag = SIFT_COLTAG_ARRAY;
		cells[g].xp = NULL;
		cells[g].xplen = 0;
		for (int c = g + 1; c < ncols; c++)
			if (schema->cols[c].parent == g && sift_f2_def_map_key(&schema->cols[c]))
			{
				cells[g].tag = SIFT_COLTAG_OBJECT;
				break;
			}
	}
}

#ifdef SIFT_TESTING
static uint64 write_detoasts;
static uint64 write_leaves;

PG_FUNCTION_INFO_V1(sift_test_f2_write_cells);

Datum
sift_test_f2_write_cells(PG_FUNCTION_ARGS)
{
	Datum values[] = {Int64GetDatum(write_detoasts), Int64GetDatum(write_leaves)};
	bool nulls[] = {false, false};

	if (PG_GETARG_BOOL(0))
		write_detoasts = write_leaves = 0;
	PG_RETURN_DATUM(sift_result_row(fcinfo, values, nulls));
}
#endif

static void
make_row(Relation index, SiftF2Rel *f, MemoryContext rowcxt, const ItemPointerData *tid, const Datum *values, const bool *isnull, SiftCell *cells, SiftCell **elem, uint8 *key, bool writing)
{
	/* check-memory: allow the row is made from the entry before anything is read */
	SiftColRel *r = sift_col_rel(index);
	const SiftColSchema *schema = r->schema;
	const int16 *attlen = r->attlen;
	int			natts = r->natts;
	SiftColRow	row;
	Datum		detoasted[INDEX_MAX_KEYS];
	MemoryContext old = MemoryContextSwitchTo(rowcxt);
#ifdef SIFT_TESTING
	bool key_att[INDEX_MAX_KEYS] = {false};

	if (writing)
		for (int k = 0; k < f->nkey; k++)
			key_att[schema->cols[f->key_cols[k]].attno - 1] = true;
#endif

	for (int a = 0; a < natts; a++)
	{
		detoasted[a] = values[a];
		if (!isnull[a] && attlen[a + 1] == -1 &&
			(VARATT_IS_EXTERNAL(DatumGetPointer(values[a])) || VARATT_IS_COMPRESSED(DatumGetPointer(values[a]))))
		{
#ifdef SIFT_TESTING
			write_detoasts += writing && !key_att[a];
#endif
			detoasted[a] = PointerGetDatum(PG_DETOAST_DATUM(values[a]));
		}
	}
	MemoryContextSwitchTo(old);
	r = sift_col_rel(index);
	sift_col_make_row(r, (ItemPointer) tid, detoasted, isnull, &row, rowcxt);
	keep_datums(r, detoasted, isnull, &row);
	for (int c = 0; c < f->ncols; c++)
		if (f->parent[c] < 0)
			cells[c] = sift_f2_value_cell(f->kinds[c], &row.val[c]);
	if (f->has_keys)
		tag_root_keys(f, natts, rowcxt, detoasted, isnull, cells);
	if (f->has_groups)
		sift_f2_overflow_large_groups(schema, f->ncols, cells);
	for (int c = 0; c < f->ncols; c++)
	{
		int			g = f->parent[c];
		int64		n;

		if (g < 0)
			continue;
		n = cells[g].isnull ? 0 : cells[g].i;
		elem[c] = n > 0 ? MemoryContextAlloc(rowcxt, n * sizeof(SiftCell)) : NULL;
		for (int64 j = 0; j < n; j++)
			elem[c][j] = sift_f2_value_cell(f->kinds[c], &row.elem[c][j]);
	}
#ifdef SIFT_TESTING
	if (writing)
		for (int c = 0; c < f->ncols; c++)
		{
			int g = f->parent[c];

			if (!key_att[schema->cols[c].attno - 1])
				write_leaves += g < 0 ? 1 : cells[g].isnull ? 0 : cells[g].i;
		}
#endif
	if (key != NULL)
		sift_row_key(&f->spec, cells, sift_f2_tid(tid), key);
}

void
sift_f2_row(Relation index, SiftF2Rel *f, MemoryContext rowcxt, const ItemPointerData *tid, const Datum *values, const bool *isnull,
			SiftCell *cells, SiftCell **elem, uint8 *key)
{
	make_row(index, f, rowcxt, tid, values, isnull, cells, elem, key, false);
}

void
sift_f2_write_row(Relation index, SiftF2Rel *f, MemoryContext rowcxt, const ItemPointerData *tid, const Datum *values, const bool *isnull,
				 SiftCell *cells, SiftCell **elem, uint8 *key)
{
	make_row(index, f, rowcxt, tid, values, isnull, cells, elem, key, true);
}

static SiftCell *stage_cells = NULL;
static SiftCell **stage_elem = NULL;
static int	stage_scratch_cap = 0;
static bool stage_scratch_hooked = false;

static void
stage_scratch_xact(XactEvent event, void *arg pg_attribute_unused())
{
	if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_PREPARE || event == XACT_EVENT_ABORT ||
		event == XACT_EVENT_PARALLEL_COMMIT || event == XACT_EVENT_PARALLEL_ABORT)
	{
		stage_cells = NULL;
		stage_elem = NULL;
		stage_scratch_cap = 0;
	}
}

static inline void
href_row_time_slot(const SiftColRel *r, const SiftF2Rel *f, const Datum *values, const bool *isnull, SiftL0Bounds *row_b, int s, uint32 bit)
{
	int			c = f->spec.time_cols[s] - 1;

	if (c < 0 || c >= r->schema->ncols)
		return;
	const SiftColDef *d = &r->schema->cols[c];

	if (d->attno <= 0 || r->json[d->attno])
		return;
	SiftColValue v = {.isnull = isnull[d->attno - 1]};

	if (!v.isnull)
		sift_col_datum_values(d, values[d->attno - 1], r->name[d->attno], &v);
	if (!v.overflow)
	{
		SiftCell	cell = sift_f2_value_cell(f->kinds[c], &v);

		row_b->flags |= bit;
		row_b->time_min[s] = cell.isnull ? PG_INT64_MAX : cell.i;
		row_b->time_max[s] = cell.isnull ? PG_INT64_MIN : cell.i;
	}
}

void
sift_f2_href_row_bounds(Relation index, const Datum *values, const bool *isnull, const uint8 *key, SiftL0Bounds *row_b)
{
	const SiftF2Rel *f = sift_f2_rel(index);

	*row_b = (SiftL0Bounds) {{0}};
	row_b->flags = SIFT_L0B_NONEMPTY;
	if (f->spec.nsort > 0)
		sift_l0_bounds_set_keys(row_b, sift_f2_spec_key_sig(&f->spec), key, key);
	href_row_time_slot(sift_col_rel(index), f, values, isnull, row_b, 0, SIFT_L0B_HAS_TIME0);
	href_row_time_slot(sift_col_rel(index), f, values, isnull, row_b, 1, SIFT_L0B_HAS_TIME1);
}

static inline void
href_tuple_time_slot(Relation index, Relation heap, HeapTuple tup, Datum *values, bool *isnull, int s, bool *ok)
{
	const SiftF2Rel *f = sift_f2_rel(index);
	const SiftColSchema *sch = sift_col_rel(index)->schema;
	int			c = f->spec.time_cols[s] - 1;

	if (!*ok || c < 0 || c >= sch->ncols || sch->cols[c].attno <= 0 || sift_col_rel(index)->json[sch->cols[c].attno])
		return;
	{
		AttrNumber	ia = sch->cols[c].attno;
		AttrNumber	ha = index->rd_index->indkey.values[ia - 1];

		if (ha == InvalidAttrNumber)
		{
			*ok = false;
			return;
		}
		values[ia - 1] = heap_getattr(tup, ha, RelationGetDescr(heap), &isnull[ia - 1]);
	}
}

void
sift_f2_href_tuple_bounds(Relation index, Relation heap, HeapTuple tup, const uint8 *key, SiftL0Bounds *row_b)
{
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];
	bool		ok = true;

	href_tuple_time_slot(index, heap, tup, values, isnull, 0, &ok);
	href_tuple_time_slot(index, heap, tup, values, isnull, 1, &ok);
	if (!ok)
		*row_b = (SiftL0Bounds) {{0}};
	else
		sift_f2_href_row_bounds(index, values, isnull, key, row_b);
}

static void
fill_href_row_bounds(Relation index, const SiftF2Rel *f, SiftCell *cells, const ItemPointerData *heap_tid,
					 const Datum *values, const bool *isnull, uint8 *key, SiftL0Bounds *row_b)
{
	sift_f2_key_of(sift_col_rel(index), f, cells, heap_tid, values, isnull, key);
	sift_f2_href_row_bounds(index, values, isnull, key, row_b);
}

void
sift_f2_stage_row(Relation index, const Datum *values, const bool *isnull, ItemPointer heap_tid, SiftStageBy by)
{
	SiftF2Rel  *f = sift_f2_rel(index);
	MemoryContext rowcxt = sift_col_rel_rowcxt(sift_col_rel(index));
	uint8		key[SIFT_BOUND_BYTES];
	SiftTxnStage *st = sift_stage_get(index, &f->spec);

	if (by.provisional && st->row_source == SIFT_STAGE_HEAP_REFS)
	{
		sift_stage_add(index, st, NULL, sift_f2_tid(heap_tid), by, NULL, NULL);
		return;
	}
	if (!stage_scratch_hooked)
	{
		sift_xact_callback(stage_scratch_xact, NULL);
		stage_scratch_hooked = true;
	}
	if (f->ncols > stage_scratch_cap)
	{
		int			cap = Max(f->ncols, 16);

		/* check-memory: allow bounded to SIFT_F2_MAX_COLS leaves */
		stage_cells = stage_cells != NULL ? repalloc(stage_cells, (Size) cap * sizeof(SiftCell))
			: MemoryContextAlloc(TopTransactionContext, (Size) cap * sizeof(SiftCell));
		if (stage_elem != NULL)
			stage_elem = repalloc(stage_elem, (Size) cap * sizeof(SiftCell *));
		stage_scratch_cap = cap;
	}
	if (st->row_source == SIFT_STAGE_HEAP_REFS)
	{
		SiftL0Bounds row_b;
		MemoryContext old = MemoryContextSwitchTo(rowcxt);

		fill_href_row_bounds(index, f, stage_cells, heap_tid, values, isnull, key, &row_b);
		MemoryContextSwitchTo(old);
		by.row_bounds = &row_b;
		sift_stage_add(index, st, key, sift_f2_tid(heap_tid), by, NULL, NULL);
		MemoryContextReset(rowcxt);
		return;
	}
	if (stage_elem == NULL)
		stage_elem = MemoryContextAlloc(TopTransactionContext, (Size) stage_scratch_cap * sizeof(SiftCell *));
	memset(stage_cells, 0, (Size) f->ncols * sizeof(SiftCell));
	memset(stage_elem, 0, (Size) f->ncols * sizeof(SiftCell *));
	sift_f2_write_row(index, f, rowcxt, heap_tid, values, isnull, stage_cells, stage_elem, key);
	sift_stage_add(index, st, key, sift_f2_tid(heap_tid), by,
				   stage_cells, (const SiftCell *const *) stage_elem);
	MemoryContextReset(rowcxt);
}

bool
sift_f2_holds_rows(Relation rel)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	bool		holds = sift_stage_holds_in(rel, 0, PG_UINT64_MAX);

	for (int i = 0; i < mr.n && !holds; i++)
		holds = mr.entries[i].nparts > 0 ||
			sift_part_l0_head(rel, &mr.entries[i]) != InvalidBlockNumber ||
			sift_part_pd_head(rel, &mr.entries[i]) != InvalidBlockNumber;
	return holds;
}

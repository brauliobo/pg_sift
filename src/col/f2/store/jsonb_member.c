/*
 * col/f2/store/jsonb_member.c - the paths below a jsonb document of an index or a table of format major 2 (SiftJsonbOps.member_leaf, path_declared): `doc -> 'a' ->> 'k'` reads the leaf the paths
 * option declares at `doc.a.k`, one value a row as a top-level key has, or the member `k` of a map `doc.a.*`: one of the elements of its group, which the scan finds by its key in each row.
 */
#include "postgres.h"

#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "nodes/value.h"
#include "utils/memutils.h"

#include "col/f2/store/ops_int.h"
#include "col/f2/cache.h"
#include "col/f2/f2.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/store/jsonb_path.h"
#include "col/f2/store/store.h"

/* the path text the shredder gives a leaf of the keys of path below the attribute named name: name.k1.k2 */
static char *
path_text(const char *name, const List *path)
{
	StringInfoData b;

	initStringInfo(&b);
	appendStringInfoString(&b, name);
	foreach_node(String, k, path)
	{
		if (strpbrk(strVal(k), ".[]*#") != NULL)
			return NULL;
		appendStringInfo(&b, ".%s", strVal(k));
	}
	return b.data;
}

/* the leaf of attribute att whose path text is path followed by suffix, a top-level leaf of one value a row when scalar; -1: none */
static int
leaf_at(const SiftF2Store *st, int att, const List *path, const char *suffix, bool scalar)
{
	const SiftColSchema *sch = st->schema;
	const int	first = att >= 1 && att <= st->natts ? st->att_first[att] : -1;
	char	   *text = first >= 0 && sch->cols[first].name != NULL ? path_text(sch->cols[first].name, path) : NULL;
	const size_t len = text != NULL ? strlen(text) : 0;

	for (int c = first; text != NULL && c < sch->ncols && sch->cols[c].attno == att; c++)
	{
		const SiftColDef *d = &sch->cols[c];

		if (d->path != NULL && strncmp(d->path, text, len) == 0 && strcmp(d->path + len, suffix) == 0 && d->lane == 0 &&
			(!scalar || (d->kind == SIFT_COLK_SCALAR && d->parent < 0)))
			return c;
	}
	return -1;
}

static bool
float_leaf(const SiftColDef *d)
{
	return d->store == SIFT_COLS_F4 || d->store == SIFT_COLS_F8;
}

/* a leaf of the numbers or the booleans of a path: floats, integers or bool */
static bool
value_leaf(const SiftColDef *d)
{
	return float_leaf(d) || (d->store == SIFT_COLS_INT && ((d->type >= SIFT_COLT_INT2 && d->type <= SIFT_COLT_INT8) || d->type == SIFT_COLT_BOOL));
}

/* the leaf of the values of the map whose member the path names (`doc.a.*` for doc -> 'a' -> 'k'), when they are floats or text and the keys are text; -1: none */
static int
map_value_leaf(const SiftF2Store *st, int att, const List *path)
{
	const int	group = leaf_at(st, att, list_copy_head(path, list_length(path) - 1), ".*", false);
	int			key = -1,
				value = -1;

	for (int c = group + 1; group >= 0 && c < st->schema->ncols; c++)
		if (st->schema->cols[c].parent == group && strstr(st->schema->cols[c].path, "#key") != NULL)
			key = c;
		else if (st->schema->cols[c].parent == group)
			value = c;
	return key >= 0 && value >= 0 && st->schema->cols[key].store == SIFT_COLS_STR &&
		(float_leaf(&st->schema->cols[value]) || st->schema->cols[value].store == SIFT_COLS_STR) ? value : -1;
}

int
sift_f2_jsonb_path_leaf(Oid relid, int att, const List *path)
{
	return leaf_at(sift_f2_store_from_oid(relid), att, path, "", true);
}

int
sift_f2_jsonb_member_leaf(Oid relid, int att, const List *path)
{
	const SiftF2Store *st = sift_f2_store_from_oid(relid);
	const int	leaf = leaf_at(st, att, path, "", true);

	if (leaf >= 0)
		return value_leaf(&st->schema->cols[leaf]) ? leaf : -1;
	return map_value_leaf(st, att, path);
}

/* the paths option declares the leaf at the path, its array, or the map whose member the path is */
bool
sift_f2_jsonb_path_declared(Oid relid, bool is_table, int att, const List *path)
{
	const SiftF2Store *st;

	if (is_table)
		return true;
	st = sift_f2_store_from_oid(relid);
	return leaf_at(st, att, path, "", false) >= 0 || leaf_at(st, att, path, "[]", false) >= 0 ||
		(path != NIL && leaf_at(st, att, list_copy_head(path, list_length(path) - 1), ".*", false) >= 0);
}

bool
sift_f2_path_granule_exact(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const SiftVariantExcSummary *exc)
{
	const SiftGranuleDesc *gd = &dir[exc->granule];
	bool	   *want = palloc0(part->hdr.ncols * sizeof(bool));
	char	   *rec = palloc(gd->data_len);
	SiftGranuleView v;
	uint8		tags[SIFT_GRANULE_ROWS];

	want[exc->col] = true;
	sift_part_read_granule_into(rel, part, exc->granule, want, gd, rec);
	v = sift_granule_open_part(rel, part, rec, gd->data_len, gd);
	sift_granule_tags(&v, exc->col, tags);
	pfree(rec);
	pfree(want);
	for (int r = 0; r < gd->nrows; r++)
		if (!sift_f2_path_tag_exact(tags[r]))
			return false;
	return true;
}

static bool
part_paths_exact(Relation rel, const SiftF2Store *store, const SiftPartDesc *d, uint32 part_id, const Bitmapset *paths)
{
	SiftPart   *part = sift_part_open_desc(rel, d, part_id);
	uint64		len;
	const SiftVariantExcSummary *exc = sift_part_read_section(rel, part, SEC_VARIANT_EXC, &len);
	const SiftGranuleDesc *dir = exc == NULL ? NULL : sift_part_granule_dir(rel, part);
	const int16 *phys = store == NULL ? NULL : sift_f2_store_part_phys(store,
		store->host->build_col_map(store, rel, part, CurrentMemoryContext), CurrentMemoryContext);

	for (int leaf = bms_next_member(paths, -1); leaf >= 0; leaf = bms_next_member(paths, leaf))
	{
		const int col = phys == NULL ? leaf : phys[leaf];

		if (col < 0 || col >= part->hdr.ncols)
			return false;
		for (uint64 i = 0; exc != NULL && i < len / sizeof(*exc); i++)
			if (exc[i].col == col && !sift_f2_path_granule_exact(rel, part, dir, &exc[i]))
				return false;
	}
	return true;
}

static bool
float8_zones_bounded(Relation rel, const SiftF2Store *store, SiftF2PartPin *pin, const Bitmapset *paths, double limit)
{
	const int16 *phys = sift_f2_store_part_phys(store, pin->col_map, CurrentMemoryContext);
	int			nexc;
	const SiftVariantExcSummary *exc = sift_f2_pin_exc(rel, pin, &nexc);
	bool		bounded = true;

	for (int leaf = bms_next_member(paths, -1); bounded && leaf >= 0; leaf = bms_next_member(paths, leaf))
	{
		const int	col = phys == NULL ? leaf : phys[leaf];
		const bool	scalar = store->schema->cols[leaf].parent < 0;
		const SiftZone *zones = col >= 0 && col < pin->part->hdr.ncols ? sift_f2_pin_zones(rel, pin, col) : NULL;

		bounded = zones != NULL;
		for (int i = 0; bounded && i < nexc; i++)
			bounded = exc[i].col != col;
		for (uint32 g = 0; bounded && g < pin->part->hdr.ngranules; g++)
		{
			const SiftZone *z = &zones[g];

			bounded = !(z->flags & SIFT_ZONE_HAS_NAN) &&
				((z->flags & SIFT_ZONE_FLOAT) ? z->fmin >= -limit && z->fmax <= limit : scalar && z->nnull == pin->gdir[g].nrows);
		}
	}
	return bounded;
}

static bool
part_float8_paths_bounded(Relation rel, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id,
						  const Bitmapset *paths, double limit)
{
	SiftF2PartPin *pin = sift_f2_pin_open(rel, store, d, part_id);
	bool		bounded;

	PG_TRY();
	{
		bounded = float8_zones_bounded(rel, store, pin, paths, limit);
	}
	PG_FINALLY();
	{
		sift_f2_pin_release(pin);
	}
	PG_END_TRY();
	return bounded;
}

static bool
sealed_paths(Relation rel, bool is_table, const Bitmapset *paths, const double *limit)
{
	SiftF2Store *store = is_table || limit != NULL ? sift_f2_store_open(rel) : NULL;
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift sealed paths", ALLOCSET_SMALL_SIZES);
	const SiftPlanSnapshot *plan = sift_plan_cache_get(rel, CurrentMemoryContext);
	bool		covered = !sift_stage_has_pending(rel);

	for (int p = 0; covered && p < plan->npartitions; p++)
	{
		const SiftPartitionEntry *e = &plan->partitions[p];

		CHECK_FOR_INTERRUPTS();
		covered = !BlockNumberIsValid(e->l0_slab_blk) && (limit == NULL || !(e->flags & SIFT_PARTENTRY_HAS_COL_DELTA));
		for (int j = 0; covered && j < plan->partlists[p].nparts; j++)
		{
			const SiftPartDesc *d = &plan->partlists[p].parts[j];
			MemoryContext old = MemoryContextSwitchTo(cx);

			covered = !BlockNumberIsValid(d->col_delta_blk) && (limit == NULL ?
				part_paths_exact(rel, is_table ? store : NULL, d, (uint32) e->part_id, paths) :
				part_float8_paths_bounded(rel, store, d, (uint32) e->part_id, paths, *limit));
			MemoryContextSwitchTo(old);
			MemoryContextReset(cx);
		}
	}
	MemoryContextDelete(cx);
	return covered;
}

bool
sift_f2_jsonb_paths_exact(Relation rel, bool is_table, const Bitmapset *paths)
{
	return sealed_paths(rel, is_table, paths, NULL);
}

bool
sift_f2_jsonb_float8_paths_bounded(Relation rel, bool is_table, const Bitmapset *paths, double limit)
{
	return sealed_paths(rel, is_table, paths, &limit);
}

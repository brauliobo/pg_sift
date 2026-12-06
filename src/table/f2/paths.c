/*
 * table/f2/paths.c - the paths a sift_table declares for its jsonb columns (sift.table_set_paths) as leaves of its store.
 *
 * The grammar and the shredder are those of the `paths` option of a sift_col index. The leaf of the column keeps the exact bytes of the document; the leaves of its paths follow it, so a part
 * written under a declaration holds both and a part written before it holds the first only. A part names its leaves by the attribute and the hash of the path (SiftPartColIdentity), which is how
 * a store finds what a part has of the paths it declares now (f2_ddl.c).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "catalog/pg_type.h"
#include "common/hashfn.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/pg.h"
#include "col/shred/pg.h"
#include "core/limits.h"
#include "table/f2/tbl.h"
#include "table/options_int.h"

typedef struct PathsOptionVal
{
	const char *val;
} PathsOptionVal;

static void
take_paths_opt(const char *name, const char *value, void *arg)
{
	if (strcmp(name, "paths") == 0)
		((PathsOptionVal *) arg)->val = value;
}

static const char *
explicit_paths_opt(const char *opt)
{
	if (opt == NULL || opt[0] == '\0')
		return NULL;
	if (strncmp(opt, "auto", 4) == 0 && (opt[4] == '\0' || opt[4] == ':'))
		opt = opt[4] == ':' ? opt + 5 + strspn(opt + 5, " ") : "";
	return opt[0] != '\0' ? opt : NULL;
}

/* Appends the paths declared in sift.table_paths for paths_relid, replacing column attno with spec_of when attno is valid */
static void
append_table_paths(Relation rel, Oid paths_relid, AttrNumber attno, const char *spec_of, StringInfo spec)
{
	Oid			nsp = get_namespace_oid("sift", true);
	Oid			reloid = OidIsValid(nsp) ? get_relname_relid("table_paths", nsp) : InvalidOid;
	TupleDesc	desc = RelationGetDescr(rel);
	Relation	pr;
	SysScanDesc scan;
	ScanKeyData key;
	HeapTuple	tup;

	if (!OidIsValid(reloid))
		return;
	pr = table_open(reloid, AccessShareLock);
	ScanKeyInit(&key, 1, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(paths_relid));
	scan = systable_beginscan(pr, InvalidOid, false, NULL, 1, &key);
	while (HeapTupleIsValid(tup = systable_getnext(scan)))
	{
		bool		isnull;
		Name		name = DatumGetName(heap_getattr(tup, 2, RelationGetDescr(pr), &isnull));

		for (int a = 1; a <= desc->natts; a++)
		{
			Form_pg_attribute att = TupleDescAttr(desc, a - 1);

			if (a != attno && sift_f2_attr_has_leaf(att) &&
				(att->atttypid == JSONBOID || sift_shred_array_elem_ok(get_element_type(att->atttypid))) &&
				namestrcmp(name, NameStr(att->attname)) == 0)
				appendStringInfo(spec, "%s%s", spec->len ? ", " : "", TextDatumGetCString(heap_getattr(tup, 3, RelationGetDescr(pr), &isnull)));
		}
	}
	systable_endscan(scan);
	table_close(pr, AccessShareLock);
	if (AttributeNumberIsValid(attno) && spec_of != NULL && spec_of[0] != '\0')
		appendStringInfo(spec, "%s%s", spec->len ? ", " : "", spec_of);
}

/* The paths the table declares for its jsonb columns, with spec in place of the declaration of column attno when attno is valid */
char *
sift_tbl_f2_declared_paths(Relation rel, Oid paths_relid, AttrNumber attno, const char *spec_of, MemoryContext cx)
{
	StringInfoData spec;

	initStringInfo(&spec);
	append_table_paths(rel, paths_relid, attno, spec_of, &spec);
	if (spec.len == 0 && !AttributeNumberIsValid(attno))
	{
		PathsOptionVal po = {0};
		const char *opt;

		sift_tbl_read_rows(paths_relid, true, take_paths_opt, &po);
		opt = explicit_paths_opt(po.val);
		if (opt != NULL)
			appendStringInfoString(&spec, opt);
	}
	return spec.len ? MemoryContextStrdup(cx, spec.data) : NULL;
}

int
sift_tbl_f2_path_leaf_count(Relation rel, SiftF2Store *store, const char *paths)
{
	int			n = 0;

	if (paths == NULL)
		return 0;
	store->paths = sift_col_shred_create_for(store->cx, RelationGetDescr(rel), RelationGetDescr(rel)->natts, paths);
	sift_col_shred_keep_payloads(store->paths);
	for (int a = 1; a <= store->natts; a++)
		if (sift_f2_attr_has_leaf(TupleDescAttr(RelationGetDescr(rel), a - 1)))
			n += sift_col_shred_nleaves(store->paths, a);
	return n;
}

void
sift_tbl_f2_check_ncols(Relation rel, int ncols)
{
	const int	max_cols = (int) sift_limit(tbl_f2_columns, SIFT_TBL_F2_MAX_COLS);

	if (ncols > max_cols)
		ereport(ERROR, (errcode(ERRCODE_TOO_MANY_COLUMNS), errmsg("table \"%s\" has %d columns, the most a sift_table keeps is %d", RelationGetRelationName(rel), ncols, max_cols)));
}

/* What a part keeps to tell this leaf from the others of its column: the hash of the path and of how its values are held, in the 24 bits of the identity that a column leaves free */
static uint32
path_hash(const SiftColDef *d)
{
	const char *below = strncmp(d->path, d->name, strlen(d->name)) == 0 ? d->path + strlen(d->name) : d->path;	/* under the name of its column: a rename of the column keeps the leaves */
	const uint32 h = hash_bytes((const unsigned char *) below, strlen(below));
	const size_t plen = strlen(d->path);
	uint32		tag = (uint32) d->kind << 24 | (uint32) d->store << 16 | (uint32) d->type << 8 | (d->flags & 0xFF);

	/* hash_combine discards bits 24..31 after & 0x00FFFFFF, colliding group vs child int8[] leaves whose store/type/flags match */
	if (d->kind == SIFT_COLK_SCALAR && d->parent >= 0 && d->store == SIFT_COLS_INT && d->type == SIFT_COLT_INT8 &&
		(d->flags & 0xFF) == 0 && plen >= 2 && strcmp(d->path + plen - 2, "[]") == 0)
		tag |= UINT32_C(1) << 20;
	return hash_combine(h, tag) & 0x00FFFFFF;
}

/* ERROR when two of the k leaves of column `name` hash alike, or one hashes as the column itself (0): a part could not tell them apart */
static int
cmp_path_hash_entry(const void *a, const void *b)
{
	const uint64 x = *(const uint64 *) a,
				y = *(const uint64 *) b;

	return x < y ? -1 : x > y;
}

static void
paths_distinct(Relation rel, const SiftColDef *d, int k, const char *name)
{
	uint64	   *entries;

	if (k <= 0)
		return;
	entries = palloc(sizeof(uint64) * k);
	for (int i = 0; i < k; i++)
	{
		uint32		h = path_hash(&d[i]);

		if (h == 0)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("the path \"%s\" of column \"%s\" of table \"%s\" cannot be told apart from the column", d[i].path, name,
																			 RelationGetRelationName(rel))));
		entries[i] = ((uint64) h << 32) | (uint32) i;
	}
	if (k > 1)
	{
		qsort(entries, k, sizeof(uint64), cmp_path_hash_entry);
		for (int i = 1; i < k; i++)
			if ((entries[i - 1] >> 32) == (entries[i] >> 32))
			{
				int			a = (int) (entries[i - 1] & PG_UINT32_MAX),
							b = (int) (entries[i] & PG_UINT32_MAX);

				ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("the paths \"%s\" and \"%s\" of column \"%s\" of table \"%s\" cannot be told apart", d[a].path, d[b].path, name,
																				 RelationGetRelationName(rel))));
			}
	}
	pfree(entries);
}

/* The count of the leaves the paths make for attribute a; ERROR when two of them hash alike */
static int
attr_paths_distinct(Relation rel, SiftColShredAdapter *shred, AttrNumber a)
{
	const int	k = sift_col_shred_nleaves(shred, a);
	SiftColDef *d = palloc0(Max(k, 1) * sizeof(SiftColDef));
	const char *name = NameStr(TupleDescAttr(RelationGetDescr(rel), a - 1)->attname);

	for (int i = 0; i < k; i++)
	{
		sift_col_shred_leaf(shred, a, i, &d[i]);
		d[i].name = name;
	}
	paths_distinct(rel, d, k, name);
	return k;
}

static void
validate_paths_spec(Relation rel, const char *paths)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift_table paths check", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cx);
	TupleDesc	desc = RelationGetDescr(rel);
	SiftColShredAdapter *shred = paths != NULL ? sift_col_shred_create_for(cx, desc, desc->natts, paths) : NULL;
	int			n = 0;

	for (int a = 1; a <= desc->natts; a++)
		if (sift_f2_attr_has_leaf(TupleDescAttr(desc, a - 1)))
			n += 1 + (shred != NULL ? attr_paths_distinct(rel, shred, a) : 0);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	sift_tbl_f2_check_ncols(rel, n);
}

void
sift_tbl_f2_paths_check(Relation rel, AttrNumber attno, const char *spec)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift_table paths check", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cx);
	const char *paths = sift_tbl_f2_declared_paths(rel, RelationGetRelid(rel), attno, spec, cx);

	MemoryContextSwitchTo(old);
	validate_paths_spec(rel, paths);
	MemoryContextDelete(cx);
}

void
sift_tbl_f2_paths_check_opt(Relation rel, const char *value)
{
	StringInfoData declared;

	initStringInfo(&declared);
	append_table_paths(rel, RelationGetRelid(rel), InvalidAttrNumber, NULL, &declared);
	if (declared.len > 0)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("cannot set option \"paths\" on sift_table \"%s\" while sift.table_paths has declarations for it",
							   RelationGetRelationName(rel)),
						errhint("Clear them first with SELECT sift.table_set_paths('%s'::regclass, column_name, NULL).",
								RelationGetRelationName(rel))));
	pfree(declared.data);
	validate_paths_spec(rel, explicit_paths_opt(value));
}

void
sift_tbl_f2_path_identity(const SiftF2Store *store, int leaf, uint8 *flags, uint16 *hash16)
{
	const uint32 h = sift_f2_leaf_is_path(store, leaf) ? path_hash(&store->path_def[leaf]) : 0;

	*flags = (uint8) (h >> 16);
	*hash16 = (uint16) h;
}

void
sift_tbl_f2_paths_changed(Relation rel)
{
	sift_tbl_f2_flush_all_slabs(rel);
	sift_f2_rel_invalidate(RelationGetRelid(rel));
	sift_stage_note_uncommitted_layout(rel);
}

int
sift_tbl_f2_add_path_leaves(Relation rel, SiftF2Store *store, int a, int n)
{
	const int	k = sift_col_shred_nleaves(store->paths, a);
	const char *name = NameStr(TupleDescAttr(RelationGetDescr(rel), a - 1)->attname);

	store->path_first[a] = k > 0 ? n : -1;
	for (int i = 0; i < k; i++)
	{
		SiftColDef *d = &store->path_def[n + i];

		sift_col_shred_leaf(store->paths, a, i, d);
		d->id = n + i;
		d->attno = a;
		d->name = MemoryContextStrdup(store->cx, name);
		d->parent = d->parent < 0 ? -1 : n + d->parent;
		store->leaf_attno[n + i] = a;
		store->kinds[n + i] = sift_f2_def_kind(d);
		store->hints[n + i] = sift_f2_def_hint(d);
		store->scales[n + i] = d->scale;
		store->parent[n + i] = d->parent;
		store->has_groups = store->has_groups || d->kind == SIFT_COLK_GROUP;
	}
	paths_distinct(rel, &store->path_def[n], k, name);
	return n + k;
}

/* ---- whether every part has the leaves ---- */

/* A part written before a declaration lacks the leaves it makes, and a store that has them gives no leaf of the paths to a scan until a rewrite has taken those parts out */
static bool
part_has_paths(Relation rel, SiftF2Store *store, const SiftPartDesc *d, uint64 part_id)
{
	SiftTblF2Extra *x = sift_tbl_extra(store);
	bool		found;
	SiftF2ColMap *map;
	bool		ready = true;
	MemoryContext tmp;
	MemoryContext old;

	if (x->path_parts == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(uint64),.entrysize = sizeof(uint64),.hcxt = store->cx};

		/* MEM[MEM-TBL-18]: the parts of a table known to hold every leaf of its declared paths (8 B a part; a table that declares none has none) */
		x->path_parts = hash_create("sift table path parts", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	(void) hash_search(x->path_parts, &d->part_gen, HASH_FIND, &found);
	if (found)
		return true;
	/* MEM[MEM-TBL-19]: transient decode ctx of one part's schema (ALLOCSET_SMALL_SIZES) */
	tmp = AllocSetContextCreate(CurrentMemoryContext, "sift table path parts check", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(tmp);
	map = sift_tbl_f2_build_col_map(store, rel, sift_part_open_desc(rel, d, (uint32) part_id), tmp);
	for (int c = 0; map != NULL && c < store->ncols; c++)
		ready = ready && !(map->phys_col[c] < 0 && sift_f2_leaf_is_path(store, c));
	MemoryContextSwitchTo(old);
	MemoryContextDelete(tmp);
	if (ready)
		(void) hash_search(x->path_parts, &d->part_gen, HASH_ENTER, &found);
	return ready;
}

bool
sift_tbl_f2_paths_ready(Relation rel, SiftF2Store *store)
{
	const SiftPlanSnapshot *snap = sift_plan_cache_get(rel, CurrentMemoryContext);

	for (int i = 0; i < snap->npartitions; i++)
		for (int k = 0; k < snap->partlists[i].nparts; k++)
			if (!part_has_paths(rel, store, &snap->partlists[i].parts[k], snap->partitions[i].part_id))
				return false;
	return true;
}

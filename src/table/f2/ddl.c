/*
 * table/f2/ddl.c - a sift_table follows ALTER TABLE without rewriting a block.
 *
 * Every part names its columns by the permanent attribute number of PostgreSQL (SEC_SCHEMA with SIFT_SCHEMA_EXT_ATTNUM), so a part written under an older tuple descriptor is read
 * through a map from the leaves of today to its chunks: a column added later is the constant of its fast default (getmissingattr) and costs no byte, a dropped column is a chunk
 * no map names, a rename changes nothing stored. A compaction rewrites an old part under the current schema. Also here: the leaves of a table, and the checks around the DDL.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/relation.h"
#include "access/xact.h"
#include "catalog/dependency.h"
#include "catalog/objectaddress.h"
#include "catalog/pg_type.h"
#include "common/hashfn.h"
#include "executor/spi.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parse_coerce.h"
#include "parser/parse_expr.h"
#include "parser/parse_relation.h"
#include "parser/parse_type.h"
#include "utils/builtins.h"
#include "utils/datetime.h"
#include "utils/datum.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/syscache.h"
#include "utils/typcache.h"
#include "catalog/namespace.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_index.h"
#include "commands/tablecmds.h"
#include "nodes/readfuncs.h"

#include "col/names.h"
#include "col/f2/l0/stage.h"
#include "col/f2/store/schema.h"
#include "col/f2/tier/host.h"
#include "col/f2/preagg/v2.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/tbl.h"
#include "core/catalog.h"
#include "core/compat.h"
#include "core/damage.h"
#include "core/derived.h"
#include "core/meta_peek.h"
#include "core/owner_sql.h"
#include "core/restrict.h"
#include "table/dispatch.h"

static bool
is_time_type(Oid t)
{
	return t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID;
}

static SiftPartColIdentity
identity_of(Relation rel, const SiftF2Store *store, int leaf)
{
	Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), store->leaf_attno[leaf] - 1);

	SiftPartColIdentity id = {
		.attnum = store->leaf_attno[leaf],
		.phys_kind = (uint8) store->kinds[leaf],
		.phys_hint = store->hints[leaf],
		.phys_scale = store->scales[leaf],
		.flags = store->headerless && sift_f2_attr_bare_bytes(att) ? SIFT_COLID_HEADERLESS : 0,
	};

	if (sift_f2_leaf_is_path(store, leaf))
		sift_tbl_f2_path_identity(store, leaf, &id.flags, &id.path_hash16);
	return id;
}

static SiftPartColIdentity *
sift_tbl_f2_column_identities(Relation rel, const SiftF2Store *store, int *n)
{
	SiftPartColIdentity *ids = MemoryContextAlloc(store->cx, sizeof(SiftPartColIdentity) * Max(store->ncols, 1));

	for (int c = 0; c < store->ncols; c++)
		ids[c] = identity_of(rel, store, c);
	*n = store->ncols;
	return ids;
}

static uint32
sift_tbl_f2_identities_hash(const SiftPartColIdentity *ids, int n)
{
	return DatumGetUInt32(hash_any((const unsigned char *) ids, n * sizeof(SiftPartColIdentity)));
}

/* ---- the leaves of a table ---- */

/* A Format 2.0 table made by this build says so in its metapage; one that has no block yet is made with the flags of the host; a Format 1 table (the source of sift.upgrade_table) has none */
static bool
native_strings(Relation rel)
{
	SiftMetaPeek peek = sift_meta_peek_format(rel);

	return peek.status == SIFT_FMT_EMPTY || (peek.major != SIFT_FORMAT_MAJOR && (sift_col_meta_read(rel).common.compat_flags & SIFT_COMPAT_NATIVE_STRINGS) != 0);
}

static void
define_time_columns(Relation rel, SiftF2Store *store)
{
	TupleDesc	desc = RelationGetDescr(rel);
	int			t = 0;

	for (int a = 1; a <= desc->natts && t < SIFT_MANIFEST_TIME_COLS; a++)
	{
		Oid			type = TupleDescAttr(desc, a - 1)->atttypid;

		if (!sift_f2_attr_has_leaf(TupleDescAttr(desc, a - 1)) || !is_time_type(type))
			continue;
		store->spec.time_cols[t] = store->att_first[a] + 1;
		store->time_unit[t++] = type == DATEOID ? USECS_PER_DAY : 1;
	}
	store->spec.time_col = store->spec.time_cols[0];
}

static void
unique_indexes(Relation rel, SiftTblF2Extra *x)
{
	List	   *indexes = RelationGetIndexList(rel);
	ListCell   *lc;

	foreach(lc, indexes)
	{
		HeapTuple	tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(lfirst_oid(lc)));
		Form_pg_index ix;

		if (!HeapTupleIsValid(tup))
			continue;
		ix = (Form_pg_index) GETSTRUCT(tup);
		x->has_unique = x->has_unique || ix->indisunique || ix->indisexclusion;
		x->has_exclusion = x->has_exclusion || ix->indisexclusion;
		ReleaseSysCache(tup);
	}
	list_free(indexes);
}

static void
index_expr_attrs(Relation idx, AttrNumber att, Bitmapset **attrs)
{
	bool        isnull;
	Datum       expr = SysCacheGetAttr(INDEXRELID, idx->rd_indextuple, att, &isnull);

	if (!isnull)
		pull_varattnos(stringToNode(TextDatumGetCString(expr)), 1, attrs);
}

static Bitmapset *
hot_blocking_attrs(Relation rel)
{
	Bitmapset  *attrs = NULL;
	List       *indexes = RelationGetIndexList(rel);

	foreach_oid(idxoid, indexes)
	{
		Relation	idx = index_open(idxoid, AccessShareLock);

		if (!idx->rd_indam->amsummarizing && !sift_am_oid_is_derived(idx->rd_rel->relam))
		{
			for (int i = 0; i < idx->rd_index->indnatts; i++)
				if (idx->rd_index->indkey.values[i] != 0)
					attrs = bms_add_member(attrs, idx->rd_index->indkey.values[i] - FirstLowInvalidHeapAttributeNumber);
			index_expr_attrs(idx, Anum_pg_index_indexprs, &attrs);
			index_expr_attrs(idx, Anum_pg_index_indpred, &attrs);
		}
		index_close(idx, AccessShareLock);
	}
	list_free(indexes);
	return attrs;
}

/* The cubes the option preagg of the table asks of the parts written from now on */
static void
declare_preagg(Relation rel, SiftF2Store *store)
{
	SiftPreaggDecl *decl = MemoryContextAllocZero(store->cx, sizeof(SiftPreaggDecl));
	bool		off;
	const char *bad = sift_preagg_decl_parse(store->opts.preagg, store->schema, false, decl, &off);

	if (bad != NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("option preagg of table \"%s\" is not valid: %s", RelationGetRelationName(rel), bad)));
	store->spec.preagg = !off;
	store->spec.preagg_decl = sift_preagg_decl_any(decl) ? decl : NULL;
}

/* The leaves of the columns of rel and of the paths that paths_relid declares for them (the table itself, or the one a rewrite copies from) */
static void
define_leaves_from(Relation rel, SiftF2Store *store, Oid paths_relid)
{
	TupleDesc	desc = RelationGetDescr(rel);
	MemoryContext cx = store->cx;
	SiftTblF2Extra *x = MemoryContextAllocZero(cx, sizeof(SiftTblF2Extra));
	MemoryContext old;
	int			n = 0;
	int			cap;

	store->host_data = x;
	store->natts = desc->natts;
	store->paths = NULL;
	store->has_groups = false;
	cap = desc->natts + sift_tbl_f2_path_leaf_count(rel, store, sift_tbl_f2_declared_paths(rel, paths_relid, InvalidAttrNumber, NULL, cx));
	store->att_first = MemoryContextAlloc(cx, sizeof(int) * (desc->natts + 1));
	store->leaf_attno = MemoryContextAlloc(cx, sizeof(int16) * Max(cap, 1));
	store->kinds = MemoryContextAlloc(cx, sizeof(SiftCellKind) * Max(cap, 1));
	store->hints = MemoryContextAllocZero(cx, Max(cap, 1));
	store->scales = MemoryContextAllocZero(cx, Max(cap, 1));
	if (store->paths != NULL)
	{
		store->parent = MemoryContextAlloc(cx, sizeof(int16) * Max(cap, 1));
		store->path_def = MemoryContextAllocZero(cx, sizeof(SiftColDef) * Max(cap, 1));
		store->path_first = MemoryContextAlloc(cx, sizeof(int) * (desc->natts + 1));
		memset(store->parent, -1, sizeof(int16) * Max(cap, 1));
		memset(store->path_first, -1, sizeof(int) * (desc->natts + 1));
	}
	store->att_first[0] = -1;
	store->headerless = native_strings(rel);
	for (int a = 1; a <= desc->natts; a++)
	{
		Form_pg_attribute att = TupleDescAttr(desc, a - 1);

		store->att_first[a] = -1;
		if (!sift_f2_attr_has_leaf(att))
			continue;
		store->att_first[a] = n;
		store->leaf_attno[n] = a;
		store->kinds[n] = sift_f2_kind_of_attribute(att);
		if (sift_f2_attr_num64(att, &store->scales[n]))
			store->hints[n] = SIFT_CHINT_NUM64;
		else if (att->atttypid == FLOAT4OID)
			store->hints[n] = SIFT_CHINT_F4;
		else if (store->headerless && att->atttypid == UUIDOID)
			store->hints[n] = SIFT_CHINT_UUID;
		x->has_wide = x->has_wide || (store->kinds[n] == SIFT_CELL_STR && !att->attbyval && att->attlen == -1);
		n++;
		if (store->paths != NULL)
			n = sift_tbl_f2_add_path_leaves(rel, store, a, n);
		store->has_jsonb = store->has_jsonb || att->atttypid == JSONBOID;
	}
	sift_tbl_f2_check_ncols(rel, n);
	store->ncols = n;

	bool	   *map_key = NULL;

	for (int c = 0; c < n; c++)
		if (sift_f2_leaf_is_path(store, c) && sift_f2_def_map_key(&store->path_def[c]))
		{
			map_key = map_key != NULL ? map_key : MemoryContextAllocZero(cx, n * sizeof(bool));
			map_key[c] = true;
		}
	store->spec = (SiftPartSpec) {
		.ncols = n,.kinds = store->kinds,.sort_cols = store->key_cols,.hints = store->hints,.scales = store->scales,
		.parent = store->has_groups ? store->parent : NULL,.map_key = map_key,
	};
	define_time_columns(rel, store);
	if (store->opts.scope[0] != '\0' && strcmp(store->opts.scope, "off") != 0)
		sift_f2_store_scopes(rel, store);
	sift_tbl_f2_apply_key_order(rel, store);
	store->spec.nsort = store->nkey;
	store->spec.col_ids = sift_tbl_f2_column_identities(rel, store, &store->spec.ncol_ids);
	store->schema_hash = sift_tbl_f2_identities_hash(store->spec.col_ids, store->spec.ncol_ids);
	sift_f2_store_hydrate(rel, store);
	declare_preagg(rel, store);
	sift_tbl_f2_defaults_attach(rel, store);
	sift_part_spec_stamp(&store->spec);
	old = MemoryContextSwitchTo(cx);
	x->key_attrs = bms_copy(RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_KEY));
	x->hot_blocking_attrs = hot_blocking_attrs(rel);
	x->summarized_attrs = bms_copy(RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_SUMMARIZED));
	x->protected_attrs = sift_col_delta_protected_attrs(rel, store);
	unique_indexes(rel, x);
	MemoryContextSwitchTo(old);
}

/* The leaves of the table; the new heap an ALTER TABLE rewrites a table into takes the layout of that table */
void
sift_tbl_f2_define_leaves(Relation rel, SiftF2Store *store)
{
	Oid			from = sift_tbl_rewrite_source(rel);
	Relation	old;

	if (!OidIsValid(from))
	{
		define_leaves_from(rel, store, RelationGetRelid(rel));
		return;
	}
	old = relation_open(from, NoLock);
	sift_tbl_f2_adopt_layout(rel, store, sift_f2_store_open(old));
	relation_close(old, NoLock);
}

/*
 * The paths and the key order of the table a rewrite copies from: the new relation has neither its options nor its primary key nor its declarations yet, and its parts must hold the leaves and sort
 * as the old ones do. The key is taken by attribute, up to a column that has no leaf in the new relation.
 */
void
sift_tbl_f2_adopt_layout(Relation to_rel, SiftF2Store *to, const SiftF2Store *from)
{
	to->opts.preagg      = MemoryContextStrdup(to->cx, from->opts.preagg);
	to->opts.sketches    = MemoryContextStrdup(to->cx, from->opts.sketches);
	to->opts.compression = MemoryContextStrdup(to->cx, from->opts.compression);
	to->opts.skip_index  = MemoryContextStrdup(to->cx, from->opts.skip_index);
	define_leaves_from(to_rel, to, from->relid);
	to->nkey = 0;
	for (int k = 0; k < from->nkey && to->att_first[from->leaf_attno[from->key_cols[k]]] >= 0; k++)
	{
		to->spec.sort_flags[k] = from->spec.sort_flags[k];
		to->key_cols[to->nkey++] = to->att_first[from->leaf_attno[from->key_cols[k]]];
	}
	to->spec.nsort = to->nkey;
	sift_part_spec_stamp(&to->spec);
}

/* ---- SEC_SCHEMA ---- */

static inline Size
align8(Size n)
{
	return (n + 7) & ~(Size) 7;
}

const SiftPartColIdentity *
sift_tbl_f2_schema_identities(const char *schema, uint64 len, int *n)
{
	uint16		hdr[2];
	Size		off;
	int			nsort;

	if (len < sizeof(hdr))
		SIFT_DAMAGE_OTHER_DATA(errmsg("the schema section of a part of a sift_table is shorter than its header"));
	memcpy(hdr, schema, sizeof(hdr));
	if ((hdr[1] & SIFT_SCHEMA_EXT_ATTNUM) == 0)
		return NULL;
	nsort = hdr[1] & 0x00FF;
	off = ((4 + hdr[0] + 1) & ~(Size) 1) + (Size) nsort * 3;
	if ((hdr[1] & SIFT_SCHEMA_EXT_PROMO) != 0)
	{
		uint16		npromo;

		off = align8(off);
		if (off + sizeof(npromo) > len)
			SIFT_DAMAGE_OTHER_DATA(errmsg("the schema section of a part of a sift_table is shorter than its promotions"));
		memcpy(&npromo, schema + off, sizeof(npromo));
		off = align8(off + 2) + (Size) npromo * sizeof(SiftColPromo);
	}
	off = align8(off);
	if (off + (Size) hdr[0] * sizeof(SiftPartColIdentity) > len)
		SIFT_DAMAGE_OTHER_DATA(errmsg("the schema section of a part of a sift_table is shorter than its columns"));
	*n = hdr[0];
	return (const SiftPartColIdentity *) (schema + off);
}

/* ---- the map from the leaves of today to the chunks of a part ---- */

static void
set_missing(SiftF2ColMap *m, const SiftF2Store *store, Relation rel, int c, MemoryContext cx)
{
	int			a = store->leaf_attno[c];
	Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), a - 1);
	Datum		raw = (Datum) 0;
	bool		isnull = true;
	MemoryContext old = MemoryContextSwitchTo(cx);

	if (!sift_f2_leaf_is_path(store, c))
		raw = getmissingattr(RelationGetDescr(rel), a, &isnull);
	m->mode[c] = SIFT_CMAP_MISSING;
	m->phys_col[c] = -1;
	m->phys_kind[c] = (uint8) store->kinds[c];
	m->old_scale[c] = store->scales[c];
	m->has_missing = true;
	m->missing_val[c] = isnull ? raw : datumCopy(raw, att->attbyval, att->attlen);
	m->missing_null[c] = isnull;
	m->missing_cell[c].isnull = isnull;
	if (!isnull)
		sift_f2_cell_of_datum(store, att, m->missing_val[c], cx, false, &m->missing_cell[c]);
	MemoryContextSwitchTo(old);
}

static void
set_found(SiftF2ColMap *m, const SiftF2Store *store, const SiftPartColIdentity *id, int phys, int c)
{
	m->phys_col[c] = phys;
	m->leaf_of_phys[phys] = c;
	m->phys_kind[c] = id->phys_kind;
	m->old_scale[c] = id->phys_scale;
	bool		f4_compat = id->phys_kind == SIFT_CELL_F8 &&
		(id->phys_hint == SIFT_CHINT_AUTO || id->phys_hint == SIFT_CHINT_F4) &&
		(store->hints[c] == SIFT_CHINT_AUTO || store->hints[c] == SIFT_CHINT_F4);

	m->mode[c] = id->phys_scale != store->scales[c] ? SIFT_CMAP_WIDEN_N64 :
		(id->phys_hint != store->hints[c] && !f4_compat) ? SIFT_CMAP_RECAST : SIFT_CMAP_DIRECT;
}

/* The chunk of the part that holds each leaf of the store, -1 where it has none: a column by its attribute, a path by its attribute and the hash of it (a part is read through the identities it was written with) */
static uint32
leaf_slot_hash(int16 attnum, uint16 path_hash16)
{
	return hash_combine((uint32) (uint16) attnum, path_hash16);
}

static void
map_leaves(const SiftF2Store *store, const SiftPartColIdentity *ids, int nids, int16 *phys)
{
	uint32		cap = pg_nextpower2_32(Max((uint32) nids * 2, 16));
	uint32		mask = cap - 1;
	int32	   *head = palloc(sizeof(int32) * cap);
	int32	   *next = palloc(sizeof(int32) * Max(nids, 1));

	memset(head, -1, sizeof(int32) * cap);
	for (int p = nids - 1; p >= 0; p--)
	{
		uint32		b = leaf_slot_hash(ids[p].attnum, ids[p].path_hash16) & mask;

		next[p] = head[b];
		head[b] = p;
	}
	for (int c = 0; c < store->ncols; c++)
	{
		const bool	path = sift_f2_leaf_is_path(store, c);
		uint8		flags = 0;
		uint16		hash = 0;
		uint32		b;

		if (path)
			sift_tbl_f2_path_identity(store, c, &flags, &hash);
		b = leaf_slot_hash(store->leaf_attno[c], hash) & mask;
		phys[c] = -1;
		for (int p = head[b]; p >= 0; p = next[p])
			if (ids[p].attnum == store->leaf_attno[c] && ids[p].path_hash16 == hash && (!path || ids[p].flags == flags))
			{
				phys[c] = (int16) p;
				break;
			}
	}
	pfree(next);
	pfree(head);
}

SiftF2ColMap *
sift_tbl_f2_build_col_map(const SiftF2Store *store, Relation rel, const SiftPart *part, MemoryContext cx)
{
	uint64		len;
	char	   *schema = sift_part_read_section(rel, part, SEC_SCHEMA, &len);
	const SiftPartColIdentity *ids;
	int			nids;
	SiftF2ColMap *m;
	int16	   *phys;

	if (schema == NULL)
		return NULL;
	ids = sift_tbl_f2_schema_identities(schema, len, &nids);
	if (ids == NULL || sift_tbl_f2_identities_hash(ids, nids) == store->schema_hash)
		return NULL;
	phys = palloc(sizeof(int16) * Max(store->ncols, 1));
	map_leaves(store, ids, nids, phys);
	m = MemoryContextAllocZero(cx, sizeof(SiftF2ColMap));
	m->cur_ncols = store->ncols;
	m->phys_ncols = nids;
	m->leaf_of_phys = MemoryContextAlloc(cx, sizeof(int16) * Max(nids, 1));
	memset(m->leaf_of_phys, -1, sizeof(int16) * Max(nids, 1));
	m->phys_col = MemoryContextAlloc(cx, sizeof(int16) * store->ncols);
	m->mode = MemoryContextAlloc(cx, sizeof(SiftColMapMode) * store->ncols);
	m->old_scale = MemoryContextAllocZero(cx, store->ncols);
	m->phys_kind = MemoryContextAllocZero(cx, store->ncols);
	m->missing_val = MemoryContextAllocZero(cx, sizeof(Datum) * store->ncols);
	m->missing_null = MemoryContextAllocZero(cx, sizeof(bool) * store->ncols);
	m->missing_cell = MemoryContextAllocZero(cx, sizeof(SiftCell) * store->ncols);
	for (int c = 0; c < store->ncols; c++)
		if (phys[c] < 0)
			set_missing(m, store, rel, c, cx);
		else
			set_found(m, store, &ids[phys[c]], phys[c], c);
	pfree(phys);
	pfree(schema);
	return m;
}

/* ---- the fence and the checks of the DDL ---- */

void
sift_tbl_f2_flush_all_slabs(Relation rel)
{
	SiftManifestRead mr;
	SiftF2Store *store = NULL;

	sift_stage_flush(rel);
	if (sift_meta_peek_format(rel).status == SIFT_FMT_EMPTY)
		return;
	mr = sift_manifest_read_range(rel, NULL, NULL);
	for (int i = 0; i < mr.n; i++)
	{
		SiftPartTailView tv;

		sift_part_tail_read(rel, &mr.entries[i], &tv);
		if (tv.l0_head != InvalidBlockNumber)
		{
			if (store == NULL)
				store = sift_f2_store_open(rel);
			sift_l0_slab_flush(rel, mr.entries[i].part_id, mr.entries[i].key_lo, &store->spec);
		}
	}
	if (mr.entries != NULL)
		pfree(mr.entries);
}

static void
sift_tbl_f2_ddl_prepare(Relation rel)
{
	sift_tbl_f2_flush_all_slabs(rel);
}

static const struct
{
	const char *name;
	size_t		off;
}			text_opts[] = {
	{"key_order", offsetof(SiftF2StoreOpts, key_order)}, {"scope", offsetof(SiftF2StoreOpts, scope)}, {"connect", offsetof(SiftF2StoreOpts, connect)},
	{"paths", offsetof(SiftF2StoreOpts, paths)}, {"preagg", offsetof(SiftF2StoreOpts, preagg)}, {"sketches", offsetof(SiftF2StoreOpts, sketches)},
	{"skip_index", offsetof(SiftF2StoreOpts, skip_index)}, {"compression", offsetof(SiftF2StoreOpts, compression)},
};

#define TEXT_OPTS	((int) lengthof(text_opts))
#define TEXT_OPT(o, i)	(*(char *const *) ((const char *) (o) + text_opts[i].off))

static void
check_drop_column(Relation rel, const SiftF2StoreOpts *o, const char *column)
{
	for (int i = 0; i < TEXT_OPTS; i++)
		if (sift_names_option_names_column(text_opts[i].name, TEXT_OPT(o, i), RelationGetRelid(rel), column))
			ereport(ERROR, (errcode(ERRCODE_DEPENDENT_OBJECTS_STILL_EXIST), errmsg("cannot drop column \"%s\" of table \"%s\": the option %s names it", column, RelationGetRelationName(rel), text_opts[i].name),
							errhint("Update or reset the option first with SELECT sift.table_reset_option('%s'::regclass, '%s').", RelationGetRelationName(rel), text_opts[i].name)));
}

/* The column of the TTL keeps the rows of an expired part together: a row without a time would be dropped with the part it is in, and a column that is gone ends the TTL without a word */
static void
check_ttl_column(Relation rel, const char *column, const char *what)
{
	SiftTtlPolicy ttl;

	if (sift_ttl_policy_of(rel, &ttl) && strcmp(ttl.col, column) == 0)
		ereport(ERROR, (errcode(ERRCODE_DEPENDENT_OBJECTS_STILL_EXIST), errmsg("cannot %s column \"%s\" of table \"%s\": its TTL names it", what, column, RelationGetRelationName(rel)),
						errhint("Clear the TTL first with SELECT sift.set_ttl('%s'::regclass, '%s', NULL).", RelationGetRelationName(rel), column)));
}

/* Whether PostgreSQL rewrites the rows for the type change of attnum: the transform it computes (ATPrepAlterColumnType) is more than relabels and domains without constraints over the column */
static bool
type_change_rewrites(Relation rel, AttrNumber attnum, Node *using_expr, Oid typid, int32 typmod)
{
	Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), attnum - 1);
	ParseState *pstate = make_parsestate(NULL);
	Node	   *expr;

	addNSItemToQuery(pstate, addRangeTableEntryForRelation(pstate, rel, AccessShareLock, NULL, false, true), false, true, true);
	expr = using_expr != NULL ? transformExpr(pstate, copyObject(using_expr), EXPR_KIND_ALTER_COL_TRANSFORM) :
		(Node *) makeVar(1, attnum, att->atttypid, att->atttypmod, att->attcollation, 0);
	expr = coerce_to_target_type(pstate, expr, exprType(expr), typid, typmod, COERCION_ASSIGNMENT, COERCE_IMPLICIT_CAST, -1);
	expr = expr != NULL ? (Node *) expression_planner((Expr *) expr) : NULL;
	for (;;)
		if (expr != NULL && IsA(expr, Var) && ((Var *) expr)->varattno == attnum)
			return false;
		else if (expr != NULL && IsA(expr, RelabelType))
			expr = (Node *) ((RelabelType *) expr)->arg;
		else if (expr != NULL && IsA(expr, CoerceToDomain) && !sift_domain_has_constraints(((CoerceToDomain *) expr)->resulttype))
			expr = (Node *) ((CoerceToDomain *) expr)->arg;
		else
			return true;
}

/*
 * Whether the parts read the cells of from as cells of to: the same kind (a string kept the same way: bare bytes or its datum, by the declared type, so a domain of text is not bare), or the scaled
 * integer of a numeric that a numeric of no scale reads as its datum (SIFT_CMAP_WIDEN_N64)
 */
static bool
same_form(const SiftF2Store *store, Form_pg_attribute from, Form_pg_attribute to)
{
	SiftCellKind kf = sift_f2_kind_of_attribute(from);
	SiftCellKind kt = sift_f2_kind_of_attribute(to);
	uint8		scale;

	if (kf == SIFT_CELL_STR && kt == SIFT_CELL_STR)
		return !store->headerless || sift_f2_attr_bare_bytes(from) == sift_f2_attr_bare_bytes(to);
	return kf == kt || (kt == SIFT_CELL_STR && sift_f2_attr_num64(from, &scale));
}

/* A type change that PostgreSQL makes without a rewrite keeps the cells the parts hold: one to a type whose parts keep its values in another form would have them read in the wrong one */
static void
check_type_change(Relation rel, const SiftF2Store *store, const AlterTableCmd *cmd)
{
	const ColumnDef *def = castNode(ColumnDef, cmd->def);
	AttrNumber	attnum = get_attnum(RelationGetRelid(rel), cmd->name);
	FormData_pg_attribute to;

	if (attnum <= 0)
		return;
	to = *TupleDescAttr(RelationGetDescr(rel), attnum - 1);
	typenameTypeIdAndMod(NULL, def->typeName, &to.atttypid, &to.atttypmod);
	get_typlenbyval(to.atttypid, &to.attlen, &to.attbyval);
	if (same_form(store, TupleDescAttr(RelationGetDescr(rel), attnum - 1), &to) || type_change_rewrites(rel, attnum, def->raw_default, to.atttypid, to.atttypmod))
		return;
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
					errmsg("cannot change the type of column \"%s\" of sift_table \"%s\" to %s without rewriting it", cmd->name, RelationGetRelationName(rel), format_type_be(to.atttypid)),
					errdetail("The parts of a sift_table keep the values of the two types in different forms, and PostgreSQL changes this type without rewriting the rows."),
					errhint("Give a USING expression that computes each value, such as USING %s%s.", quote_identifier(cmd->name), sift_f2_kind_of_attribute(&to) == SIFT_CELL_STR ? " || ''" : " + 0")));
}

/* From PostgreSQL 18 the NOT NULL of a column is a constraint too, which DROP CONSTRAINT drops by its name */
static void
check_ttl_constraint(Relation rel, const char *conname)
{
#if PG_VERSION_NUM >= 180000
	SiftTtlPolicy ttl;
	HeapTuple	tup = sift_ttl_policy_of(rel, &ttl) ? findNotNullConstraint(RelationGetRelid(rel), ttl.col) : NULL;

	if (tup != NULL && strcmp(NameStr(((Form_pg_constraint) GETSTRUCT(tup))->conname), conname) == 0)
		check_ttl_column(rel, ttl.col, "drop NOT NULL of");
#endif
}

/* The options of the tables are rows of a catalog of the extension that only its owner writes: the table owner who renames a column is let write the rows that name it */
static void
write_catalog(const char *sql, int nargs, const Oid *types, const Datum *values, int expect)
{
	Oid			catalog = get_relname_relid("table_option_values", get_namespace_oid("sift", false));

	sift_owner_sql(catalog, &(SiftOwnerSql) {.sql = sql,.nargs = nargs,.types = types,.values = values,.expect = expect});
}

static const char *const catalog_deletes[] = {
	"DELETE FROM sift.table_option_values WHERE rel::pg_catalog.oid = $1", "DELETE FROM sift.table_paths WHERE relid::pg_catalog.oid = $1",
	"DELETE FROM sift.tier_policies WHERE relid::pg_catalog.oid = $1", "DELETE FROM sift.ttl_policies WHERE relid::pg_catalog.oid = $1",
};

/* A table that left sift_table keeps no row of the catalogs of the extension, as a table that is dropped does not: the rewrite that copied its rows read them */
static void
forget_catalogs(Relation rel)
{
	Oid			argtype = OIDOID;
	Datum		arg = ObjectIdGetDatum(RelationGetRelid(rel));

	for (int i = 0; i < (int) lengthof(catalog_deletes); i++)
		write_catalog(catalog_deletes[i], 1, &argtype, &arg, SPI_OK_DELETE);
}

static void
drop_derived_indexes(Relation rel)
{
	List	   *indexes = RelationGetIndexList(rel);
	bool		any = false;

	foreach_oid(idxoid, indexes)
	{
		if (sift_am_oid_is_derived(sift_relid_relam(idxoid)))
		{
			ObjectAddress obj;

			ObjectAddressSet(obj, RelationRelationId, idxoid);
			sift_drop_object(&obj);
			any = true;
		}
	}
	list_free(indexes);
	if (any)
		CommandCounterIncrement();
}

void
sift_tbl_f2_ddl_before(Relation rel, AlterTableStmt *stmt)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	bool		fence = false,
				fold = false,
				drop_derived = false;
	ListCell   *lc;

	foreach(lc, stmt->cmds)
	{
		AlterTableCmd *cmd = lfirst_node(AlterTableCmd, lc);

		switch (cmd->subtype)
		{
			case AT_DropNotNull:
				check_ttl_column(rel, cmd->name, "drop NOT NULL of");
				break;
			case AT_DropConstraint:
				check_ttl_constraint(rel, cmd->name);
				break;
			case AT_DropColumn:
				check_drop_column(rel, &store->opts, cmd->name);
				check_ttl_column(rel, cmd->name, "drop");
				fence = true;
				break;
			case AT_AlterColumnType:
				if (!is_time_type(getBaseType(typenameTypeId(NULL, castNode(ColumnDef, cmd->def)->typeName))))
					check_ttl_column(rel, cmd->name, "change the type of");
				check_type_change(rel, store, cmd);
				fold = fence = true;
				break;
			case AT_SetAccessMethod:
			{
				const char *am = cmd->name != NULL ? cmd->name : default_table_access_method;

				if (strcmp(am, "sift_table") != 0)
					drop_derived = true;
				break;
			}
			case AT_AddColumn:
			case AT_SetTableSpace:
			case AT_SetLogged:
			case AT_SetUnLogged:
				fence = true;
				break;
			default:
				break;
		}
	}
	if (drop_derived)
		drop_derived_indexes(rel);
	if (fold)
		sift_tbl_f2_fold_col_deltas(rel, "change the type of a column of");
	if (fence)
		sift_tbl_f2_ddl_prepare(rel);
}

void
sift_tbl_f2_guard_publication(Relation rel)
{
	(void) sift_tbl_check_publication(rel);
}

/* An ALTER TABLE leaves a table whose store opens: a fast default its parts cannot keep (sift_tbl_f2_defaults_attach) is refused by the statement that sets it, not by every later one */
void
sift_tbl_f2_ddl_after(Relation rel, Node *parsetree)
{
	if (!sift_tbl_is_table(rel))
		forget_catalogs(rel);
	else if (IsA(parsetree, AlterObjectSchemaStmt) && castNode(AlterObjectSchemaStmt, parsetree)->objectType == OBJECT_TABLE)
		sift_tbl_f2_guard_publication(rel);
	else if (IsA(parsetree, AlterTableStmt))
		(void) sift_f2_store_open(rel);
}

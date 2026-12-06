/*
 * table/f2/defaults.c - the fast defaults and the dropped attributes of a sift_table as SEC_SCHEMA_DEFAULTS (col/f2/defaults.h).
 *
 * ALTER TABLE ADD COLUMN ... DEFAULT <constant> and DROP COLUMN change the catalog and no part: a part written before the column reads it as the constant of attmissingval (or null), a dropped
 * column is a chunk that no current column names, and the next compaction rewrites the part under the tuple descriptor of the day (col/f2/compact/compact.c, through sift_tbl_f2_build_col_remap). Each part
 * written afterwards carries the defaults and the dropped attributes it was written under, stamped in its SEC_SCHEMA, so that a part names what its neighbours may not have been written with.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/part/format.h"
#include "col/f2/store/schema.h"
#include "table/f2/tbl.h"
#include "core/damage.h"

StaticAssertDecl(SEC_SCHEMA_DEFAULTS == SEC_SCHEMA_DEFAULTS_TAG, "SEC_SCHEMA_DEFAULTS is section 0x0305");

static SiftDefaultKind
default_kind(SiftCellKind kind)
{
	return kind == SIFT_CELL_INT ? SIFT_DEFAULT_INT : kind == SIFT_CELL_F8 ? SIFT_DEFAULT_F8 : SIFT_DEFAULT_STR;
}

static SiftDefaultsStatus
add_missing(const SiftF2Store *store, SiftSchemaDefaults *d, TupleDesc desc, int attnum, MemoryContext tmp)
{
	Form_pg_attribute att = TupleDescAttr(desc, attnum - 1);
	SiftDefaultVal dv = {.attnum = attnum,.kind = default_kind(sift_f2_kind_of_attribute(att))};
	Datum		value = getmissingattr(desc, attnum, &dv.isnull);

	if (!dv.isnull)
	{
		SiftCell	cell = {0};

		sift_f2_cell_of_datum(store, att, value, tmp, false, &cell);
		if (cell.tag != 0)
			return sift_defaults_add(d, &(SiftDefaultVal) {.attnum = attnum,.kind = SIFT_DEFAULT_STR,.s = (const uint8 *) cell.xp,.slen = cell.xplen});
		dv.i = cell.i;
		dv.f = cell.f;
		dv.s = (const uint8 *) cell.s;
		dv.slen = cell.slen;
	}
	return sift_defaults_add(d, &dv);
}

static SiftSchemaDefaults *
defaults_of_desc(Relation rel, const SiftF2Store *store)
{
	TupleDesc	desc = RelationGetDescr(rel);
	SiftSchemaDefaults *d = sift_defaults_new();
	/* MEM[MEM-TBL-17]: transient table defaults decode ctx (ALLOCSET_SMALL_SIZES) */
	MemoryContext tmp = AllocSetContextCreate(CurrentMemoryContext, "sift table defaults", ALLOCSET_SMALL_SIZES);

	for (int a = 1; a <= desc->natts; a++)
	{
		Form_pg_attribute att = TupleDescAttr(desc, a - 1);
		SiftDefaultsStatus st = SIFT_DEFAULTS_OK;

		if (att->attisdropped)
			st = sift_defaults_add_dropped(d, a);
		else if (att->atthasmissing && sift_f2_attr_has_leaf(att))
			st = add_missing(store, d, desc, a, tmp);
		if (st != SIFT_DEFAULTS_OK)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the default of column %d of sift_table \"%s\" cannot be kept in its parts: %s", a, RelationGetRelationName(rel),
																			sift_defaults_status_text(st)),
							errhint("Set the default on a column of fewer or smaller defaults, or rewrite the table with VACUUM FULL so that no part keeps an old one.")));
	}
	MemoryContextDelete(tmp);
	return d;
}

void
sift_tbl_f2_defaults_attach(Relation rel, SiftF2Store *store)
{
	MemoryContext old = MemoryContextSwitchTo(store->cx);
	SiftSchemaDefaults *d = defaults_of_desc(rel, store);
	uint8	   *bytes;
	uint64		len;

	if (d->n > 0 || d->ndropped > 0)
	{
		if (sift_defaults_encode(d, &bytes, &len) != SIFT_DEFAULTS_OK)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the defaults of sift_table \"%s\" are larger than a part keeps", RelationGetRelationName(rel)),
							errhint("Drop a column that has a large default, or rewrite the table with VACUUM FULL so that no part keeps the old ones.")));
		sift_tbl_extra(store)->defaults = d;
		store->spec.defaults = bytes;
		store->spec.defaults_len = len;
		store->spec.defaults_stamp = d->stamp;
	}
	else
		sift_defaults_free(d);
	MemoryContextSwitchTo(old);
}

static SiftSchemaDefaults *
sift_tbl_f2_part_defaults(Relation rel, const SiftPart *part)
{
	uint64		len;
	char	   *bytes = sift_part_read_section(rel, part, SEC_SCHEMA_DEFAULTS, &len);
	SiftSchemaDefaults *d;
	SiftDefaultsStatus st;

	if (bytes == NULL)
		return NULL;
	st = sift_defaults_decode((const uint8 *) bytes, len, &d);
	pfree(bytes);
	if (st != SIFT_DEFAULTS_OK)
		SIFT_DAMAGE_OTHER_DATA(errmsg("the defaults of a part of sift_table \"%s\" are damaged: %s", RelationGetRelationName(rel), sift_defaults_status_text(st)));
	return d;
}

/* The bytes are one whole plain varlena, its header telling their length: what a part keeps of the numeric an exception holds */
static bool
plain_varlena(const char *s, uint32 len)
{
	if (s == NULL || len < VARHDRSZ_SHORT || (!VARATT_IS_1B(s) && len < VARHDRSZ))
		return false;
	return !VARATT_IS_EXTERNAL(s) && !VARATT_IS_COMPRESSED(s) && VARSIZE_ANY(s) == len;
}

/* A part written before its numeric(p,s) column was widened in place keeps the default as the scaled integer of the old scale, or as the numeric its exception keeps (NaN, an infinity):
 * it is the numeric the catalog has now */
static void
widen_defaults(Relation rel, const SiftF2Store *store, const SiftF2ColMap *m, SiftSchemaDefaults *pd)
{
	for (int i = 0; i < pd->n; i++)
	{
		SiftDefaultVal *e = &pd->e[i];
		int			leaf = e->attnum <= store->natts ? store->att_first[e->attnum] : -1;
		SiftCell	cell = {0};
		Datum		num;

		if (e->isnull || leaf < 0 || m->phys_col[leaf] < 0 || m->phys_kind[leaf] != SIFT_CELL_INT || store->kinds[leaf] != SIFT_CELL_STR ||
			(e->kind != SIFT_DEFAULT_INT && (e->kind != SIFT_DEFAULT_STR || !plain_varlena((const char *) e->s, e->slen))))
			continue;
		num = e->kind == SIFT_DEFAULT_INT ? sift_f2_num64_datum(e->i, m->old_scale[leaf]) : sift_f2_num64_exception_datum((const char *) e->s, e->slen, CurrentMemoryContext);
		sift_f2_cell_of_datum(store, TupleDescAttr(RelationGetDescr(rel), e->attnum - 1), num, CurrentMemoryContext, false, &cell);
		if (e->s != NULL)
			pfree((void *) e->s);
		*e = (SiftDefaultVal) {.attnum = e->attnum,.kind = SIFT_DEFAULT_STR,.s = memcpy(palloc(Max(cell.slen, 1)), cell.s, cell.slen),.slen = cell.slen};
		if (cell.s != DatumGetPointer(num))
			pfree((void *) cell.s);
		pfree(DatumGetPointer(num));
	}
}

/* ERROR when the part was written under another fast default of an attribute than the catalog has now */
static void
defaults_verify(Relation rel, const SiftF2Store *store, const SiftF2ColMap *m, const SiftPart *part)
{
	SiftSchemaDefaults *pd = sift_tbl_f2_part_defaults(rel, part);
	SiftSchemaDefaults none = {0};
	const SiftSchemaDefaults *cat = sift_tbl_extra(store)->defaults;
	int16		bad;

	if (pd == NULL)
		return;
	widen_defaults(rel, store, m, pd);
	if (sift_defaults_check(pd, cat != NULL ? cat : &none, &bad) != SIFT_DEFAULTS_OK)
		SIFT_DAMAGE_OTHER_DATA(errmsg("column %d of sift_table \"%s\" has another fast default or another dropped state than a part was written under", bad, RelationGetRelationName(rel)),
							   errhint("Do not change pg_attribute.attmissingval of a sift_table by hand; a rewrite of the table (VACUUM FULL) makes every part agree again."));
	sift_defaults_free(pd);
}

const SiftColRemap *
sift_tbl_f2_build_col_remap(const SiftF2Store *store, Relation rel, const SiftPart *part, MemoryContext cx)
{
	SiftF2ColMap *m = sift_tbl_f2_build_col_map(store, rel, part, cx);
	SiftColRemap *r;
	int16	   *num64 = NULL;

	if (m == NULL)
		return NULL;
	defaults_verify(rel, store, m, part);
	for (int c = 0; c < m->cur_ncols; c++)
		if (m->phys_col[c] >= 0 && m->phys_kind[c] == SIFT_CELL_INT && store->kinds[c] == SIFT_CELL_STR)
		{
			num64 = num64 != NULL ? num64 : memset(MemoryContextAlloc(cx, sizeof(int16) * m->cur_ncols), -1, sizeof(int16) * m->cur_ncols);
			num64[c] = m->old_scale[c];
		}
	r = MemoryContextAlloc(cx, sizeof(SiftColRemap));
	*r = (SiftColRemap) {.ncols = m->cur_ncols,.phys = m->phys_col,.missing = m->missing_cell,.num64_scale = num64};
	for (int c = 0; c < store->ncols; c++)
		r->incomplete = r->incomplete || (m->phys_col[c] < 0 && sift_f2_leaf_is_path(store, c));
	return r;
}

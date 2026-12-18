/*
 * col/f1/store_ops.c - Format 1 behind the storage seam of the unified engine (core/store/ops.h): its sift_col indexes and sift_table tables are read, never written, as the batches of
 * Sift Aggregate (agg/batch_source.h) through the unit reader (col/f1/reader.h) that decodes their units. The rows of a unit that the tombstones and the snapshot leave go to batches of
 * SIFT_VEC_LEN rows, which may span units; the quals of the operator run over each batch. The optional sub-vtables it hands over are in col/f1_engine/store_ops_ext.c and f1_store_ops_jsonb.c.
 */
/* check-memory: allow-allocs every array here follows the columns of one scan or the rows of one batch, not the rows of the relation */
#include "postgres.h"

#include "access/tableam.h"
#include "access/stratnum.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/float.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "agg/agg.h"
#include "agg/batch_source.h"
#include "col/am.h"
#include "col/col.h"
#include "col/pg.h"
#include "col/source_fold.h"
#include "col/f1/reader.h"
#include "col/f1/store_ops.h"
#include "col/f1/store_src.h"
#include "core/opclass.h"
#include "core/compat.h"
#include "core/errctx.h"
#include "core/float4.h"
#include "core/memtrack.h"
#include "core/store/ops.h"
#include "core/tidbridge.h"
#include "table/f1/rel.h"

/* ---- the leaves a scan decodes as they are stored ---- */

/* the leaf of a key of a document that att names (SIFT_AGG_JLEAF_VATT + the leaf); NULL for an attribute of the index or a virtual one of a key (its type, its text...) */
static const SiftSrcLeaf *
doc_leaf(const SiftSrcLayout *lay, int att)
{
	if (att < SIFT_AGG_JLEAF_VATT || sift_agg_vatt_is_json(att))
		return NULL;
	SIFT_INVARIANT(att - SIFT_AGG_JLEAF_VATT < lay->nleaves, "sift: attribute %d names leaf %d of a layout of %d leaves", att, att - SIFT_AGG_JLEAF_VATT, lay->nleaves);
	return &lay->leaf[att - SIFT_AGG_JLEAF_VATT];
}

/* the leaf of attribute att when it is the only one (the lanes of a wide value, which have no type, are its head's): a scalar of the attribute itself, none for a document, a declared path or a list */
const SiftSrcLeaf *
sift_f1_att_leaf(const SiftSrcLayout *lay, int att)
{
	const SiftSrcLeaf *found = NULL;

	if (att >= SIFT_AGG_JLEAF_VATT)
	{
		found = doc_leaf(lay, att);
		return found != NULL && found->parent < 0 ? found : NULL;
	}
	for (int i = 0; i < lay->nleaves; i++)
	{
		const SiftSrcLeaf *l = &lay->leaf[i];

		if (l->attno != att || l->typid == InvalidOid || l->scope)
			continue;
		if (found != NULL || l->parent >= 0 || l->kind != SCL_SCALAR || l->path != NIL || l->arrhead || l->arrlen != 0 || l->lossy || l->astext)
			return NULL;
		found = l;
	}
	return found;
}

Expr *
sift_f1_att_expr(const SiftSrcLayout *lay, int att)
{
	return att >= 1 && att <= list_length(lay->attexprs) ? list_nth(lay->attexprs, att - 1) : NULL;
}

Oid
sift_f1_att_typid(const SiftSrcLayout *lay, int att)
{
	const Node *e = (const Node *) sift_f1_att_expr(lay, att);
	const SiftSrcLeaf *l = doc_leaf(lay, att);

	if (l != NULL)
		return l->typid;
	return e == NULL ? InvalidOid : getBaseType(exprType(e));
}

AttrNumber
sift_f1_att_heap_column(const SiftSrcLayout *lay, int att)
{
	const Node *e = (const Node *) sift_f1_att_expr(lay, att);

	return e != NULL && IsA(e, Var) ? ((const Var *) e)->varattno : 0;
}

/* a jsonb document is no leaf: it is the Datum of its heap row, which the scan reads for the rows it keeps */
static bool
doc_holds(const SiftSrcLayout *lay, int att)
{
	return att >= 1 && att <= lay->natts && sift_f1_att_typid(lay, att) == JSONBOID && sift_f1_att_heap_column(lay, att) != 0;
}

/* the list of the elements of an array column (`paths = '+tags[] text'`): the leaf of its lengths, which has no path, and the leaves of the elements below it */
static bool
elem_list(const SiftSrcLeaf *l)
{
	return l->parent >= 0 || (l->kind == SCL_ARRAY && l->path == NIL);
}

/* the head of the leaves that keep attribute att whole: a scalar of the attribute itself, which for an array is the image its lengths and the list of its elements come after */
static const SiftSrcLeaf *
datum_head(const SiftSrcLayout *lay, int att)
{
	const SiftSrcLeaf *found = NULL;

	for (int i = 0; i < lay->nleaves; i++)
	{
		const SiftSrcLeaf *l = &lay->leaf[i];

		if (l->attno != att || l->typid == InvalidOid || l->scope || l->arrlen != 0 || elem_list(l))
			continue;
		if (found != NULL || l->kind != SCL_SCALAR || l->path != NIL || l->noimage || l->lossy || l->astext)
			return NULL;
		found = l;
	}
	return found;
}

static bool
is_text_type(Oid typid)
{
	return typid == TEXTOID || typid == VARCHAROID || typid == BPCHAROID || typid == NAMEOID;
}

/* a type whose Datum is made of the leaf as stored: an integer or float by value, a scaled numeric, an enum label, a text from its dictionary, or the image of a wide value */
static bool
datum_by_value(const SiftSrcLeaf *l, Oid typid)
{
	typid = getBaseType(typid);
	if (typid == FLOAT4OID || typid == FLOAT8OID)
		return l->vtype == SCV_F64;
	if (typid == NUMERICOID)
		return l->vtype == SCV_I64;
	if (is_text_type(typid))
		return l->vtype == SCV_CODE;
	if (l->vtype == SCV_I32 && get_typtype(typid) == TYPTYPE_ENUM)
		return true;
	return (typid == BOOLOID || typid == INT2OID || typid == INT4OID || typid == INT8OID || typid == DATEOID || typid == TIMEOID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID ||
			typid == CASHOID) && (l->vtype == SCV_I32 || l->vtype == SCV_I64);
}

static bool
leaf_serves(const SiftSrcLeaf *l, Oid typid, SiftAggClass cls)
{
	if (l->wide || l->arrhead)
		return cls == SAGG_C_DATUM && !l->noimage && l->vtype == SCV_CODE;
	if (cls == SAGG_C_DATUM)
		return datum_by_value(l, typid);
	return cls == SAGG_C_F64 ? l->vtype == SCV_F64 : cls == SAGG_C_TEXT ? l->vtype == SCV_CODE :
		(cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL) && (l->vtype == SCV_I32 || l->vtype == SCV_I64);
}

static const SiftAggClass vec_class[] = {[SVEC_BOOL] = SAGG_C_BOOL,[SVEC_I32] = SAGG_C_I32,[SVEC_I64] = SAGG_C_I64,[SVEC_NUM64] = SAGG_C_I64,[SVEC_F64] = SAGG_C_F64,
	[SVEC_STRVIEW] = SAGG_C_TEXT,[SVEC_DATUM] = SAGG_C_DATUM};

/* ---- what the format tells the planner ---- */

const SiftF1ReaderOps *
sift_f1_reader_of(bool is_table)
{
	return is_table ? &sift_f1_tbl_reader : &sift_f1_idx_reader;
}

static bool
f1_owns_rel(Oid relid, bool is_table)
{
	const char	relkind = get_rel_relkind(relid);

	if (is_table)
		return (relkind == RELKIND_RELATION || relkind == RELKIND_MATVIEW) && sift_f1_tbl_owns(relid);
	return OidIsValid(sift_col_am_oid()) && get_rel_relam(relid) == sift_col_am_oid() &&
		sift_col_index_oid_engine(relid) == SIFT_FORMAT_MAJOR && !sift_col_index_stale(relid);
}

static SiftStoreAtt
describe_att(const SiftSrcLayout *lay, int att)
{
	const SiftSrcLeaf *l = sift_f1_att_leaf(lay, att);
	const Node *e = (const Node *) sift_f1_att_expr(lay, att);
	SiftStoreAtt a = {.attno = att,.typid = sift_f1_att_typid(lay, att),.typmod = e == NULL ? -1 : exprTypmod(e),.vec_type = SVEC_DATUM};

	a.is_jsonb = a.typid == JSONBOID;
	if (a.is_jsonb)
		return a;
	if (l == NULL || l->wide)
	{
		a.is_wide = l != NULL;
		return a;
	}
	switch (l->vtype)
	{
		case SCV_I32:
			a.vec_type = a.typid == BOOLOID ? SVEC_BOOL : SVEC_I32;
			break;
		case SCV_I64:
			a.vec_type = a.typid == NUMERICOID ? SVEC_DATUM : SVEC_I64;
			a.scale = l->scale;
			a.prec = a.typid == NUMERICOID ? 18 : 0;
			break;
		case SCV_F64:
			a.vec_type = SVEC_F64;
			break;
		case SCV_CODE:
			a.vec_type = SVEC_STRVIEW;
			break;
	}
	return a;
}

static Oid
att_opfamily(Oid typid)
{
	const Oid	opc = OidIsValid(typid) ? sift_default_btree_opclass(typid) : InvalidOid;

	return OidIsValid(opc) ? get_opclass_family(opc) : InvalidOid;
}

static uint8
leaf_store(const SiftSrcLeaf *l)
{
	if (l->wide)
		return SIFT_COLS_STR;
	return l->vtype == SCV_F64 ? SIFT_COLS_F8 : l->vtype == SCV_CODE ? SIFT_COLS_STR : SIFT_COLS_INT;
}

static SiftColDef
leaf_def(const SiftSrcLeaf *l)
{
	return (SiftColDef) {.id = l->id,.parent = l->parent,.kind = l->kind == SCL_SCALAR ? SIFT_COLK_SCALAR : SIFT_COLK_GROUP,.store = leaf_store(l),
		.type = OidIsValid(l->typid) ? sift_col_type_of_oid(l->typid) : SIFT_COLT_OTHER,.flags = (l->lossy ? SIFT_COLD_LOSSY : 0) | (l->astext ? SIFT_COLD_ASTEXT : 0),.attno = l->attno,
		.path = l->colpath != NULL ? l->colpath : l->arrhead ? "path" : "",.scale = l->scale};
}

/*
 * The leaves of the layout as the leaf map the planner reads the columns by: an attribute is held by the leaves that name it, in the span from its first leaf to its last (a table keeps the leaves
 * of its declared paths after all its columns), and a scan decodes it when it is the one plain leaf (leaf_class_ok)
 */
static void
leaf_map(Oid relid, const SiftSrcLayout *lay, SiftStoreSchema *out)
{
	SiftColSchema *sc = palloc0(sizeof(SiftColSchema));
	int		   *first = palloc((out->natts + 1) * sizeof(int));
	int		   *span = palloc0((out->natts + 1) * sizeof(int));
	Oid		   *family = palloc0((out->natts + 1) * sizeof(Oid));
	SiftCellKind *kinds = palloc(Max(lay->nleaves, 1) * sizeof(SiftCellKind));

	sc->ncols = lay->nleaves;
	sc->cols = palloc0(Max(lay->nleaves, 1) * sizeof(SiftColDef));
	memset(first, -1, (out->natts + 1) * sizeof(int));
	for (int i = 0; i < lay->nleaves; i++)
	{
		const SiftSrcLeaf *l = &lay->leaf[i];

		sc->cols[i] = leaf_def(l);
		kinds[i] = l->vtype == SCV_F64 ? SIFT_CELL_F8 : l->vtype == SCV_CODE ? SIFT_CELL_STR : SIFT_CELL_INT;
		if (l->attno < 1 || l->attno > out->natts || l->scope)
			continue;
		sc->cols[i].name = get_attname(relid, l->attno, false);
		first[l->attno] = first[l->attno] < 0 ? i : first[l->attno];
		span[l->attno] = i - first[l->attno] + 1;
	}
	for (int a = 1; a <= out->natts; a++)
		family[a] = att_opfamily(out->atts[a - 1].typid);
	out->leaves = sc;
	out->att_first = first;
	out->att_nleaves = span;
	out->att_opfamily = family;
	out->leaf_kinds = kinds;
	out->leaf_hints = palloc0(Max(lay->nleaves, 1));
}

static bool
f1_schema(Oid relid, bool is_table, SiftStoreSchema *out)
{
	const SiftF1Rel r = sift_f1_rel_open(relid, is_table);
	const SiftSrcLayout *lay = sift_f1_reader_of(is_table)->layout(r.rel);

	*out = (SiftStoreSchema) {.natts = lay->natts,.is_table = is_table,.atts = palloc0(lay->natts * sizeof(SiftStoreAtt))};
	for (int a = 1; a <= lay->natts; a++)
	{
		out->atts[a - 1] = describe_att(lay, a);
		out->has_jsonb |= out->atts[a - 1].is_jsonb;
	}
	leaf_map(relid, lay, out);
	sift_f1_rel_close(&r);
	return true;
}

static bool
f1_stats(Oid relid, bool is_table, SiftStoreStats *out)
{
	const SiftF1Rel r = sift_f1_rel_open(relid, is_table);
	SiftSrcStats st;

	sift_f1_reader_of(is_table)->stats(r.rel, &st);
	*out = (SiftStoreStats) {.live_rows = r.heap->rd_rel->reltuples >= 0 ? r.heap->rd_rel->reltuples : st.nrows,
		.stored_bytes = is_table ? table_relation_size(r.heap, MAIN_FORKNUM) : (uint64) st.bytes,.allvis_frac = Min(Max(st.allvisible_frac, 0.0), 1.0),.row_frac = st.row_frac};
	sift_f1_rel_close(&r);
	return true;
}

/* a leaf that kept no value of some rows (a string or a bytea past the limits of its unit) leaves those rows' values in the heap: a scan of the leaf alone would read them as NULL */
static bool
leaf_complete(const SiftF1Rel *r, bool is_table, int att, const SiftSrcLeaf *l)
{
	SiftSrcStats st;

	if (att >= SIFT_AGG_JLEAF_VATT)
		return true;
	sift_f1_reader_of(is_table)->stats(r->rel, &st);
	return !st.ovf[l->id];
}

static bool
f1_leaf_holds(Oid relid, bool is_table, int att, int cls)
{
	const SiftF1Rel r = sift_f1_rel_open(relid, is_table);
	const SiftSrcLayout *lay = sift_f1_reader_of(is_table)->layout(r.rel);
	const SiftSrcLeaf *l = cls == SAGG_C_DATUM ? datum_head(lay, att) : sift_f1_att_leaf(lay, att);
	const bool	holds = (cls == SAGG_C_DATUM && doc_holds(lay, att)) ||
		(l != NULL && leaf_serves(l, sift_f1_att_typid(lay, att), (SiftAggClass) cls) && leaf_complete(&r, is_table, att, l));

	sift_f1_rel_close(&r);
	return holds;
}

/* ---- the batches ---- */

static bool
types_pass(SiftF1Src *s)
{
	for (int t = 0; t < s->ntypes; t++)
		if (s->types[t].key ? !sift_f1_src_filter_key(s, &s->types[t], s->bits) : !sift_f1_src_filter_types(s, &s->lay->leaf[s->types[t].leaf], s->types[t].types, s->bits))
			return false;
	return true;
}

static const SiftStoreOps f1_store_ops;

static bool
unit_next(SiftF1Src *s)
{
	for (;;)
	{
		int			nw;

		MemoryContextReset(s->unit_cx);
		if (f1_store_ops.delta->next(&s->delta) == NULL)
			return false;
		if (s->cube != NULL && s->cube->offer(s->cube->arg, s->rd, s->src, &s->unit))
			continue;
		if (s->unit.nsu > 0)
		{
			s->rd->split(s->src, &s->unit);
			continue;
		}
		if (!sift_f1_src_bridge_unit(s))
			continue;
		nw = (s->unit.nrow + 63) / 64;
		s->bits = (uint64 *) f1_store_ops.delta->changes(s, s->unit.sb);
		s->vet_unit = s->rd->vet_needed(s->src, &s->unit);
		if (!types_pass(s) || !sift_f1_src_text_pass(s))
			continue;
		for (int w = 0; w < nw; w++)
			if (s->bits[w] != 0)
			{
				for (int i = 0; i < s->in.ncols; i++)
					if (s->jkind[i] == SIFT_F1_JSON_TYPE)
						sift_f1_src_read_types(s, i);
					else if (s->jkind[i] == SIFT_F1_JSON_PRESENT)
						sift_f1_src_read_presence(s, i);
				s->units_read++;
				s->rows_read += s->unit.nrow;
				for (int k = 0; k < s->nread; k++)
					s->rd->read(s->src, &s->unit, s->read_leaf[k], &s->read_vec[k]);
				for (int i = 0; i < s->in.ncols; i++)
					if (s->col_mem[i] != NULL)
						sift_f1_member_unit(s->col_mem[i], s->read_vec);
				for (int a = 0; a < s->nelem; a++)
					sift_f1_elems_unit(s->elem[a].elems, s->rd, s->src, &s->unit, s->bits, s->unit_cx);
				s->pos = 0;
				return true;
			}
	}
}

static int
unit_take(SiftF1Src *s, int cap)
{
	const int	nw = (s->unit.nrow + 63) / 64;
	int			k = 0;

	for (int w = s->pos >> 6; w < nw && k < cap; w++)
	{
		uint64		word = s->bits[w];

		if (w == s->pos >> 6)
			word &= ~UINT64CONST(0) << (s->pos & 63);
		for (; word != 0 && k < cap; word &= word - 1)
			s->ords[k++] = w * 64 + pg_rightmost_one_pos64(word);
		if (k == cap)
			break;
	}
	s->pos = k == cap ? (int) s->ords[k - 1] + 1 : s->unit.nrow;
	return k;
}

static void
unreadable(const SiftF1Src *s, const SiftSrcLeaf *l)
{
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("column \"%s\" holds a value the stored form cannot hold", get_attname(s->in.indexoid, l->attno, false)),
					errhint("Run the statement with sift.enable_agg = off.")));
}

static Datum
numeric_datum(const SiftSrcLeaf *l, const SiftSrcVec *v, uint32 r)
{
	return v->ovf != NULL && sift_src_bit(v->ovf, r) ? sift_col_nan_numeric() : sift_col_key_numeric(l->scale, sift_src_int(v->data, l->vtype, r));
}

static Datum
code_datum(SiftF1Src *s, Oid typid, const SiftSrcVec *v, uint32 r, bool image)
{
	char		buf[SIFT_SRC_DICT_ENTRY];
	uint32		len;
	const char *p = sift_srcdict_str(v->dict, ((const uint32 *) v->data)[r], &len, buf);
	NameData   *name;

	if (image)
		return PointerGetDatum(memcpy(MemoryContextAlloc(s->batch_cx, len), p, len));
	if (getBaseType(typid) != NAMEOID)
		return PointerGetDatum(cstring_to_text_with_len(p, len));
	name = MemoryContextAllocZero(s->batch_cx, NAMEDATALEN);
	memcpy(NameStr(*name), p, Min(len, NAMEDATALEN - 1));
	return NameGetDatum(name);
}

static Datum
datum_of(SiftF1Src *s, int i, const SiftSrcVec *v, uint32 r)
{
	const SiftSrcLeaf *l = s->col_leaf[i];
	const Oid	typid = s->in.col[i].typid;

	if (l->vtype == SCV_CODE)
		return code_datum(s, typid, v, r, l->wide || l->arrhead);
	if (typid == NUMERICOID)
		return numeric_datum(l, v, r);
	switch (typid)
	{
		case BOOLOID:
			return BoolGetDatum(sift_src_int(v->data, l->vtype, r) != 0);
		case INT2OID:
			return Int16GetDatum((int16) sift_src_int(v->data, l->vtype, r));
		case INT4OID:
		case DATEOID:
			return Int32GetDatum((int32) sift_src_int(v->data, l->vtype, r));
		case FLOAT4OID:
			return sift_f4_datum(s->in.is_table && v->ovf != NULL && sift_src_bit(v->ovf, r) ? get_float8_nan() : ((const double *) v->data)[r]);
		case FLOAT8OID:
			return Float8GetDatum(s->in.is_table && v->ovf != NULL && sift_src_bit(v->ovf, r) ? get_float8_nan() : ((const double *) v->data)[r]);
		default:
			return get_typtype(typid) == TYPTYPE_ENUM ? ObjectIdGetDatum((Oid) sift_src_int(v->data, l->vtype, r)) : Int64GetDatum(sift_src_int(v->data, l->vtype, r));
	}
}

static void
put_col(SiftF1Src *s, int i, uint32 r, int n)
{
	const SiftSrcVec *v = &s->read_vec[s->col_read[i]];
	const SiftSrcLeaf *l = s->col_leaf[i];
	const bool	datum = s->in.col[i].type == SVEC_DATUM;
	const bool	ovf = v->ovf != NULL && sift_src_bit(v->ovf, r);
	const bool	keyed = ovf && s->jkind[i] != 0;
	const bool	float_nan = ovf && s->in.is_table && (l->typid == FLOAT4OID || l->typid == FLOAT8OID);
	const bool	unheld = (keyed && s->jkind[i] == SIFT_F1_JSON_VALUE) || float_nan;
	const bool	nan = ovf && !keyed && !datum && !float_nan;
	const bool	valid = (v->isnull == NULL || !v->isnull[r] || float_nan) && !keyed && !nan;

	if (s->jkind[i] == SIFT_F1_JSON_NUM_MATCH)
	{ sift_f1_src_put_num_match(s, i, r, n); return; }

	if (nan && !sift_src_nan_leaf(l))
		unreadable(s, l);
	if (valid && s->jkind[i] == SIFT_F1_JSON_VALUE && l->vtype == SCV_F64 && s->in.col[i].type == SVEC_I64)
		return (void) sift_f1_src_put_f8_int(s, i, n, ((const double *) v->data)[r]);
	if (unheld)
	{
		s->unheld[i][n >> 6] |= UINT64CONST(1) << (n & 63);
		s->has_unheld[i] = true;
	}
	s->valid[i][n >> 6] |= (uint64) valid << (n & 63);
	s->nan[i][n >> 6] |= (uint64) nan << (n & 63);
	s->has_nan[i] |= nan;
	switch (s->in.col[i].type)
	{
		case SVEC_BOOL:
			((uint8 *) s->data[i])[n] = valid && sift_src_int(v->data, l->vtype, r) != 0;
			break;
		case SVEC_I32:
			((int32 *) s->data[i])[n] = valid ? (int32) sift_src_int(v->data, l->vtype, r) : 0;
			break;
		case SVEC_I64:
		case SVEC_NUM64:
			((int64 *) s->data[i])[n] = valid ? sift_src_int(v->data, l->vtype, r) : 0;
			break;
		case SVEC_F64:
			((double *) s->data[i])[n] = float_nan ? get_float8_nan() : valid ? ((const double *) v->data)[r] : 0;
			break;
		case SVEC_STRVIEW:
			sift_f1_src_put_strview(s, &((SiftStrView *) s->data[i])[n], v, r, valid);
			break;
		default:
			((Datum *) s->data[i])[n] = valid ? datum_of(s, i, v, r) : (Datum) 0;
			break;
	}
}

static void
put_mask(SiftF1Src *s, int m, uint32 r, int n)
{
	const SiftSrcVec *v = &s->read_vec[s->mask_read[m]];
	const bool	valid = v->isnull == NULL || !v->isnull[r];

	s->mvalid[m][n >> 6] |= (uint64) valid << (n & 63);
	s->mbits[m][n >> 6] |= (uint64) (valid && sift_src_int(v->data, s->mask_leaf[m]->vtype, r) != 0) << (n & 63);
}

static void
batch_start(SiftF1Src *s)
{
	MemoryContextReset(s->batch_cx);
	s->has_raises = false;
	for (int i = 0; i < s->in.ncols; i++)
	{
		memset(s->valid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
		memset(s->nan[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
		s->has_nan[i] = s->has_unheld[i] = false;
		if (s->col_mem[i] != NULL)
			sift_f1_member_batch(s->col_mem[i]);
		if (s->unheld[i] != NULL)
			memset(s->unheld[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
		if (s->raises[i] != NULL)
			memset(s->raises[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
	}
	for (int m = 0; m < s->in.nmasks; m++)
	{
		memset(s->mbits[m], 0, SIFT_VEC_WORDS * sizeof(uint64));
		memset(s->mvalid[m], 0, SIFT_VEC_WORDS * sizeof(uint64));
	}
}

/* up to SIFT_VEC_LEN rows of the relation in the vectors, from as many units as that takes */
static int
batch_fill(SiftF1Src *s)
{
	int			n = 0;

	batch_start(s);
	s->vet_from = -1;
	while (n < SIFT_VEC_LEN && (s->in_unit || (s->in_unit = unit_next(s))))
	{
		const int	cap = SIFT_VEC_LEN - n;
		const int	k = unit_take(s, cap);

		s->rd->tids(s->src, &s->unit, s->ords, k, s->tids);
		for (int j = 0; j < k; j++)
		{
			for (int i = 0; i < s->in.ncols; i++)
				if (s->col_mem[i] != NULL)
					sift_f1_member_put(s->col_mem[i], s->batch_cx, s->ords[j], n + j, s->data[i], s->valid[i], s->raises[i], &s->has_raises);
				else if (s->jkind[i] == SIFT_F1_JSON_TYPE)
					sift_f1_src_put_type(s, i, s->ords[j], n + j);
				else if (s->jkind[i] == SIFT_F1_JSON_PRESENT)
					sift_f1_src_put_presence(s, i, s->ords[j], n + j);
				else if (i != s->score_col && s->col_leaf[i] != NULL)
					put_col(s, i, s->ords[j], n + j);
			for (int m = 0; m < s->in.nmasks; m++)
				put_mask(s, m, s->ords[j], n + j);
			s->tag[n + j] = (uint64) ItemPointerGetBlockNumber(&s->tids[j]) << 16 | ItemPointerGetOffsetNumber(&s->tids[j]);
		}
		n += k;
		s->in_unit = k == cap;
		if (k > 0 && s->vet_unit)
		{
			s->vet_from = n - k;
			break;
		}
		if (n > 0 && s->nelem > 0)
			break;
	}
	for (int i = 0; i < s->in.ncols; i++)
		s->vec[i] = sift_agg_in_vec(&s->in.col[i], s->data[i], s->valid[i], s->has_nan[i] ? s->nan[i] : NULL, (uint16) n, s->typlen[i], s->typbyval[i]);
	return n;
}

static bool
next_batch(SiftF1Src *s, SiftAggBatch *out)
{
	int			n;

	while ((n = batch_fill(s)) > 0)
	{
		const bool	docs_before_quals = s->ndocs > 0 && s->quals != NULL;

		*out = (SiftAggBatch) {.n = (uint16) n,.col = s->vec,.masks = s->masks,.tag = s->tag};
		if (s->bridge != NULL && !sift_f1_src_bridge_narrow(s, out))
			continue;
		if (docs_before_quals)
		{
			if (s->vet_from >= 0 && !sift_f1_src_vet(s, out))
				continue;
			sift_f1_src_fill_docs(s, out);
		}
		if (s->quals != NULL)
		{
			sift_agg_vexpr_cover(s->quals, &s->in, out);
			if (sift_agg_vexpr_filter(s->vctx, s->quals, out, s->mask) == 0)
				continue;
			out->mask = s->mask;
		}
		if (s->tid_range && !sift_f1_src_tid_narrow(s, out))
			continue;
		if (!docs_before_quals && s->vet_from >= 0 && !sift_f1_src_vet(s, out))
			continue;
		sift_f1_src_fill_heap(s, out, !docs_before_quals);
		sift_f1_src_fill_elems(s, out);
		return true;
	}
	return false;
}

/* the decoders of the units report damage against the relation of the scope (core/damage.h): the one the source reads, as its open does */
static bool
f1_next(SiftAggSource *base, SiftAggBatch *out)
{
	SiftF1Src	   *s = (SiftF1Src *) base;
	SiftErrCtx	ctx;
	bool		got;

	sift_errctx_push(&ctx, s->in.indexoid);
	got = next_batch(s, out);
	sift_errctx_pop(&ctx);
	return got;
}

bool
sift_f1_src_fetch(SiftAggSource *base, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	SiftF1Src	   *s = (SiftF1Src *) base;

	if (!sift_f1_src_fetch_row(s, tag))
		return false;
	for (int i = 0; i < n; i++)
		values[i] = slot_getattr(s->fslot, attnos[i], &isnull[i]);
	return true;
}

static void
f1_granules(SiftAggSource *base, SiftAggGranCounts *out)
{
	SiftF1Src	   *s = (SiftF1Src *) base;

	out->read += s->units_read;
	out->pruned_search += s->units_search;
	out->bridge_rows += s->rows_bridge;
	out->rows += s->rows_read;
	out->reread += s->rows_reread;
	s->rd->pruned(s->src, out);
}

static void
f1_close(SiftAggSource *base)
{
	SiftF1Src	   *s = (SiftF1Src *) base;

	f1_store_ops.delta->close(&s->delta);
	if (s->index_fetch != NULL)
		table_index_fetch_end(s->index_fetch);
	if (s->doc_estate != NULL)
		FreeExecutorState(s->doc_estate);
	ExecDropSingleTupleTableSlot(s->fslot);
	sift_f1_rel_close(&s->rels);
	MemoryContextDelete(s->cx);
}

/* ---- the open ---- */

static int
read_slot(SiftF1Src *s, const SiftSrcLeaf *l)
{
	for (int k = 0; k < s->nread; k++)
		if (s->read_leaf[k] == l->id)
			return k;
	s->read_leaf[s->nread] = l->id;
	return s->nread++;
}

static const SiftSrcLeaf *
input_leaf(const SiftF1Src *s, int att, SiftAggClass cls)
{
	const SiftSrcLeaf *l = cls == SAGG_C_DATUM ? datum_head(s->lay, att) : sift_f1_att_leaf(s->lay, att);
	SIFT_INVARIANT(l != NULL && ((att >= SIFT_AGG_JLEAF_VATT && l->vtype == SCV_F64 && cls == SAGG_C_I64) || leaf_serves(l, sift_f1_att_typid(s->lay, att), cls)), "attribute %d of relation %u is not a leaf Format 1 decodes as class %d", att, s->in.indexoid, (int) cls);
	return l;
}

static void
alloc_column(SiftF1Src *s, int i, size_t width)
{
	s->data[i] = palloc_aligned((SIFT_VEC_LEN + SIFT_VEC_PAD) * width, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	s->valid[i] = palloc_aligned(SIFT_VEC_WORDS * sizeof(uint64), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	s->nan[i] = palloc_aligned(SIFT_VEC_WORDS * sizeof(uint64), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
}

static void
bind_doc(SiftF1Src *s, int i)
{
	SiftAggInCol *c = &s->in.col[i];

	SIFT_INVARIANT(doc_holds(s->lay, c->attno), "attribute %d of relation %u is not a jsonb document Format 1 reads from the heap row", c->attno, s->in.indexoid);
	c->typid = JSONBOID;
	get_typlenbyval(c->typid, &s->typlen[i], &s->typbyval[i]);
	s->doc_col[s->ndocs] = i;
	s->doc_att[s->ndocs++] = sift_f1_att_heap_column(s->lay, c->attno);
	alloc_column(s, i, sizeof(Datum));
}

/* the JSON type of a key of a document (SIFT_AGG_JTYPE_VATT + the leaf of the key) and whether a document has the key (SIFT_AGG_JPRES_VATT + the leaf) are columns of the input of their own */
static void
bind_type(SiftF1Src *s, int i)
{
	const bool	present = sift_agg_vatt_is_presence(s->in.col[i].attno);
	SiftSrcStats st;

	SIFT_INVARIANT(sift_agg_vatt_is_type(s->in.col[i].attno) && s->in.col[i].type == (present ? SVEC_I64 : SVEC_STRVIEW), "attribute %d of relation %u is not the JSON type of a key of a document",
				   s->in.col[i].attno, s->in.indexoid);
	s->jkind[i] = present ? SIFT_F1_JSON_PRESENT : SIFT_F1_JSON_TYPE;
	s->jleaf[i] = &s->lay->leaf[sift_agg_vatt_leaf(s->in.col[i].attno)];
	if (present)
	{
		s->rd->stats(s->rels.rel, &st);
		s->jrootless[i] = st.rootless[s->jleaf[i]->id] > 0;
	}
	alloc_column(s, i, present ? sizeof(int64) : sizeof(SiftStrView));
}

static void
bind_member(SiftF1Src *s, int i)
{
	const SiftAggInCol *c = &s->in.col[i];
	SiftF1Member *m = sift_f1_member_new(s->cx, s->lay, c->attno - SIFT_AGG_JLEAF_VATT, c->path, c->typid, c->numeric_match, c->jsonb_cast);

	for (int part = 0; part < 3; part++)
		sift_f1_member_bind(m, part, read_slot(s, &s->lay->leaf[sift_f1_member_leaf(m, part)]));
	s->col_mem[i] = m;
	s->mem_att[i] = s->lay->leaf[sift_f1_member_leaf(m, 0)].attno;
	alloc_column(s, i, sift_f1_member_text(m) ? sizeof(SiftStrView) : sizeof(int64));
	s->raises[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
}

static void
bind_column(SiftF1Src *s, int i)
{
	SiftAggInCol *c = &s->in.col[i];
	const bool	held = sift_agg_vatt_is_held(c->attno);
	const int	att = held ? SIFT_AGG_JLEAF_VATT + sift_agg_vatt_leaf(c->attno) : c->attno;
	const SiftSrcLeaf *l;
	size_t		width;

	if (c->path != NIL && s->lay->leaf[c->attno - SIFT_AGG_JLEAF_VATT].parent >= 0)
		return bind_member(s, i);
	if (c->type == SVEC_DATUM && getBaseType(c->typid) == JSONBOID)
		return bind_doc(s, i);
	if (sift_agg_vatt_is_json(c->attno) && !held)
		return bind_type(s, i);
	l = sift_f1_src_json_leaf(s, c, att);
	if (l == NULL)
		l = sift_agg_attno_found(c->attno) >= 0 ? sift_f1_found_leaf(s->rels.rel, s->lay, c->attno) : input_leaf(s, att, vec_class[c->type]);
	width = c->type == SVEC_STRVIEW ? sizeof(SiftStrView) : c->type == SVEC_I32 ? sizeof(int32) : c->type == SVEC_BOOL ? 1 : sizeof(int64);
	SIFT_INVARIANT(c->type != SVEC_NUM64 || l->scale == c->scale, "numeric attribute %d of relation %u is stored at scale %d, not %d", c->attno, s->in.indexoid, l->scale, c->scale);
	if (c->type == SVEC_DATUM)
	{
		c->typid = sift_f1_att_typid(s->lay, c->attno);
		get_typlenbyval(c->typid, &s->typlen[i], &s->typbyval[i]);
	}
	s->col_leaf[i] = l;
	s->col_read[i] = read_slot(s, l);
	alloc_column(s, i, width);
	if (c->numeric_match != NULL)
	{ s->jkind[i] = SIFT_F1_JSON_NUM_MATCH; s->unheld[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64)); }
	else if (held)
		s->jkind[i] = SIFT_F1_JSON_HELD;
	else if (att >= SIFT_AGG_JLEAF_VATT)
	{
		s->jkind[i] = SIFT_F1_JSON_VALUE;
		s->unheld[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		s->raises[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
	}
	else if (s->in.is_table && (l->typid == FLOAT4OID || l->typid == FLOAT8OID))
		s->unheld[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
}

static void
bind_score(SiftF1Src *s, int i)
{
	SIFT_INVARIANT(s->bridge != NULL && s->in.col[i].type == SVEC_F64, "relation %u was asked for scores of a scan without a text bridge", s->in.indexoid);
	s->score_col = i;
	alloc_column(s, i, sizeof(double));
}

static void
bind_columns(SiftF1Src *s)
{
	s->score_col = -1;
	for (int i = 0; i < s->in.ncols; i++)
		if (s->in.col[i].attno == SIFT_AGG_SCORE_ATTNO)
			bind_score(s, i);
		else
			bind_column(s, i);
	for (int m = 0; m < s->in.nmasks; m++)
	{
		SIFT_INVARIANT(s->in.mask[m].key == NULL, "a source of relation %u was asked for the keys of a document", s->in.indexoid);
		s->mask_leaf[m] = input_leaf(s, s->in.mask[m].attno, SAGG_C_BOOL);
		s->mask_read[m] = read_slot(s, s->mask_leaf[m]);
		s->mbits[m] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		s->mvalid[m] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		s->masks[m] = (SiftVexprMaskIn) {.bits = s->mbits[m],.valid = s->mvalid[m]};
	}
}

static void
bind_elems(SiftF1Src *s, const SiftF1ElemSpec *spec, int n)
{
	s->nelem = n;
	for (int a = 0; a < n; a++)
	{
		SiftF1SrcElems *e = &s->elem[a];

		e->elems = sift_f1_elems_new(s->cx, &spec[a], s->lay);
		e->group = read_slot(s, &s->lay->leaf[spec[a].group_leaf]);
		e->nchild = spec[a].nchild;
		for (int c = 0; c < spec[a].nchild; c++)
			e->child[c] = read_slot(s, &s->lay->leaf[spec[a].child_leaf[c]]);
	}
}

typedef struct SrcKeys
{
	const SiftF1Src *s;
	SiftSrcBound bound[SIFT_SRC_MAX_BOUNDS];
	int			nbound;
} SrcKeys;

/* The keys of leaf the bounds of the quals admit (SiftColLeafKeys): those of its integer bounds, the conjuncts the units are pruned by */
static bool
bound_keys(int leaf, const void *arg, int64 *lo, int64 *hi, bool *null)
{
	const SrcKeys *k = arg;
	bool		found = false;

	*lo = PG_INT64_MIN;
	*hi = PG_INT64_MAX;
	*null = false;
	for (int i = 0; i < k->nbound; i++)
	{
		const SiftSrcLeaf *l = k->s->col_leaf[k->bound[i].slot];

		if (l == NULL || l->id != leaf || l->wide || (l->vtype != SCV_I32 && l->vtype != SCV_I64))
			continue;
		*lo = k->bound[i].has_lo ? Max(*lo, k->bound[i].lo) : *lo;
		*hi = k->bound[i].has_hi ? Min(*hi, k->bound[i].hi) : *hi;
		found = true;
	}
	return found;
}

/* The reader of the source: an index read by the statement alone opens only the partitions of its key_cut the bounds of the quals may find rows in, a worker the directory of its leader */
void *
sift_f1_open_reader(SiftF1Src *s, const SiftF1Range *range)
{
	SrcKeys		k = {.s = s};
	SiftKeyRange keys;

	if (s->in.is_table)
		return s->rd->open(s->rels.heap, NULL, s->snap, s->cx, range ? range->view : NULL);
	k.nbound = s->quals != NULL && range == NULL ? sift_srcfold_bounds(s->quals, k.bound) : 0;
	return sift_f1_idx_open_keys(s->rels.heap, s->rels.rel, s->snap, s->cx, range ? range->view : NULL,
								 k.nbound > 0 && sift_col_key_range_by(s->rels.rel, bound_keys, &k, &keys) ? &keys : NULL);
}

SiftAggSource *
sift_f1_source_open(MemoryContext parent, Snapshot snap, const SiftAggInput *in, const SiftAggVexpr *quals, const SiftF1Scan *scan)
{
	const SiftF1Scan none = {0};
	const SiftF1Range *range;
	MemoryContext cx = sift_mem_allocset_create(parent, "sift f1 source");
	SiftF1Src	   *s = MemoryContextAllocZero(cx, sizeof(SiftF1Src));
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftErrCtx	ctx;

	sift_errctx_push(&ctx, in->indexoid);
	scan = scan != NULL ? scan : &none;
	range = scan->range;
	s->cx = cx;
	s->unit_cx = sift_mem_allocset_create(cx, "sift f1 source unit");
	s->batch_cx = sift_mem_allocset_create(cx, "sift f1 source batch");
	s->in = *in;
	s->snap = snap;
	s->cube = scan->cube;
	s->tid_range = scan->tid_range;
	s->tid_lo = scan->tid_lo;
	s->tid_hi = scan->tid_hi;
	s->rels = sift_f1_rel_open(in->indexoid, in->is_table);
	sift_f1_src_bridge_begin(s, scan->bridge);
	s->rd = sift_f1_reader_of(in->is_table);
	s->lay = s->rd->layout(in->is_table ? s->rels.heap : s->rels.rel);
	bind_columns(s);
	bind_elems(s, scan->elem, scan->nelem);
	if (quals != NULL)
		s->quals = sift_agg_vexpr_dup(cx, quals);
	s->delta = (SiftDeltaReader) {.snapshot = snap, .source = s};
	f1_store_ops.delta->open(&s->delta, range);
	s->view = range ? range->view : NULL;
	if (s->cube != NULL && s->rd->super != NULL)
		s->rd->super(s->src, true);
	s->fslot = table_slot_create(s->rels.heap, NULL);
	if (!in->is_table)
		s->index_fetch = sift_table_index_fetch_begin(s->rels.heap);
	s->vctx = sift_vexpr_ctx_new(cx);
	if (scan->keep != NULL)
		s->rd->select(s->src, scan->keep);
	else if (s->tid_range)
		s->rd->select(s->src, sift_f1_src_tid_pages(s));
	sift_f1_src_bind_tests(s, scan);
	if (scan->elems != NULL && s->rd->elems != NULL)
		s->rd->elems(s->src, scan->elems);
	sift_f1_src_prune_begin(s, scan);
	sift_errctx_pop(&ctx);
	MemoryContextSwitchTo(old);
	s->base = (SiftAggSource) {.next = f1_next,.fetch = sift_f1_src_fetch,.close = f1_close,.granules = f1_granules,.raise = sift_f1_src_raise};
	return &s->base;
}

static SiftAggSource *
f1_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted)
{
	SIFT_INVARIANT(!sorted, "Format 1 sorts nothing: a sorted source of relation %u was asked for", in->indexoid);
	return sift_f1_source_open(estate->es_query_cxt, estate->es_snapshot, in, quals, NULL);
}

static const SiftStoreOps f1_store_ops = {
	.delta = &sift_f1_delta_ops,
	.name = "f1",
	.owns_rel = f1_owns_rel,
	.schema = f1_schema,
	.stats = f1_stats,
	.card_view = sift_f1_card_view,
	.card_leaf = sift_f1_card_leaf,
	.open = f1_open,
	.leaf_holds = f1_leaf_holds,
	.zone = &sift_f1_zone_ops,
	.dict = &sift_f1_dict_ops,
	.par = &sift_f1_par_ops,
	.order = &f1_order_ops,
	.preagg = &f1_preagg_ops,
	.jsonb = &f1_jsonb_ops,
	.hybrid = &f1_hybrid_ops,
	.conn = &sift_f1_conn_ops,
	.scope = &sift_f1_scope_ops
};

void
sift_f1_store_ops_init(void)
{
	sift_store_ops_register(&f1_store_ops);
}

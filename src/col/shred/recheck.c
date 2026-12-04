/*
 * col/shred/recheck.c - the walk of a row that holds a value a typed leaf cannot store, read as the SQL of the query reads it
 *. The shredder keeps such a value as an overflow slot; here it is turned into the value the expression
 * gives (the text of a scalar through the input function of the leaf's type), into NULL (a key of an array or scalar is NULL), or into
 * the error SQL raises for it, which is kept to be raised when the row reaches the expression.
 */
#include "core/host.h"

#include "catalog/pg_type.h"
#include "fmgr.h"
#include "nodes/miscnodes.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/jsonb.h"
#include "utils/memutils.h"
#include "utils/numeric.h"

#include "col/shred/pg.h"

static Oid
input_function(SiftShredType t)
{
	switch (t)
	{
		case SIFT_SHRED_BOOL:
			return F_BOOLIN;
		case SIFT_SHRED_INT2:
			return F_INT2IN;
		case SIFT_SHRED_INT4:
			return F_INT4IN;
		case SIFT_SHRED_INT8:
			return F_INT8IN;
		case SIFT_SHRED_FLOAT4:
			return F_FLOAT4IN;
		case SIFT_SHRED_FLOAT8:
			return F_FLOAT8IN;
		default:
			return InvalidOid;
	}
}

SiftShredRecheck *
sift_shred_recheck_create(MemoryContext mcxt, const SiftShredSpec *spec)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftShredRecheck *rc = palloc0(sizeof(SiftShredRecheck));

	rc->spec = spec;
	rc->err_cx = AllocSetContextCreate(mcxt, "sift shred recheck errors", ALLOCSET_SMALL_SIZES);
	rc->col = palloc0(Max(spec->ncols, 1));
	rc->grp = palloc0(Max(spec->ngroups, 1));
	rc->in = palloc0(Max(spec->ncols, 1) * sizeof(FmgrInfo));
	for (int c = 0; c < spec->ncols; c++)
		if (OidIsValid(input_function(spec->cols[c].type)))
			fmgr_info(input_function(spec->cols[c].type), &rc->in[c]);
	MemoryContextSwitchTo(old);
	return rc;
}

void
sift_shred_recheck_begin(SiftShredRecheck *rc)
{
	MemoryContextReset(rc->err_cx);
	rc->err = NULL;
	rc->poison_grp = -1;
}

/* the first error of a document is the one SQL raises (the walk is in document order) */
static void
keep_error(SiftShredRecheck *rc, ErrorData *err)
{
	if (rc->err == NULL)
		rc->err = err;
}

/* an error SQL raises for the value, kept */
static void
save_error(SiftShredRecheck *rc, int sqlstate, const char *msg, const char *arg1, const char *arg2)
{
	ErrorSaveContext esc = {T_ErrorSaveContext};
	MemoryContext old = MemoryContextSwitchTo(rc->err_cx);

	esc.details_wanted = true;
	errsave((Node *) &esc, (errcode(sqlstate), errmsg(msg, arg1, arg2)));
	keep_error(rc, esc.error_data);
	MemoryContextSwitchTo(old);
}

/* the text of a scalar or container the way `->>` and a record column give it; NULL for a JSON null */
static char *
value_text(const JsonbValue *v)
{
	switch (v->type)
	{
		case jbvString:
			return pnstrdup(v->val.string.val, v->val.string.len);
		case jbvNumeric:
			return DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(v->val.numeric)));
		case jbvBool:
			return pstrdup(v->val.boolean ? "true" : "false");
		case jbvBinary:
			return JsonbToCString(NULL, v->val.binary.data, v->val.binary.len);
		default:
			return NULL;
	}
}

/* the value of the leaf's type the text gives; false when the input function raises (kept) */
static bool
convert(SiftShred *sh, SiftShredRecheck *rc, int col, char *text)
{
	SiftShredType type = rc->spec->cols[col].type;
	ErrorSaveContext esc = {T_ErrorSaveContext};
	MemoryContext old = MemoryContextSwitchTo(rc->err_cx);
	bool		ok;
	Datum		d;

	esc.details_wanted = true;
	ok = InputFunctionCallSafe(&rc->in[col], text, InvalidOid, -1, (Node *) &esc, &d);
	MemoryContextSwitchTo(old);
	pfree(text);
	if (!ok)
	{
		keep_error(rc, esc.error_data);
		if (rc->spec->cols[col].group >= 0 && rc->grp[rc->spec->cols[col].group] == SRG_RECORDSET)
			rc->poison_grp = rc->spec->cols[col].group;
		return false;
	}
	switch (type)
	{
		case SIFT_SHRED_BOOL:
			sift_shred_value_i64(sh, DatumGetBool(d));
			return true;
		case SIFT_SHRED_INT2:
			sift_shred_value_i64(sh, DatumGetInt16(d));
			return true;
		case SIFT_SHRED_INT4:
			sift_shred_value_i64(sh, DatumGetInt32(d));
			return true;
		case SIFT_SHRED_INT8:
			sift_shred_value_i64(sh, DatumGetInt64(d));
			return true;
		default:
			{
				double		f = type == SIFT_SHRED_FLOAT4 ? (double) DatumGetFloat4(d) : DatumGetFloat8(d);

				/* a leaf never holds -0 (the accumulators do not): it is stored as 0, equal to it, which differs only in the sign a result that is all zeros prints */
				if (f == 0)
					f = 0;
				sift_shred_value_f64(sh, f);
				return true;
			}
	}
}

/* Room for one more member: the capacity changes after the array has grown */
static void
member_room(SiftShredRecheck *rc)
{
	const int	cap = Max(8, rc->memcap * 2);

	if (rc->nmem < rc->memcap)
		return;
	SIFT_REGROW(rc->mem, (Size) cap * sizeof(SiftRecheckMember));
	rc->memcap = cap;
}

void
sift_shred_recheck_member(SiftShredRecheck *rc, int col, const char *key, Oid cast)
{
	MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(rc->col));
	SiftRecheckMember *m;

	member_room(rc);
	m = &rc->mem[rc->nmem++];
	m->col = col;
	m->key = pstrdup(key);
	m->keylen = strlen(key);
	m->cast = cast;
	rc->col[col] = SRC_MEMBER;
	MemoryContextSwitchTo(old);
}

void
sift_shred_recheck_haskey(SiftShredRecheck *rc, int col, const char *key)
{
	MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(rc->col));
	SiftRecheckMember *m;

	member_room(rc);
	m = &rc->mem[rc->nmem++];
	m->col = col;
	m->key = pstrdup(key);
	m->keylen = strlen(key);
	m->cast = InvalidOid;
	MemoryContextSwitchTo(old);
}

/* a document that is no object says, for each key tested with ?, whether it has it: a string equal to the key, an array holding that string */
static void
root_has_keys(SiftShred *sh, const JsonbValue *v, const SiftShredRecheck *rc)
{
	for (int i = 0; i < rc->nmem; i++)
	{
		const SiftRecheckMember *m = &rc->mem[i];
		bool		has = false;

		if (m->cast != InvalidOid)
			continue;
		if (v->type == jbvString)
			has = v->val.string.len == m->keylen && memcmp(v->val.string.val, m->key, m->keylen) == 0;
		else if (v->type == jbvBinary && JsonContainerIsArray(v->val.binary.data))
		{
			JsonbIterator *it = JsonbIteratorInit(v->val.binary.data);
			JsonbValue	e;
			JsonbIteratorToken tok;

			while (!has && (tok = JsonbIteratorNext(&it, &e, true)) != WJB_DONE)
				has = tok == WJB_ELEM && e.type == jbvString && e.val.string.len == m->keylen && memcmp(e.val.string.val, m->key, m->keylen) == 0;
			while (tok != WJB_DONE && (tok = JsonbIteratorNext(&it, &e, true)) != WJB_DONE)
				;
		}
		if (has)
			sift_shred_root_has(sh, m->key, m->keylen);
	}
}

/* the type a jsonb cast to the leaf's number type gives */
static Oid
leaf_type(SiftShredType t)
{
	switch (t)
	{
		case SIFT_SHRED_INT2:
			return INT2OID;
		case SIFT_SHRED_INT4:
			return INT4OID;
		case SIFT_SHRED_INT8:
			return INT8OID;
		case SIFT_SHRED_FLOAT4:
			return FLOAT4OID;
		default:
			return FLOAT8OID;
	}
}

/* the error of a cast of a jsonb value that is no number: its type is named as jsonb_int4, jsonb_int8 and jsonb_float8 name it */
static void
cast_error(SiftShredRecheck *rc, const JsonbValue *v, Oid to)
{
	const char *type = v->type == jbvString ? "string" : v->type == jbvBool ? "boolean" : v->type == jbvNull ? "null" :
		JsonContainerIsArray(v->val.binary.data) ? "array" : "object";

	save_error(rc, ERRCODE_INVALID_PARAMETER_VALUE, "cannot cast jsonb %s to type %s", type, format_type_be(to));
}

/* a jsonb number cast to type to, as numeric_int2/int4/int8 (rounded: 3.0 and 1e2 are integers) and numeric_float4/float8 give it */
static bool
cast_number(SiftShred *sh, SiftShredRecheck *rc, int col, Numeric n, Oid to)
{
	bool		err = false;
	int64		i;

	if (to == FLOAT4OID || to == FLOAT8OID)
		return convert(sh, rc, col, DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(n))));
	i = sift_numeric_int8(n, &err);
	if (err || (to == INT4OID && i != (int32) i) || (to == INT2OID && i != (int16) i))
	{
		save_error(rc, ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE, "%s out of range", format_type_be(to), NULL);
		return false;
	}
	if (rc->spec->cols[col].type == SIFT_SHRED_FLOAT4 || rc->spec->cols[col].type == SIFT_SHRED_FLOAT8)
		sift_shred_value_f64(sh, (double) i);
	else
		sift_shred_value_i64(sh, i);
	return true;
}

/* a value where a leaf is declared, read as the query's expression reads it */
static bool
recheck_leaf(SiftShred *sh, const JsonbValue *v, SiftShredRecheck *rc, int col)
{
	char	   *text;

	if (rc->col[col] == SRC_JSONCAST)
	{
		if (v->type == jbvNumeric)
			return cast_number(sh, rc, col, v->val.numeric, leaf_type(rc->spec->cols[col].type));
		if (v->type != jbvNull || SIFT_JSON_NULL_CAST_RAISES)
			cast_error(rc, v, leaf_type(rc->spec->cols[col].type));
		return false;
	}
	if (rc->col[col] == SRC_MEMBER)
	{
		for (int i = 0; i < rc->nmem; i++)
			if (rc->mem[i].col == col && rc->mem[i].keylen == rc->keylen && memcmp(rc->mem[i].key, rc->key, rc->keylen) == 0)
			{
				if (v->type == jbvNumeric)
					return cast_number(sh, rc, col, v->val.numeric, rc->mem[i].cast);
				if (v->type != jbvNull || SIFT_JSON_NULL_CAST_RAISES)
					cast_error(rc, v, rc->mem[i].cast);
				return false;
			}
		return false;
	}
	if (rc->col[col] != SRC_TEXTIO || v->type == jbvNull)
		return false;
	text = value_text(v);
	if (!SIFT_SHRED_IS_TEXTUAL(rc->spec->cols[col].type))
		return convert(sh, rc, col, text);
	sh->any_length = true;
	sift_shred_string(sh, text, strlen(text));
	pfree(text);
	sh->any_length = false;
	return true;
}

bool
sift_shred_recheck_value(SiftShred *sh, const JsonbValue *v, SiftShredRecheck *rc)
{
	bool		arr = v->type == jbvBinary && JsonContainerIsArray(v->val.binary.data);
	bool		obj = v->type == jbvBinary && !arr;
	int			id = 0;

	switch (sift_shred_target(sh, &id))
	{
		case SIFT_SHRED_T_LEAF:
			return recheck_leaf(sh, v, rc, id);
		case SIFT_SHRED_T_OBJECT:
			/* a document that is no object: a key of it is NULL, as for `->` and a record column, but for the keys tested with ?, which a string or an array can have */
			if (sift_shred_at_root(sh) && (arr || v->type != jbvBinary))
			{
				if (rc->nmem > 0)
					root_has_keys(sh, v, rc);
				return true;
			}
			if (!arr)
				return false;
			sift_shred_null(sh);
			return true;
		case SIFT_SHRED_T_ELEM:
			if (obj)
				return false;
			if (rc->grp[id] == SRG_RECORDSET)
			{
				save_error(rc, ERRCODE_INVALID_PARAMETER_VALUE, "argument of %s must be an array of objects", "jsonb_to_recordset", NULL);
				rc->poison_grp = id;
			}
			sift_shred_null(sh);
			return true;
		case SIFT_SHRED_T_LIST:
			if (arr || rc->grp[id] != SRG_RECORDSET)
				return false;
			save_error(rc, ERRCODE_INVALID_PARAMETER_VALUE, "cannot call %s on a non-array", "jsonb_to_recordset", NULL);
			if (v->type != jbvNull)
				return false;
			sift_shred_bool(sh, false);
			return true;
		default:
			return false;
	}
}

void
sift_shred_recheck_settle(SiftShred *sh, SiftShredRecheck *rc)
{
	if (rc->poison_grp >= 0)
	{
		sift_shred_poison(sh);
		rc->poison_grp = -1;
	}
}

/*
 * col/shred/pg.c - walks a jsonb for the shredder (docs/COL-SHRED.md). The iterator keeps one frame per level and never builds
 * the document; a container no declared path reaches is not entered (skipNested), an object is left as soon as its last
 * declared key was seen, and a wide object is searched key by key.
 */
#include "core/host.h"

#include <math.h>

#include "catalog/pg_type.h"
#include "fmgr.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/fmgrprotos.h"
#include "utils/jsonb.h"
#include "utils/numeric.h"

#include "col/shred/pg.h"
#include "col/api/rel.h"
#include "core/compat.h"
#include "core/par/arena.h"

/* An object with more than this many members per declared key is searched by key, else walked */
#define LOOKUP_RATIO 3

static void walk_value(SiftShred *sh, JsonbValue *v, SiftShredRecheck *rc);

/* A wide object with few declared keys: one binary search per key beats walking every member */
static void
lookup_members(SiftShred *sh, JsonbContainer *c, int nkeys, SiftShredRecheck *rc)
{
	for (int i = 0; i < nkeys; i++)
	{
		int			len;
		const char *key = sift_shred_object_key(sh, i, &len);
		JsonbValue	v;

		CHECK_FOR_INTERRUPTS();
		if (getKeyJsonValueFromContainer(c, key, len, &v) == NULL)
			continue;
		sift_shred_key(sh, key, len);
		if (rc != NULL)
		{
			rc->key = key;
			rc->keylen = len;
		}
		walk_value(sh, &v, rc);
	}
}

static void
walk_object(SiftShred *sh, JsonbContainer *c, SiftShredRecheck *rc)
{
	int			nkeys = sift_shred_object_keys(sh);
	JsonbIterator *it;
	JsonbValue	k,
				v;

	if (nkeys > 0 && JsonContainerSize(c) > LOOKUP_RATIO * nkeys)
	{
		lookup_members(sh, c, nkeys, rc);
		return;
	}
	it = JsonbIteratorInit(c);
	JsonbIteratorNext(&it, &v, true);	/* WJB_BEGIN_OBJECT */
	while (JsonbIteratorNext(&it, &k, true) == WJB_KEY)
	{
		SiftShredKey act = sift_shred_key(sh, k.val.string.val, k.val.string.len);

		CHECK_FOR_INTERRUPTS();
		JsonbIteratorNext(&it, &v, true);	/* WJB_VALUE */
		if (act == SIFT_SHRED_SKIP)
			continue;
		if (rc != NULL)
		{
			rc->key = k.val.string.val;
			rc->keylen = k.val.string.len;
		}
		walk_value(sh, &v, rc);
		if (act == SIFT_SHRED_STOP)
		{
			pfree(it);
			return;
		}
	}
}

static void
walk_array(SiftShred *sh, JsonbContainer *c, SiftShredRecheck *rc)
{
	JsonbIterator *it = JsonbIteratorInit(c);
	JsonbValue	v;

	JsonbIteratorNext(&it, &v, true);	/* WJB_BEGIN_ARRAY */
	while (JsonbIteratorNext(&it, &v, true) == WJB_ELEM)
	{
		CHECK_FOR_INTERRUPTS();
		walk_value(sh, &v, rc);
		if (sift_shred_full(sh))
		{
			pfree(it);
			return;
		}
	}
}

static bool
numeric_fast_float(Datum value, int scale, bool f4, double *out)
{
	static const double powers[] = {1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15};
	int64		v;

	if (scale > (f4 ? 10 : 15) || !sift_col_numeric_key_exact(scale, value, &v))
		return false;
	if (f4)
	{
		if (v < -16777216 || v > 16777216)
			return false;
		*out = (float) v / (float) powers[scale];
	}
	else
	{
		if (v < -INT64CONST(1000000000000000) || v > INT64CONST(1000000000000000))
			return false;
		*out = (double) v / powers[scale];
	}
	return true;
}

static void
walk_number(SiftShred *sh, Numeric num)
{
	Datum		value = NumericGetDatum(num);
	int			col;
	SiftShredType type;
	int			scale;
	int64		i;
	double		f;

	if (sift_shred_target(sh, &col) != SIFT_SHRED_T_LEAF)
	{
		sift_shred_number(sh, NULL, 0);
		return;
	}
	type = sh->spec->cols[col].type;
	scale = type >= SIFT_SHRED_INT2 && type <= SIFT_SHRED_FLOAT8 ? DatumGetInt32(DirectFunctionCall1(numeric_scale, value)) : 0;
	if (type >= SIFT_SHRED_INT2 && type <= SIFT_SHRED_INT8)
	{
		if (scale != 0)
			sift_shred_number(sh, NULL, 0);
		else if (!sift_col_numeric_key_exact(0, value, &i))
			sift_shred_number_range(sh);
		else
			sift_shred_number_i64(sh, i);
	}
	else if ((type == SIFT_SHRED_FLOAT4 || type == SIFT_SHRED_FLOAT8) && numeric_fast_float(value, scale, type == SIFT_SHRED_FLOAT4, &f))
		sift_shred_value_f64(sh, f);
	else if (type == SIFT_SHRED_FLOAT8)
	{
		f = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, value));

		if (!isfinite(f) || (sift_f8_exact_int(f) && !sift_col_numeric_key_exact(0, value, &i)))
			sift_shred_number_range(sh);
		else
			sift_shred_value_f64(sh, f == 0 ? 0.0 : f);
	}
	else if (type == SIFT_SHRED_FLOAT4 && sift_col_numeric_key_exact(0, value, &i))
		sift_shred_value_f64(sh, (float4) i);
	else if (type == SIFT_SHRED_FLOAT4 || type == SIFT_SHRED_ASTEXT)
	{
		char	   *text = DatumGetCString(DirectFunctionCall1(numeric_out, value));

		sift_shred_number(sh, text, strlen(text));
		pfree(text);
	}
	else
		sift_shred_number(sh, NULL, 0);
}

/* The value the one entry of a raw scalar's root says it has lies within the avail bytes of body: a string or a numeric varlena no longer than its entry */
static bool
held_scalar_fits(const char *body, uint32 avail, JEntry je)
{
	const uint32 elen = JBE_OFFLENFLD(je);
	varattrib_4b w = {0};
	uint32		nsz;

	if (JBE_ISNULL(je) || JBE_ISBOOL(je))
		return true;
	if (elen > avail || !(JBE_ISSTRING(je) || JBE_ISNUMERIC(je)))
		return false;
	if (JBE_ISSTRING(je))
		return true;
	if (elen < 1)
		return false;
	memcpy(&w, body, Min(elen, VARHDRSZ));
	if (VARATT_IS_1B_E(&w) || (!VARATT_IS_1B(&w) && elen < VARHDRSZ))
		return false;
	nsz = VARATT_IS_1B(&w) ? VARSIZE_1B(&w) : VARSIZE_4B(&w);
	return nsz >= (VARATT_IS_1B(&w) ? VARHDRSZ_SHORT : VARHDRSZ) && nsz <= elen;
}

/*
 * A stored payload is the varlena sift_shred_pay_jsonb made: its 4-byte header says its length, and a root container follows. A container JsonbExtractScalar
 * reads past its header is a raw scalar: an array of one element, not an object, whose entry and value lie within the payload.
 */
static bool
held_payload_ok(const char *payload, uint32 len)
{
	const uint32 head = VARHDRSZ + sizeof(uint32) + sizeof(JEntry);
	uint32		hdr,
				root;
	JEntry		je;

	if (len < VARHDRSZ + sizeof(uint32) || len > MaxAllocSize)
		return false;
	memcpy(&hdr, payload, sizeof(hdr));
	if (!VARATT_IS_4B_U(&hdr) || VARSIZE_4B(&hdr) != len)
		return false;
	memcpy(&root, payload + VARHDRSZ, sizeof(root));
	if (!(root & JB_FSCALAR))
		return true;
	if ((root & (JB_FARRAY | JB_FOBJECT)) != JB_FARRAY || (root & JB_CMASK) != 1 || len < head)
		return false;
	memcpy(&je, payload + VARHDRSZ + sizeof(uint32), sizeof(je));
	return held_scalar_fits(payload + head, len - head, je);
}

bool
sift_shred_held_int(const char *payload, uint32 len, int64 *out)
{
	Jsonb	   *jb;
	JsonbValue	v;
	bool		held;

	if (payload == NULL)
		return false;
	if (!held_payload_ok(payload, len))
		SIFT_FAIL_CORRUPT("sift: a kept jsonb value of %u bytes is not one", len);
	jb = memcpy(palloc(len), payload, len);
	held = JsonbExtractScalar(&jb->root, &v) && v.type == jbvNumeric && sift_col_numeric_key_exact(0, NumericGetDatum(v.val.numeric), out);
	pfree(jb);
	return held;
}

static void
walk_plain(SiftShred *sh, JsonbValue *v, SiftShredRecheck *rc)
{
	switch (v->type)
	{
		case jbvNull:
			sift_shred_null(sh);
			break;
		case jbvBool:
			sift_shred_bool(sh, v->val.boolean);
			break;
		case jbvString:
			sift_shred_string(sh, v->val.string.val, v->val.string.len);
			break;
		case jbvNumeric:
			walk_number(sh, v->val.numeric);
			break;
		case jbvBinary:
			{
				JsonbContainer *c = v->val.binary.data;
				bool		is_array = JsonContainerIsArray(c);

				if (!sift_shred_enter(sh, is_array))
					break;
				check_stack_depth();
				if (is_array)
					walk_array(sh, c, rc);
				else
					walk_object(sh, c, rc);
				sift_shred_leave(sh);
				break;
			}
		default:
			SIFT_INVARIANT(false, "sift shred: unexpected jsonb value type %d", v->type);
	}
}

const char *
sift_shred_pay_jsonb(const void *ev, uint32 *len)
{
	Jsonb	   *jb = JsonbValueToJsonb((JsonbValue *) ev);

	*len = VARSIZE(jb);
	return (const char *) jb;
}

static void
walk_value(SiftShred *sh, JsonbValue *v, SiftShredRecheck *rc)
{
	sh->ev = v;
	if (rc == NULL)
		walk_plain(sh, v, NULL);
	else
	{
		if (!sift_shred_recheck_value(sh, v, rc))
			walk_plain(sh, v, rc);
		sift_shred_recheck_settle(sh, rc);
	}
}

void
sift_shred_value_rc(SiftShred *sh, Jsonb *jb, SiftShredRecheck *rc)
{
	JsonbContainer *c = &jb->root;
	JsonbValue	v;

	if (JsonContainerIsScalar(c))
	{
		JsonbIterator *it = JsonbIteratorInit(c);

		JsonbIteratorNext(&it, &v, true);	/* WJB_BEGIN_ARRAY, rawScalar */
		JsonbIteratorNext(&it, &v, true);	/* WJB_ELEM */
		walk_value(sh, &v, rc);
		JsonbIteratorNext(&it, &v, true);	/* WJB_END_ARRAY frees the iterator */
		return;
	}
	v.type = jbvBinary;
	v.val.binary.data = c;
	v.val.binary.len = VARSIZE(jb) - VARHDRSZ;
	walk_value(sh, &v, rc);
}

void
sift_shred_value(SiftShred *sh, Jsonb *jb)
{
	sift_shred_value_rc(sh, jb, NULL);
}

void
sift_shred_jsonb(SiftShred *sh, Jsonb *jb)
{
	sift_shred_begin(sh);
	sift_shred_value(sh, jb);
	sift_shred_finish(sh);
}

/* The storage pg_type gives an element type sift_shred_array_elem_ok, without a syscache lookup for every array */
static void
elem_storage(Oid elem, int16 *len, bool *byval, char *align)
{
	*len = elem == INT2OID ? sizeof(int16) : elem == INT4OID ? sizeof(int32) : elem == INT8OID ? sizeof(int64) : -1;
	*byval = elem == INT2OID || elem == INT4OID || (elem == INT8OID && FLOAT8PASSBYVAL);
	*align = elem == INT2OID ? TYPALIGN_SHORT : elem == INT8OID ? TYPALIGN_DOUBLE : TYPALIGN_INT;
}

/* A native array as the value of a list: its elements flattened in storage order (a multidimensional array is one list, as unnest reads it), read one at a time up to
 * the elements a document keeps */
void
sift_shred_array(SiftShred *sh, ArrayType *arr)
{
	const Oid	elem = ARR_ELEMTYPE(arr);
	ArrayMetaState meta = {.element_type = elem};
	ArrayIterator it;
	Datum		d;
	bool		isnull;

	if (!sift_shred_enter(sh, true))
		return;
	elem_storage(elem, &meta.typlen, &meta.typbyval, &meta.typalign);
	it = array_create_iterator(arr, 0, &meta);
	while (!sift_shred_full(sh) && array_iterate(it, &d, &isnull))
	{
		CHECK_FOR_INTERRUPTS();
		if (isnull)
			sift_shred_null(sh);
		else if (elem == INT2OID || elem == INT4OID || elem == INT8OID)
		{
			int64		v = elem == INT2OID ? DatumGetInt16(d) : elem == INT4OID ? DatumGetInt32(d) : DatumGetInt64(d);
			int			col;

			if (sift_shred_target(sh, &col) == SIFT_SHRED_T_LEAF && sh->spec->cols[col].type == SIFT_SHRED_ASTEXT)
			{
				char	   *text = DatumGetCString(DirectFunctionCall1(int8out, Int64GetDatum(v)));

				sift_shred_number(sh, text, strlen(text));
				pfree(text);
			}
			else
				sift_shred_number_i64(sh, v);
		}
		else
		{
			text	   *t = DatumGetTextPP(d);

			sift_shred_string(sh, VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
			if ((Pointer) t != DatumGetPointer(d))
				pfree(t);
		}
	}
	array_free_iterator(it);
	sift_shred_leave(sh);
}

/* the element types of a native array a path may name (the planner tests them with literals of the same type) */
bool
sift_shred_array_elem_ok(Oid elem)
{
	return elem == TEXTOID || elem == VARCHAROID || elem == INT2OID || elem == INT4OID || elem == INT8OID;
}

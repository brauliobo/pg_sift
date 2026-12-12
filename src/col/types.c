/*
 * col/types.c - where the types of PostgreSQL meet the leaf types of the column engine: which
 * leaves an index attribute becomes, the type tag of an OID and back, the values a datum yields, and the constants of predicates on the
 * wide types. The format side (lane keys, canonical images) is col/wide.[ch], portable.
 */
#include "postgres.h"

#include "access/tupmacs.h"
#include "catalog/pg_type_d.h"
#include "fmgr.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/inet.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/numeric.h"
#include "utils/timestamp.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/uuid.h"

#include "col/am.h"
#include "core/damage.h"
#include "core/float4.h"
#include "core/limits.h"

/* The storage class of a type the table AM holds as one leaf of a single lane (the index adds the wide types in sift_col_att_leaves) */
bool
sift_col_leaf_store(Oid typid, SiftColStore *store)
{
	switch (typid)
	{
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case BOOLOID:
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
		case NUMERICOID:
			*store = SIFT_COLS_INT;
			return true;
		case FLOAT4OID:
			*store = SIFT_COLS_F4;
			return true;
		case FLOAT8OID:
			*store = SIFT_COLS_F8;
			return true;
		case TEXTOID:
		case VARCHAROID:
			*store = SIFT_COLS_STR;
			return true;
	}
	return false;
}

typedef struct TypeTag
{
	Oid			oid;
	uint8		tag;
} TypeTag;

/* The type each tag stands for */
static const TypeTag tag_types[] = {
	{BOOLOID, SIFT_COLT_BOOL}, {INT2OID, SIFT_COLT_INT2}, {INT4OID, SIFT_COLT_INT4}, {INT8OID, SIFT_COLT_INT8},
	{FLOAT4OID, SIFT_COLT_FLOAT4}, {FLOAT8OID, SIFT_COLT_FLOAT8}, {NUMERICOID, SIFT_COLT_NUMERIC}, {TEXTOID, SIFT_COLT_TEXT},
	{BYTEAOID, SIFT_COLT_BYTEA}, {DATEOID, SIFT_COLT_DATE}, {TIMESTAMPOID, SIFT_COLT_TIMESTAMP}, {TIMESTAMPTZOID, SIFT_COLT_TIMESTAMPTZ},
	{UUIDOID, SIFT_COLT_UUID}, {JSONBOID, SIFT_COLT_JSONB}, {CASHOID, SIFT_COLT_MONEY}, {INTERVALOID, SIFT_COLT_INTERVAL},
	{TIMEOID, SIFT_COLT_TIME}, {TIMETZOID, SIFT_COLT_TIMETZ}, {MACADDROID, SIFT_COLT_MACADDR}, {MACADDR8OID, SIFT_COLT_MACADDR8}
};

/* The other types stored as a tag's type */
static const TypeTag tag_aliases[] = {
	{VARCHAROID, SIFT_COLT_TEXT}, {BPCHAROID, SIFT_COLT_TEXT}, {NAMEOID, SIFT_COLT_TEXT},
	{INETOID, SIFT_COLT_VARLENA}, {CIDROID, SIFT_COLT_VARLENA}, {BITOID, SIFT_COLT_VARLENA}, {VARBITOID, SIFT_COLT_VARLENA}
};

bool
sift_col_int_datum(Oid typid, Datum d, int64 *out)
{
	switch (typid)
	{
		case INT2OID:
			*out = DatumGetInt16(d);
			return true;
		case INT4OID:
			*out = DatumGetInt32(d);
			return true;
		case INT8OID:
			*out = DatumGetInt64(d);
			return true;
		default:
			return false;
	}
}

/* The format's tag of a PostgreSQL type, and the type a tag stands for: the one place the engine's logical types meet type OIDs */
uint8
sift_col_type_of_oid(Oid typid)
{
	for (int i = 0; i < lengthof(tag_types); i++)
		if (tag_types[i].oid == typid)
			return tag_types[i].tag;
	for (int i = 0; i < lengthof(tag_aliases); i++)
		if (tag_aliases[i].oid == typid)
			return tag_aliases[i].tag;
	if (type_is_enum(typid))
		return SIFT_COLT_ENUM;
	return OidIsValid(get_element_type(typid)) || type_is_range(typid) || type_is_multirange(typid) ? SIFT_COLT_VARLENA : SIFT_COLT_OTHER;
}

static Oid
type_of_tag(uint8 tag)
{
	for (int i = 0; i < lengthof(tag_types); i++)
		if (tag_types[i].tag == tag)
			return tag_types[i].oid;
	return InvalidOid;
}

/* A leaf of a plain attribute yields exactly the type of the attribute in desc (varchar stays varchar); any other one the tag's type */
Oid
sift_col_def_typid(TupleDesc desc, const SiftColDef *def)
{
	if (sift_col_def_arrlen_lane(def))
		return INT4OID;
	if (def->flags & SIFT_COLD_DERIVED)
		return type_of_tag(def->type);
	if (def->attno > 0 && (def->path[0] == '\0' || def->lane > 0))
		return getBaseType(TupleDescAttr(desc, def->attno - 1)->atttypid);
	return type_of_tag(def->type);
}

/* The name sift.col_leaves gives a leaf: its path, else the column it is */
char *
sift_col_leaf_path(TupleDesc desc, const SiftColDef *def)
{
	return def->path[0] ? pstrdup(def->path) : pstrdup(NameStr(TupleDescAttr(desc, def->attno - 1)->attname));
}

/* The type sift.col_leaves gives a leaf: the type the leaf holds, and the lane of a range or network */
char *
sift_col_leaf_type(TupleDesc desc, const SiftColDef *def)
{
	char	   *type = format_type_be(sift_col_def_typid(desc, def));

	return def->lane > 0 ? psprintf("%s (lane %d)", type, def->lane) : type;
}

/*
 * numeric(p, s) has three forms: p <= 18 and 0 <= s <= 18 a scaled int64 (one INT leaf, the 3.1 form, and the one sift_table keeps); p <= 38 and
 * 0 <= s <= 38 otherwise a scaled 128-bit integer (two INT lanes, at most p digits so it fits); anything else (no typmod, more digits, a negative
 * scale, a scale above 38) the canonical image of the number in a STR head with the display scale as its INT lane.
 */
typedef enum NumericForm
{
	NUMERIC_NARROW,
	NUMERIC_WIDE,
	NUMERIC_IMAGE
} NumericForm;

static NumericForm
numeric_form(int32 typmod, uint8 *scale)
{
	int32		tm = typmod - VARHDRSZ;
	int			prec = (tm >> 16) & 0xFFFF,
				s = ((tm & 0x7FF) ^ 1024) - 1024;

	const int	wide_max = (int) sift_limit(wide_digits, SIFT_COL_MAX_WIDE_SCALE);
	const int	int_max = (int) sift_limit(int_digits, SIFT_COL_MAX_SCALE);

	*scale = 0;
	if (typmod < VARHDRSZ || s < 0 || s > wide_max || prec > wide_max)
		return NUMERIC_IMAGE;
	*scale = s;
	return prec <= int_max && s <= int_max ? NUMERIC_NARROW : NUMERIC_WIDE;
}

/* The typmod of the attribute's base type: a column of a domain over char(3) or numeric(10, 2) has none of its own, the domain holds it */
int32
sift_col_att_typmod(Form_pg_attribute att)
{
	int32		typmod = att->atttypmod;

	(void) getBaseTypeAndTypmod(att->atttypid, &typmod);
	return typmod;
}

/* The scale of numeric(p, s) when it is one INT leaf of the 3.1 form (p <= 18, 0 <= s <= 18) */
bool
sift_col_numeric_scale(Form_pg_attribute att, uint8 *scale)
{
	uint8		s;

	if (numeric_form(sift_col_att_typmod(att), &s) != NUMERIC_NARROW)
		return false;
	*scale = s;
	return true;
}

/* The types of a sift_col index: the table AM's set plus char(n) and name, which are strings too (the table AM keeps its narrower set) */
static bool
col_leaf_store(Oid typid, SiftColStore *store)
{
	if (typid != BPCHAROID && typid != NAMEOID)
		return sift_col_leaf_store(typid, store);
	*store = SIFT_COLS_STR;
	return true;
}

/* A head and its lanes: a lane after the head is an INT leaf named "<attribute>#k" (a path no shredder produces) */
static int
make_lanes(Form_pg_attribute att, SiftColDef *defs, int lanes)
{
	for (int k = 0; k < lanes; k++)
	{
		SiftColDef *d = &defs[k];

		d->parent = -1;
		d->kind = SIFT_COLK_SCALAR;
		d->type = defs[0].type;
		d->scale = defs[0].scale;
		if (k > 0)
			d->flags = defs[0].flags & SIFT_COLD_SHAPE;	/* the head keeps its own flags (a char(n) without a length is lossy) */
		d->lanes = k == 0 && lanes > 1 ? lanes : 0;
		d->lane = k;
		d->path = k == 0 ? "" : psprintf("%s#%d", NameStr(att->attname), k);
		if (k > 0)
			d->store = SIFT_COLS_INT;
	}
	return lanes;
}

/* an array type proper (not int2vector, oidvector, a range or a domain): the image is an ArrayType whose header gives the lengths */
bool
sift_col_is_array_type(Oid typid)
{
	Oid			elem = get_element_type(typid);

	return OidIsValid(elem) && get_array_type(elem) == typid;
}

int
sift_col_att_leaves(Form_pg_attribute att, SiftColDef *defs, int arr)
{
	int32		typmod = att->atttypmod;
	Oid			typid = getBaseTypeAndTypmod(att->atttypid, &typmod);
	SiftColStore store = SIFT_COLS_INT;
	int			shape;

	memset(defs, 0, SIFT_COL_MAX_LANES * sizeof(SiftColDef));
	defs[0].type = sift_col_type_of_oid(typid);
	defs[0].store = SIFT_COLS_INT;
	switch (typid)
	{
		case CASHOID:
			return make_lanes(att, defs, 1);
		case INTERVALOID:
			return make_lanes(att, defs, 3);
		case TIMEOID:
			return make_lanes(att, defs, 1);
		case NUMERICOID:
			switch (numeric_form(typmod, &defs[0].scale))
			{
				case NUMERIC_NARROW:
					return make_lanes(att, defs, 1);
				case NUMERIC_WIDE:
					return make_lanes(att, defs, 2);
				case NUMERIC_IMAGE:
					defs[0].store = SIFT_COLS_STR;
					return make_lanes(att, defs, 2);
			}
			break;
		default:
			if (col_leaf_store(typid, &store))
			{
				defs[0].store = store;
				defs[0].flags = typid == BPCHAROID && typmod < 0 ? SIFT_COLD_LOSSY : 0;
				return make_lanes(att, defs, 1);
			}
			if (defs[0].type == SIFT_COLT_ENUM)
				return make_lanes(att, defs, 1);
			if ((shape = sift_col_shape_of(typid)) != 0)
			{
				defs[0].store = SIFT_COLS_STR;
				defs[0].flags = SIFT_COLD_SHAPE | (shape == SIFT_COL_SHAPE_INET ? SIFT_COLD_NET : 0);
				return make_lanes(att, defs, 3);
			}
			if (defs[0].type == SIFT_COLT_UUID || defs[0].type == SIFT_COLT_BYTEA || sift_col_def_is_image(&defs[0]))
			{
				defs[0].store = SIFT_COLS_STR;
				if (arr != 0 && sift_col_is_array_type(typid))
				{
					if (arr == SIFT_COL_ARR_NOIMAGE)
						defs[0].flags = SIFT_COLD_LOSSY | SIFT_COLD_NOIMAGE;
					return make_lanes(att, defs, SIFT_COL_ARRLEN_LANES);
				}
				return make_lanes(att, defs, 1);
			}
	}
	/* every other type is an opaque image of its datum: held and returned as it is, never decided by the leaf (the heap decides every qual on it) */
	defs[0].type = SIFT_COLT_OTHER;
	defs[0].store = SIFT_COLS_STR;
	defs[0].flags = SIFT_COLD_LOSSY;
	return make_lanes(att, defs, 1);
}

/* 10^scale as a numeric, for the lifetime of the backend */
static Datum
numeric_pow10(int scale)
{
	static Datum pow10[SIFT_COL_MAX_WIDE_SCALE + 1];

	if (pow10[scale] == (Datum) 0)
	{
		MemoryContext old = MemoryContextSwitchTo(TopMemoryContext);
		char		txt[SIFT_COL_MAX_WIDE_SCALE + 2] = "1";

		memset(txt + 1, '0', scale);
		txt[scale + 1] = '\0';
		pow10[scale] = DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
		MemoryContextSwitchTo(old);
	}
	return pow10[scale];
}

/* value times 10^scale, made an integer as round asks */
static Datum
numeric_scaled(int scale, Datum value, SiftColRound round)
{
	Datum		scaled = DirectFunctionCall2(numeric_mul, value, numeric_pow10(scale));

	if (round == SIFT_COL_ROUND_DOWN)
		return DirectFunctionCall1(numeric_floor, scaled);
	if (round == SIFT_COL_ROUND_UP)
		return DirectFunctionCall1(numeric_ceil, scaled);
	return DirectFunctionCall2(numeric_round, scaled, Int32GetDatum(0));
}

bool
sift_col_numeric_key_fits(int scale, Datum value)
{
	Numeric		n = DatumGetNumeric(value);

	if (numeric_is_nan(n) || numeric_is_inf(n))
		return false;
	return DatumGetInt32(DirectFunctionCall2(numeric_cmp, DirectFunctionCall1(numeric_abs, DirectFunctionCall2(numeric_mul, value, numeric_pow10(scale))),
											 numeric_pow10(SIFT_COL_MAX_SCALE))) < 0;
}

/*
 * The on-disk numeric (utils/numeric.c, stable since 8.3): a 2-byte header whose top bits 10 say short (sign 0x2000, dscale 0x1F80, weight sign 0x0040 and
 * magnitude 0x003F, digits at byte 2) or long (header = sign 0xC000 and dscale, then a 2-byte weight, digits at byte 4); base 10000 digits, the first
 * of weight `weight`. A value of up to 5 base-10000 digits whose exact integer key fits in int64 is read straight from them (about 70 instructions against
 * 1,400 for the multiply, round and int8 conversion through the fmgr); anything else, and any rounding, is left to the arithmetic
 */
bool
sift_col_numeric_key_exact(int scale, Datum value, int64 *key)
{
	const struct varlena *v = (const struct varlena *) DatumGetPointer(value);
	const uint8 *p;
	uint32		len;
	uint16		hdr;
	int			weight,
				nd,
				e;
	bool		neg;
	sift_wu128	d = 0;

	if (VARATT_IS_COMPRESSED(v) || VARATT_IS_EXTERNAL(v))
		return false;
	p = (const uint8 *) VARDATA_ANY(v);
	len = VARSIZE_ANY_EXHDR(v);
	if (len < 2)
		return false;
	memcpy(&hdr, p, 2);
	if ((hdr & 0xC000) == 0x8000)
	{
		neg = (hdr & 0x2000) != 0;
		weight = (hdr & 0x003F) - ((hdr & 0x0040) ? 0x0040 : 0);
		p += 2;
		len -= 2;
	}
	else
	{
		int16		w;

		if ((hdr & 0xC000) == 0xC000 || len < 4)
			return false;
		neg = (hdr & 0xC000) == 0x4000;
		memcpy(&w, p + 2, 2);
		weight = w;
		p += 4;
		len -= 4;
	}
	nd = len / 2;
	if (nd > 5)
		return false;
	for (int i = 0; i < nd; i++)
	{
		int16		digit;

		memcpy(&digit, p + 2 * i, 2);
		d = d * 10000 + digit;
	}
	if (d == 0)
	{
		*key = 0;
		return true;
	}
	e = 4 * (weight - (nd - 1)) + scale;
	for (; e < 0 && d % 10 == 0; e++)
		d /= 10;
	if (e < 0 || e > 18)
		return false;
	for (; e > 0; e--)
		d *= 10;
	if (d > (uint64) PG_INT64_MAX + neg)
		return false;
	*key = neg ? -(int64) (d - 1) - 1 : (int64) d;
	return true;
}

bool
sift_col_numeric_leaf_key(int scale, Datum value, int64 *key)
{
	const int64 lim = INT64CONST(1000000000000000000);
	Numeric		n = DatumGetNumeric(value);

	if (numeric_is_nan(n) || numeric_is_inf(n) || DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(n))) != scale)
		return false;
	if (sift_col_numeric_key_exact(scale, value, key))
		return *key > -lim && *key < lim;
	if (!sift_col_numeric_key_fits(scale, value))
		return false;
	*key = sift_col_numeric_key(scale, value, SIFT_COL_ROUND_NEAREST);
	return true;
}

/* A number a leaf does not hold as its typmod has it is an exception of its slot with its datum as the payload; a NaN keeps none */
static void
numeric_exception(Datum d, SiftColValue *v, int lanes)
{
	Numeric		n = DatumGetNumeric(d);

	for (int k = 0; k < lanes; k++)
		v[k].isnull = v[k].overflow = true;
	if (numeric_is_nan(n))
		return;
	v->tag = SIFT_COLTAG_NUMBER;
	v->xp = (const char *) n;
	v->xplen = VARSIZE(n);
}

Datum
sift_col_numeric_exception(const char *xp, uint32 xplen)
{
	return xplen == 0 ? sift_col_nan_numeric() : PointerGetDatum(memcpy(palloc(xplen), xp, xplen));
}

int64
sift_col_numeric_key(int scale, Datum value, SiftColRound round)
{
	int64		key;

	if (round == SIFT_COL_ROUND_NEAREST && sift_col_numeric_key_exact(scale, value, &key))
		return key;
	return DatumGetInt64(DirectFunctionCall1(numeric_int8, numeric_scaled(scale, value, round)));
}

Datum
sift_col_key_numeric(int scale, int64 key)
{
	return NumericGetDatum(int64_div_fast_to_numeric(key, scale));
}

int
sift_col_numeric_wide_key(int scale, Datum value, SiftColRound round, int64 *hi, int64 *lo)
{
	char	   *txt = DatumGetCString(DirectFunctionCall1(numeric_out, numeric_scaled(scale, value, round)));
	sift_w128	v = 0;
	SiftW128Status st = sift_col_decimal_to_w128(txt, 0, &v);

	pfree(txt);
	if (st == SIFT_W128_ABOVE)
		v = (sift_w128) (((sift_wu128) 1 << 127) - 1);
	else if (st == SIFT_W128_BELOW)
		v = (sift_w128) ((sift_wu128) 1 << 127);
	else if (st != SIFT_W128_OK)
		return 2;				/* NaN or an infinity: not a number of the scaled domain */
	*hi = sift_col_wide_hi(v);
	*lo = sift_col_wide_lo(v);
	return st == SIFT_W128_ABOVE ? 1 : st == SIFT_W128_BELOW ? -1 : 0;
}

/* v / 10^scale as a numeric of that scale: the text carries all the digits, so 1.50 keeps its display scale */
Datum
sift_col_w128_numeric(sift_w128 v, int scale)
{
	char		txt[SIFT_COL_W128_TEXT];

	/* a value of 18 digits or fewer is divided by the power of ten in the digits of the numeric, which keeps the display scale as the text does */
	if (scale >= 0 && scale <= 18 && v == (sift_w128) (int64) v)
		return NumericGetDatum(int64_div_fast_to_numeric((int64) v, scale));
	sift_col_w128_to_decimal(v, scale, txt);
	return DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

uint8 *
sift_col_numeric_image(Datum value, uint32 *len, int32 *dscale)
{
	char	   *txt = DatumGetCString(DirectFunctionCall1(numeric_out, value));
	uint8	   *img = palloc(SIFT_NIMG_MAXLEN(strlen(txt)));

	*len = sift_col_numimg_from_text(txt, img, dscale);
	SIFT_INVARIANT(*len != 0, "sift_col: no image for the numeric \"%.40s\"", txt);
	pfree(txt);
	return img;
}

Datum
sift_col_image_numeric(const uint8 *img, uint32 len, int32 dscale)
{
	char		txt[SIFT_NIMG_TEXT_MAX];

	if (sift_col_numimg_to_text(img, len, dscale, txt, sizeof(txt)) == 0)
		SIFT_DAMAGE_DATA(NULL, errmsg("sift_col: a numeric image of %u bytes is damaged", len));
	return DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

void
sift_col_interval_lanes(const Interval *iv, int64 *hi, int64 *lo, int64 *md)
{
	sift_w128	total = sift_col_interval_total(iv->time, iv->day, iv->month);

	*hi = sift_col_wide_hi(total);
	*lo = sift_col_wide_lo(total);
	*md = sift_col_interval_md(iv->day, iv->month);
}

Interval *
sift_col_lanes_interval(int64 hi, int64 lo, int64 md)
{
	Interval   *iv = palloc(sizeof(Interval));

	sift_col_interval_raw(sift_col_wide_join(hi, lo), md, &iv->time, &iv->day, &iv->month);
	return iv;
}

/* The image of a datum of a type with no leaf of its own: the bytes the datum is (a value by value is copied out of the Datum, a varlena is detoasted whole) */
static void
opaque_image(int16 attlen, bool attbyval, Datum d, SiftColValue *v)
{
	if (attbyval)
	{
		char	   *buf = palloc(attlen);

		store_att_byval(buf, d, attlen);
		v->v.s = buf;
		v->len = attlen;
	}
	else if (attlen > 0)
	{
		v->v.s = DatumGetPointer(d);
		v->len = attlen;
	}
	else if (attlen == -2)
	{
		v->v.s = DatumGetCString(d);
		v->len = strlen(v->v.s) + 1;
	}
	else
	{
		struct varlena *image = pg_detoast_datum((struct varlena *) DatumGetPointer(d));

		v->v.s = (const char *) image;
		v->len = VARSIZE(image);
	}
}

/* Every lane of one datum: v[0 .. max(lanes, 1)) are the values of the head and of the leaves after it; attlen and attbyval are those of the attribute (an opaque leaf reads them) */
void
sift_col_datum_values_att(const SiftColDef *def, int16 attlen, bool attbyval, Datum d, bool name, SiftColValue *v)
{
	int			lanes = Max(def->lanes, 1);

	for (int k = 0; k < lanes; k++)
		v[k] = (SiftColValue) {.tag = SIFT_COLTAG_UNKNOWN};
	switch (def->type)
	{
		case SIFT_COLT_INT2:
			v->v.i = DatumGetInt16(d);
			break;
		case SIFT_COLT_INT4:
		case SIFT_COLT_DATE:
			v->v.i = DatumGetInt32(d);
			break;
		case SIFT_COLT_INT8:
		case SIFT_COLT_TIMESTAMP:
		case SIFT_COLT_TIMESTAMPTZ:
		case SIFT_COLT_MONEY:
			v->v.i = DatumGetInt64(d);
			break;
		case SIFT_COLT_BOOL:
			v->v.i = DatumGetBool(d);
			break;
		case SIFT_COLT_TIME:
			v->v.i = DatumGetTimeADT(d);
			break;
		case SIFT_COLT_ENUM:
			v->v.i = (int32) DatumGetObjectId(d);
			break;
		case SIFT_COLT_UUID:
			v->v.s = (const char *) DatumGetUUIDP(d);
			v->len = UUID_LEN;
			break;
		case SIFT_COLT_MACADDR:
			v->v.s = (const char *) DatumGetMacaddrP(d);
			v->len = sizeof(macaddr);
			break;
		case SIFT_COLT_MACADDR8:
			v->v.s = (const char *) DatumGetMacaddr8P(d);
			v->len = sizeof(macaddr8);
			break;
		case SIFT_COLT_TIMETZ:
			v->v.s = (const char *) DatumGetTimeTzADTP(d);
			v->len = 12;		/* typlen: the struct has 4 bytes of padding that no value owns */
			break;
		case SIFT_COLT_BYTEA:
		case SIFT_COLT_VARLENA:
			{
				struct varlena *image = pg_detoast_datum((struct varlena *) DatumGetPointer(d));

				v->v.s = (const char *) image;
				v->len = VARSIZE(image);
				if (sift_col_def_arrlen_head(def))
				{
					const ArrayType *a = (const ArrayType *) image;

					v[1].v.i = ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a));
					v[2].v.i = ARR_NDIM(a) > 0 && v[1].v.i > 0 ? ARR_DIMS(a)[0] : 0;
					v[2].isnull = v[2].v.i == 0;	/* array_length of an empty array is NULL */
					/* an array of other dimensions or bounds than one from 1 keeps its image: the lists cannot tell it from the one that is */
					v->isnull |= (def->flags & SIFT_COLD_NOIMAGE) != 0 && (ARR_NDIM(a) == 0 || (ARR_NDIM(a) == 1 && ARR_LBOUND(a)[0] == 1));
				}
				if (sift_col_def_shape(def))
					sift_col_shape_values(def, PointerGetDatum(image), v);
			}
			break;
		case SIFT_COLT_NUMERIC:
			d = NumericGetDatum(DatumGetNumeric(d));
			if (def->store == SIFT_COLS_STR)
			{
				int32		dscale;

				v[0].v.s = (const char *) sift_col_numeric_image(d, &v[0].len, &dscale);
				v[1].v.i = dscale;
			}
			else if (lanes == 1 ? !sift_col_numeric_leaf_key(def->scale, d, &v->v.i) : numeric_is_nan(DatumGetNumeric(d)))
				numeric_exception(d, v, lanes);
			else if (lanes > 1)
			{
				char	   *txt = DatumGetCString(DirectFunctionCall1(numeric_out, d));
				sift_w128	w = 0;

				if (sift_col_decimal_to_w128(txt, def->scale, &w) != SIFT_W128_OK || DatumGetInt32(DirectFunctionCall1(numeric_scale, d)) != def->scale)
					numeric_exception(d, v, lanes);
				else
				{
					v[0].v.i = sift_col_wide_hi(w);
					v[1].v.i = sift_col_wide_lo(w);
				}
				pfree(txt);
			}
			break;
		case SIFT_COLT_INTERVAL:
			sift_col_interval_lanes(DatumGetIntervalP(d), &v[0].v.i, &v[1].v.i, &v[2].v.i);
			break;
		case SIFT_COLT_FLOAT4:
			v->v.f = sift_f4_datum_wide(d);
			break;
		case SIFT_COLT_FLOAT8:
			v->v.f = DatumGetFloat8(d);
			break;
		case SIFT_COLT_OTHER:
			opaque_image(attlen, attbyval, d, v);
			break;
		default:
			if (name)
			{
				v->v.s = NameStr(*DatumGetName(d));
				v->len = strlen(v->v.s);
			}
			else
			{
				text	   *t = DatumGetTextPP(d);

				v->v.s = VARDATA_ANY(t);
				v->len = VARSIZE_ANY_EXHDR(t);
			}
	}
}

/* The values of a datum of a type that has a leaf of its own (an opaque leaf needs the length of its attribute: sift_col_datum_values_att) */
void
sift_col_datum_values(const SiftColDef *def, Datum d, bool name, SiftColValue *v)
{
	SIFT_INVARIANT(def->type != SIFT_COLT_OTHER, "sift_col: the image of an opaque leaf is read with the length of its attribute");
	sift_col_datum_values_att(def, 0, false, d, name, v);
}

Datum
sift_col_nan_numeric(void)
{
	return DirectFunctionCall3(numeric_in, CStringGetDatum("NaN"), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

static Datum
image_datum(const SiftColValue *v, Size size, Size len, MemoryContext cx)
{
	return PointerGetDatum(memcpy(MemoryContextAllocZero(cx, size), v->v.s, len));
}

static Datum
opaque_datum(int16 typlen, bool typbyval, const SiftColValue *v, MemoryContext cx)
{
	int64		word = 0;

	if (!typbyval)
		return image_datum(v, v->len, v->len, cx);
	memcpy(&word, v->v.s, typlen);
	return fetch_att(&word, true, typlen);
}

static Datum
text_datum(Oid typid, const SiftColValue *v, MemoryContext cx)
{
	NameData   *name;

	if (getBaseType(typid) != NAMEOID)
		return PointerGetDatum(cstring_to_text_with_len(v->v.s, v->len));
	name = MemoryContextAllocZero(cx, NAMEDATALEN);
	memcpy(NameStr(*name), v->v.s, Min(v->len, NAMEDATALEN - 1));
	return NameGetDatum(name);
}

/* The datum of a leaf head of the attribute type typid (its lengths typlen, typbyval) from the values of its leaves, the inverse of sift_col_datum_values_att: v[0 .. sift_col_def_value_lanes) as the scan read them, allocated in cx */
Datum
sift_col_values_datum(const SiftColDef *def, Oid typid, int16 typlen, bool typbyval, const SiftColValue *v, MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	Datum		d;

	switch (def->type)
	{
		case SIFT_COLT_BOOL:
			d = BoolGetDatum(v->v.i != 0);
			break;
		case SIFT_COLT_INT2:
			d = Int16GetDatum((int16) v->v.i);
			break;
		case SIFT_COLT_INT4:
		case SIFT_COLT_DATE:
			d = Int32GetDatum((int32) v->v.i);
			break;
		case SIFT_COLT_FLOAT4:
			d = sift_f4_datum(v->v.f);
			break;
		case SIFT_COLT_FLOAT8:
			d = Float8GetDatum(v->v.f);
			break;
		case SIFT_COLT_INT8:
		case SIFT_COLT_TIMESTAMP:
		case SIFT_COLT_TIMESTAMPTZ:
		case SIFT_COLT_MONEY:
		case SIFT_COLT_TIME:
			d = Int64GetDatum(v->v.i);
			break;
		case SIFT_COLT_ENUM:
			d = ObjectIdGetDatum((Oid) v->v.i);
			break;
		case SIFT_COLT_NUMERIC:
			d = v->isnull ? sift_col_numeric_exception(v->xp, v->xplen)
				: def->store == SIFT_COLS_STR ? sift_col_image_numeric((const uint8 *) v->v.s, v->len, (int32) v[1].v.i)
				: def->lanes == 2 ? sift_col_w128_numeric(sift_col_wide_join(v[0].v.i, v[1].v.i), def->scale)
				: sift_col_key_numeric(def->scale, v->v.i);
			break;
		case SIFT_COLT_INTERVAL:
			d = IntervalPGetDatum(sift_col_lanes_interval(v[0].v.i, v[1].v.i, v[2].v.i));
			break;
		case SIFT_COLT_UUID:
			d = image_datum(v, UUID_LEN, UUID_LEN, cx);
			break;
		case SIFT_COLT_MACADDR:
			d = image_datum(v, sizeof(macaddr), sizeof(macaddr), cx);
			break;
		case SIFT_COLT_MACADDR8:
			d = image_datum(v, sizeof(macaddr8), sizeof(macaddr8), cx);
			break;
		case SIFT_COLT_TIMETZ:
			d = image_datum(v, sizeof(TimeTzADT), 12, cx);
			break;
		case SIFT_COLT_BYTEA:
		case SIFT_COLT_VARLENA:
			d = image_datum(v, v->len, v->len, cx);
			break;
		case SIFT_COLT_OTHER:
			d = opaque_datum(typlen, typbyval, v, cx);
			break;
		default:
			d = text_datum(typid, v, cx);
	}
	MemoryContextSwitchTo(old);
	return d;
}

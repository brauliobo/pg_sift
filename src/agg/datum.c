/*
 * agg/datum.c - SVEC_DATUM vectors and their conversions (agg/datum.h).
 */
#include "postgres.h"

#include "access/detoast.h"
#include "catalog/pg_type_d.h"
#include "libpq/pqformat.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/date.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/timestamp.h"
#include "utils/uuid.h"

#include "agg/agg.h"
#include "agg/engine.h"
#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/ht/ht.h"
#include "agg/ht/rawkey.h"
#include "core/memtrack.h"
#include "core/float4.h"

bool
sift_agg_type_native(Oid typid)
{
	return sift_agg_class(sift_base_type(typid)) != SAGG_C_NONE && sift_base_type(typid) != NUMERICOID;
}

bool
sift_agg_type_generic(Oid typid)
{
	const SiftAggClass cls = sift_agg_class(sift_base_type(typid));

	return cls == SAGG_C_NONE || cls == SAGG_C_F64 || sift_base_type(typid) == NUMERICOID;
}

bool
sift_agg_key_generic(const SiftAggSpec *s, const SiftAggCol *c)
{
	const bool	text_by_collation = sift_agg_class(sift_base_type(c->typid)) == SAGG_C_TEXT && OidIsValid(c->collid) && !sift_text_bytes_equal(c->collid);

	return (sift_agg_type_generic(c->typid) || text_by_collation) && !(c->derive > 0 && s->derive[c->derive - 1].kind == SVD_EXTRACT);
}

static Datum
numeric_of(SiftI128 x, int scale)
{
	return sift_agg_scaled_numeric(x, scale);
}

static Datum
text_of(Oid typid, const SiftStrView *sv)
{
	const uint8 *p = sift_strview_bytes(sv);

	if (typid == BYTEAOID)
	{
		bytea	   *b = palloc(VARHDRSZ + sv->len);

		SET_VARSIZE(b, VARHDRSZ + sv->len);
		memcpy(VARDATA(b), p, sv->len);
		return PointerGetDatum(b);
	}
	return PointerGetDatum(cstring_to_text_with_len((const char *) p, sv->len));
}

static Datum
uuid_of(const SiftUuid16 *u)
{
	pg_uuid_t  *out = palloc(sizeof(pg_uuid_t));

	sift_uuid16_bytes(u, out->data);
	return UUIDPGetDatum(out);
}

static Datum
interval_of(const SiftInterval16 *iv)
{
	Interval   *out = palloc(sizeof(Interval));

	out->time = iv->time;
	out->day = iv->day;
	out->month = iv->month;
	return IntervalPGetDatum(out);
}

static Datum
int_datum(const SiftVec *v, uint16 r, Oid typid, int scale)
{
	const int64 x = sift_vec_int(v, r);

	switch (typid)
	{
		case INT2OID:
			return Int16GetDatum((int16) x);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum((int32) x);
		case BOOLOID:
			return BoolGetDatum(x != 0);
		case NUMERICOID:
			return numeric_of((SiftI128) {.lo = (uint64) x,.hi = x < 0 ? -1 : 0}, scale);
		default:
			return Int64GetDatum(x);
	}
}

Datum
sift_agg_dict_text(const SiftVec *v, uint16 r)
{
	const SiftGranuleDict *d = v->dict;
	const uint32 code = ((const uint32 *) v->data)[r];

	return PointerGetDatum(cstring_to_text_with_len((const char *) d->bytes + d->off[code], d->off[code + 1] - d->off[code]));
}

Datum
sift_agg_native_datum(const SiftVec *v, uint16 r, Oid typid, int scale)
{
	switch (v->type)
	{
		case SVEC_BOOL:
		case SVEC_I32:
		case SVEC_I64:
			return int_datum(v, r, typid, scale);
		case SVEC_F64:
			return typid == FLOAT4OID ? sift_f4_datum(((const double *) v->data)[r]) : Float8GetDatum(((const double *) v->data)[r]);
		case SVEC_NUM64:
			return int_datum(&(SiftVec) {.data = v->data,.type = SVEC_I64}, r, NUMERICOID, scale);
		case SVEC_NUM128:
			return numeric_of(((const SiftI128 *) v->data)[r], scale);
		case SVEC_STRVIEW:
			return text_of(typid, &((const SiftStrView *) v->data)[r]);
		case SVEC_UUID:
			return uuid_of(&((const SiftUuid16 *) v->data)[r]);
		case SVEC_INTERVAL:
			return interval_of(&((const SiftInterval16 *) v->data)[r]);
		case SVEC_DATUM:
			return ((const Datum *) v->data)[r];
		case SVEC_DICT32:
			return sift_agg_dict_text(v, r);
		case SVEC_NUM256:
			break;
	}
	SIFT_INVARIANT(false, "a vector of a numeric product past 128 bits is not turned into datums");
	return (Datum) 0;
}

static Datum
numeric_wire(const uint16 *digits, int n, int weight, uint16 sign, int scale)
{
	char		data[(4 + 21) * sizeof(uint16)];
	StringInfoData wire = {.data = data,.maxlen = sizeof(data)};

	pq_writeint16(&wire, n);
	pq_writeint16(&wire, weight);
	pq_writeint16(&wire, sign);
	pq_writeint16(&wire, scale);
	for (int i = n - 1; i >= 0; i--)
		pq_writeint16(&wire, digits[i]);
	return DirectFunctionCall3(numeric_recv, PointerGetDatum(&wire), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

Datum
sift_agg_numeric_from_words(const uint64 *words, int nwords, bool negative, int scale)
{
	static const uint32 powers[] = {1, 10, 100, 1000};
	const int	pad = (4 - scale % 4) % 4;
	uint64		limbs[4];
	uint16		digits[21];
	uint32		carry = 0;
	int			n = 0;

	Assert(nwords > 0 && nwords <= lengthof(limbs) && scale >= 0);
	memcpy(limbs, words, nwords * sizeof(uint64));
	while (nwords > 0)
	{
		unsigned __int128 rem = 0;
		uint32		group;

		for (int i = nwords - 1; i >= 0; i--)
		{
			const unsigned __int128 part = (rem << 64) | limbs[i];

			limbs[i] = (uint64) (part / 10000);
			rem = part % 10000;
		}
		group = (uint32) rem * powers[pad] + carry;
		Assert(n < lengthof(digits));
		digits[n++] = group % 10000;
		carry = group / 10000;
		while (nwords > 0 && limbs[nwords - 1] == 0)
			nwords--;
	}
	if (carry)
	{
		Assert(n < lengthof(digits));
		digits[n++] = carry;
	}
	return numeric_wire(digits, n, n - 1 - (scale + pad) / 4, negative ? 0x4000 : 0, scale);
}

Datum
sift_agg_numeric_nan(void)
{
	return numeric_wire(NULL, 0, 0, 0xC000, 0);
}

void
sift_agg_refuse_nan(const SiftVec *v, const SiftBatchSel *bs)
{
	if (v->nan == NULL)
		return;
	for (int w = 0; w < (bs->n_raw + 63) / 64; w++)
		if ((v->nan[w] & bs->mask[w]) != 0)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a numeric NaN cannot be used by this aggregate on the stored values"),
							errhint("Run the statement with sift.enable_agg = off.")));
}

Datum
sift_agg_vec_datum(const SiftVec *v, uint16 r, Oid typid, int scale, bool *isnull)
{
	const bool	nan = sift_vec_nan_at(v, r);

	*isnull = !nan && !sift_vec_valid_at(v, r);
	if (*isnull)
		return (Datum) 0;
	return nan ? sift_agg_numeric_nan() : sift_agg_native_datum(v, r, typid, scale);
}

void
sift_agg_vec_put_datum(SiftVec *v, uint32 n, Oid typid, Datum d)
{
	typid = sift_base_type(typid);
	if (v->type == SVEC_STRVIEW)
		sift_agg_result_put(TEXTOID, v->data, n, datumCopy(d, false, -1));
	else if (v->type == SVEC_I32)
		((int32 *) v->data)[n] = typid == INT2OID ? (int32) DatumGetInt16(d) : DatumGetInt32(d);
	else if (v->type == SVEC_F64)
		((double *) v->data)[n] = typid == FLOAT4OID ? sift_f4_datum_wide(d) : DatumGetFloat8(d);
	else if (v->type == SVEC_BOOL)
		((uint8 *) v->data)[n] = DatumGetBool(d);
	else if (v->type == SVEC_DATUM)
		((Datum *) v->data)[n] = datumCopy(d, v->typbyval, v->typlen);
	else
		((int64 *) v->data)[n] = DatumGetInt64(d);
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

SiftVecType
sift_agg_vec_type_of(Oid typid)
{
	if (!sift_agg_type_native(typid))
		return SVEC_DATUM;
	switch (sift_agg_class(sift_base_type(typid)))
	{
		case SAGG_C_I32:
			return SVEC_I32;
		case SAGG_C_F64:
			return SVEC_F64;
		case SAGG_C_BOOL:
			return SVEC_BOOL;
		case SAGG_C_TEXT:
			return SVEC_STRVIEW;
		default:
			return SVEC_I64;
	}
}

SiftVecType
sift_agg_result_vec_type(Oid typid)
{
	switch (sift_agg_class(sift_base_type(typid)))
	{
		case SAGG_C_F64:
			return SVEC_F64;
		case SAGG_C_TEXT:
			return SVEC_STRVIEW;
		default:
			return SVEC_I64;
	}
}

void
sift_agg_result_put(Oid typid, void *data, uint16 r, Datum d)
{
	switch (typid)
	{
		case INT2OID:
			((int64 *) data)[r] = DatumGetInt16(d);
			break;
		case INT4OID:
		case DATEOID:
			((int64 *) data)[r] = DatumGetInt32(d);
			break;
		case BOOLOID:
			((int64 *) data)[r] = DatumGetBool(d);
			break;
		case INT8OID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			((int64 *) data)[r] = DatumGetInt64(d);
			break;
		case FLOAT4OID:
			((double *) data)[r] = sift_f4_datum_wide(d);
			break;
		case FLOAT8OID:
			((double *) data)[r] = DatumGetFloat8(d);
			break;
		default:
			{
				const text *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));
				const uint32 len = VARSIZE_ANY_EXHDR(t);
				SiftStrView *sv = &((SiftStrView *) data)[r];

				*sv = (SiftStrView) {.len = len};
				if (len > 0)
				{
					memcpy(sv->prefix, VARDATA_ANY(t), Min(len, 4));
					if (len <= 12)
						memcpy(sv->u.tail, VARDATA_ANY(t) + 4, len > 4 ? len - 4 : 0);
					else
						sv->u.ptr = VARDATA_ANY(t);
				}
				break;
			}
	}
}

struct SiftAggGenKeys
{
	SiftAggSpec	spec;
	MemoryContext cx;
	MemoryContext scratch;
	int			nkeys;
	SiftGenKey *gen[SIFT_AGG_MAX_KEYS];
	SiftRawKeys *raw[SIFT_AGG_MAX_KEYS][SVEC_NUM256 + 1];	/* by the type of the vector: equal bytes of two types are not one value */
	int			raw_scale[SIFT_AGG_MAX_KEYS][SVEC_NUM256 + 1];	/* the scale the bytes of raw were read at: equal bytes at two scales are not one value */
	uint16		raw_probes[SIFT_AGG_MAX_KEYS][SVEC_NUM256 + 1];
	uint16		raw_misses[SIFT_AGG_MAX_KEYS][SVEC_NUM256 + 1];
	bool		raw_bypass[SIFT_AGG_MAX_KEYS][SVEC_NUM256 + 1];
	uint32		raw_presize;
	uint32		nan_code[SIFT_AGG_MAX_KEYS];
	uint32		dict_cap;		/* the dictionary codes dict_seen and dict_code have room for */
	uint32		epoch;			/* dict_seen[c] == epoch: dict_code[c] is the code of dictionary code c in the key and batch at hand */
	uint32	   *dict_seen;
	uint32	   *dict_code;
	Oid			typid[SIFT_AGG_MAX_KEYS];
	int			scale[SIFT_AGG_MAX_KEYS];
	int16		typlen[SIFT_AGG_MAX_KEYS];
	bool		typbyval[SIFT_AGG_MAX_KEYS];
	int64	   *codes[SIFT_AGG_MAX_KEYS];
	uint64		valid[SIFT_AGG_MAX_KEYS][SIFT_VEC_WORDS];
	SiftVec		vec[SIFT_AGG_MAX_KEYS];
	SiftVec    *out[SIFT_AGG_MAX_KEYS];
};

SiftAggGenKeys *
sift_agg_genkeys_new(MemoryContext cx, const SiftAggSpec *spec, bool code_text)
{
	SiftAggGenKeys *g = NULL;

	for (int i = 0; i < spec->nkeys; i++)
	{
		if (!sift_agg_key_generic(spec, &spec->key[i]) &&
			!(code_text && sift_agg_class(spec->key[i].typid) == SAGG_C_TEXT))
			continue;
		if (g == NULL)
		{
			g = MemoryContextAllocZero(cx, sizeof(SiftAggGenKeys));
			g->spec = *spec;
			g->cx = cx;
			g->nkeys = spec->nkeys;
			g->spec.key = MemoryContextAlloc(cx, SIFT_AGG_MAX_KEYS * sizeof(SiftAggCol));
			memcpy(g->spec.key, spec->key, spec->nkeys * sizeof(SiftAggCol));
			g->scratch = sift_mem_allocset_create(cx, "sift agg generic key values");
		}
		g->typid[i] = sift_base_type(spec->key[i].typid);
		g->scale[i] = spec->key[i].scale;
		g->gen[i] = sift_genkey_new(cx, g->typid[i], spec->key[i].collid);
		get_typlenbyval(g->typid[i], &g->typlen[i], &g->typbyval[i]);
		g->codes[i] = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		g->spec.key[i].typid = INT8OID;
		g->spec.key[i].scale = 0;
		g->spec.key[i].collid = InvalidOid;
	}
	return g;
}

const SiftAggSpec *
sift_agg_genkeys_spec(const SiftAggGenKeys *g)
{
	return &g->spec;
}

void
sift_agg_genkeys_presize(SiftAggGenKeys *g, uint64 est, uint64 budget)
{
	int			ng = 0;
	uint64		room;
	uint32		target;

	if (g == NULL || est < 4 * SIFT_VEC_LEN || budget < 512 * 1024)
		return;
	for (int i = 0; i < g->nkeys; i++)
		ng += g->gen[i] != NULL;
	if (ng == 0)
		return;
	room = budget == UINT64_MAX ? 65536 : (budget / 8 / (uint64) ng) / 64;
	if (room <= 64)
		return;
	target = (uint32) Min(Min(est, (uint64) 65536), room);
	g->raw_presize = target;
	for (int i = 0; i < g->nkeys; i++)
		if (g->gen[i] != NULL)
			sift_genkey_presize(g->gen[i], target);
}

/* the bytes of the image of a datum, when they are the whole value: not those of a compressed or toasted varlena, whose equal values can be different bytes */
static const void *
key_datum_image(const SiftAggGenKeys *g, int k, const Datum *d, uint32 *len)
{
	const struct varlena *p = (const struct varlena *) DatumGetPointer(*d);

	if (g->typbyval[k])
	{
		*len = sizeof(Datum);
		return d;
	}
	if (g->typlen[k] > 0)
	{
		*len = g->typlen[k];
		return p;
	}
	if (g->typlen[k] == -2)
	{
		*len = strlen((const char *) p);
		return p;
	}
	if (VARATT_IS_EXTENDED(p) && !VARATT_IS_SHORT(p))
		return NULL;
	*len = VARSIZE_ANY_EXHDR(p);
	return VARDATA_ANY(p);
}

/* the bytes a row's datum is built from: the cell, the string of a view or of a dictionary code, or the image of a datum */
static const void *
key_raw_bytes(const SiftAggGenKeys *g, int k, const SiftVec *v, uint16 r, uint32 *len)
{
	if (v->type == SVEC_DATUM)
		return key_datum_image(g, k, &((const Datum *) v->data)[r], len);
	if (v->type == SVEC_STRVIEW)
	{
		const SiftStrView *sv = &((const SiftStrView *) v->data)[r];

		*len = sv->len;
		return sift_strview_bytes(sv);
	}
	if (v->type == SVEC_DICT32)
	{
		const SiftGranuleDict *d = v->dict;
		const uint32 c = ((const uint32 *) v->data)[r];

		*len = d->off[c + 1] - d->off[c];
		return d->bytes + d->off[c];
	}
	*len = sift_vec_cell_size(v->type);
	return (const char *) v->data + (Size) r * *len;
}

static uint32
key_native_code(SiftAggGenKeys *g, int k, const SiftVec *v, uint16 r, bool insert)
{
	uint32		len;
	const void *p = key_raw_bytes(g, k, v, r, &len);
	const int	scale = g->scale[k] == SIFT_AGG_SCALE_DATUM ? v->scale : g->scale[k];
	uint32	   *code;

	if (p == NULL)
		return insert ? sift_genkey_intern(g->gen[k], ((const Datum *) v->data)[r])
			: sift_genkey_find(g->gen[k], ((const Datum *) v->data)[r]);
	if (!insert)
		return sift_genkey_find(g->gen[k], sift_agg_native_datum(v, r, g->typid[k], scale));
	if (g->raw_bypass[k][v->type] && g->raw_scale[k][v->type] == scale)
		return sift_genkey_intern(g->gen[k], sift_agg_native_datum(v, r, g->typid[k], scale));
	if (g->raw[k][v->type] == NULL)
	{
		g->raw[k][v->type] = sift_rawkeys_new(g->cx);
		g->raw_probes[k][v->type] = 0;
		g->raw_misses[k][v->type] = 0;
		if (g->raw_presize > 0)
			sift_rawkeys_presize(g->raw[k][v->type], g->raw_presize);
	}
	else if (g->raw_scale[k][v->type] != scale)
	{
		sift_rawkeys_reset(g->raw[k][v->type]);
		g->raw_probes[k][v->type] = 0;
		g->raw_misses[k][v->type] = 0;
	}
	g->raw_bypass[k][v->type] = false;
	g->raw_scale[k][v->type] = scale;
	code = sift_rawkeys_code(g->raw[k][v->type], p, len);
	g->raw_probes[k][v->type]++;
	if (*code == 0)
	{
		g->raw_misses[k][v->type]++;
		*code = sift_genkey_intern(g->gen[k], sift_agg_native_datum(v, r, g->typid[k], scale));
	}
	if (g->raw_probes[k][v->type] >= 1024)
	{
		if (g->raw_misses[k][v->type] * 4 > g->raw_probes[k][v->type] * 3)
		{
			const uint32 res = *code;

			sift_rawkeys_free(g->raw[k][v->type]);
			g->raw[k][v->type] = NULL;
			g->raw_bypass[k][v->type] = true;
			return res;
		}
		g->raw_probes[k][v->type] = 0;
		g->raw_misses[k][v->type] = 0;
	}
	return *code;
}

static void
key_dict_room(SiftAggGenKeys *g, uint32 n)
{
	if (n <= g->dict_cap)
		return;
	if (g->dict_seen != NULL)
	{
		pfree(g->dict_seen);
		pfree(g->dict_code);
	}
	g->dict_cap = Max(n, g->dict_cap * 2);
	g->dict_seen = MemoryContextAllocExtended(g->cx, g->dict_cap * sizeof(uint32), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	g->dict_code = MemoryContextAllocExtended(g->cx, g->dict_cap * sizeof(uint32), MCXT_ALLOC_HUGE);
	g->epoch = 0;
}

static void
key_dict_epoch(SiftAggGenKeys *g)
{
	if (++g->epoch == 0)
	{
		if (g->dict_cap > 0)
			memset(g->dict_seen, 0, g->dict_cap * sizeof(uint32));
		g->epoch = 1;
	}
}

/* the code of row r of key k: a dictionary code once per batch, the bytes of a value once per interner */
static uint32
key_row_code(SiftAggGenKeys *g, int k, const SiftVec *v, uint16 r, bool insert)
{
	if (sift_vec_nan_at(v, r))
	{
		if (insert && g->nan_code[k] == 0)
			g->nan_code[k] = sift_genkey_intern(g->gen[k], sift_agg_numeric_nan());
		return g->nan_code[k];
	}
	if (v->type == SVEC_DICT32)
	{
		const uint32 c = ((const uint32 *) v->data)[r];

		if (g->dict_seen[c] != g->epoch)
		{
			g->dict_code[c] = key_native_code(g, k, v, r, insert);
			g->dict_seen[c] = g->epoch;
		}
		return g->dict_code[c];
	}
	return key_native_code(g, k, v, r, insert);
}

static void
key_codes(SiftAggGenKeys *g, int k, const SiftVec *v, const SiftBatchSel *bs, bool insert)
{
	MemoryContext old = MemoryContextSwitchTo(g->scratch);
	int64	   *codes = g->codes[k];
	uint64	   *valid = g->valid[k];

	if (v->type == SVEC_DICT32)
	{
		key_dict_room(g, ((const SiftGranuleDict *) v->dict)->n);
		key_dict_epoch(g);
	}
	memset(valid, 0, sizeof(uint64) * SIFT_VEC_WORDS);
	for (uint16 w = 0; w < (bs->n_raw + 63) / 64; w++)
		for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));

			if (!sift_vec_nan_at(v, r) && !sift_vec_valid_at(v, r))
				continue;
			codes[r] = key_row_code(g, k, v, r, insert);
			valid[r >> 6] |= UINT64CONST(1) << (r & 63);
		}
	MemoryContextSwitchTo(old);
}

SiftVec *const *
sift_agg_genkeys_apply(SiftAggGenKeys *g, const SiftBatchSel *bs, SiftVec *const *keyvec, bool insert)
{
	for (int i = 0; i < g->nkeys; i++)
	{
		g->out[i] = keyvec[i];
		if (g->gen[i] == NULL)
			continue;
		key_codes(g, i, keyvec[i], bs, insert);
		g->vec[i] = (SiftVec) {.data = g->codes[i],.valid = g->valid[i],.len = bs->n_raw,.dense = true,.type = SVEC_I64};
		g->out[i] = &g->vec[i];
	}
	MemoryContextReset(g->scratch);
	return g->out;
}

uint32
sift_agg_genkeys_vec_hash(SiftAggGenKeys *g, int k, const SiftVec *v, uint16 r)
{
	MemoryContext old;
	uint32		hash;

	if (sift_vec_nan_at(v, r))
	{
		if (g->nan_code[k] != 0)
			return sift_genkey_code_hash(g->gen[k], g->nan_code[k]);
		old = MemoryContextSwitchTo(g->scratch);
		hash = sift_genkey_value_hash(g->gen[k], sift_agg_numeric_nan());
	}
	else if (g->codes[k][r] != 0)
		return sift_genkey_code_hash(g->gen[k], (uint32) g->codes[k][r]);
	else
	{
		const int	scale = g->scale[k] == SIFT_AGG_SCALE_DATUM ? v->scale : g->scale[k];

		old = MemoryContextSwitchTo(g->scratch);
		hash = sift_genkey_value_hash(g->gen[k], sift_agg_native_datum(v, r, g->typid[k], scale));
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(g->scratch);
	return hash;
}

Datum
sift_agg_genkeys_datum(const SiftAggGenKeys *g, int k, int64 code)
{
	return sift_genkey_datum(g->gen[k], (uint32) code);
}

int64
sift_agg_genkeys_intern(SiftAggGenKeys *g, int k, Datum d)
{
	return sift_genkey_intern(g->gen[k], d);
}

void
sift_agg_genkeys_resolve(const SiftAggGenKeys *g, Datum *values, const bool *isnull, uint32 want)
{
	for (int i = 0; i < g->nkeys; i++)
		if (g->gen[i] != NULL && ((want >> i) & 1) && !isnull[i])
			values[i] = sift_agg_genkeys_datum(g, i, DatumGetInt64(values[i]));
}

/* the bytes interning row r of the generic keys takes: the native bytes and the datum built from them */
static uint64
genkeys_row_bytes(const SiftAggGenKeys *g, SiftVec *const *keyvec, uint16 r)
{
	uint64		bytes = 0;

	for (int k = 0; k < g->nkeys; k++)
	{
		const SiftVec *v = keyvec[k];
		uint32		len;

		if (g->gen[k] == NULL || !sift_vec_valid_at(v, r))
			continue;
		if (key_raw_bytes(g, k, v, r, &len) == NULL)
			len = (uint32) toast_raw_datum_size(((const Datum *) v->data)[r]);
		bytes += 2 * (uint64) len;
	}
	return bytes;
}

bool
sift_agg_genkeys_slice(const SiftAggGenKeys *g, const SiftBatchSel *bs, SiftVec *const *keyvec, uint64 cap, SiftBatchIter *it, SiftBatchSel *out)
{
	uint64		bytes = 0;
	uint32		r;

	memset(out->mask, 0, sizeof(out->mask));
	out->n_raw = bs->n_raw;
	out->n_active = 0;
	out->all_active = out->has_sel = false;
	while (out->n_active == 0 || bytes < cap)
	{
		SiftBatchIter at = *it;

		if (!sift_batch_iter_next(it, &r))
			break;
		bytes += genkeys_row_bytes(g, keyvec, (uint16) r);
		if (out->n_active > 0 && bytes > cap)
		{
			*it = at;
			break;
		}
		out->mask[r >> 6] |= UINT64CONST(1) << (r & 63);
		out->n_active++;
	}
	return out->n_active > 0;
}

uint64
sift_agg_genkeys_bytes(const SiftAggGenKeys *g)
{
	uint64		bytes = 0;

	for (int i = 0; i < g->nkeys; i++)
		if (g->gen[i] != NULL)
			bytes += sift_genkey_bytes(g->gen[i]) + SIFT_VEC_LEN * sizeof(int64);
	for (int i = 0; i < g->nkeys; i++)
		for (int t = 0; t <= SVEC_NUM256; t++)
			bytes += g->raw[i][t] != NULL ? sift_rawkeys_bytes(g->raw[i][t]) : 0;
	return bytes + (uint64) g->dict_cap * 2 * sizeof(uint32);
}

bool
sift_agg_genkeys_is(const SiftAggGenKeys *g, int k)
{
	return g->gen[k] != NULL;
}

Oid
sift_agg_genkeys_typid(const SiftAggGenKeys *g, int k)
{
	return g->typid[k];
}

uint32
sift_agg_genkeys_hash(const SiftAggGenKeys *g, int k, int64 code)
{
	return sift_genkey_code_hash(g->gen[k], (uint32) code);
}

void
sift_agg_genkeys_put(const SiftAggGenKeys *g, int k, int64 code, SiftHugeBytes *out)
{
	const Datum d = sift_genkey_datum(g->gen[k], (uint32) code);
	const Size	room = datumEstimateSpace(d, false, g->typbyval[k], g->typlen[k]);
	char	   *at;

	at = (char *) sift_hbytes_room(out, room);
	datumSerialize(d, false, g->typbyval[k], g->typlen[k], &at);
	out->len = (Size) (at - (char *) out->buf);
}

int64
sift_agg_genkeys_get(SiftAggGenKeys *g, int k, const char **p)
{
	MemoryContext old = MemoryContextSwitchTo(g->scratch);
	char	   *at = (char *) *p;
	bool		isnull;
	const Datum d = datumRestore(&at, &isnull);
	const int64 code = sift_genkey_intern(g->gen[k], d);

	MemoryContextSwitchTo(old);
	MemoryContextReset(g->scratch);
	*p = at;
	return code;
}

bool
sift_agg_genkeys_equal(SiftAggGenKeys *g, int k, const char **a, const char **b)
{
	MemoryContext old = MemoryContextSwitchTo(g->scratch);
	char	   *pa = (char *) *a;
	char	   *pb = (char *) *b;
	bool		isnull;
	const Datum da = datumRestore(&pa, &isnull);
	const Datum db = datumRestore(&pb, &isnull);
	const bool	equal = sift_genkey_equal(g->gen[k], da, db);

	MemoryContextSwitchTo(old);
	MemoryContextReset(g->scratch);
	*a = pa;
	*b = pb;
	return equal;
}

void
sift_agg_genkeys_reset(SiftAggGenKeys *g)
{
	g->raw_presize = 0;
	memset(g->raw_probes, 0, sizeof(g->raw_probes));
	memset(g->raw_misses, 0, sizeof(g->raw_misses));
	memset(g->raw_bypass, 0, sizeof(g->raw_bypass));
	for (int i = 0; i < g->nkeys; i++)
		if (g->gen[i] != NULL)
		{
			sift_genkey_reset(g->gen[i]);
			for (int t = 0; t <= SVEC_NUM256; t++)
				if (g->raw[i][t] != NULL)
					sift_rawkeys_reset(g->raw[i][t]);
			g->nan_code[i] = 0;
		}
}

void
sift_agg_genkeys_free(SiftAggGenKeys *g)
{
	for (int i = 0; i < g->nkeys; i++)
		if (g->gen[i] != NULL)
		{
			sift_genkey_free(g->gen[i]);
			for (int t = 0; t <= SVEC_NUM256; t++)
				if (g->raw[i][t] != NULL)
					sift_rawkeys_free(g->raw[i][t]);
			pfree(g->codes[i]);
		}
	if (g->dict_seen != NULL)
	{
		pfree(g->dict_seen);
		pfree(g->dict_code);
	}
	MemoryContextDelete(g->scratch);
	pfree(g->spec.key);
	pfree(g);
}

#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "utils/fmgrprotos.h"
#include "utils/uuid.h"

#include "agg/distinct/distinct.h"
#include "agg/distinct/pg.h"
#include "core/scan_types.h"

void
sift_dkey_init(SiftDistinctKey *k, MemoryContext cx)
{
	sift_bytes_init(k, cx);
}

void
sift_dkey_reset(SiftDistinctKey *k)
{
	sift_bytes_reset(k);
}

void
sift_dkey_free(SiftDistinctKey *k)
{
	sift_bytes_free(k);
}

void
sift_dkey_null(SiftDistinctKey *k)
{
	sift_bytes_put1(k, 0);
}

void
sift_dkey_i64(SiftDistinctKey *k, int64 v)
{
	sift_bytes_put1(k, 1);
	sift_bytes_put(k, &v, sizeof(v));
}

void
sift_dkey_f64(SiftDistinctKey *k, double v)
{
	sift_dkey_i64(k, (int64) sift_distinct_f64_bits(v));
}

void
sift_dkey_bytes(SiftDistinctKey *k, const void *p, uint32 len)
{
	sift_bytes_put1(k, 2);
	sift_bytes_put(k, &len, sizeof(len));
	sift_bytes_put(k, p, len);
}

static void
sift_dkey_uuid(SiftDistinctKey *k, const void *bytes)
{
	sift_bytes_put1(k, 1);
	sift_bytes_put(k, bytes, UUID_LEN);
}

bool
sift_dkey_datum_type(Oid typid)
{
	return typid == NUMERICOID || typid == UUIDOID || typid == BYTEAOID;
}

void
sift_dkey_datum(SiftDistinctKey *k, Oid typid, Datum d)
{
	bytea	   *wire;

	if (typid == UUIDOID)
	{
		sift_dkey_uuid(k, DatumGetUUIDP(d));
		return;
	}
	if (typid == BYTEAOID)
	{
		wire = DatumGetByteaPP(d);
		sift_dkey_bytes(k, VARDATA_ANY(wire), VARSIZE_ANY_EXHDR(wire));
		if (PointerGetDatum(wire) != d)
			pfree(wire);
		return;
	}
	SIFT_INVARIANT(typid == NUMERICOID, "count distinct: a key from a datum of type %u", typid);
	wire = sift_distinct_numeric_wire(d);
	sift_dkey_bytes(k, VARDATA(wire), VARSIZE(wire) - VARHDRSZ);
	pfree(wire);
}

void
sift_dkey_vec(SiftDistinctKey *k, const SiftVec *v, uint32 row, const char *slab)
{
	switch (sift_vec_state_at(v, row))
	{
		case SIFT_CELL_STATE_NULL:
			sift_dkey_null(k);
			return;
		case SIFT_CELL_STATE_NAN:
			sift_bytes_put1(k, 3);
			return;
	}
	switch (v->type)
	{
		case SVEC_I32:
			sift_dkey_i64(k, ((const int32 *) v->data)[row]);
			break;
		case SVEC_BOOL:
			sift_dkey_i64(k, ((const uint8 *) v->data)[row]);
			break;
		case SVEC_I64:
		case SVEC_NUM64:
			sift_dkey_i64(k, ((const int64 *) v->data)[row]);
			break;
		case SVEC_NUM128:
			sift_bytes_put1(k, 1);
			sift_bytes_put(k, &((const SiftI128 *) v->data)[row], sizeof(SiftI128));
			break;
		case SVEC_F64:
			sift_dkey_f64(k, ((const double *) v->data)[row]);
			break;
		case SVEC_UUID:
			{
				uint8 bytes[UUID_LEN];

				sift_uuid16_bytes(&((const SiftUuid16 *) v->data)[row], bytes);
				sift_dkey_uuid(k, bytes);
				break;
			}
		case SVEC_DICT32:
			{
				const SiftGranuleDict *d = v->dict;
				const uint32 c = ((const uint32 *) v->data)[row];

				sift_dkey_bytes(k, d->bytes + d->off[c], d->off[c + 1] - d->off[c]);
			}
			break;
		case SVEC_STRVIEW:
			{
				const SiftStrView *s = &((const SiftStrView *) v->data)[row];

				sift_dkey_bytes(k, s->len <= 12 ? (const void *) s->prefix : slab != NULL ? (const void *) (slab + s->u.offset) : (const void *) s->u.ptr, s->len);
			}
			break;
		case SVEC_DATUM:
			sift_dkey_datum(k, v->typid, ((const Datum *) v->data)[row]);
			break;
		default:
			SIFT_INVARIANT(false, "count distinct: a key from a vector of type %d", (int) v->type);
	}
}

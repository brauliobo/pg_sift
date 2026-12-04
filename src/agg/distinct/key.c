#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "utils/fmgrprotos.h"
#include "utils/uuid.h"

#include "agg/dictseen.h"
#include "agg/distinct/distinct.h"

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
	int64		bits;

	if (v != v)
		bits = INT64_C(0x7FF8000000000000);
	else if (v == 0)
		bits = 0;
	else
		memcpy(&bits, &v, sizeof(bits));
	sift_dkey_i64(k, bits);
}

void
sift_dkey_bytes(SiftDistinctKey *k, const void *p, uint32 len)
{
	sift_bytes_put1(k, 2);
	sift_bytes_put(k, &len, sizeof(len));
	sift_bytes_put(k, p, len);
}

void
sift_dkey_uuid(SiftDistinctKey *k, const SiftUuid16 *u)
{
	sift_bytes_put1(k, 1);
	sift_bytes_put(k, u, sizeof(*u));
}

bool
sift_dkey_datum_type(Oid typid)
{
	return typid == NUMERICOID || typid == UUIDOID;
}

void
sift_dkey_datum(SiftDistinctKey *k, Oid typid, Datum d)
{
	bytea	   *wire;

	if (typid == UUIDOID)
	{
		sift_dkey_uuid(k, (const SiftUuid16 *) DatumGetUUIDP(d));
		return;
	}
	SIFT_INVARIANT(typid == NUMERICOID, "count distinct: a key from a datum of type %u", typid);
	wire = DatumGetByteaP(DirectFunctionCall1(numeric_send, d));
	/* Numeric's wire header has ndigits, weight, sign and display scale. */
	memset(VARDATA(wire) + 6, 0, sizeof(uint16));
	sift_dkey_bytes(k, VARDATA(wire), VARSIZE(wire) - VARHDRSZ);
	pfree(wire);
}

void
sift_dkey_group(SiftDistinctKey *k, const void *prefix, uint32 plen)
{
	sift_bytes_reset(k);
	sift_bytes_put(k, &plen, sizeof(plen));
	sift_bytes_put(k, prefix, plen);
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
			sift_dkey_uuid(k, &((const SiftUuid16 *) v->data)[row]);
			break;
		case SVEC_DICT32:
			{
				const SiftDictSrc *ds = v->dict;
				const uint32 c = ((const uint32 *) v->data)[row];

				sift_dkey_bytes(k, ds->bytes + ds->off[c], ds->off[c + 1] - ds->off[c]);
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

static inline uint32
dist_slot(const uint32 *gid, uint32 base, uint32 r)
{
	return base + (gid != NULL ? gid[r] : 0);
}

void
sift_distinct_add_i64(SiftDistinct *d, const SiftBatchSel *bs, const uint32 *gid, uint32 slot_base, const SiftVec *v)
{
	const int64 *x = v->data;
	SiftBatchIter it;
	uint32		r;

	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &r))
		if (sift_vec_valid_at(v, r))
			sift_distinct_add_u64(d, dist_slot(gid, slot_base, r), (uint64) x[r]);
}

void
sift_distinct_add_i32(SiftDistinct *d, const SiftBatchSel *bs, const uint32 *gid, uint32 slot_base, const SiftVec *v)
{
	const int32 *x = v->data;
	SiftBatchIter it;
	uint32		r;

	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &r))
		if (sift_vec_valid_at(v, r))
			sift_distinct_add_u64(d, dist_slot(gid, slot_base, r), (uint64) (int64) x[r]);
}

void
sift_distinct_add_uuid(SiftDistinct *d, const SiftBatchSel *bs, const uint32 *gid, uint32 slot_base, const SiftVec *v)
{
	const SiftUuid16 *x = v->data;
	SiftBatchIter it;
	uint32		r;

	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &r))
		if (sift_vec_valid_at(v, r))
			sift_distinct_add(d, dist_slot(gid, slot_base, r), &x[r], sizeof(SiftUuid16));
}

void
sift_distinct_add_str(SiftDistinct *d, const SiftBatchSel *bs, const uint32 *gid, uint32 slot_base, const SiftVec *v, const char *slab)
{
	const SiftStrView *x = v->data;
	SiftBatchIter it;
	uint32		r;

	sift_batch_iter_init(&it, bs);
	while (sift_batch_iter_next(&it, &r))
	{
		const SiftStrView *s = &x[r];
		const void *bytes;

		if (!sift_vec_valid_at(v, r))
			continue;
		if (s->len <= 12)
			bytes = s->prefix;
		else
			bytes = slab != NULL ? slab + s->u.offset : (const void *) s->u.ptr;
		sift_distinct_add(d, dist_slot(gid, slot_base, r), bytes, s->len);
	}
}

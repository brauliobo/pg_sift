#include "col/f2/preagg/sketch.h"
#include "col/hll.h"
#include "col/kll.h"
#include "col/f2/part/format.h"

#include "utils/date.h"
#include "utils/timestamp.h"

bool
sift_preagg_sketch_exact(const SiftPreaggSketchSpec *spec, const SiftColIn *col, const SiftDictEnc *dict, int n)
{
	for (int r = 0; r < n; r++)
	{
		if (col->tag != NULL && col->tag[r] != 0 && col->tag[r] != SIFT_COLTAG_JNULL)
			return false;
		if (spec->kind == SIFT_PSK_HLL_BYTES && col->s == NULL && (col->isnull == NULL || !col->isnull[r]) &&
			(dict == NULL || col->dcode == NULL || col->dcode[r] >= dict->n))
			return false;
	}
	return true;
}

static SiftHll *
hll_state(SiftPreaggSketch *sk, MemoryContext cx)
{
	if (sk->hll == NULL)
	{
		sk->hll = MemoryContextAlloc(cx, sizeof(SiftHll));
		sift_hll_init(sk->hll, cx);
	}
	return sk->hll;
}

static void
add_kll(SiftPreaggSketch *sk, const SiftPreaggSketchSpec *spec, const SiftColIn *col, int row, MemoryContext cx)
{
	double		value;

	if (col->kind == SIFT_CELL_F8)
		value = col->f[row];
	else
	{
		double		div = 1;

		if ((spec->kind == SIFT_PSK_KLL_DATE && DATE_NOT_FINITE((DateADT) col->i[row])) ||
			(spec->kind == SIFT_PSK_KLL_TIMESTAMP && TIMESTAMP_NOT_FINITE((Timestamp) col->i[row])))
			return;
		for (int s = 0; s < col->scale; s++)
			div *= 10;
		value = (double) col->i[row] / div;
	}
	if (!isfinite(value))
		return;
	if (sk->kll == NULL)
	{
		bool		ok;

		sk->kll = MemoryContextAlloc(cx, sizeof(SiftKll));
		ok = sift_kll_init(sk->kll, spec->k, cx);
		SIFT_INVARIANT(ok, "preagg sketch parameter k is in range");
	}
	sift_kll_add(sk->kll, value);
}

void
sift_preagg_sketch_add(SiftPreaggSketch *sk, const SiftPreaggSketchSpec *spec, const SiftColIn *col,
					  const SiftDictEnc *dict, int row, MemoryContext cx)
{
	uint64		hash;

	if (col->isnull != NULL && col->isnull[row])
		return;
	switch (spec->kind)
	{
		case SIFT_PSK_HLL32:
			hash = sift_hll_hash_i32((int32) col->i[row]);
			break;
		case SIFT_PSK_HLL64:
			hash = sift_hll_hash_i64(col->i[row]);
			break;
		case SIFT_PSK_HLL_BYTES:
			if (col->s != NULL)
				hash = sift_hll_hash_bytes(col->s[row], col->slen[row]);
			else
			{
				const uint32 code = col->dcode[row];

				hash = sift_hll_hash_bytes(dict->p[code], dict->len[code]);
			}
			break;
		default:
			add_kll(sk, spec, col, row, cx);
			return;
	}
	sift_hll_add(hll_state(sk, cx), hash);
}

bool
sift_preagg_sketch_merge(SiftPreaggSketch *sk, const SiftPreaggSketchSpec *spec, const uint8 *blob,
						uint32 len, MemoryContext cx)
{
	SiftKll		in;

	if (len == 0)
		return true;
	if (spec->kind < SIFT_PSK_KLL)
	{
		if (!sift_hll_check(blob, len))
			return false;
		sift_hll_merge_blob(hll_state(sk, cx), blob);
		return true;
	}
	if (!sift_kll_decode(&in, blob, len, cx))
		return false;
	if (in.k != spec->k || (sk->kll != NULL && PG_UINT64_MAX - sk->kll->n < in.n))
	{
		sift_kll_free(&in);
		return false;
	}
	if (sk->kll == NULL)
	{
		sk->kll = MemoryContextAlloc(cx, sizeof(SiftKll));
		*sk->kll = in;
	}
	else
	{
		sift_kll_merge(sk->kll, &in);
		sift_kll_free(&in);
	}
	return true;
}

SiftPreaggSketchRef
sift_preagg_sketch_write(const SiftPreaggSketch *sk, const SiftPreaggSketchSpec *spec, SiftPartBuf *data)
{
	SiftPreaggSketchRef ref = {0};

	if (sk->state == NULL)
		return ref;
	ref.off = (uint32) data->len;
	if (spec->kind < SIFT_PSK_KLL)
	{
		StringInfoData out;

		initStringInfo(&out);
		sift_hll_encode(sk->hll, &out);
		sift_part_buf_append(data, out.data, out.len);
		ref.len = out.len;
		pfree(out.data);
	}
	else
	{
		const uint32 bytes = sift_kll_wire_size(sk->kll);

		sift_part_buf_reserve(data, bytes);
		ref.len = sift_kll_encode(sk->kll, (uint8 *) data->data + data->len, bytes);
		data->len += ref.len;
	}
	return ref;
}

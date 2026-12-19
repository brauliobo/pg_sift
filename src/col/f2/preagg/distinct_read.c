/*
 * col/f2/preagg/distinct_read.c - the sets of distinct values of SEC_PREAGG version 2 as the reader sees them (col/f2/preagg/distinct.h): an
 * integer set read in order with its multiplicities, and any set unpacked to its values.
 */
#include "core/host.h"

#include "col/f2/preagg/distinct.h"
#include "core/par/arena.h"
#include "core/span.h"
#include "core/varint.h"

bool
sift_preagg_dist_iter_init(SiftPreaggDistIter *it, const SiftPreaggDistRef *ref, const uint8 *bytes)
{
	const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

	*it = (SiftPreaggDistIter) {.mode = mode,.span = sift_span_make(bytes, ref->len)};
	if (mode == SIFT_PDIST_INLINE_I64)
	{
		it->n = 1;
		it->last = (int32) ref->off;
		it->one = ref->count;
		it->span.len = 0;
		return ref->len == 0 && ref->count != 0 && ref->count <= 3;
	}
	if (mode == SIFT_PDIST_I64_LIST)
	{
		it->n = ref->count;
		it->fixed = true;
		it->counts = bytes + (Size) ref->count * sizeof(int64);
		it->span.len = (Size) ref->count * sizeof(int64);
		return ref->count != 0 && ref->count <= SIFT_PAG_DIST_LIST_MAX && (uint64) ref->count * sizeof(int64) + (ref->count + 3) / 4 <= ref->len;
	}
	if (mode == SIFT_PDIST_I64_DELTA_C || mode == SIFT_PDIST_I64_COUNTED)
	{
		uint8		hdr;

		if (!sift_span_try_read_u8(&it->span, &hdr))
			return false;
		it->fixed = (hdr & SIFT_PDIST_C_FIXED) != 0;
		it->n = hdr >> 2;
		if (it->n == 0 && !sift_span_try_read_varint32(&it->span, &it->n))
			return false;
		if (it->n == 0 || it->n > SIFT_PAG_DIST_PACKED_MAX || (ref->count != 0 && it->n <= 255 && it->n != ref->count))
			return false;
		it->one = (hdr & SIFT_PDIST_C_ALL_ONE) != 0;
		if (mode == SIFT_PDIST_I64_COUNTED)
			return it->one == 0;
	}
	else
	{
		uint16		n16;
		SiftSpan	value;

		it->fixed = mode == SIFT_PDIST_I64_FIXED;
		if (!sift_span_try_take(&it->span, sizeof(n16), &value))
			return false;
		memcpy(&n16, value.ptr, sizeof(n16));
		it->n = n16;
		if (it->n <= SIFT_PAG_DIST_LIST_MAX || it->n > SIFT_PAG_DIST_PACKED_MAX || it->span.len < sizeof(int64) + (it->n + 3) / 4)
			return false;
	}
	if (it->one == 0)
	{
		const uint32 nmult = (it->n + 3) / 4;

		if (it->span.len < nmult)
			return false;
		it->span.len -= nmult;
		it->counts = it->span.ptr + it->span.len;
	}
	return true;
}

static bool
iter_bad(SiftPreaggDistIter *it)
{
	it->bad = true;
	return false;
}

/* The multiplicity of the value just read: exact, or SIFT_PDIST_MULT_SAT for a code of 3 of the 2-bit encodings */
static bool
iter_mult(SiftPreaggDistIter *it, uint32 i, uint32 *mult)
{
	uint64		exact;
	uint8		code;

	if (it->mode != SIFT_PDIST_I64_COUNTED)
	{
		code = it->counts == NULL ? it->one : (it->counts[i >> 2] >> ((i & 3) * 2)) & 3;
		*mult = code == 3 ? SIFT_PDIST_MULT_SAT : code;
		return true;
	}
	if (!sift_span_try_read_varint(&it->span, &exact) || exact == 0 || exact >= SIFT_PDIST_MULT_SAT)
		return false;
	*mult = (uint32) exact;
	return true;
}

/* The next value and its multiplicity, ascending; false at the end, or with it->bad set when the bytes are malformed */
bool
sift_preagg_dist_iter_next(SiftPreaggDistIter *it, int64 *value, uint32 *mult)
{
	const uint32 i = it->i;
	int64		v;

	if (i == it->n)
	{
		it->bad = it->span.len != 0;
		return false;
	}
	if (it->mode == SIFT_PDIST_INLINE_I64)
		v = it->last;
	else if (it->fixed || (i == 0 && it->mode == SIFT_PDIST_I64_DELTA))
	{
		SiftSpan	raw;

		if (!sift_span_try_take(&it->span, sizeof(v), &raw))
			return iter_bad(it);
		memcpy(&v, raw.ptr, sizeof(v));
	}
	else
	{
		uint64		z;

		if (!sift_span_try_read_varint(&it->span, &z))
			return iter_bad(it);
		v = i == 0 ? sift_unzigzag(z) : (int64) ((uint64) it->last + z);
	}
	if (!iter_mult(it, i, mult) || (i != 0 && v <= it->last) || (*mult == 0 && it->mode != SIFT_PDIST_I64_LIST))
		return iter_bad(it);
	it->last = v;
	it->i++;
	*value = v;
	return true;
}

uint32
sift_preagg_distinct_unpack(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *values,
						   uint32 *mult, uint32 cap)
{
	SiftPreaggDistIter it;
	int64		v;
	uint32		m;

	if (!sift_preagg_dist_iter_init(&it, ref, bytes))
		return UINT32_MAX;
	while (sift_preagg_dist_iter_next(&it, &v, &m))
		if (it.i <= cap)
		{
			if (values != NULL)
				values[it.i - 1] = v;
			if (mult != NULL)
				mult[it.i - 1] = m;
		}
	return it.bad ? UINT32_MAX : Min(it.n, cap + 1);
}

uint32
sift_preagg_dist_decode(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap)
{
	uint32		n = 0;

	switch (ref->mode & SIFT_PDIST_MODE_MASK)
	{
		case SIFT_PDIST_U32_LIST:
			for (uint32 i = 0; i < ref->len / sizeof(uint32); i++)
			{
				uint32		v;

				memcpy(&v, bytes + i * sizeof(v), sizeof(v));
				if (n == cap)
					return cap + 1;
				out[n++] = v;
			}
			break;
		case SIFT_PDIST_I64_LIST:
			{
				const uint32 count = ref->count;
				const uint32 mb = (count + 3) / 4;

				if (count > SIFT_PAG_DIST_LIST_MAX || (uint64) count * sizeof(int64) + mb > ref->len)
					return UINT32_MAX;
				for (uint32 i = 0; i < count; i++)
				{
					const uint8 m = (bytes[count * sizeof(int64) + (i >> 2)] >> ((i & 3) * 2)) & 3;

					if (m == 0)
						continue;
					if (n == cap)
						return cap + 1;
					memcpy(&out[n++], bytes + i * sizeof(int64), sizeof(int64));
				}
				break;
			}
		case SIFT_PDIST_INLINE_I64:
			if (cap == 0)
				return 1;
			out[0] = (int32) ref->off;
			return 1;
		case SIFT_PDIST_INLINE_U32:
			if (cap == 0)
				return 1;
			out[0] = (int64) ref->off;
			return 1;
		case SIFT_PDIST_I64_DELTA:
		case SIFT_PDIST_I64_FIXED:
		case SIFT_PDIST_I64_DELTA_C:
		case SIFT_PDIST_I64_COUNTED:
			return sift_preagg_distinct_unpack(ref, bytes, out, NULL, cap);
		case SIFT_PDIST_DICT_BM:
			for (uint32 i = 0; i < ref->len; i++)
				for (uint32 bits = bytes[i]; bits != 0; bits &= bits - 1)
				{
					if (n == cap)
						return cap + 1;
					out[n++] = (int64) i * 8 + __builtin_ctz(bits);
				}
			break;
		default:
			break;
	}
	return n;
}

uint32
sift_preagg_dist_values(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap)
{
	const uint32 n = sift_preagg_dist_decode(ref, bytes, out, cap);

	if (n == UINT32_MAX)
		SIFT_FAIL_CORRUPT("sift: a list of distinct values is longer than its bytes");
	return n;
}

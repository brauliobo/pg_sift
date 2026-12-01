/*
 * col/f2/agg/unnest/json.c - the leaf of a key of a document as a column of the rows of an unnest: a row whose value the leaf could not hold has it as the payload of its exception, converted as
 * the statement reads it. A row whose conversion raises is read from the heap (UnRun.raised), where the quals of the statement decide in PostgreSQL's order whether it reaches the cast.
 */
#include "postgres.h"

#include "col/shred/pg.h"
#include "col/f2/agg/unnest/int.h"

/* the type the statement reads column i as */
static Oid
json_type(const UnRun *u, int i)
{
	return u->cols[i].cls == SAGG_C_TEXT ? TEXTOID : u->cols[i].typid;
}

/* column i is an integer the leaf holds as such: a row it could not hold has the integer in its payload */
static bool
json_held(const UnRun *u, int i)
{
	return u->cols[i].cls == SAGG_C_I64 && !u->cols[i].jint;
}

/* the value of row r of column i that its leaf could not hold, from the payload of its exception (*payload, NULL: none) */
static SiftAggJsonExc
json_read(UnRun *u, int i, uint16 r, SiftAggJsonValue *val, const char **payload, uint32 *len)
{
	*payload = sift_f2_pull_payload(u->pull, u->pcol[i], r, len);
	return *payload == NULL || json_held(u, i) ? SAGG_JX_NULL : sift_agg_json_exception_read(json_type(u, i), false, *payload, *len, u->bcx, val);
}

void
sift_f2_unnest_json_column(UnRun *u, int i, const SiftF2ExtBatch *b, const SiftBatchSel *bs)
{
	const SiftVec *src = &b->col[i];
	const size_t width = sift_gather_width(src->type);
	const int	words = (b->n + 63) / 64;

	memcpy(u->jdata[i], src->data, b->n * width);
	if (src->all_valid)
		memset(u->jvalid[i], 0xff, words * sizeof(uint64));
	else
		memcpy(u->jvalid[i], src->valid, words * sizeof(uint64));
	for (int w = 0; w < words; w++)
		for (uint64 bits = bs->mask[w] & ~u->jvalid[i][w]; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));
			uint32		len;
			const char *payload;
			SiftAggJsonValue val;
			const SiftAggJsonExc res = json_read(u, i, r, &val, &payload, &len);

			if (res == SAGG_JX_RAISES)
				u->raised[w] |= UINT64CONST(1) << (r & 63);
			if (json_held(u, i) && payload != NULL && sift_shred_held_int(payload, len, &((int64 *) u->jdata[i])[r]))
				u->jvalid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
			if (res != SAGG_JX_VALUE)
				continue;
			if (u->cols[i].cls == SAGG_C_F64)
				((double *) u->jdata[i])[r] = sift_agg_json_float(json_type(u, i), val.value);
			else if (u->cols[i].cls == SAGG_C_TEXT)
				((SiftStrView *) u->jdata[i])[r] = sift_vstr_make(val.text, val.tlen);
			else
				((int64 *) u->jdata[i])[r] = sift_agg_json_int(json_type(u, i), val.value);
			u->jvalid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
		}
	u->fv[i].data = u->jdata[i];
	u->fv[i].valid = u->jvalid[i];
	u->fv[i].all_valid = false;
}

void
sift_f2_unnest_json_raise(UnRun *u, uint32 r)
{
	for (int i = 0; i < u->ncols; i++)
	{
		uint32		len;
		const char *payload;
		SiftAggJsonValue val;

		if (u->cols[i].json && u->cols[i].read && !u->cols[i].member && u->cols[i].mask == 0 && !((u->jvalid[i][r >> 6] >> (r & 63)) & 1) &&
			json_read(u, i, (uint16) r, &val, &payload, &len) == SAGG_JX_RAISES)
			sift_agg_json_exception_raise(json_type(u, i), false, payload, len, u->bcx);
	}
}

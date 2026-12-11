/*
 * col/granule/enc_alp.c - the NaNs an ALP chunk (put_alp of col/granule/enc.c) holds apart from its keys, read by col/granule/dec_alp.c: sift_col_f8_key folds every NaN to one,
 * so a NaN of another sign or payload is put after the blob, its position and its bits, and their count in the second word of the blob's header.
 */
#include "core/host.h"

#include "lib/stringinfo.h"

#include "col/granule/int.h"
#include "core/cmp.h"
#include "core/par/sbuf.h"

static bool
alp_patched(double v, int64 key)
{
	const double back = sift_col_f8_from_key(key);

	return v != v && memcmp(&v, &back, sizeof(v)) != 0;
}

uint32
sift_alp_npatch(const double *vals, const int64 *keys, int nn)
{
	uint32		n = 0;

	for (int i = 0; i < nn; i++)
		n += alp_patched(vals[i], keys[i]);
	return n;
}

/* The positions of the patched values ascending and padded to 8, then their bits */
void
sift_alp_put(StringInfo s, const StringInfoData *blob, const double *vals, const int64 *keys, int nn, uint32 npatch)
{
	const uint32 start = s->len;

	sift_cc_blob_put(s, blob);
	memcpy(s->data + start + 4, &npatch, sizeof(npatch));
	if (npatch == 0)
		return;
	for (uint32 i = 0; i < (uint32) nn; i++)
		if (alp_patched(vals[i], keys[i]))
			sift_sb_append(s, (const char *) &i, sizeof(i));
	sift_sb_pad8(s);
	for (int i = 0; i < nn; i++)
		if (alp_patched(vals[i], keys[i]))
			sift_sb_append(s, (const char *) &vals[i], sizeof(double));
}

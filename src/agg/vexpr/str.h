/*
 * agg/vexpr/str.h - the text kernels the expression compiler of Sift Aggregate uses beside the register machine of agg/vexpr/vexpr.h: lower, btrim and split_part of a text column (a
 * pipeline of steps over the strings of a batch), comparisons and IN lists of text with the three-valued logic of SQL and a pool of the strings a batch makes.
 *
 * A string result is a SiftStrView: a slice of its input when it can be (btrim, split_part), a string of the arena of the batch when it cannot (lower); the arena is reset for every batch of
 * SIFT_VEC_LEN rows. The register machine keeps 8-byte values in its registers and a SiftStrView is 16 bytes, so these results leave as vectors of their own and the booleans as the
 * (true, known) bitmaps of a SiftVexprMaskIn, which the machine composes with AND, OR, NOT and CASE as it does a boolean column.
 *
 * Portable: only core/host.h and agg/vec.h.
 */
#ifndef SIFT_AGG_VEXPR_STR_H
#define SIFT_AGG_VEXPR_STR_H

#include "core/host.h"

#include "agg/vec.h"

/* ---- strings ---- */

static inline const char *
sift_vstr_bytes(const SiftStrView *v)
{
	return v->len <= 12 ? (const char *) v + 4 : v->u.ptr;
}

static inline SiftStrView
sift_vstr_make(const char *p, uint32 len)
{
	SiftStrView v;

	memset(&v, 0, sizeof(v));
	v.len = len;
	if (len > 12)
	{
		memcpy(v.prefix, p, 4);
		v.u.ptr = p;
	}
	else if (len > 0)
		memcpy((char *) &v + 4, p, len);
	return v;
}

#endif							/* SIFT_AGG_VEXPR_STR_H */

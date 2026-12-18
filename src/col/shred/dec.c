/*
 * col/shred/dec.c - the decimal text of a JSON number: its digits, whether it is an integer, and its float4 / float8 for a leaf of the shredder (col/shred/shred.c).
 */
#include "core/host.h"
#include "core/sift.h"

#include <errno.h>
#include <math.h>
#include <stdlib.h>
#include <string.h>

#include "col/shred/int.h"

#define ISDIG(c)	((c) >= '0' && (c) <= '9')

/* a slice of bytes as the C string strtod and strtof need: they read until a byte that ends a number, which a slice of a larger buffer may not have
 * before its end; the copy is on the stack up to 255 bytes */
typedef struct SiftCStrBuf
{
	char	   *s;
	char		stack[256];
} SiftCStrBuf;

/* p[0..len) and a '\0' after it, in b */
static const char *
sift_cstr_of(SiftCStrBuf *b, const char *p, Size len)
{
	if (len >= MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a string of %zu bytes is too large", len),
						errhint("Store values shorter than 1 GB.")));
	b->s = len < sizeof(b->stack) ? b->stack : palloc(len + 1);
	if (len > 0)
		memcpy(b->s, p, len);
	b->s[len] = '\0';
	return b->s;
}

static void
sift_cstr_done(SiftCStrBuf *b)
{
	if (b->s != b->stack)
		pfree(b->s);
}

/* [+-]digits[.digits][(e|E)[+-]digits] covering the whole text, at least one digit */
bool
sift_shred_dec_parse(const char *s, int len, SiftShredDec *d)
{
	const char *p = s,
			   *e = s + len;

	memset(d, 0, sizeof(*d));
	if (p < e && (*p == '-' || *p == '+'))
		d->neg = *p++ == '-';
	d->ip = p;
	while (p < e && ISDIG(*p))
		p++;
	d->nint = p - d->ip;
	d->fp = p;
	if (p < e && *p == '.')
	{
		d->fp = ++p;
		while (p < e && ISDIG(*p))
			p++;
		d->nfrac = p - d->fp;
	}
	if (d->nint + d->nfrac == 0)
		return false;
	if (p < e && (*p == 'e' || *p == 'E'))
	{
		bool		eneg = false;

		p++;
		if (p < e && (*p == '+' || *p == '-'))
			eneg = *p++ == '-';
		if (p >= e || !ISDIG(*p))
			return false;
		for (; p < e && ISDIG(*p); p++)
			if (d->ex < 100000)
				d->ex = d->ex * 10 + (*p - '0');
		if (eneg)
			d->ex = -d->ex;
	}
	return p == e;
}

/* The magnitude when the number is an integer below 10^19; false for a fraction or a larger number */
bool
sift_shred_dec_integral(const SiftShredDec *d, uint64 *mag)
{
	int			total = d->nint + d->nfrac,
				lead = 0,
				end;
	long		scale;

	if (d->ex == 0 && d->nfrac == 0 && d->nint <= 18)
	{
		*mag = 0;
		for (int i = 0; i < d->nint; i++)
			*mag = *mag * 10 + (d->ip[i] - '0');
		return true;
	}
#define DIG(i)	((i) < d->nint ? d->ip[i] : d->fp[(i) - d->nint])
	while (lead < total && DIG(lead) == '0')
		lead++;
	*mag = 0;
	if (lead == total)
		return true;
	for (end = total; DIG(end - 1) == '0'; end--)
		;
	scale = d->ex - d->nfrac + (total - end);
	if (scale < 0 || (end - lead) + scale > 19)
		return false;
	for (int i = lead; i < end; i++)
		*mag = *mag * 10 + (DIG(i) - '0');
	for (long k = 0; k < scale; k++)
		*mag *= 10;
#undef DIG
	return true;
}

/*
 * float4 / float8 of the decimal text: the correctly rounded value strtof / strtod give, which is what float4in / float8in return
 * (the backend keeps LC_NUMERIC at "C"). Like them, a result that is infinite or rounds to zero is out of range; denormals are not.
 * Short decimals that are exact in the type skip the library. A fraction whose float8 rounds to an integer below SIFT_F8_EXACT_INT is out of range too: an integral value of a float8 leaf is its
 * number exactly (sift_f8_exact_int). Up to 15 digits no fraction rounds to an integer, as half the spacing of the doubles is below the last digit.
 */
bool
sift_shred_dec_float(const SiftShredDec *d, const char *text, int len, bool is4, double *out)
{
	double		v;
	char	   *end;
	uint64		mag;
	bool		ok;

	/* up to 15 digits are exact in a double and so are the powers of ten up to 10^22: one division is the correctly rounded value strtod gives (a float4 only for an integer) */
	if (d->ex == 0 && d->nint + d->nfrac <= 15 && (!is4 || d->nfrac == 0))
	{
		static const double pow10[] = {1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15};
		uint64		m = 0;

		for (int i = 0; i < d->nint; i++)
			m = m * 10 + (d->ip[i] - '0');
		for (int i = 0; i < d->nfrac; i++)
			m = m * 10 + (d->fp[i] - '0');
		if (!is4 || m <= (UINT64CONST(1) << 24))
		{
			*out = m == 0 ? 0.0 : (d->neg ? -(double) m : (double) m) / pow10[d->nfrac];
			return true;
		}
	}
	{
		SiftCStrBuf b;
		const char *cs = sift_cstr_of(&b, text, len);

		errno = 0;
		v = is4 ? (double) strtof(cs, &end) : strtod(cs, &end);
		ok = end == cs + len && !isinf(v) && !(errno == ERANGE && v == 0);
		sift_cstr_done(&b);
	}
	if (!ok)
		return false;
	if (!is4 && sift_f8_exact_int(v) && !sift_shred_dec_integral(d, &mag))
		return false;
	*out = v == 0 ? 0.0 : v;
	return true;
}

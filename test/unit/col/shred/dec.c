/*
 * test/unit/col/shred/dec.c - the float of a JSON number read from a slice of a larger buffer (col/shred/dec.c): the slice has no terminator, so the library
 * must read a copy of it, never the bytes after it. Each text sits in an allocation of exactly its length (AddressSanitizer sees a byte read past it), and
 * then before more digits, which must not count.
 */
#include "postgres.h"

#include <math.h>
#include <stdlib.h>

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/shred/int.h"

static void
check_float(const char *text, bool is4)
{
	const int	len = (int) strlen(text);
	char	   *exact = malloc(len);
	char	   *longer = malloc(len + 8);
	SiftShredDec d;
	double		got,
				want = is4 ? (double) strtof(text, NULL) : strtod(text, NULL);

	memcpy(exact, text, len);
	SIFT_CHECK(sift_shred_dec_parse(exact, len, &d));
	SIFT_CHECKF(sift_shred_dec_float(&d, exact, len, is4, &got) && got == want, "%s exact: %.17g, want %.17g", text, got, want);
	memcpy(longer, text, len);
	memcpy(longer + len, "98765432", 8);
	SIFT_CHECK(sift_shred_dec_parse(longer, len, &d));
	SIFT_CHECKF(sift_shred_dec_float(&d, longer, len, is4, &got) && got == want, "%s before digits: %.17g, want %.17g", text, got, want);
	free(exact);
	free(longer);
}

int
main(void)
{
	char		wide[600];

	check_float("1.2345678901234567", false);
	check_float("-0.000012345678901234567", false);
	check_float("123456789012345678e-3", false);
	check_float("3.4028234e38", true);
	check_float("1.1754944e-38", true);
	check_float("16777217", true);
	/* past the stack copy of the slice */
	wide[0] = '0';
	wide[1] = '.';
	for (size_t i = 2; i < sizeof(wide) - 1; i++)
		wide[i] = (char) ('0' + i % 10);
	wide[sizeof(wide) - 1] = '\0';
	check_float(wide, false);
	return sift_check_summary();
}

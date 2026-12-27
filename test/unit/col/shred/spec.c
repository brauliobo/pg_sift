#include "postgres.h"

#include "col/shred/shred.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static void
parse(void *input)
{
	(void) sift_shred_spec_parse(input);
}

static void
check_error(const char *input, const char *message, const char *hint)
{
	SIFT_CHECK(!pgshim_try(parse, (void *) input));
	SIFT_CHECKF(strcmp(pgshim_errmsg, message) == 0, "%s", pgshim_errmsg);
	SIFT_CHECK(strcmp(pgshim_errhint, hint ? hint : "") == 0);
}

static void
check_limits(void)
{
	StringInfoData spec;

	initStringInfo(&spec);
	for (int i = 1; i <= 1025; i++)
	{
		appendStringInfo(&spec, "%sc%d int4", i == 1 ? "" : ", ", i);
		if (i == 256)
			SIFT_CHECK(sift_shred_spec_parse(spec.data)->ncols == 256);
	}
	check_error(spec.data, "sift shred paths: more than 1024 columns at position 11182",
				"Declare fewer paths, or use a wildcard path.");

	resetStringInfo(&spec);
	for (int i = 1; i <= 256; i++)
	{
		appendStringInfo(&spec, "%sg%d[] int4", i == 1 ? "" : ", ", i);
		if (i == 255)
			SIFT_CHECK(sift_shred_spec_parse(spec.data)->ngroups == 256);
	}
	check_error(spec.data, "sift shred paths: more than 255 arrays and wildcards at position 3208",
				"Declare fewer nested arrays or wildcards.");

	resetStringInfo(&spec);
	for (int i = 0; i < 20000; i++)
		appendStringInfoString(&spec, "a int4,");
	appendStringInfoString(&spec, "b int4");
	check_error(spec.data, "sift shred paths: the spec has more than 65536 bytes",
				"Declare fewer paths, or a wildcard path for the keys of an object.");
}

int
main(void)
{
	static const struct
	{
		const char *input, *want;
	} good[] = {
		{ "attributes->locale text, metrics.* float4, items[]{category text, sku text, kind text, qty int4, price float4}, notes[]{type text, author_kind text}",
		  "attributes.locale text, metrics.* float4, items[].category text, items[].sku text, items[].kind text, items[].qty int4, items[].price float4, notes[].type text, notes[].author_kind text" },
		{ "a.b int4, a.c text, a.d.e bool", "a.b int4, a.c text, a.d.e bool" },
		{ "A INT, b SmallInt, c BIGINT, d Real, e DOUBLE PRECISION, f double, g boolean, h Text",
		  "A int4, b int2, c int8, d float4, e float8, f float8, g bool, h text" },
		{ "items[].sku text, items[]{qty int4}, items[].price float4",
		  "items[].sku text, items[].qty int4, items[].price float4" },
		{ "a[]{b[]{c int4, d text}, e float8}, f int8", "a[].b[].c int4, a[].b[].d text, a[].e float8, f int8" },
		{ "m[][] float4, t[] text(64), w.*{x int4, y[] text}", "m[][] float4, t[] text(64), w.*.x int4, w.*.y[] text" },
		{ "a.*.* int4", "a.*.* int4" },
		{ "a.* [] text", "a.*[] text" },
		{ " \"a.b\" -> \"c d\" text ,\"say \"\"hi\"\"\" int4", "\"a.b\".\"c d\" text, \"say \"\"hi\"\"\" int4" },
		{ "a\n->\tb[ ]\n  text", "a.b[] text" },
		{ "naïve int4, ключ text", "naïve int4, ключ text" },
		{ "$id int8, 2024 text", "$id int8, 2024 text" },
		{ "a1.b2.c3.d4.e5.f6.g7.h8.i9.j10.k11.l12.m13.n14.o15.p16 int4",
		  "a1.b2.c3.d4.e5.f6.g7.h8.i9.j10.k11.l12.m13.n14.o15.p16 int4" },
	};
	static const struct
	{
		const char *input, *error, *hint;
	} bad[] = {
		{ "", "sift shred paths: expected a key at the start of a path at position 1", NULL },
		{ "a",
		  "sift shred paths: expected a type after the path (bool, int2, int4, int8, float4, float8, text or astext) at position 2",
		  "Name the type of every path, 'doc.id int4, doc.items[]{sku text}'; 'auto' lets the build choose the paths from the documents." },
		{ "a nope",
		  "sift shred paths: unknown type \"nope\" (bool, int2, int4, int8, float4, float8, text or astext) at position 3",
		  NULL },
		{ "a int4,", "sift shred paths: expected a key at the start of a path at position 8", NULL },
		{ "a int4 b text", "sift shred paths: expected \",\" or the end of the paths at position 8", NULL },
		{ "a int4 junk", "sift shred paths: expected \",\" or the end of the paths at position 8", NULL },
		{ "a.b.", "sift shred paths: expected a key at position 5", NULL },
		{ "a - b int4",
		  "sift shred paths: unexpected \"-\" (a separator is \".\" or \"->\"; quote keys that contain it) at position 3",
		  NULL },
		{ "a[ int4", "sift shred paths: expected \"[]\" at position 2", NULL },
		{ "\"a int4", "sift shred paths: unterminated quoted key at position 1", NULL },
		{ "a int4 #", "sift shred paths: unexpected character \"#\" at position 8", NULL },
		{ "\"\" int4", "sift shred paths: empty key at position 1", NULL },
		{ "* int4", "sift shred paths: expected a key at the start of a path at position 1", NULL },
		{ "[] int4", "sift shred paths: expected a key at the start of a path at position 1", NULL },
		{ "a text(", "sift shred paths: expected the length in bytes at position 8", NULL },
		{ "a text(x)", "sift shred paths: the length of a text is a number of bytes at position 8", NULL },
		{ "a text(0)", "sift shred paths: the length of a text is between 1 and 1048576 bytes at position 8", NULL },
		{ "a text(2000000)", "sift shred paths: the length of a text is between 1 and 1048576 bytes at position 8",
		  NULL },
		{ "a text(10", "sift shred paths: expected \")\" at position 10", NULL },
		{ "a int4(10)", "sift shred paths: expected \",\" or the end of the paths at position 7", NULL },
		{ "a {b int4}",
		  "sift shred paths: a group of keys needs an array (key[]) or a wildcard (key.*) before it at position 3",
		  NULL },
		{ "a[] {}", "sift shred paths: expected a key at position 6", NULL },
		{ "a[] {b int4", "sift shred paths: expected \"}\" at position 12", NULL },
		{ "a[] {b int4} c", "sift shred paths: expected \",\" or the end of the paths at position 14", NULL },
		{ "a int4, a text", "sift shred paths: path \"a\" is declared twice at position 9", NULL },
		{ "a int4, a.b text", "sift shred paths: path \"a\" is used as a value and as an object at position 9", NULL },
		{ "a.b text, a int4", "sift shred paths: path \"a\" is used as an object and as a value at position 11", NULL },
		{ "a.* int4, a.b int4", "sift shred paths: path \"a\" is used as a wildcard and as an object at position 11",
		  NULL },
		{ "a.b int4, a.* int4", "sift shred paths: path \"a\" is used as an object and as a wildcard at position 11",
		  NULL },
		{ "a[] int4, a.b int4", "sift shred paths: path \"a\" is used as an array and as an object at position 11",
		  NULL },
		{ "a[] int4, a.* int4", "sift shred paths: path \"a\" is used as an array and as a wildcard at position 11",
		  NULL },
		{ "a[].b int4, a[] int4", "sift shred paths: path \"a[]\" is used as an object and as a value at position 14",
		  NULL },
		{ "a[]{b int4, b text}", "sift shred paths: path \"a[].b\" is declared twice at position 13", NULL },
		{ "a1.b2.c3.d4.e5.f6.g7.h8.i9.j10.k11.l12.m13.n14.o15.p16.q17 int4",
		  "sift shred paths: a path has at most 16 steps at position 56", "Shorten the path to at most 16 steps." },
	};
	SiftShredSpec *a = sift_shred_spec_parse("a int4");
	SiftShredSpec *b = sift_shred_spec_parse(" a   INT4 ");

	SIFT_CHECK(strlen(sift_shred_spec_deparse(a)) == 6);
	SIFT_CHECK(strcmp(sift_shred_spec_deparse(a), sift_shred_spec_deparse(b)) == 0);
	SIFT_CHECK(a->fingerprint == b->fingerprint);
	for (size_t i = 0; i < lengthof(good); i++)
		SIFT_CHECK(strcmp(sift_shred_spec_deparse(sift_shred_spec_parse(good[i].input)), good[i].want) == 0);
	for (size_t i = 0; i < lengthof(bad); i++)
		check_error(bad[i].input, bad[i].error, bad[i].hint);
	check_limits();
	return sift_check_summary();
}

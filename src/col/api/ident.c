#include "col/api/ident.h"

#include <ctype.h>

/*
 * One name of a list in an option, from *pp up to the first character of stops (or the end); *pp is left on it. Blanks, tabs and newlines around the name go.
 * "A name in double quotes" is taken as written ("" stands for a quote), so a column may be called "Order Date" or "a,b"; any other name is taken as written
 * too, case included: the names of JSON keys are case-sensitive, and the options the build wrote in earlier releases carry the column names as they are.
 */
char *
sift_ident_take(const char **pp, const char *stops)
{
	const char *p = *pp;
	StringInfoData name;

	while (isspace((unsigned char) *p))
		p++;
	initStringInfo(&name);
	if (*p == '"')
	{
		const char *open = p++;

		for (; *p != '"' || p[1] == '"'; p++)
		{
			if (*p == '\0')
				ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid list of column names: the quote that opens at \"%s\" is not closed", open)));
			appendStringInfoChar(&name, *p);
			p += *p == '"';
		}
		for (p++; isspace((unsigned char) *p); p++)
			;
		if (*p != '\0' && strchr(stops, *p) == NULL)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid list of column names: \"%s\" follows a quoted name", p)));
	}
	else
	{
		const char *end;

		for (end = p; *end != '\0' && strchr(stops, *end) == NULL; end++)
			;
		for (*pp = end; end > p && isspace((unsigned char) end[-1]); end--)
			;
		appendBinaryStringInfo(&name, p, end - p);
		p = *pp;
	}
	*pp = p;
	return name.data;
}

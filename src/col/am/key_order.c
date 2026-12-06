/*
 * col/am/key_order.c - the text of the key_order option: a list of at most SIFT_KEY_ORDER_MAX columns, each "name [ASC | DESC] [NULLS FIRST | NULLS LAST]" as ORDER BY writes them.
 */
#include "postgres.h"

#include "col/am.h"
#include "col/api/ident.h"
#include "core/limits.h"
#include "core/range.h"

#define SYNTAX "a list of column names, each with an optional ASC or DESC and NULLS FIRST or NULLS LAST ('group, key' for two)"

static bool
word_is(const char *w, size_t n, const char *word)
{
	return strlen(word) == n && pg_strncasecmp(w, word, n) == 0;
}

/* The last word of [start, end), a run of letters that a blank precedes: its place in *w and *n, and where the text before it ends (without the blanks) in *before */
static bool
last_word(const char *start, const char *end, const char **w, size_t *n, const char **before)
{
	const char *b = end;

	while (b > start && isalpha((unsigned char) b[-1]))
		b--;
	if (b == end || b == start || !isspace((unsigned char) b[-1]))
		return false;
	*w = b;
	*n = end - b;
	for (*before = b; *before > start && isspace((unsigned char) (*before)[-1]); (*before)--)
		;
	return true;
}

/* One item, [start, end) of the text: the modifiers off its end, then the name */
static bool
item_parse(const char *start, const char *end, SiftKeyOrderItem *it, bool table)
{
	const char *w,
			   *before,
			   *p;
	size_t		n;
	bool		desc = false,
				nulls_first = false,
				nulls_said = false,
				whole;
	char	   *text;

	while (end > start && isspace((unsigned char) end[-1]))
		end--;
	if (last_word(start, end, &w, &n, &before) && (word_is(w, n, "first") || word_is(w, n, "last")))
	{
		nulls_first = word_is(w, n, "first");
		nulls_said = true;
		if (!last_word(start, before, &w, &n, &end) || !word_is(w, n, "nulls"))
			return false;
	}
	if (last_word(start, end, &w, &n, &before) && (word_is(w, n, "asc") || word_is(w, n, "desc")))
	{
		desc = word_is(w, n, "desc");
		end = before;
	}
	text = pnstrdup(start, end - start);
	p = text;
	it->name = sift_ident_take(&p, "");
	it->flags = (desc ? SIFT_KEY_DESC : 0) | ((nulls_said ? nulls_first : desc && !table) ? SIFT_KEY_NULLS_FIRST : 0);
	whole = it->name[0] != '\0' && *p == '\0';
	pfree(text);
	return whole;
}

const char *
sift_key_order_parse(const char *text, SiftKeyOrderItem *items, int *n, bool table)
{
	const char *p = text;

	const int	max_cols = (int) sift_limit(key_order_cols, SIFT_KEY_ORDER_MAX);

	*n = 0;
	for (;;)
	{
		const char *start = p;
		bool		quoted = false;

		for (; *p != '\0' && (quoted || *p != ','); p++)
			quoted ^= *p == '"';
		if (*n >= max_cols && table)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("key_order names more than %d columns", max_cols),
							errhint("Name at most %d columns in key_order.", max_cols)));
		if (*n >= max_cols)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("key_order lists more than %d columns", max_cols),
							errdetail("SIFT_KEY_ORDER_MAX is %d.", max_cols)));
		if (!item_parse(start, p, &items[*n], table))
			return SYNTAX;
		(*n)++;
		if (*p == '\0')
			return NULL;
		p++;
	}
}

/* 'column: bloom' and 'column: trigram' items separated by commas, or empty: the columns are resolved where the index or table is built */
const char *
sift_skip_index_syntax(const char *value)
{
	const char *p = value;

	while (*p != '\0')
	{
		char	   *name = sift_ident_take(&p, ":,");
		bool		empty = name[0] == '\0';

		pfree(name);
		if (empty || *p++ != ':')
			return "an item is 'column: bloom' or 'column: trigram'";
		while (isspace((unsigned char) *p))
			p++;
		if (strncmp(p, "bloom", 5) == 0)
			p += 5;
		else if (strncmp(p, "trigram", 7) == 0)
			p += 7;
		else
			return "the kind of a skipping index is bloom or trigram";
		while (isspace((unsigned char) *p))
			p++;
		if (*p == ',')
		{
			if (*++p == '\0')
				return "an item is 'column: bloom' or 'column: trigram'";
		}
		else if (*p != '\0')
			return "the items are separated by commas";
	}
	return NULL;
}

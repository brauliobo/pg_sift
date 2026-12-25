#ifndef SIFT_COL_IDENT_H
#define SIFT_COL_IDENT_H

#include "col/api/schema.h"
#include "core/sift_rs_ffi.h"

extern char *sift_rs_ident_take(const char **pp, const char *stops, SiftErrBuf *err);

/* One name of an option list up to a character of stops, trimmed or in double quotes (palloc'd; empty at the end); *pp is left on the stop. ERROR for a quote that is not closed */
static inline char *
sift_ident_take(const char **pp, const char *stops)
{
	SiftErrBuf	eb = {0};
	char	   *res = sift_rs_ident_take(pp, stops, &eb);

	if (res == NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("%s", eb.msg)));
	return res;
}

/* Resolves the names of a column list against the schema, or checks syntax when s is NULL. */
extern const char *sift_cpagg_leaf_list(const char *opt, const SiftColSchema *s, const char *const *names, bool *leaf,
									bool (*ok) (const SiftColSchema *, const SiftColDef *), const char *bad);

#endif

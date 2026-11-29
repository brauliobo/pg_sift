#ifndef SIFT_COL_IDENT_H
#define SIFT_COL_IDENT_H

#include "core/host.h"

/* One name of an option list up to a character of stops, trimmed or in double quotes (palloc'd; empty at the end); *pp is left on the stop. ERROR for a quote that is not closed */
extern char *sift_ident_take(const char **pp, const char *stops);

#endif

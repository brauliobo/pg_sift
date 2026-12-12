/*
 * core/extver.c - whether the SQL of the database is as new as the library (see core/ops.h)
 *
 * A new library can run over the SQL objects of an older release until ALTER EXTENSION UPDATE: a feature that looks up an object of the newer SQL
 * (the access method of the shared value store) finds nothing and fails with a bare catalog error. Such a feature asks here first and stays off
 * until the update. The version is read from pg_extension at each call, so an update in the same session takes effect at once; the callers are build paths.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/table.h"
#include "catalog/indexing.h"
#include "catalog/pg_extension.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/rel.h"

#include "core/ops.h"

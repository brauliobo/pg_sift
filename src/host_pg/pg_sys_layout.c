#include "postgres.h"

#include "access/relscan.h"
#include "access/tupdesc.h"
#include "catalog/pg_type_d.h"
#include "executor/tuptable.h"
#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"
#include "optimizer/optimizer.h"
#include "storage/bufmgr.h"
#include "utils/rel.h"

#if PG_VERSION_NUM >= 180000
typedef CompactAttribute SiftAttribute;
#define ATTRS_OFFSET offsetof(TupleDescData, compact_attrs)
#else
typedef FormData_pg_attribute SiftAttribute;
#define ATTRS_OFFSET offsetof(TupleDescData, attrs)
#endif

#define PG_SIZE(t) size_t size_##t;
#define PG_FIELD(name, t, field, ctype, rust) \
	_Static_assert(_Generic(((t *) 0)->field, ctype: 1, default: 0), #t "." #field); \
	size_t name;
#define PG_VALUE(v, t) t value_##v;
typedef struct SiftPgLayout
{
#include "../../rust/crates/sift-pg-sys/layout.def"
} SiftPgLayout;
#undef PG_SIZE
#undef PG_FIELD
#undef PG_VALUE

#define PG_SIZE(t) sizeof(t),
#define PG_FIELD(name, t, field, ctype, rust) offsetof(t, field),
#define PG_VALUE(v, t) v,
extern const SiftPgLayout sift_pg_layout;
const SiftPgLayout sift_pg_layout = {
#include "../../rust/crates/sift-pg-sys/layout.def"
};

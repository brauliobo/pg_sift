#include "postgres.h"

#include "access/relscan.h"
#include "access/tupdesc.h"
#include "access/visibilitymapdefs.h"
#include "catalog/pg_attribute.h"
#include "catalog/pg_class.h"
#include "catalog/pg_type_d.h"
#include "executor/tuptable.h"
#include "nodes/execnodes.h"
#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"
#include "nodes/primnodes.h"
#include "optimizer/optimizer.h"
#include "storage/bufmgr.h"
#include "pgstat.h"
#include "utils/rel.h"
#include "utils/rls.h"
#include "utils/snapshot.h"
#include "utils/syscache.h"
#include "col/f2/vacuum/vm_capture.h"
#include "table/dispatch.h"
#include "table/f1/scan_int.h"

typedef struct SiftScanShell {
	SiftTblScanHeader hdr;
	void *rs;
} SiftScanShell;

typedef struct SiftSlotShell {
	VirtualTupleTableSlot base;
	void *rs;
} SiftSlotShell;

#if PG_VERSION_NUM >= 180000
#define SIFT_RTE_GROUP RTE_GROUP
typedef CompactAttribute SiftAttribute;
#define COMPACT_ATTR_STRIDE sizeof(CompactAttribute)
#define ATTRS_OFFSET offsetof(TupleDescData, compact_attrs)
#else
#define SIFT_RTE_GROUP (-1)
typedef FormData_pg_attribute SiftAttribute;
#define COMPACT_ATTR_STRIDE 0
#define ATTRS_OFFSET offsetof(TupleDescData, attrs)
#endif

#define PG_OFFSET(name, t, field) size_t name;
#define PG_SIZE(t) size_t size_##t;
#define PG_FIELD(name, t, field, ctype, rust) \
	_Static_assert(_Generic(((t *) 0)->field, ctype: 1, default: 0), #t "." #field); \
	size_t name;
#define PG_VALUE(v, t) t value_##v;
typedef struct SiftPgLayout
{
#include "../../rust/crates/sift-pg-sys/layout.def"
} SiftPgLayout;
#undef PG_OFFSET
#undef PG_SIZE
#undef PG_FIELD
#undef PG_VALUE

#define PG_OFFSET(name, t, field) offsetof(t, field),
#define PG_SIZE(t) sizeof(t),
#define PG_FIELD(name, t, field, ctype, rust) offsetof(t, field),
#define PG_VALUE(v, t) v,
extern const SiftPgLayout sift_pg_layout;
const SiftPgLayout sift_pg_layout = {
#include "../../rust/crates/sift-pg-sys/layout.def"
};

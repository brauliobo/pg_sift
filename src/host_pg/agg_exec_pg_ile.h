#pragma once
#include "postgres.h"
#include "access/heapam.h"
#include "datatype/timestamp.h"
#include "utils/typcache.h"
#include "access/nbtree.h"
#include "catalog/index.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_amop.h"
#include "catalog/pg_amproc.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_language.h"
#include "catalog/pg_opfamily.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_statistic.h"
#include "commands/defrem.h"
#include "executor/functions.h"
#include "executor/nodeSubplan.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planmain.h"
#include "optimizer/planner.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/subselect.h"
#include "optimizer/tlist.h"
#include "parser/parse_agg.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "rewrite/rewriteHandler.h"
#include "rewrite/rewriteManip.h"
#include "storage/predicate.h"
#include "tcop/tcopprot.h"
#include "utils/acl.h"
#include "utils/catcache.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/rangetypes.h"
#include "utils/rls.h"
#include "utils/selfuncs.h"
#include "utils/spccache.h"
#include "utils/uuid.h"
#include "agg/ffi.h"
#include "agg/cost/ffi.h"
#include "agg/expr/pg.h"
#include "agg/hybrid/hybrid.h"
#include "agg/join/ffi.h"
#include "agg/par/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/topn/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/ffi.h"
#include "agg/win/ffi.h"
#include "bm25/ffi.h"
#include "core/ffi.h"
#include "core/quarantine/ffi.h"
#include "core/steps.h"
#include "host_pg/ffi_pg.h"
#define P(T, x) ((T *) (uintptr_t) (x))
#define U(p) SIFT_U64_PTR(p)
#define F64U(d) (((union { double f; uint64 u; }) {.f = (d)}).u)
#define U64F(x) (((union { uint64 u; double f; }) {.u = (x)}).f)
#define MK(T, ...) ile_nd(sizeof(T), &(T){.type = T_##T, __VA_ARGS__})
#define XMK(T, ...) ile_nd(sizeof(T), &(T){.xpr.type = T_##T, __VA_ARGS__})
static inline uint64 p2(uint64 *o, uint64 a, uint64 b) { return (o[0] = a), (o[1] = b), a; }
static inline uint64 p3(uint64 *o, uint64 a, uint64 b, uint64 c) { return (o[0] = a), (o[1] = b), (o[2] = c), a; }
static inline uint64 p4(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d) { return (o[0] = a), (o[1] = b), (o[2] = c), (o[3] = d), a; }
static inline uint64 p5(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d, uint64 e) { return (o[4] = e), p4(o, a, b, c, d); }
static inline uint64 p6(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d, uint64 e, uint64 f) { return (o[4] = e), (o[5] = f), p4(o, a, b, c, d); }
static inline uint64 p8(uint64 *o, uint64 a, uint64 b, uint64 c, uint64 d, uint64 e, uint64 f, uint64 g, uint64 h) { return (o[4] = e), (o[5] = f), (o[6] = g), (o[7] = h), p4(o, a, b, c, d); }
static inline void *ile_nd(Size sz, const void *src) { return memcpy(palloc(sz), src, sz); }

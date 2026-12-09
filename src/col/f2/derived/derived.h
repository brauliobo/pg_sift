#ifndef SIFT_F2_DERIVED_H
#define SIFT_F2_DERIVED_H

#include "access/amapi.h"
#include "nodes/execnodes.h"

#include "col/f2/meta.h"
#include "col/f2/store/store.h"
#include "core/f2/fsm/release_guard.h"
#include "core/derived.h"

typedef enum SiftDerivedRefresh
{
	SIFT_DERIVED_ASYNC = 1,
	SIFT_DERIVED_VACUUM,
	SIFT_DERIVED_MANUAL
} SiftDerivedRefresh;

typedef struct SiftDerivedOptions
{
	int32       vl_len_;
	int         base;
	int         populate;
	int         refresh;
	int         include;
} SiftDerivedOptions;

typedef struct SiftDerivedBase
{
	Relation    rel;
	SiftF2Store *store;
	int16      *leaf;
	Bitmapset  *required;
} SiftDerivedBase;

typedef struct SiftDerivedRecord
{
	SiftDerivedLinkEntry link;
	SiftPartDesc part;
} SiftDerivedRecord;

typedef struct SiftDerivedLedger
{
	SiftDerivedLinkHeader header;
	SiftDerivedRecord *records;
	BlockNumber *blocks;
	int         n;
	int         nblocks;
} SiftDerivedLedger;

extern SiftAmKind sift_derived_kind(Oid am);
extern IndexAmRoutine *sift_derived_routine(ambuild_function build, ambuildempty_function empty);
extern const char *sift_derived_base_name(Relation index);
extern bool sift_derived_async_build(Relation index);
extern bool sift_derived_include_all(Relation index);
extern SiftDerivedRefresh sift_derived_refresh_mode(Relation index);

extern SiftDerivedBase sift_derived_base_of(Relation heap, Relation rel, SiftF2Store *store);
extern SiftDerivedBase sift_derived_bind(Relation heap, Relation index);
extern SiftDerivedBase sift_derived_bound(Relation heap, Relation index, Relation rel);
extern SiftDerivedBase sift_derived_choose_base(Relation heap, Relation index, List *exclude, bool required, bool notice);
extern void sift_derived_depend(Relation index, Oid old, Relation base);
extern void sift_derived_base_close(SiftDerivedBase *base, Relation heap);
extern uint32 sift_derived_spec_hash(Relation index);
extern SiftDerivedLinkHeader sift_derived_identity(const SiftDerivedBase *base, Relation index);
extern bool sift_derived_same_base(const SiftDerivedLinkHeader *a, const SiftDerivedLinkHeader *b);
extern void sift_derived_ledger_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only);
extern void sift_derived_ledger_write(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, SiftUncommittedGuard *parts);
extern const SiftDerivedRecord *sift_derived_record(const SiftDerivedLedger *ledger, uint64 src_gen);

extern bool sift_derived_wants_restart(Relation index);
extern bool sift_derived_refresh(Relation heap, Relation index, const SiftDerivedBase *base, bool populate, const IndexInfo *info, bool *more);

#endif

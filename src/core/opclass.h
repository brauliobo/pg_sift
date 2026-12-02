/*
 * core/opclass.h - the default B-tree operator class of a type, kept across plans until the catalogs change.
 */
#ifndef SIFT_CORE_OPCLASS_H
#define SIFT_CORE_OPCLASS_H

#include "postgres.h"

extern Oid	sift_default_btree_opclass(Oid type);
extern Oid	sift_default_btree_opfamily(Oid type);

#endif

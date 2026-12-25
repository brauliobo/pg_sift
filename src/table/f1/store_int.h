/*
 * table/f1/store_int.h - shared between the files of the layout of a sift_table (store.c and the files that hold the rest of it).
 */
#ifndef SIFT_TBL_STORE_INT_H
#define SIFT_TBL_STORE_INT_H

#include "core/damage.h"

#define corrupt(rel, ...) \
	SIFT_DAMAGE_OTHER_DATA(errmsg("sift_table relation \"%s\" is corrupted", RelationGetRelationName(rel)), errdetail(__VA_ARGS__))

#endif							/* SIFT_TBL_STORE_INT_H */

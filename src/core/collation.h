/*
 * core/collation.h - what a collation does to text that a scan decides on bytes.
 */
#ifndef SIFT_COLLATION_H
#define SIFT_COLLATION_H

#include "postgres.h"

/* Does lower() of the collation fold the ASCII capitals as C does (a deterministic collation of a UTF-8 database whose lower case of A..Z is a..z: not Turkic)? false for no collation */
extern bool sift_collation_ascii_lower(Oid collid);

#endif

/*
 * col/f2/tier/curlabi.h - the part of the libcurl easy interface that f2_tier_curl.c uses, declared by hand: pg_sift links no libcurl and needs no curl header to build. The numbers are those of
 * curl.h and have been stable since 7.x; tests/test_curl_abi.c compares every one with the curl.h of the build host when there is one.
 */
#ifndef SIFT_F2_TIER_CURLABI_H
#define SIFT_F2_TIER_CURLABI_H

#ifndef CURLINC_CURL_H
typedef void CURL;
typedef int CURLcode;
typedef int64 curl_off_t;
struct curl_slist;
#endif

#define SC_OK						0

#endif							/* SIFT_F2_TIER_CURLABI_H */

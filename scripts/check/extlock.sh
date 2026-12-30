#!/usr/bin/env bash
# PostgreSQL forbids every other heavyweight lock while the relation extension lock is held, and whatever runs under it may report an error whose context and damage record look
# names up (core/extlock.h). The lock is taken, and a relation extended under it, only in crt/errctx_extlock.rs, which makes those lookups first; a C or Rust file that calls the
# PostgreSQL function itself fails here.
#
#   scripts/check/extlock.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
direct='\b(LockRelationForExtension|ConditionalLockRelationForExtension|ExtendBufferedRel[A-Za-z]*|RelationAddBlocks)\('
owner=rust/crates/sift-pg-runtime/src/crt/errctx_extlock.rs
bad=$(git grep -nE "$direct" -- include postgres 'rust/crates/*/src/*' ':!rust/crates/sift-pg-sys' ":!$owner" ':!postgres/include/core/compat.h' | grep -vE '^[^:]+:[0-9]+:\s*(/?\*|//)' || true)
[[ -z $bad ]] || { echo "check-extlock: these lines take the extension lock or extend a relation outside $owner (call sift_extension_lock / sift_extend_zeroed_to there: they make the lookups of a report before the lock, and a lookup under it is a lock-order violation, not a thing to guard at the call site):"; echo "$bad"; exit 1; }
echo "check-extlock: ok"

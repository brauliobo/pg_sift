#!/usr/bin/env python3
"""Verify test/unit manifest registration, build commands, and symbol origins.

Subcommands:
  --selftest        Run negative/positive controls on synthetic fixtures plus
                    live repo registration checks (default when no args given).
  check-manifest    Validate live test/unit main() registration invariants.
  snapshot          Emit a JSON manifest of targets, flags, deps, and commands.
  compare           Compare base and head manifest JSON snapshots.
  check-symbols     Verify defining object origin and autostub absence for
                    target symbols in a built OUT/MODE directory.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from typing import Any, Dict, List, Optional, Sequence, Set, Tuple

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DEFAULT_UNIT_DIR = os.path.join(ROOT, "test", "unit")

MAIN_RE = re.compile(r"(?m)^(?:int\s+)?main\s*\(")
STUB_FN_RE = re.compile(r"(?m)^(?:void|int|long|unsigned|char|Datum|uint32|MemoryContext)\s*\*?\s*([A-Za-z_][A-Za-z0-9_]*)\s*\(")

PROBE_MK = r"""
.PHONY: __unit_linkage_probe
__unit_linkage_probe:
	@printf 'TESTS\t%s\n' '$(TESTS)'
	@printf 'BENCHES\t%s\n' '$(BENCHES)'
	@printf 'AUTOSTUB\t%s\n' '$(AUTOSTUB)'
	@printf 'HEAVY\t%s\n' '$(HEAVY)'
	@printf 'WRAPPED\t%s\n' '$(WRAPPED)'
	@printf 'LDFLAGS\t%s\n' '$(LDFLAGS)'
	@printf 'SHIM\t%s\n' '$(SHIM)'
	@$(foreach t,$(TESTS) $(BENCHES),printf 'TARGET\t%s\tXFLAGS=%s\tLIB=%s\tFX=%s\n' '$(t)' '$(XFLAGS_$(t))' '$(LIB_$(t))' '$(FX_$(t))';)
"""


def _tmp_root() -> Optional[str]:
    env_tmp = os.environ.get("TMPDIR")
    if env_tmp and os.path.isdir(env_tmp):
        return env_tmp
    if os.path.isdir("/dev/shm"):
        return "/dev/shm"
    return None


def find_main_sources(unit_dir: str) -> List[str]:
    found: List[str] = []
    for cur, _, files in os.walk(unit_dir):
        for fname in sorted(files):
            if not fname.endswith(".c"):
                continue
            full = os.path.join(cur, fname)
            with open(full, "r", encoding="utf-8", errors="replace") as fh:
                text = fh.read()
            if MAIN_RE.search(text):
                rel = os.path.relpath(full, unit_dir)[:-2].replace(os.sep, "/")
                found.append(rel)
    found.sort()
    return found


def _norm_out(text: str, out_dir: str) -> str:
    return text.replace(out_dir, "<OUT>")


def probe_manifest(unit_dir: str, out_dir: str, mode: str = "plain") -> Dict[str, Any]:
    cmd = [
        "make",
        "-s",
        "-C",
        unit_dir,
        f"OUT={out_dir}",
        f"MODE={mode}",
        "-f",
        "Makefile",
        "-f",
        "-",
        "__unit_linkage_probe",
    ]
    res = subprocess.run(cmd, input=PROBE_MK, text=True, capture_output=True)
    if res.returncode != 0:
        raise RuntimeError(f"make probe failed ({res.returncode}): {res.stderr.strip()}")

    lists: Dict[str, List[str]] = {
        "TESTS": [],
        "BENCHES": [],
        "AUTOSTUB": [],
        "HEAVY": [],
        "WRAPPED": [],
        "LDFLAGS": [],
        "SHIM": [],
    }
    targets: Dict[str, Dict[str, Any]] = {}
    for line in res.stdout.splitlines():
        parts = line.split("\t")
        tag = parts[0]
        if tag in lists:
            val = _norm_out(parts[1], out_dir) if len(parts) > 1 else ""
            lists[tag] = val.split()
        elif tag == "TARGET" and len(parts) >= 5:
            tname = parts[1]
            xflags = _norm_out(parts[2].split("=", 1)[1], out_dir).split()
            lib = _norm_out(parts[3].split("=", 1)[1], out_dir).split()
            fx = _norm_out(parts[4].split("=", 1)[1], out_dir).split()
            targets[tname] = {
                "xflags": xflags,
                "lib": lib,
                "fx": fx,
                "autostub": False,
                "heavy": False,
            }

    autostub_set = set(lists["AUTOSTUB"])
    heavy_set = set(lists["HEAVY"])
    for tname, info in targets.items():
        info["autostub"] = tname in autostub_set
        info["heavy"] = tname in heavy_set

    return {
        "mode": mode,
        "lists": lists,
        "targets": targets,
        "mains": find_main_sources(unit_dir),
    }


def validate_manifest(manifest: Dict[str, Any]) -> List[str]:
    errors: List[str] = []
    lists = manifest["lists"]
    for key in ("TESTS", "BENCHES", "AUTOSTUB", "HEAVY"):
        items = lists[key]
        seen: Set[str] = set()
        dups: List[str] = []
        for item in items:
            if item in seen:
                dups.append(item)
            seen.add(item)
        if dups:
            errors.append(f"duplicate entries in {key}: {sorted(set(dups))}")

    tests_set = set(lists["TESTS"])
    benches_set = set(lists["BENCHES"])
    overlap = sorted(tests_set & benches_set)
    if overlap:
        errors.append(f"targets registered in both TESTS and BENCHES: {overlap}")

    registered = tests_set | benches_set
    mains = set(manifest["mains"])

    missing_reg = sorted(mains - registered)
    if missing_reg:
        errors.append(f"main() sources missing from TESTS/BENCHES: {missing_reg}")

    missing_main = sorted(registered - mains)
    if missing_main:
        errors.append(f"registered targets without main() source: {missing_main}")

    bad_heavy = sorted(set(lists["HEAVY"]) - tests_set)
    if bad_heavy:
        errors.append(f"HEAVY entries not in TESTS: {bad_heavy}")

    bad_autostub = sorted(set(lists["AUTOSTUB"]) - registered)
    if bad_autostub:
        errors.append(f"AUTOSTUB entries not in TESTS/BENCHES: {bad_autostub}")

    return errors


def compare_manifests(
    base: Dict[str, Any],
    head: Dict[str, Any],
    allow_fx_add: Optional[Dict[str, Set[str]]] = None,
) -> List[str]:
    errors: List[str] = []
    allow_fx_add = allow_fx_add or {}

    for key in ("TESTS", "BENCHES", "AUTOSTUB", "HEAVY", "WRAPPED", "LDFLAGS", "SHIM"):
        b_multiset = sorted(base["lists"][key])
        h_multiset = sorted(head["lists"][key])
        if b_multiset != h_multiset:
            b_only = sorted(set(b_multiset) - set(h_multiset))
            h_only = sorted(set(h_multiset) - set(b_multiset))
            errors.append(
                f"{key} multiset changed: removed={b_only} added={h_only} "
                f"(counts {len(b_multiset)} -> {len(h_multiset)})"
            )

    b_targets = base["targets"]
    h_targets = head["targets"]
    for tname in sorted(set(b_targets) | set(h_targets)):
        if tname not in b_targets:
            errors.append(f"unexpected added target: {tname}")
            continue
        if tname not in h_targets:
            errors.append(f"unexpected removed target: {tname}")
            continue
        bt = b_targets[tname]
        ht = h_targets[tname]
        for field in ("xflags", "lib", "autostub", "heavy"):
            if bt[field] != ht[field]:
                errors.append(f"{tname}: {field} changed: {bt[field]} -> {ht[field]}")
        b_fx = list(bt["fx"])
        h_fx = list(ht["fx"])
        allowed = allow_fx_add.get(tname, set())
        if b_fx != h_fx:
            removed_fx = [x for x in b_fx if x not in h_fx]
            added_fx = [x for x in h_fx if x not in b_fx]
            unexpected_add = [x for x in added_fx if x not in allowed]
            if removed_fx or unexpected_add:
                errors.append(
                    f"{tname}: fx changed unexpectedly: removed={removed_fx} "
                    f"added={added_fx} allowed={sorted(allowed)}"
                )

    return errors


def defined_symbols_in_object(obj_path: str) -> Set[str]:
    res = subprocess.run(
        ["nm", "-g", "--defined-only", "-P", obj_path],
        text=True,
        capture_output=True,
    )
    if res.returncode != 0:
        raise RuntimeError(f"nm failed on {obj_path}: {res.stderr.strip()}")
    syms: Set[str] = set()
    for line in res.stdout.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[1] in ("T", "D", "B", "R", "W"):
            syms.add(parts[0])
    return syms


def check_symbol_origins(
    objects_by_label: Dict[str, str],
    expected_origins: Dict[str, str],
    stubs_c_path: Optional[str] = None,
) -> List[str]:
    """Verify each expected symbol is defined by exactly one object matching its origin."""
    errors: List[str] = []
    sym_owners: Dict[str, List[str]] = {sym: [] for sym in expected_origins}
    for label, path in sorted(objects_by_label.items()):
        if not os.path.exists(path):
            errors.append(f"missing object for origin check: {label} ({path})")
            continue
        syms = defined_symbols_in_object(path)
        for sym in expected_origins:
            if sym in syms:
                sym_owners[sym].append(label)

    stub_syms: Set[str] = set()
    if stubs_c_path and os.path.exists(stubs_c_path):
        with open(stubs_c_path, "r", encoding="utf-8", errors="replace") as fh:
            stub_syms = set(STUB_FN_RE.findall(fh.read()))

    for sym, want in sorted(expected_origins.items()):
        owners = sym_owners[sym]
        if sym in stub_syms:
            errors.append(f"symbol {sym} unexpectedly generated as autostub in {stubs_c_path}")
        if not owners:
            errors.append(f"symbol {sym}: not defined in any linked object (expected {want})")
        elif len(owners) > 1:
            errors.append(f"symbol {sym}: defined in multiple objects {owners} (expected only {want})")
        elif owners[0] != want:
            errors.append(f"symbol {sym}: wrong origin {owners[0]} (expected {want})")

    return errors


def check_target_symbols(
    manifest: Dict[str, Any],
    out_dir: str,
    mode: str,
    expectations: Dict[str, Dict[str, str]],
) -> List[str]:
    """Check symbol origins for built targets in out_dir/mode."""
    errors: List[str] = []
    build_dir = os.path.join(out_dir, mode)
    shim_rel = [x.replace("<OUT>/<MODE>/", "").replace(f"<OUT>/{mode}/", "") for x in manifest["lists"]["SHIM"]]

    for target, sym_map in sorted(expectations.items()):
        if target not in manifest["targets"]:
            errors.append(f"{target}: not found in manifest")
            continue
        tinfo = manifest["targets"][target]
        objs: Dict[str, str] = {
            f"{target}.o": os.path.join(build_dir, f"{target}.o"),
        }
        for src in tinfo["lib"]:
            rel_o = "lib/" + src[:-2] + ".o"
            objs[rel_o] = os.path.join(build_dir, rel_o)
        for fx in tinfo["fx"]:
            rel_o = fx.replace(f"<OUT>/{mode}/", "")
            objs[rel_o] = os.path.join(build_dir, rel_o)
        for sh in shim_rel:
            objs[sh] = os.path.join(build_dir, sh)

        stubs_c = os.path.join(build_dir, f"{target}.stubs.c")
        t_errs = check_symbol_origins(objs, sym_map, stubs_c_path=stubs_c)
        for err in t_errs:
            errors.append(f"{target}: {err}")
    return errors


def _write_file(path: str, content: str) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(content)


def _compile_obj(src_path: str, obj_path: str) -> None:
    cc = os.environ.get("CC", "cc")
    res = subprocess.run([cc, "-c", "-o", obj_path, src_path], text=True, capture_output=True)
    if res.returncode != 0:
        raise RuntimeError(f"compile failed for {src_path}: {res.stderr.strip()}")


def run_selftest() -> int:
    with tempfile.TemporaryDirectory(prefix="unit-linkage-", dir=_tmp_root()) as td:
        # 1. Negative control: duplicate main registration in TESTS and TESTS/BENCHES overlap
        dup_manifest = {
            "mode": "plain",
            "lists": {
                "TESTS": ["a/one", "a/one", "b/two"],
                "BENCHES": ["b/two"],
                "AUTOSTUB": ["a/one"],
                "HEAVY": [],
                "WRAPPED": [],
                "LDFLAGS": [],
                "SHIM": [],
            },
            "targets": {},
            "mains": ["a/one", "b/two"],
        }
        errs = validate_manifest(dup_manifest)
        if not any("duplicate entries in TESTS" in e for e in errs):
            print(f"FAIL: duplicate TESTS registration not rejected: {errs}", file=sys.stderr)
            return 1
        if not any("both TESTS and BENCHES" in e for e in errs):
            print(f"FAIL: TESTS/BENCHES overlap not rejected: {errs}", file=sys.stderr)
            return 1

        # 2. Negative control: missing main registration and dangling registration
        missing_manifest = {
            "mode": "plain",
            "lists": {
                "TESTS": ["a/one", "a/dangling"],
                "BENCHES": [],
                "AUTOSTUB": [],
                "HEAVY": [],
                "WRAPPED": [],
                "LDFLAGS": [],
                "SHIM": [],
            },
            "targets": {},
            "mains": ["a/one", "a/unregistered"],
        }
        errs = validate_manifest(missing_manifest)
        if not any("missing from TESTS/BENCHES" in e and "a/unregistered" in e for e in errs):
            print(f"FAIL: unregistered main() not rejected: {errs}", file=sys.stderr)
            return 1
        if not any("without main() source" in e and "a/dangling" in e for e in errs):
            print(f"FAIL: registered target without main() not rejected: {errs}", file=sys.stderr)
            return 1

        # 3. Negative controls: wrong symbol origin, duplicate symbol, autostub fallback
        src_test = os.path.join(td, "t.c")
        src_fx = os.path.join(td, "crc.c")
        src_empty = os.path.join(td, "empty.c")
        obj_test = os.path.join(td, "t.o")
        obj_fx = os.path.join(td, "crc.o")
        obj_empty = os.path.join(td, "empty.o")
        _write_file(src_test, "unsigned int sift_crc32c(const void *p, unsigned long n) { return (unsigned int)n; }\n")
        _write_file(src_fx, "unsigned int sift_crc32c(const void *p, unsigned long n) { return (unsigned int)n + 1; }\n")
        _write_file(src_empty, "int helper_ok(void) { return 1; }\n")
        _compile_obj(src_test, obj_test)
        _compile_obj(src_fx, obj_fx)
        _compile_obj(src_empty, obj_empty)

        # 3a. Wrong origin (defined in t.o when fixtures/crc.o expected)
        errs = check_symbol_origins(
            {"t.o": obj_test, "fixtures/crc.o": obj_empty},
            {"sift_crc32c": "fixtures/crc.o"},
        )
        if not any("wrong origin t.o" in e for e in errs):
            print(f"FAIL: wrong symbol origin not rejected: {errs}", file=sys.stderr)
            return 1

        # 3b. Duplicate origin (defined in both t.o and fixtures/crc.o)
        errs = check_symbol_origins(
            {"t.o": obj_test, "fixtures/crc.o": obj_fx},
            {"sift_crc32c": "fixtures/crc.o"},
        )
        if not any("defined in multiple objects" in e for e in errs):
            print(f"FAIL: duplicate symbol definition not rejected: {errs}", file=sys.stderr)
            return 1

        # 3c. Autostub fallback rejected
        stubs_c = os.path.join(td, "t.stubs.c")
        _write_file(stubs_c, "uint32 sift_crc32c(void) { abort(); }\n")
        errs = check_symbol_origins(
            {"t.o": obj_empty, "fixtures/crc.o": obj_fx},
            {"sift_crc32c": "fixtures/crc.o"},
            stubs_c_path=stubs_c,
        )
        if not any("unexpectedly generated as autostub" in e for e in errs):
            print(f"FAIL: autostub fallback not rejected: {errs}", file=sys.stderr)
            return 1

        # 3d. Positive symbol origin control
        errs = check_symbol_origins(
            {"t.o": obj_empty, "fixtures/crc.o": obj_fx},
            {"sift_crc32c": "fixtures/crc.o"},
        )
        if errs:
            print(f"FAIL: valid symbol origin rejected: {errs}", file=sys.stderr)
            return 1

        # 4. Negative control: manifest comparison detects XFLAGS/FX/HEAVY drift
        base_m = {
            "lists": {
                "TESTS": ["a/one"],
                "BENCHES": [],
                "AUTOSTUB": ["a/one"],
                "HEAVY": [],
                "WRAPPED": ["palloc"],
                "LDFLAGS": ["-Wl,--wrap=palloc"],
                "SHIM": ["<OUT>/plain/pgshim.o"],
            },
            "targets": {
                "a/one": {
                    "xflags": ["-DSIFT_TESTING"],
                    "lib": ["core/par/arena.c"],
                    "fx": [],
                    "autostub": True,
                    "heavy": False,
                }
            },
        }
        drifted_m = json.loads(json.dumps(base_m))
        drifted_m["targets"]["a/one"]["xflags"] = []
        drifted_m["targets"]["a/one"]["fx"] = ["<OUT>/plain/fixtures/crc.o"]
        errs = compare_manifests(base_m, drifted_m)
        if not any("xflags changed" in e for e in errs):
            print(f"FAIL: xflags drift not rejected: {errs}", file=sys.stderr)
            return 1
        if not any("fx changed unexpectedly" in e for e in errs):
            print(f"FAIL: unapproved fx addition not rejected: {errs}", file=sys.stderr)
            return 1

        # 4b. Positive comparison when FX addition is explicitly allowed
        drifted_m["targets"]["a/one"]["xflags"] = ["-DSIFT_TESTING"]
        errs = compare_manifests(
            base_m,
            drifted_m,
            allow_fx_add={"a/one": {"<OUT>/plain/fixtures/crc.o"}},
        )
        if errs:
            print(f"FAIL: explicitly allowed fx addition rejected: {errs}", file=sys.stderr)
            return 1

        # 5. Live repo manifest invariant check
        live_out = os.path.join(td, "probe-out")
        live = probe_manifest(DEFAULT_UNIT_DIR, live_out, mode="plain")
        errs = validate_manifest(live)
        if errs:
            for e in errs:
                print(f"FAIL (live manifest): {e}", file=sys.stderr)
            return 1

    print(
        f"unit-linkage selftest ok "
        f"(tests={len(live['lists']['TESTS'])}, benches={len(live['lists']['BENCHES'])}, "
        f"autostub={len(live['lists']['AUTOSTUB'])}, heavy={len(live['lists']['HEAVY'])})"
    )
    return 0


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Verify test/unit manifest and symbol origins.")
    parser.add_argument("--selftest", action="store_true", help="run selftests and live manifest checks")
    sub = parser.add_subparsers(dest="cmd")

    p_check = sub.add_parser("check-manifest", help="validate test/unit manifest invariants")
    p_check.add_argument("--unit-dir", default=DEFAULT_UNIT_DIR)
    p_check.add_argument("--mode", default="plain")

    p_snap = sub.add_parser("snapshot", help="write expanded unit manifest JSON")
    p_snap.add_argument("--unit-dir", default=DEFAULT_UNIT_DIR)
    p_snap.add_argument("--mode", default="plain")
    p_snap.add_argument("--out", required=True)

    p_cmp = sub.add_parser("compare", help="compare two manifest JSON snapshots")
    p_cmp.add_argument("--base", required=True)
    p_cmp.add_argument("--head", required=True)
    p_cmp.add_argument("--allow-fx-json", help="optional JSON mapping target -> [allowed added FX entries]")

    p_sym = sub.add_parser("check-symbols", help="verify built object symbol origins")
    p_sym.add_argument("--unit-dir", default=DEFAULT_UNIT_DIR)
    p_sym.add_argument("--out-dir", required=True)
    p_sym.add_argument("--mode", default="plain")
    p_sym.add_argument("--expect-json", required=True)

    args = parser.parse_args(argv)
    if args.selftest or args.cmd is None:
        return run_selftest()

    if args.cmd == "check-manifest":
        with tempfile.TemporaryDirectory(prefix="unit-linkage-chk-", dir=_tmp_root()) as td:
            m = probe_manifest(args.unit_dir, td, mode=args.mode)
        errs = validate_manifest(m)
        if errs:
            for e in errs:
                print(f"ERROR: {e}", file=sys.stderr)
            return 1
        print(f"manifest ok: {len(m['lists']['TESTS'])} tests, {len(m['lists']['BENCHES'])} benches")
        return 0

    if args.cmd == "snapshot":
        with tempfile.TemporaryDirectory(prefix="unit-linkage-snap-", dir=_tmp_root()) as td:
            m = probe_manifest(args.unit_dir, td, mode=args.mode)
        errs = validate_manifest(m)
        if errs:
            for e in errs:
                print(f"ERROR: {e}", file=sys.stderr)
            return 1
        with open(args.out, "w", encoding="utf-8") as fh:
            json.dump(m, fh, indent=2, sort_keys=True)
            fh.write("\n")
        return 0

    if args.cmd == "compare":
        with open(args.base, "r", encoding="utf-8") as fh:
            base = json.load(fh)
        with open(args.head, "r", encoding="utf-8") as fh:
            head = json.load(fh)
        allow_fx: Dict[str, Set[str]] = {}
        if args.allow_fx_json:
            with open(args.allow_fx_json, "r", encoding="utf-8") as fh:
                raw = json.load(fh)
            allow_fx = {k: set(v) for k, v in raw.items()}
        errs = compare_manifests(base, head, allow_fx_add=allow_fx)
        if errs:
            for e in errs:
                print(f"DIFF: {e}", file=sys.stderr)
            return 1
        print("manifest compare ok")
        return 0

    if args.cmd == "check-symbols":
        with open(args.expect_json, "r", encoding="utf-8") as fh:
            expectations = json.load(fh)
        m = probe_manifest(args.unit_dir, args.out_dir, mode=args.mode)
        errs = check_target_symbols(m, args.out_dir, args.mode, expectations)
        if errs:
            for e in errs:
                print(f"SYMBOL ERROR: {e}", file=sys.stderr)
            return 1
        print(f"symbol origins ok ({len(expectations)} targets)")
        return 0

    return 2


if __name__ == "__main__":
    sys.exit(main())

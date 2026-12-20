"""The format plans: which tests format1-skip.txt keeps out of the Format 1 plan, and which tests set the format
of every object they create, so that the ambient sift.test_create_format1 of the plan does not change what they run."""
from __future__ import annotations

import re
from typing import Dict, List

from case_ledger.tree import TreeSnapshot


def _read_format1_skips(tree: TreeSnapshot) -> List[str]:
    texts: List[str] = []
    if hasattr(tree, 'files_under'):
        frags = sorted(tree.files_under('scripts/ci/format1-skip.txt.d', ''))
        if frags:
            texts = [tree.read(f) for f in frags]
    if not texts and tree.exists('scripts/ci/format1-skip.txt'):
        texts = [tree.read('scripts/ci/format1-skip.txt')]
    pats: List[str] = []
    for text in texts:
        for line in text.splitlines():
            s = line.split('#', 1)[0].strip()
            if s:
                pats.extend(s.split())
    return pats


def _is_f1_skipped(stem: str, patterns: List[str]) -> bool:
    job = f'installcheck-{stem}'
    for pat in patterns:
        if pat.endswith('*'):
            if job.startswith(pat[:-1]):
                return True
        elif job == pat:
            return True
    return False


SET_RE = re.compile(
    r"^\s*SET\s+(?:(LOCAL|SESSION)\s+)?sift\.test_create_format1\s*(?:=|TO)\s*'?([a-z0-9_]+)'?\s*;?",
    re.I,
)
SET_CONFIG_RE = re.compile(
    r"set_config\s*\(\s*'sift\.test_create_format1'\s*,\s*'([^']+)'\s*,\s*(true|false)\s*\)",
    re.I,
)
RESET_RE = re.compile(
    r"^\s*RESET\s+(?:sift\.test_create_format1|ALL)\s*;?",
    re.I,
)
CURR_RE = re.compile(r"current_setting\s*\(\s*'sift\.test_create_format1'", re.I)
SIFT_OBJ_RE = re.compile(
    r"\bUSING\s+(?:sift_table|sift_col|sift_scope|sift_preagg)\b",
    re.I,
)
BEGIN_RE = re.compile(r"^\s*BEGIN\b", re.I)
COMMIT_RE = re.compile(r"^\s*(?:COMMIT|END)\b", re.I)
ROLLBACK_RE = re.compile(r"^\s*ROLLBACK\b(?!\s+TO\b)", re.I)
INCLUDE_RE = re.compile(r"^\s*\\ir?\s+", re.I)
IF_RE = re.compile(r"^\s*\\if\b", re.I)


def norm_bool(val):
    v = val.strip().lower()
    if v in ("on", "true", "1", "yes"):
        return "f1"
    if v in ("off", "false", "0", "no"):
        return "f2"
    return None


def analyze_sql(text):
    """Classify how a SQL script depends on the ambient sift.test_create_format1 GUC.

    Tracks explicit SET / SET LOCAL / set_config / RESET / BEGIN / COMMIT / ROLLBACK
    across statements and records the effective format state at each sift object DDL.
    """
    # state: "ambient", "f1", "f2", or "ambient_after_reset" / "ambient_after_rollback" / "ambient_after_local"
    session_state = "ambient"
    tx_state = None
    in_tx = False
    tx_had_local = False

    reasons = set()
    obj_states = []
    explicit_formats = set()

    for raw in text.splitlines():
        line = re.sub(r"--.*$", "", raw)
        if not line.strip():
            continue

        if INCLUDE_RE.match(line):
            reasons.add("has_include")
        if IF_RE.match(line) or CURR_RE.search(line):
            reasons.add("ambient_branch")

        if BEGIN_RE.match(line):
            in_tx = True
            tx_state = session_state
            tx_had_local = False
            continue
        if ROLLBACK_RE.match(line):
            if in_tx and tx_state != session_state:
                session_state = "ambient_after_rollback" if session_state == "ambient" else session_state
            elif in_tx and session_state == "ambient" and tx_state in ("f1", "f2"):
                session_state = "ambient_after_rollback"
            in_tx = False
            tx_state = None
            tx_had_local = False
            continue
        if COMMIT_RE.match(line):
            if in_tx:
                if tx_had_local:
                    if session_state == "ambient":
                        session_state = "ambient_after_local"
                elif tx_state is not None:
                    session_state = tx_state
            in_tx = False
            tx_state = None
            tx_had_local = False
            continue

        m_set = SET_RE.match(line)
        if m_set:
            scope = (m_set.group(1) or "SESSION").upper()
            fmt = norm_bool(m_set.group(2))
            if fmt:
                explicit_formats.add(fmt)
                if scope == "LOCAL":
                    if in_tx:
                        tx_state = fmt
                        tx_had_local = True
                else:
                    if in_tx:
                        tx_state = fmt
                    else:
                        session_state = fmt
            continue

        m_cfg = SET_CONFIG_RE.search(line)
        if m_cfg:
            fmt = norm_bool(m_cfg.group(1))
            is_local = m_cfg.group(2).lower() == "true"
            if fmt:
                explicit_formats.add(fmt)
                if is_local:
                    if in_tx:
                        tx_state = fmt
                        tx_had_local = True
                else:
                    if in_tx:
                        tx_state = fmt
                    else:
                        session_state = fmt
            # Do not continue: set_config may be inside a DO block that also checks current_setting

        if RESET_RE.match(line):
            if in_tx:
                tx_state = "ambient_after_reset"
            else:
                session_state = "ambient_after_reset"
            continue

        if SIFT_OBJ_RE.search(line):
            cur = tx_state if in_tx else session_state
            obj_states.append(cur)
            if cur == "ambient":
                reasons.add("before_set")
            elif cur == "ambient_after_reset":
                reasons.add("after_reset")
            elif cur == "ambient_after_rollback":
                reasons.add("after_rollback")
            elif cur == "ambient_after_local":
                reasons.add("after_set_local")

    # Classify
    ambient_hazards = reasons & {"before_set", "after_reset", "after_rollback", "after_set_local", "ambient_branch"}
    if ambient_hazards:
        kind = "ambient_dependent"
    elif "has_include" in reasons:
        kind = "include_review"
    elif explicit_formats == {"f1"} and obj_states and all(s == "f1" for s in obj_states):
        kind = "explicit_f1_only"
    elif explicit_formats == {"f1", "f2"}:
        kind = "mixed_format"
    else:
        kind = "other"

    return {
        "kind": kind,
        "reasons": sorted(reasons),
        "obj_states": obj_states,
        "explicit_formats": sorted(explicit_formats),
    }


def pins_format(text):
    """True when every sift object the script creates is created under a format it sets itself: the ambient format
    of the plan does not change what it runs."""
    res = analyze_sql(text)
    hazards = {"before_set", "after_reset", "after_rollback", "after_set_local", "ambient_branch", "has_include"}
    return not hazards & set(res["reasons"]) and bool(res["obj_states"]) and set(res["obj_states"]) <= {"f1", "f2"}


def _carried_format(new: Dict[str, object], fmt: str) -> str:
    """A format plan that skips a test whose SQL sets the format of every object it creates is carried by
    the plan that still runs it: the ambient format does not change what the test runs."""
    if fmt in new['ambient_formats'] or not new.get('format_pinned'):
        return fmt
    return str(new['ambient_formats'][0])

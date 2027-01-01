"""Functions that a macro_rules! makes, which the token scan of rust-hygiene.py cannot name."""
import re


def enclosed(text, at):
    """The text inside the bracket that opens at `at`."""
    depth = 0
    for i in range(at, len(text)):
        depth += (text[i] in "([{") - (text[i] in ")]}")
        if not depth:
            return text[at + 1:i]
    return ""


def macro_c_functions(text):
    """The extern C functions that a macro_rules! of the file makes from the identifiers of its calls."""
    for macro in re.finditer(r"\bmacro_rules!\s*(\w+)\s*\{", text):
        rules = enclosed(text, macro.end() - 1).strip()
        for var in set(re.findall(r'\bextern "C" fn \$(\w+)', rules)):
            item = enclosed(rules, 0).strip()
            item = enclosed(item, 1) if item.startswith("$(") else item
            shape = re.compile(r"\s*".join(
                (r"(\w+)" if name == var else r"\w+" if kind == "ident" else ".*?") if name else re.escape(token)
                for name, kind, token in re.findall(r"\$(\w+):(\w+)|(\w+|\S)", item)), re.S)
            for call in re.finditer(rf"\b{macro[1]}!\s*[({{\[]", text):
                if shape.groups:
                    yield from shape.findall(enclosed(text, call.end() - 1))

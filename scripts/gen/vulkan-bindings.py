#!/usr/bin/env python3
"""Writes rust/crates/sift-vulkan/bindings/vulkan.rs, the declarations of Vulkan that the crate uses, from vulkan_core.h with bindgen.

bindings/allow.txt of the crate names the functions and the extra types. The constants are those that the crate names.
  scripts/gen/vulkan-bindings.py [HEADER]            write the file
  scripts/gen/vulkan-bindings.py --check [HEADER]    fail when it is not what the header gives
"""
import re
import subprocess
import sys
from pathlib import Path

CRATE = Path(__file__).resolve().parents[2] / "rust/crates/sift-vulkan"
OUT = CRATE / "bindings/vulkan.rs"
HEAD = r"""// The part of `vulkan_core.h` that this crate uses, written by `scripts/gen/vulkan-bindings.py`; do not edit.

pub trait Pfn {
    type Fn;
}
impl<F> Pfn for Option<F> {
    type Fn = F;
}
/// A table of functions of the loader, an instance or a device, none of them null.
macro_rules! functions {
    ($table:ident { $($name:ident: $pfn:ident),* $(,)? }) => {
        #[derive(Clone, Copy)]
        pub struct $table { $(pub $name: <$pfn as Pfn>::Fn),* }
        impl $table {
            /// # Safety
            /// `find` gives the function of the name it gets, or null.
            pub unsafe fn load(
                find: impl Fn(&core::ffi::CStr) -> PFN_vkVoidFunction,
            ) -> Result<Self, sift_gpu::job::Fault> {
                $(let $name = {
                    let name = const {
                        match core::ffi::CStr::from_bytes_with_nul(concat!(stringify!($name), "\0").as_bytes()) {
                            Ok(name) => name,
                            Err(_) => panic!(),
                        }
                    };
                    // SAFETY: both are nullable pointers to functions, and `find` gives the one of this name.
                    unsafe { core::mem::transmute::<PFN_vkVoidFunction, $pfn>(find(name)) }.ok_or_else(|| {
                        sift_gpu::job::Fault::failed(concat!("the Vulkan driver has no ", stringify!($name)))
                    })?
                };)*
                Ok(Self { $($name),* })
            }
        }
    };
}

/// The header builds it with a macro that bindgen cannot evaluate.
pub const VK_API_VERSION_1_2: u32 = (1 << 22) | (2 << 12);
"""


def sections():
    found = {}
    for line in (CRATE / "bindings/allow.txt").read_text().splitlines():
        if line.startswith("["):
            names = found.setdefault(line.strip("[]"), [])
        elif line and not line.startswith("#"):
            names.append(line)
    return found


def used_constants():
    text = "\n".join(p.read_text() for d in ("src", "tests") for p in (CRATE / d).rglob("*.rs"))
    return set(re.findall(r"(?<!\")\bVK_[A-Z0-9_]+\b", text))


def safe_defaults(text):
    """bindgen makes the default value of a struct with a pointer from zero bytes; the language can derive it, but for the arrays of more than 32."""
    text, zeroed = re.sub(r"impl Default for \w+ \{.*?\n\}\n", "", text, flags=re.S), re.findall(r"impl Default for (\w+)", text)
    for name in zeroed:
        item = re.search(rf"(#\[derive\()([^)]*\)\]\npub struct {name} \{{(.*?)\n\}}\n)", text, re.S)
        fields = re.findall(r"pub (\w+): (?:\[[^;]*; (\d+)usize\])?", item[3])
        if all(int(size or 0) <= 32 for _, size in fields):
            text = text.replace(item[0], f"{item[1]}Default, {item[2]}")
        else:
            values = ", ".join(f"{field}: [0; {size}]" if int(size or 0) > 32 else f"{field}: Default::default()" for field, size in fields)
            text = text.replace(item[0], f"{item[0]}impl Default for {name} {{ fn default() -> Self {{ Self {{ {values} }} }} }}\n")
    return text


def declarations(header, tables, extra):
    types = [f"PFN_{name}" for names in tables.values() for name in names] + extra + ["Vk.*FlagBits"]
    command = ["bindgen", header, "--rust-target", "1.85", "--rust-edition", "2024", "--use-core", "--no-layout-tests",
               "--no-doc-comments", "--default-enum-style", "consts", "--no-prepend-enum-name", "--with-derive-default",
               "--disable-header-comment", "--allowlist-var", "VK_.*"]
    command += [arg for name in types for arg in ("--allowlist-type", name)]
    text = subprocess.run(command, check=True, capture_output=True, text=True).stdout
    keep = used_constants() | set(re.findall(r"; (VK_[A-Z_]+)(?: as usize)?\]", text))
    constant = re.compile(r"^pub const (VK_\w+):\s[^=]*=[^;]*;\n", re.M)
    missing = keep - {m[1] for m in constant.finditer(HEAD + text)}
    if missing:
        sys.exit(f"vulkan-bindings: the header has no {', '.join(sorted(missing))}")
    text = constant.sub(lambda m: m[0] if m[1] in keep else "", text)
    alias = re.compile(r"^pub type (Vk\w+) = [^;]*;\n", re.M)
    text = safe_defaults(text)
    while text != (used := alias.sub(lambda m: m[0] if len(re.findall(rf"\b{m[1]}\b", text)) > 1 else "", text)):
        text = used
    return text


def main():
    args = [arg for arg in sys.argv[1:] if arg != "--check"]
    tables = sections()
    extra = tables.pop("types")
    text = HEAD + declarations(args[0] if args else "/usr/include/vulkan/vulkan_core.h", tables, extra)
    for table, names in tables.items():
        text += f"functions!({table} {{ " + ", ".join(f"{name}: PFN_{name}" for name in names) + " });\n"
    text = subprocess.run(["rustfmt", "--edition", "2024", "--config-path", str(CRATE.parents[1])], input=text,
                          check=True, capture_output=True, text=True).stdout
    if "--check" not in sys.argv:
        OUT.write_text(text)
    elif OUT.read_text() != text:
        sys.exit(f"vulkan-bindings: {OUT.name} differs from the header (run scripts/gen/vulkan-bindings.py)")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Keep references short: the project's rule for paths, enforced where rustc cannot.

Usage:
    python lint/short_paths.py check [PATHS...] [--root .] [--since REF]
    python lint/short_paths.py fix   [PATHS...] [--root .] [--since REF] [--no-verify]

**The rule** (stated in the root `Cargo.toml`): a path in code is written with the shortest name
that resolves — `CppSyntaxKind`, not `cpp_parser::CppSyntaxKind`. rustc's `unused_qualifications`
enforces the half it can see: it fires when the short spelling is *already in scope*. The half this
script owns is the opposite one — the name was never imported, so nothing shorter resolves and rustc
says nothing, which is how `crate::walk::discover_with(…)` and `cpp_parser::CppTokenKind` accumulate.

What is flagged, in code only:

    crate::module::Item        -> use crate::module;           module::Item
    cpp_parser::Item           -> use cpp_parser::Item;        Item
    super::…::Item             -> use super::…::Item;          Item
    self::Item                 -> self:: is the current module: delete it

Left alone on purpose:

* a `use` declaration — that is where the name is imported;
* comments and strings, including rustdoc links such as `[`crate::walk::f`]`;
* `$crate::…`, the metavariable that names the *defining* crate inside a `macro_rules!` body;
* a whole `macro_rules!` body: a bare `crate::` in one resolves where the macro is **expanded**, so
  rewriting it would change meaning rather than spelling;
* a path whose first segment is **already in this module's scope**. Then the short name either
  resolves to the same item (rustc's lint fires, so this script stays out of it) or to a different
  one (the qualification is necessary, and flagging it would be a false positive). The two cannot
  be told apart without name resolution, so the segment in scope means "not this script's case".

`fix` is the convenience, not the rule: it imports the first segment once per lexical module scope,
rewrites only executable code, then runs `cargo check --workspace --all-targets` and restores every
changed file if that fails. Read the diff, and run `cargo fmt` after it.
"""
from __future__ import annotations

import argparse
import pathlib
import re
import subprocess
import sys

SKIP_PARTS = {"target", ".git", ".cppls"}
USE = re.compile(r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?use\b")
# **Not anchored at the line start**: a module written as `#[cfg(test)] mod tests {` is still a
# module, and anchoring on `^\s*` missed every attributed one — the file scope then swallowed its
# body and a name imported at the root looked in scope inside it.
MOD = re.compile(r"\b(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{")
ITEM = re.compile(
    r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?"
    r"(?:struct|enum|union|trait|type|fn|const|static|mod|macro_rules!)\s+([A-Za-z_][A-Za-z0-9_]*)"
)
MACRO = re.compile(r"^\s*(?:macro_rules!|macro)\s+([A-Za-z_][A-Za-z0-9_]*)")
MANIFEST_NAME = re.compile(r'^\s*name\s*=\s*"([^"]+)"')

# **The roots a path can start at** — the crate itself, the module keywords, and every workspace
# crate a file could name. Discovered from the manifests so a crate added tomorrow is covered today.
def workspace_crates(root: pathlib.Path) -> list[str]:
    names: set[str] = set()
    for manifest in sorted(root.glob("crates/*/Cargo.toml")) + sorted(root.glob("tools/*/Cargo.toml")):
        try:
            for line in manifest.read_text(encoding="utf-8", errors="replace").splitlines():
                m = MANIFEST_NAME.match(line)
                if m:
                    names.add(m.group(1))
                    break
        except OSError:
            continue
    return sorted(names)


def path_pattern(crates: list[str]) -> re.Pattern[str]:
    alternatives = ["(?:super::)+", "crate::", "self::"] + [re.escape(name) + "::" for name in crates]
    return re.compile(r"(?<![$\w])(" + "|".join(alternatives) + r")([A-Za-z_][A-Za-z0-9_]*)")


def blank(seg: str) -> str:
    return "".join("\n" if c == "\n" else " " for c in seg)


def masked(text: str) -> str:
    """The text with comments and strings blanked, offsets and newlines preserved."""
    out = []
    i = 0
    n = len(text)
    while i < n:
        if text.startswith("//", i):
            j = text.find("\n", i)
            if j < 0:
                j = n
            out.append(blank(text[i:j]))
            i = j
            continue
        if text.startswith("/*", i):
            depth = 1
            j = i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth += 1
                    j += 2
                elif text.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            out.append(blank(text[i:j]))
            i = j
            continue
        m = re.match(r'b?r(#*)"', text[i:])
        if m:
            hashes = m.group(1)
            start = i
            i += m.end()
            close = '"' + hashes
            j = text.find(close, i)
            if j < 0:
                j = n
            else:
                j += len(close)
            out.append(blank(text[start:j]))
            i = j
            continue
        if text[i] in ('"', "'"):
            quote = text[i]
            # A lone apostrophe is a lifetime, not a character literal.
            if quote == "'" and not (i + 2 < n and text[i + 2] == "'"):
                out.append("'")
                i += 1
                continue
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j += 2
                    continue
                if text[j] == quote:
                    j += 1
                    break
                j += 1
            out.append(blank(text[i:j]))
            i = j
            continue
        out.append(text[i])
        i += 1
    return "".join(out)


def scopes(m: str) -> list[tuple[int, int, int]]:
    """`(start_line, end_line, indent)` for the file (0) and every inline module, 1-based lines."""
    lines = m.split("\n")
    result = [(0, len(lines), 0)]
    for no, line in enumerate(lines, 1):
        if not MOD.search(line):
            continue
        indent = len(line) - len(line.lstrip())
        depth = 0
        end = len(lines)
        for at in range(no, len(lines) + 1):
            depth += lines[at - 1].count("{") - lines[at - 1].count("}")
            if depth == 0 and at >= no:
                end = at
                break
        result.append((no, end, indent))
    return result


def macro_spans(m: str) -> list[tuple[int, int]]:
    lines = m.split("\n")
    spans = []
    for no, line in enumerate(lines, 1):
        if not MACRO.match(line):
            continue
        depth = 0
        end = no
        for at in range(no, len(lines) + 1):
            depth += lines[at - 1].count("{") - lines[at - 1].count("}")
            if "{" in "\n".join(lines[no - 1 : at]) and depth <= 0:
                end = at
                break
        spans.append((no, end))
    return spans


def _split_top(text: str) -> list[str]:
    parts = []
    depth = 0
    start = 0
    for i, c in enumerate(text):
        if c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
        elif c == "," and depth == 0:
            parts.append(text[start:i])
            start = i + 1
    parts.append(text[start:])
    return parts


def _use_names(tree: str, out: set[str]) -> None:
    """The names a `use` tree introduces into one scope, roughly but soundly enough for the rule."""
    tree = tree.strip()
    if not tree:
        return
    if tree.startswith("{") and tree.endswith("}"):
        for part in _split_top(tree[1:-1]):
            _use_names(part, out)
        return
    if "{" in tree:
        prefix, rest = tree.split("{", 1)
        contents = rest.rsplit("}", 1)[0]
        prefix = prefix.rstrip(":")
        for part in _split_top(contents):
            part = part.strip()
            if part == "self":
                name = prefix.split("::")[-1].strip()
                if name:
                    out.add(name)
            else:
                _use_names(prefix + "::" + part, out)
        return
    tree = tree.strip().strip(":").strip()
    if not tree or tree in ("*", "crate", "super", "self", "std", "core", "alloc"):
        return
    if " as " in tree:
        tree = tree.split(" as ")[-1].strip()
    name = tree.split("::")[-1].strip()
    if name and re.match(r"^[A-Za-z_][A-Za-z0-9_]*$", name):
        out.add(name)


def _the_use_statements(masked_lines: list[str], start: int, end: int, indent: int) -> list[str]:
    """The `use` declarations written **at exactly `indent`** between two 1-based lines, statements joined.

    **Exactly**, not "at least". The check used to be `line[:indent].strip()`, which is vacuous at zero: with the
    file scope's body indent being zero, a `use` inside a function or an inner module counted as the file root's
    own import, and a name imported only there silenced the rule for every path above it. Measured after the fix:
    162 occurrences in 25 files the rule had been unable to see.
    """
    statements = []
    no = start
    while no <= end:
        line = masked_lines[no - 1]
        if len(line) - len(line.lstrip(" \t")) != indent or not USE.match(line):
            no += 1
            continue
        text = []
        while no <= end:
            text.append(masked_lines[no - 1])
            if ";" in masked_lines[no - 1]:
                break
            no += 1
        statements.append(" ".join(text))
        no += 1
    return statements


def the_names_in_scope(masked_lines: list[str], scope: tuple[int, int, int]) -> set[str]:
    """The names visible in a lexical module scope: its own `use` bindings and the items it defines.

    **Only its own** — an inner module does not inherit the outer one's imports, which is why this is
    per scope rather than per file: a name imported at the file root is not in scope inside `mod tests`.
    """
    start, end, indent = scope
    body = 0 if start == 0 else indent + 4
    names: set[str] = set()
    for statement in _the_use_statements(masked_lines, max(start, 1), end, body):
        m = re.search(r"\buse\s+([^;]+);", statement)
        if m:
            _use_names(m.group(1), names)
    for no in range(max(start, 1), end + 1):
        line = masked_lines[no - 1]
        if len(line) - len(line.lstrip()) != body:
            continue
        m = ITEM.match(line)
        if m:
            names.add(m.group(1))
    return names


def file_info(path: pathlib.Path, pattern: re.Pattern[str]):
    """`(text, lines, [(line, column, root, segment, scope)])` for one file."""
    text = path.read_text(encoding="utf-8")
    m = masked(text)
    lines = text.split("\n")
    masked_lines = m.split("\n")
    scopes_list = scopes(m)

    def owner(no: int):
        best = scopes_list[0]
        for scope in scopes_list:
            if scope[0] <= no <= scope[1] and scope[0] >= best[0]:
                best = scope
        return best

    names_in = {}

    def names_of(scope) -> set[str]:
        if scope not in names_in:
            names_in[scope] = the_names_in_scope(masked_lines, scope)
        return names_in[scope]

    occurrences = []
    macros = macro_spans(m)
    in_use = False
    for no, line in enumerate(masked_lines, 1):
        if any(a <= no <= b for a, b in macros):
            continue
        if in_use or USE.match(line):
            in_use = ";" not in line
            continue
        for hit in pattern.finditer(line):
            scope = owner(no)
            if hit.group(2) in names_of(scope):
                # The short name is in scope: either rustc's `unused_qualifications` owns it, or the
                # qualification is what disambiguates it. Not this rule's case either way.
                continue
            occurrences.append((no, hit.start(), hit.group(1), hit.group(2), scope))
    return text, lines, occurrences


def the_files(entries: list[pathlib.Path]) -> list[pathlib.Path]:
    files = []
    for entry in entries:
        if entry.is_file():
            if entry.suffix == ".rs":
                files.append(entry)
        else:
            files.extend(p for p in entry.rglob("*.rs") if not (set(p.parts) & SKIP_PARTS))
    return sorted(set(files))


def changed_files(since: str) -> list[pathlib.Path]:
    names = subprocess.check_output(["git", "diff", "--name-only", since], text=True).splitlines()
    names += subprocess.check_output(["git", "ls-files", "-o", "--exclude-standard"], text=True).splitlines()
    return sorted({pathlib.Path(n) for n in names if n.endswith(".rs") and pathlib.Path(n).is_file()})


def check(paths: list[pathlib.Path], crates: list[str]) -> int:
    pattern = path_pattern(crates)
    total = 0
    files = 0
    for p in paths:
        _text, _lines, found = file_info(p, pattern)
        if not found:
            continue
        files += 1
        total += len(found)
        for no, _column, root, segment, scope in found[:5]:
            print(f"{p}:{no}: {root}{segment} (scope starts line {scope[0]})")
        if len(found) > 5:
            print(f"{p}: ... {len(found) - 5} more")
    print(f"short paths: {total} occurrence(s) in {files} file(s)")
    if total:
        print("write the short name instead: one `use {root}{segment};` per scope, then `{segment}`")
    return 1 if total else 0


def fix(paths: list[pathlib.Path], crates: list[str], verify: bool = True) -> int:
    pattern = path_pattern(crates)
    backups = {p: p.read_text(encoding="utf-8") for p in paths}
    changed = 0
    skipped = 0
    for p in paths:
        text, lines, occurrences = file_info(p, pattern)
        if not occurrences:
            continue
        # **Two different paths may want the same short name in one scope** — `super::Compose` and
        # `super::super::Compose` are the same name from two places, and importing both would be
        # E0252. Those occurrences are left for a person: an alias is a naming decision, not a
        # rewrite.
        wanted: dict[tuple[tuple[int, int, int], str], set[str]] = {}
        for _no, _column, root, segment, scope in occurrences:
            if root == "self::":
                continue
            wanted.setdefault((scope, segment), set()).add(root + segment)
        ambiguous = {key for key, paths in wanted.items() if len(paths) > 1}

        # **What will actually be rewritten** — decided before anything is written, because an import
        # is only wanted for an occurrence the rewrite reaches: an import for a macro body's path is
        # an unused import, which `-D warnings` then fails on. A `use` line is never edited, and an
        # ambiguous name is left for a person (an alias is a naming decision, not a rewrite).
        masked_lines = masked(text).split("\n")
        macros = macro_spans(masked(text))
        imports: list[tuple[tuple[int, int, int], str]] = []
        replace: list[tuple[int, int, str, str]] = []
        seen: set[tuple[tuple[int, int, int], str]] = set()
        for no, column, root, segment, scope in occurrences:
            if (
                (scope, segment) in ambiguous
                or any(a <= no <= b for a, b in macros)
                or USE.match(masked_lines[no - 1])
            ):
                skipped += 1
                continue
            replace.append((no, column, root + segment, segment))
            if root == "self::":
                continue
            path = root + segment
            key = (scope, path)
            if key not in seen:
                seen.add(key)
                imports.append((scope, path))
        if not replace:
            continue
        # Rewrite code lines, right to left so columns stay valid.
        by_line: dict[int, list[tuple[int, str, str]]] = {}
        for no, column, whole, short in replace:
            by_line.setdefault(no, []).append((column, whole, short))
        for no, hits in by_line.items():
            line = lines[no - 1]
            for column, whole, short in sorted(hits, key=lambda hit: hit[0], reverse=True):
                line = line[:column] + short + line[column + len(whole) :]
            lines[no - 1] = line
        # Insert the imports, bottom scope first so earlier line numbers stay true.
        inserted: set[tuple[tuple[int, int, int], str]] = set()
        for scope, path in sorted(imports, key=lambda item: (item[0][0], item[0][2]), reverse=True):
            if (scope, path) in inserted:
                continue
            inserted.add((scope, path))
            if scope[0] == 0:
                at = 0
                while at < len(lines) and (
                    lines[at].startswith("//!") or lines[at].startswith("#![") or lines[at].strip() == ""
                ):
                    at += 1
                while at < len(lines) and lines[at].lstrip().startswith(("extern crate", "#[macro_use]")):
                    at += 1
                lines.insert(at, f"use {path};")
            else:
                lines.insert(scope[0], " " * (scope[2] + 4) + f"use {path};")
        p.write_text("\n".join(lines), encoding="utf-8")
        changed += 1
    print(f"fixed {changed} file(s), skipped {skipped} conflicting/ambiguous occurrence(s)")
    if verify and changed:
        result = subprocess.run(
            ["cargo", "check", "--workspace", "--all-targets"], cwd=pathlib.Path(__file__).resolve().parent.parent
        )
        if result.returncode != 0:
            for p, original in backups.items():
                p.write_text(original, encoding="utf-8")
            print("verification failed; all changes were reverted")
            return result.returncode
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="the project's short-path rule")
    parser.add_argument("mode", choices=["check", "fix"])
    parser.add_argument("paths", nargs="*", help="files or directories; default is --root")
    parser.add_argument("--root", default=".")
    parser.add_argument("--since", help="only the Rust files changed since this git ref")
    parser.add_argument("--no-verify", action="store_true")
    args = parser.parse_args()
    root = pathlib.Path(args.root)
    crates = workspace_crates(root)
    if args.since:
        files = changed_files(args.since)
    else:
        entries = [pathlib.Path(p) for p in args.paths] or [root]
        files = the_files(entries)
    return check(files, crates) if args.mode == "check" else fix(files, crates, verify=not args.no_verify)


if __name__ == "__main__":
    sys.exit(main())

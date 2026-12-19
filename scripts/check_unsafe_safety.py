#!/usr/bin/env python3
"""Fail when a Rust `unsafe` usage has no nearby `// SAFETY:` comment.

The check scans source files under `crates/` and `tools/`. Each non-comment
line mentioning `unsafe` must have a `SAFETY:` comment in the preceding five
lines. This is intentionally simple: it catches newly added unsafe code that
forgets its justification without trying to parse Rust.
"""

from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parent.parent
WINDOW = 5


def main() -> int:
    violations: list[str] = []
    for folder in ("crates", "tools"):
        base = ROOT / folder
        if not base.exists():
            continue
        for path in sorted(base.rglob("*.rs")):
            lines = path.read_text(encoding="utf-8").splitlines()
            for index, line in enumerate(lines):
                if line.lstrip().startswith("//"):
                    continue
                if "unsafe" not in line:
                    continue
                window = lines[max(0, index - WINDOW):index]
                if any("SAFETY:" in previous for previous in window):
                    continue
                relative = path.relative_to(ROOT).as_posix()
                violations.append(f"{relative}:{index + 1}: {line.strip()}")

    if violations:
        print("Unsafe usages without a nearby SAFETY comment:", file=sys.stderr)
        for violation in violations:
            print(f"  {violation}", file=sys.stderr)
        return 1
    print("All unsafe usages have SAFETY comments.")
    return 0


if __name__ == "__main__":
    sys.exit(main())

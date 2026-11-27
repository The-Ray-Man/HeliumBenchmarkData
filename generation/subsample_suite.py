#!/usr/bin/env python3
"""Build a smaller suite from an existing one by copying an evenly spaced subset of its files.

The source suite's .vpr files are sorted by path (family/test) and every
(total / n)-th one is taken, so the selection is deterministic and spread over
all families. Files are copied byte for byte: their sha256 stays the same, so
Silicon and rustc runs already stored for them are reused.

    python3 generation/subsample_suite.py cratesTop100Split2000 cratesTop100Split800 800
"""

import shutil
import sys
from pathlib import Path

SUITES = Path(__file__).resolve().parent.parent / "suites"


def main() -> None:
    if len(sys.argv) != 4:
        sys.exit(f"usage: {sys.argv[0]} <source suite> <target suite> <count>")
    source, target, n = SUITES / sys.argv[1], SUITES / sys.argv[2], int(sys.argv[3])

    files = sorted(p.relative_to(source) for p in source.rglob("*.vpr"))
    if not 0 < n <= len(files):
        sys.exit(f"count must be in 1..{len(files)}")
    if target.exists():
        sys.exit(f"{target} exists already")

    picked = [files[i * len(files) // n] for i in range(n)]
    for rel in picked:
        (target / rel).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source / rel, target / rel)

    families = sorted({rel.parts[0] for rel in picked if len(rel.parts) > 1})
    print(f"copied {len(picked)} of {len(files)} files into {target} ({len(families)} families)")


if __name__ == "__main__":
    main()

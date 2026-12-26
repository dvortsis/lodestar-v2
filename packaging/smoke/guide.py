#!/usr/bin/env python3
"""The commands the user guide gives for the Linux service's data folder, for upgrade-service.sh.

  guide.py copy|back [PAGE]    print one block of docs/user/03-keep-lodestar-safe.md

They are the page's only ```bash blocks with a line that starts with COPY=: the copy before an update,
and the way back. The test runs them as they stand, with only its own folders filled in.
"""
import re
import sys
import textwrap
from pathlib import Path

PAGE = Path(__file__).resolve().parents[2] / "docs/user/03-keep-lodestar-safe.md"
# What tells the two apart, and what each holds for the reader to replace.
BLOCKS = {"copy": ('echo "Copy finished: $COPY"', "/mnt/backup/"), "back": ('echo "Your copy is back.', "/mnt/backup/<your-copy>")}


def block(text, name):
    found = [textwrap.dedent(b) for b in re.findall(r"^ *```bash\n(.*?)^ *```$", text, re.S | re.M)]
    found = [b for b in found if re.search(r"^COPY=", b, re.M)]
    end, theirs = BLOCKS[name]
    mine = [b for b in found if end in b]
    if len(found) != len(BLOCKS) or len(mine) != 1 or mine[0].count(theirs) != 1:
        raise ValueError(f"the guide's page doesn't hold the two COPY= blocks this test knows ({name}): "
                         "change packaging/smoke/guide.py and upgrade-service.sh with it")
    return mine[0]


if __name__ == "__main__":
    try:
        print(block(Path(sys.argv[2] if len(sys.argv) > 2 else PAGE).read_text(encoding="utf-8"), sys.argv[1]), end="")
    except ValueError as e:
        sys.exit(f"::error::{e}")

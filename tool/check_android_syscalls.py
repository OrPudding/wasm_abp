#!/usr/bin/env python3
"""Reject arm64 openat2 calls that Android app seccomp terminates with SIGSYS."""
import argparse
import re
import subprocess
from collections import deque
from pathlib import Path


def check_openat2(library: Path, objdump: Path) -> None:
    pending = deque(maxlen=16)
    failures = []
    process = subprocess.Popen(
        [str(objdump), "-d", "--no-show-raw-insn", str(library)],
        stdout=subprocess.PIPE, text=True,
    )
    for line in process.stdout:
        pending.append(line.strip())
        if re.search(r"\bbl?r?\s+.*<syscall(?:@plt)?>", line):
            if any(
                re.search(r"\bmov\s+[wx]0,\s*#(?:0x1b5|437)(?:\s|$)", item)
                for item in pending
            ):
                failures.append(line.strip())
            pending.clear()
        elif re.search(r"\bsvc\s", line):
            if any(
                re.search(r"\bmov\s+[wx]8,\s*#(?:0x1b5|437)(?:\s|$)", item)
                for item in pending
            ):
                failures.append(line.strip())
            pending.clear()
        elif re.search(r"\b(?:bl|blr|ret)\s", line):
            pending.clear()
    if process.wait():
        raise RuntimeError("Failed to disassemble Android library")
    if failures:
        raise RuntimeError(
            "Android-incompatible openat2 syscall detected: " + "; ".join(failures)
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("library", type=Path)
    parser.add_argument("--objdump", type=Path, required=True)
    args = parser.parse_args()
    check_openat2(args.library, args.objdump)
    print("PASS: no direct arm64 openat2 syscall sites")

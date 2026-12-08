#!/usr/bin/env python3
"""Use as PGVIZ_BINARY for the repository's live integration fixtures."""

import os
import re
import subprocess
import sys
from pathlib import Path


def snapshot_bytes(path):
    data = path.read_bytes()
    pattern = rb'("capturedAt":")[^"\\]*(")'
    data, count = re.subn(pattern, rb'\1<capture-time>\2', data, count=1)
    if count != 1:
        raise ValueError("the snapshot has no capture timestamp")
    return data


def main(args):
    if not args or args[0] not in ("scan", "refs", "find", "export-structure"):
        raise ValueError("unexpected integration fixture command")
    path = Path(args[args.index("--out") + 1]) if "--out" in args else None
    results = []
    for binary in ("PGVIZ_GO", "PGVIZ_RUST"):
        command = subprocess.run([os.environ[binary], *args], capture_output=True)
        data = b""
        if command.returncode == 0 and path is not None:
            data = snapshot_bytes(path) if args[0] == "scan" else path.read_bytes()
        results.append((command.returncode, command.stdout, command.stderr, data))
    for name, old, new in zip(("exit code", "stdout", "stderr", "snapshot"), *results):
        if old != new:
            if isinstance(old, bytes):
                position = next((i for i, (a, b) in enumerate(zip(old, new)) if a != b),
                                min(len(old), len(new)))
                print(f"{name} differs at byte {position} (Go {len(old)}, Rust {len(new)} bytes)",
                      file=sys.stderr)
            else:
                print(f"{name} differs (Go {old}, Rust {new})", file=sys.stderr)
            if name == "exit code":
                sys.stderr.buffer.write(results[1][2])
            return 1
    status, stdout, stderr, _ = results[1]
    sys.stdout.buffer.write(stdout)
    sys.stderr.buffer.write(stderr)
    return status


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

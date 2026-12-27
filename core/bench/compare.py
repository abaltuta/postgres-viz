#!/usr/bin/env python3
"""Compare equivalent CLI operations against the same snapshot."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import tempfile
import time


def canonical(data):
    value = json.loads(data)
    value.pop("capturedAt", None)
    return value


def wire_snapshot(data):
    # Only the capture timestamp varies between independent scans.
    return re.sub(rb'("capturedAt"\s*:\s*)"[^"\\]*"', rb'\1"<capture time>"', data, count=1)


def difference(a, b, path="$"):
    if type(a) is not type(b):
        return path
    if isinstance(a, dict):
        if a.keys() != b.keys():
            return path + " (keys)"
        for key in a:
            found = difference(a[key], b[key], path + "." + key)
            if found:
                return found
    elif isinstance(a, list):
        if len(a) != len(b):
            return path + f" (length {len(a)} vs {len(b)})"
        for i, (left, right) in enumerate(zip(a, b)):
            found = difference(left, right, f"{path}[{i}]")
            if found:
                return found
    elif a != b:
        return path
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before", "--go", required=True, type=Path)
    parser.add_argument("--after", "--rust", required=True, type=Path)
    parser.add_argument("--rounds", type=int, default=7)
    parser.add_argument("--schema")
    parser.add_argument("--find")
    parser.add_argument("--column")
    parser.add_argument("--strict-wire", action="store_true", help="require exact CLI and file bytes, except scan timestamps")
    parser.add_argument("--jsonl", required=True, type=Path)
    args = parser.parse_args()
    if args.rounds < 2:
        parser.error("--rounds must be at least 2")
    if "DATABASE_URL" not in os.environ:
        parser.error("set DATABASE_URL to a disposable database")
    binaries = {"before": args.before.resolve(), "after": args.after.resolve()}

    def invoke(variant, command):
        start = time.perf_counter_ns()
        result = subprocess.run(
            [binaries[variant], *command], capture_output=True, check=False
        )
        return result, (time.perf_counter_ns() - start) / 1e6

    with tempfile.TemporaryDirectory(prefix="pgviz-rust-compare-") as directory:
        scratch = Path(directory)
        paths = {v: scratch / "scan.json" for v in binaries}
        scan = {v: ["scan", "--out", p] for v, p in paths.items()}
        if args.schema:
            for command in scan.values():
                command.extend(["--schema", args.schema])

        # Use the same input bytes for every offline operation.
        source = scratch / "source.json"
        for v in binaries:
            result, _ = invoke(v, scan[v])
            if result.returncode:
                parser.exit(1, f"{v} scan failed: {result.stderr.decode(errors='replace')}\n")
            if v == "before":
                source.write_bytes(paths[v].read_bytes())
        operations = {"scan": scan}
        operations["redact"] = {}
        for v in binaries:
            help_text = invoke(v, ["--help"])[0].stdout
            command = "redact" if b"postgres-viz redact " in help_text else "export-structure"
            operations["redact"][v] = [command, source, "--out", scratch / "redacted.json"]
        if args.find:
            operations["find"] = {v: ["find", "--file", source, args.find] for v in binaries}
        if args.column:
            operations["refs"] = {
                v: ["refs", "--file", source, "--column", args.column, "--depth", "2", "--json"]
                for v in binaries
            }

        failed = False
        with args.jsonl.open("x") as log:
            for name, commands in operations.items():
                samples = {v: [] for v in binaries}
                for i in range(args.rounds + 1):
                    pair = {}
                    for v in (binaries if i % 2 == 0 else reversed(binaries)):
                        result, elapsed = invoke(v, commands[v])
                        if result.returncode:
                            parser.exit(1, f"{v} {name} failed: {result.stderr.decode(errors='replace')}\n")
                        wire = None
                        if name in ("scan", "redact"):
                            data = Path(commands[v][commands[v].index("--out") + 1]).read_bytes()
                            value = canonical(data)
                            wire = wire_snapshot(data) if name == "scan" else data
                        elif name == "refs":
                            value = json.loads(result.stdout)
                        else:
                            value = result.stdout.decode()
                        pair[v] = (value, elapsed, (wire, result.stdout, result.stderr))
                    mismatch = difference(pair["before"][0], pair["after"][0])
                    if args.strict_wire and mismatch is None:
                        for label, left, right in zip(
                            ("file bytes", "stdout", "stderr"), pair["before"][2], pair["after"][2]
                        ):
                            if left != right:
                                index = next(
                                    (n for n, (a, b) in enumerate(zip(left, right)) if a != b),
                                    min(len(left), len(right)),
                                )
                                mismatch = f"{label} (byte {index})"
                                break
                    for v, (value, elapsed, _) in pair.items():
                        encoded = json.dumps(value, sort_keys=True, ensure_ascii=True).encode()
                        print(json.dumps({
                            "operation": name, "round": i, "variant": v, "ms": elapsed,
                            "sha256": hashlib.sha256(encoded).hexdigest(),
                            "first_difference": mismatch,
                        }), file=log, flush=True)
                        if i:
                            samples[v].append(elapsed)
                    if mismatch:
                        failed = True
                        print(f"{name}: output mismatch at {mismatch}; omitting speed comparison")
                        break
                else:
                    medians = {v: statistics.median(values) for v, values in samples.items()}
                    print(
                        f"{name}: before {medians['before']:.2f} ms "
                        f"[{min(samples['before']):.2f}, {max(samples['before']):.2f}], "
                        f"after {medians['after']:.2f} ms "
                        f"[{min(samples['after']):.2f}, {max(samples['after']):.2f}], "
                        f"after/before {medians['after'] / medians['before']:.3f}"
                    )
        return int(failed and args.strict_wire)


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
"""Run DIT Pro's device-independent release checks and keep their logs."""
import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import time
from datetime import datetime, timezone

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", choices=("all", "desktop", "ui", "nas", "stress"), default="all")
    parser.add_argument("--stress-runs", type=int, default=1, help="Repeat the optimized stress and benchmark suites")
    args = parser.parse_args()
    if args.stress_runs < 1:
        parser.error("--stress-runs must be positive")
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S%fZ")
    output = ROOT / "output" / "qualification" / stamp
    output.mkdir(parents=True)
    manifest = {
        "platform": platform.platform(),
        "baseVersion": json.loads((ROOT / "package.json").read_text())["version"],
        "suite": args.suite,
        "checks": [],
    }
    def selected(name):
        return args.suite in ("all", name)

    stress_targets = ("stress_tests", "cascade_stress_tests", "hash_benchmark")
    commands = []
    if selected("desktop"):
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--locked", "--no-deps", "--format-version=1"], cwd=ROOT, text=True,
        ))
        package = next(p for p in metadata["packages"] if p["name"] == "dit-pro")
        tests = [target["name"] for target in package["targets"]
                 if "test" in target["kind"] and target["name"] not in (*stress_targets, "nas_worker")]
        test_flags = [argument for name in tests for argument in ("--test", name)]
        commands += [
            ("format", ["cargo", "fmt", "--all", "--check"]),
            ("clippy", ["cargo", "clippy", "--locked", "--all-targets", "--", "-D", "warnings"]),
            ("rust", ["cargo", "test", "--locked", "--workspace", "--lib", "--bins",
                      *test_flags, "--", "--test-threads=1"]),
            ("rust-docs", ["cargo", "test", "--locked", "--workspace", "--doc"]),
        ]
    if selected("ui"):
        commands += [("lint", ["npm", "run", "lint"]), ("frontend", ["npm", "run", "build"]),
                     ("e2e", ["npm", "run", "test:e2e", "--", "--workers=2", "--reporter=line"])]
    if selected("nas") and os.name == "posix":
        flags = ["--locked", "--no-default-features", "--features", "nas"]
        target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "debug" / "dit-nas"
        commands += [
            ("worker-lint", ["cargo", "clippy", *flags, "--bin", "dit-nas", "--", "-D", "warnings"]),
            ("worker", ["cargo", "build", *flags, "--bin", "dit-nas"]),
            ("worker-tests", ["cargo", "test", *flags, "--bin", "dit-nas", "--test", "nas_worker"]),
            ("nas-console", [sys.executable, "nas/test_console.py", "--worker", str(target),
                             "--evidence", str(output / "nas-restart.json")]),
        ]
    elif args.suite == "nas":
        parser.error("The NAS console uses POSIX file locking. Run this suite on Linux or macOS.")
    if args.suite in ("all", "stress", "desktop"):
        for run in range(1, args.stress_runs + 1):
            commands.append((f"stress-{run}", ["cargo", "test", "--locked", "--release",
                "--no-default-features", "--features", "nas",
                *(argument for name in stress_targets for argument in ("--test", name)),
                "--", "--test-threads=1", "--nocapture"]))
    summary = output / "results.json"
    for label, command in commands:
        started = time.monotonic()
        print(f"[{label}] {' '.join(command)}", flush=True)
        log = output / (label + ".log")
        with log.open("w", encoding="utf-8") as stream:
            program = shutil.which(command[0])
            if program:
                status = subprocess.run([program, *command[1:]], cwd=ROOT, stdout=stream,
                                        stderr=subprocess.STDOUT, check=False).returncode
            else:
                stream.write(f"Missing executable: {command[0]}\n")
                status = 127
        manifest["checks"].append({"name": label, "command": command, "exitCode": status,
                                   "seconds": round(time.monotonic() - started, 2), "log": log.name})
        summary.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
        if status:
            print(log.read_text(encoding="utf-8", errors="replace")[-4500:], file=sys.stderr)
            print(f"Failed: {log}", file=sys.stderr)
            return 1
    print(f"Passed {len(commands)} checks. Results: {summary}")
    return 0


if __name__ == "__main__":
    sys.exit(main())

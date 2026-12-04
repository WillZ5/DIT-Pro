"""End-to-end checks for the compiled NAS worker or a real Docker Compose deployment."""
import argparse
from contextlib import closing
import hashlib
import json
import math
import os
from pathlib import Path
import secrets
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen
import uuid
from datetime import datetime, timezone


class Service:
    def __init__(self, root, token, worker=None, image=None):
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        self.origin = f"http://127.0.0.1:{port}"
        self.token = token
        self.container = None
        self.process = None
        self.compose = None
        self.env = os.environ.copy()
        if image:
            uid, gid = (os.getuid(), os.getgid()) if os.getuid() else (10001, 10001)
            if not os.getuid():
                for name in ("archive", "state", "token"):
                    os.chown(root / name, uid, gid)
            # Hold the service offline after SIGKILL so the on-disk cutoff can
            # be inspected before the same container is explicitly restarted.
            override = root / "smoke.compose.json"
            override.write_text(json.dumps({"services": {"dit-nas": {"restart": "no", "cpus": 0.5}}}))
            self.compose = ["docker", "compose", "-p", "dit-smoke-" + uuid.uuid4().hex,
                            "-f", str(Path(__file__).with_name("compose.yaml")), "-f", str(override)]
            self.env.update(DIT_NAS_IMAGE=image, DIT_UID=str(uid), DIT_GID=str(gid),
                            DIT_BIND_IP="127.0.0.1", DIT_WEB_PORT=str(port),
                            DIT_CARD_DIR=str(root / "cards"), DIT_ARCHIVE_DIR=str(root / "archive"),
                            DIT_STATE_DIR=str(root / "state"), DIT_SECRET_FILE=str(root / "token"))
        else:
            self.env.update(DIT_WORKER=str(Path(worker).resolve()), DIT_TOKEN_FILE=str(root / "token"),
                            DIT_SOURCES=str(root / "cards"), DIT_ARCHIVES=str(root / "archive"),
                            DIT_STATE=str(root / "state"), DIT_PORT=str(port), DIT_LISTEN="127.0.0.1")

    def __enter__(self):
        try:
            self.start()
        except BaseException:
            self.close()
            raise
        return self

    def __exit__(self, *_):
        self.close()

    def start(self):
        if self.compose:
            if self.container:
                subprocess.run(["docker", "start", self.container], check=True, stdout=subprocess.DEVNULL)
            else:
                subprocess.run(self.compose + ["up", "-d", "--pull", "never"], env=self.env, check=True)
                self.container = subprocess.check_output(self.compose + ["ps", "-q", "dit-nas"],
                                                         env=self.env, text=True).strip()
        else:
            self.process = subprocess.Popen([sys.executable, str(Path(__file__).with_name("server.py"))],
                                            env=self.env, stderr=subprocess.DEVNULL, start_new_session=True)
        for _ in range(150):
            try:
                self.call("/health")
                return
            except (OSError, URLError):
                if self.process and self.process.poll() is not None:
                    raise RuntimeError("Console exited before becoming ready")
                time.sleep(.1)
        raise RuntimeError("Console did not become ready")

    def hard_kill(self):
        if self.container:
            subprocess.run(["docker", "kill", "--signal=KILL", self.container], check=True,
                           stdout=subprocess.DEVNULL)
            state = subprocess.check_output(["docker", "inspect", "-f", "{{json .State}}", self.container],
                                           text=True)
            state = json.loads(state)
            assert not state["Running"] and state["ExitCode"] == 137, state
            return {"signal": "SIGKILL", "container": self.container, "exit": 137}
        pid = self.process.pid
        os.killpg(pid, signal.SIGKILL)
        assert self.process.wait(timeout=10) == -signal.SIGKILL
        return {"signal": "SIGKILL", "processGroup": pid, "exit": -signal.SIGKILL}

    def close(self):
        if self.compose:
            subprocess.run(self.compose + ["down", "--timeout", "2"], env=self.env, check=True)
        elif self.process and self.process.poll() is None:
            os.killpg(self.process.pid, signal.SIGTERM)
            self.process.wait(timeout=10)

    def call(self, path, body=None, *, auth=True, origin=None, status=200):
        headers = {"Content-Type": "application/json", "Origin": origin or self.origin}
        if auth:
            headers["Authorization"] = "Bearer " + self.token
        payload = None if body is None else json.dumps(body).encode()
        req = Request(self.origin + path, data=payload, headers=headers)
        try:
            response = urlopen(req, timeout=5)
        except HTTPError as exc:
            response = exc
        with response:
            data = response.read()
            assert response.status == status, (path, response.status, data)
            return json.loads(data) if "json" in response.headers["Content-Type"] else data

    def job(self, job_id):
        return next(j for j in self.call("/api/console")["jobs"] if j["id"] == job_id)

    def wait_job(self, job_id, expected):
        deadline = time.monotonic() + 180
        while time.monotonic() < deadline:
            job = self.job(job_id)
            if job["state"] == expected:
                return job
            assert job["state"] in ("queued", "running", "waiting_source"), job
            time.sleep(.05)
        raise AssertionError(f"Timed out waiting for {expected}: {job}")


def sha(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(4 * 1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def identity(path):
    stat = path.stat()
    return {"device": stat.st_dev, "inode": stat.st_ino, "mtimeNs": stat.st_mtime_ns,
            "size": stat.st_size, "sha256": sha(path)}


def checkpoint(root, archive):
    path = root / "state" / "offloads.sqlite"
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as conn:
        rows = conn.execute("SELECT id,job_id,dest_path,status FROM copy_tasks ORDER BY dest_path").fetchall()
    return {Path(dest).name: {"id": task, "job": job, "status": state}
            for task, job, dest, state in rows if Path(dest).parent.name == archive}


def basic(svc, root):
    card = root / "cards" / "CAM_A"
    footage = card / "clip.mxf"
    assert b"DIT Pro" in svc.call("/")
    svc.call("/api/console", auth=False, status=401)
    assert svc.call("/api/console")["sources"] == ["CAM_A"]
    svc.call("/api/offload", {"source": "CAM_A"}, origin="https://other.invalid", status=403)
    svc.call("/api/offload", {"source": "missing"}, status=400)
    submission = {"source": "CAM_A", "requestId": uuid.uuid4().hex}
    job_id = svc.call("/api/offload", submission, status=202)["id"]
    assert svc.call("/api/offload", submission, status=202)["id"] == job_id
    job = svc.wait_job(job_id, "completed")
    copied = root / "archive" / job["archive"] / "clip.mxf"
    assert copied.read_bytes() == footage.read_bytes()
    verify_id = svc.call("/api/verify", {"job": job_id}, status=202)["id"]
    svc.wait_job(verify_id, "completed")
    copied.write_bytes(b"deliberately changed test data")
    verify_id = svc.call("/api/verify", {"job": job_id}, status=202)["id"]
    failed = svc.wait_job(verify_id, "failed")
    copied.write_bytes(footage.read_bytes())
    retry = {"job": verify_id, "attempt": failed["attempt"]}
    assert svc.call("/api/retry", retry, status=202)["id"] == verify_id
    assert svc.wait_job(verify_id, "completed")["attempt"] == failed["attempt"] + 1
    assert footage.read_bytes() == b"dit-nas smoke fixture" * 1000


LARGE = "03-long.bin"
PREFIX = ["01-slate.bin", "02-sound.bin"]
TAIL = "04-tail.bin"


def make_card(card, fixture_mib=1536):
    card.mkdir()
    for index, name in enumerate(PREFIX + [TAIL], 1):
        (card / name).write_bytes(bytes([index]) * (index * 100_003))
    # Distinct markers throughout the sparse file make offset errors observable.
    with (card / LARGE).open("wb") as stream:
        for n in range(fixture_mib // 4):
            stream.seek(n * 4 * 1024 * 1024)
            stream.write(hashlib.sha256(str(n).encode()).digest())
        stream.truncate(fixture_mib * 1024 * 1024)
    return {p.name: sha(p) for p in card.iterdir()}


def observe_copy_and_kill(svc, root, card, expected, legacy):
    job_id = svc.call("/api/offload", {"source": card.name}, status=202)["id"]
    job = svc.job(job_id)
    dest = root / "archive" / job["archive"]
    partial = dest / (LARGE + ".tmp")
    total = (card / LARGE).stat().st_size
    sealed = {}
    sample = None
    deadline = time.monotonic() + 180
    while time.monotonic() < deadline:
        job = svc.job(job_id)
        assert job["state"] in ("queued", "running"), job
        for name in PREFIX:
            if name not in sealed and (dest / name).is_file():
                sealed[name] = identity(dest / name)
                assert sealed[name]["sha256"] == expected[name]
        progress = job.get("progress") or {}
        speed = progress.get("bytesPerSecond")
        eta = progress.get("etaSeconds")
        if (progress.get("phase") == "copying" and progress.get("file") == LARGE
                and 0 < progress.get("fileBytes", 0) < total
                and progress.get("fileTotal") == total and isinstance(speed, (int, float))
                and math.isfinite(speed) and speed > 0 and isinstance(eta, (int, float))
                and math.isfinite(eta) and eta >= 0):
            sample = progress
        if len(sealed) == len(PREFIX) and (sample or legacy) and partial.exists():
            size = partial.stat().st_size
            if .485 * total <= size < .56 * total:
                records = checkpoint(root, dest.name)
                if all(records.get(name, {}).get("status") == "completed" for name in PREFIX):
                    kill_started = datetime.now(timezone.utc).isoformat()
                    kill = svc.hard_kill()
                    kill_ended = datetime.now(timezone.utc).isoformat()
                    break
        time.sleep(.005)
    else:
        raise AssertionError(f"No copying-phase cutoff: {job}")

    assert not (dest / LARGE).exists() and not (dest / TAIL).exists()
    cut = partial.stat()
    total_bytes = sum((card / name).stat().st_size for name in expected)
    durable_bytes = sum(data["size"] for data in sealed.values()) + cut.st_size
    percentage = 100 * durable_bytes / total_bytes
    assert 40 <= percentage <= 60, f"Power cut was at {percentage:.2f}% of job bytes"
    assert sealed == {name: identity(dest / name) for name in PREFIX}
    records = checkpoint(root, dest.name)
    ids = {row["job"] for row in records.values()}
    assert len(ids) == 1 and set(records) == set(expected), records
    assert records[LARGE]["status"] == "copying" and records[TAIL]["status"] == "pending", records
    engine_id = next(iter(ids))
    if not legacy:
        assert engine_id == job_id
    return {"job": job_id, "engineJob": engine_id, "archive": dest.name, "kill": kill,
            "before": sealed, "tasksBefore": records, "progressBefore": sample,
            "cutAt": {"startUtc": kill_started, "endUtc": kill_ended, "bytesOnDisk": durable_bytes,
                      "totalBytes": total_bytes, "percent": percentage,
                      "completedFiles": len(sealed), "totalFiles": len(expected)},
            "partialBefore": {"size": cut.st_size, "inode": cut.st_ino, "total": total}}


def verify_recovery(svc, root, card, expected, evidence):
    job_id = evidence["job"]
    dest = root / "archive" / evidence["archive"]
    partial = dest / (LARGE + ".tmp")
    waiting = svc.wait_job(job_id, "waiting_source")
    if waiting["progress"]:
        assert waiting["progress"]["bytesPerSecond"] is None and waiting["progress"]["etaSeconds"] is None
    evidence["waitingForSource"] = {"state": waiting["state"], "attempt": waiting["attempt"]}
    if svc.container:
        evidence["restartedContainer"] = svc.container
    assert evidence["before"] == {name: identity(dest / name) for name in PREFIX}

    # Poll the local filesystem independently from the service's progress API.
    # A smaller length proves truncation; a different inode proves replacement.
    observed = []
    stopped = threading.Event()
    before = evidence["partialBefore"]

    def watch_partial():
        while not stopped.is_set():
            try:
                stat = partial.stat()
            except FileNotFoundError:
                pass
            else:
                if stat.st_ino != before["inode"] or stat.st_size < before["size"]:
                    observed.append({"size": stat.st_size, "inode": stat.st_ino})
                    return
            stopped.wait(.003)

    watcher = threading.Thread(target=watch_partial)
    watcher.start()
    try:
        (root / "ejected-card").rename(card)
        job = svc.wait_job(job_id, "completed")
    finally:
        stopped.set()
        watcher.join()
    assert job["archive"] == evidence["archive"] and not partial.exists()
    progress = job["progress"]
    assert progress["phase"] == "complete" and progress["file"] is None, progress
    assert progress["copiedBytes"] == progress["totalBytes"] == evidence["cutAt"]["totalBytes"], progress
    assert progress["completedFiles"] == progress["totalFiles"] == len(expected), progress
    assert progress["bytesPerSecond"] is None and progress["etaSeconds"] is None, progress
    evidence["finalProgress"] = progress
    assert observed or (dest / LARGE).stat().st_ino != before["inode"], "No evidence the partial file restarted"
    assert not list(dest.rglob("*.tmp"))
    after = {name: identity(dest / name) for name in PREFIX}
    assert after == evidence["before"], "A previously checkpointed file was changed"
    actual = {name: sha(dest / name) for name in expected}
    assert actual == expected == {name: sha(card / name) for name in expected}
    verify_id = svc.call("/api/verify", {"job": job_id}, status=202)["id"]
    verification = json.loads(svc.wait_job(verify_id, "completed")["detail"])
    assert verification["success"] and verification["passed"] == len(expected), verification
    assert verification["missing"] == verification["failed"] == verification["errors"] == 0
    assert json.loads(job["detail"])["reusedFiles"] == len(PREFIX)
    records = checkpoint(root, dest.name)
    assert set(records) == set(expected)
    for name, row in records.items():
        assert row == {**evidence["tasksBefore"][name], "status": "completed"}, (name, row)
    assert len([j for j in svc.call("/api/console")["jobs"]
                if j["kind"] == "offload" and j["archive"] == dest.name]) == 1
    assert len(list((dest / "ascmhl").glob("*.mhl"))) == 1
    evidence.update(after=after, tasksAfter=records, partialRestart=observed,
                    finalFileInode=(dest / LARGE).stat().st_ino, sha256=actual, mhlVerifyJob=verify_id,
                    mhl=verification, reusedFiles=len(after), attempt=job["attempt"])


def run(args, legacy=False):
    token = secrets.token_hex(32)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for name in ("cards", "archive", "state"):
            (root / name).mkdir()
        (root / "token").write_text(token)
        (root / "token").chmod(0o400)
        card_a = root / "cards" / "CAM_A"
        card_a.mkdir()
        (card_a / "clip.mxf").write_bytes(b"dit-nas smoke fixture" * 1000)
        (card_a.parent / "not-a-card").symlink_to(root / "state", target_is_directory=True)
        card = card_a.parent / "CAM_B"
        image = args.legacy_image if legacy else args.image
        with Service(root, token, args.worker, image) as svc:
            if not legacy:
                basic(svc, root)
            expected = make_card(card, args.fixture_mib)
            evidence = observe_copy_and_kill(svc, root, card, expected, legacy)
            card.rename(root / "ejected-card")
            if not legacy:
                svc.start()
                if image:
                    assert svc.container == evidence["kill"]["container"]
                verify_recovery(svc, root, card, expected, evidence)
        if legacy:
            with Service(root, token, image=args.image) as upgraded:
                verify_recovery(upgraded, root, card, expected, evidence)
        return evidence


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run the smoke test without Python optimization so assertions execute")
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--worker", help="Path to the compiled dit-nas binary")
    mode.add_argument("--image", help="Locally available NAS Docker image")
    parser.add_argument("--legacy-image", help="Also hard-stop this beta.1 image and resume with --image")
    parser.add_argument("--evidence", type=Path, help="Write independent checksums, cutoff and progress evidence as JSON")
    parser.add_argument("--fixture-mib", type=int, default=1536,
                        help="Large simulated clip size, in MiB, for local or emulated runs")
    args = parser.parse_args()
    if args.fixture_mib < 256 or args.fixture_mib % 4:
        parser.error("--fixture-mib must be a multiple of 4 and at least 256")
    if args.legacy_image and not args.image:
        parser.error("--legacy-image requires --image")
    results = {"hardRestart": run(args)}
    cut = results["hardRestart"]["cutAt"]
    print(f"Hard restart passed at {cut['percent']:.2f}% of real job bytes; "
          f"{cut['completedFiles']}/{cut['totalFiles']} files were already sealed.", flush=True)
    if args.legacy_image:
        results["beta1Migration"] = run(args, legacy=True)
    if args.evidence:
        args.evidence.parent.mkdir(parents=True, exist_ok=True)
        args.evidence.write_text(json.dumps(results, indent=2) + "\n")
    print(json.dumps(results))
    print("NAS smoke passed: hard kill during a partial copy, absent card, automatic same-job recovery, unchanged sealed files, SHA-256 and MHL.")

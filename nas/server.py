"""DIT Pro NAS web console. Python standard library, Linux container."""
import fcntl
import hashlib
import hmac
import json
import os
import math
import mimetypes
import re
import shutil
import signal
import stat
import time
import sqlite3
import subprocess
import threading
import uuid
from contextlib import closing
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import presets
from desktop_api import DesktopAPI, initialize as initialize_desktop_api
from presets import RequestError

WEB = Path(__file__).resolve().parent / "web"
REPO = WEB.parent.parent
DESIGN = WEB / "design.css"
BRAND = WEB / "dit-pro.svg"
STATIC = {
    "/": (WEB / "index.html", "text/html"),
    "/console.js": (WEB / "console.js", "text/javascript"),
    "/console.css": (WEB / "console.css", "text/css"),
    "/design.css": (DESIGN if DESIGN.is_file() else REPO / "src/index.css", "text/css"),
    "/dit-pro.svg": (BRAND if BRAND.is_file() else REPO / "website/dit-pro-negative.svg", "image/svg+xml"),
}
DESKTOP_META = b'<meta name="dit-pro-runtime" content="nas">'
DESKTOP_ASSET = re.compile(r"/assets/[A-Za-z0-9][A-Za-z0-9._-]*")


def timestamp():
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


def directory_under(root, relative):
    if (not isinstance(relative, str) or len(relative) > 4096 or "\0" in relative
            or (relative and any(not part or part.startswith(".") for part in relative.split("/")))):
        raise RequestError(400, "Choose a relative directory within the mounted storage.")
    try:
        relative.encode("utf-8")
        path = root
        for part in relative.split("/") if relative else []:
            path /= part
            if not stat.S_ISDIR(path.lstat().st_mode):
                raise RequestError(400, "Directory cannot be a symbolic link or a regular file.")
        return path
    except UnicodeEncodeError as exc:
        raise RequestError(400, "Invalid directory name.") from exc
    except (FileNotFoundError, NotADirectoryError) as exc:
        raise RequestError(404, "Directory is unavailable.") from exc


def directory_entries(path, relative, *, include_storage=False):
    with os.scandir(path) as entries:
        children = []
        for entry in entries:
            if entry.name.startswith(".") or not entry.is_dir(follow_symlinks=False):
                continue
            child = {"name": entry.name, "path": f"{relative}/{entry.name}" if relative else entry.name}
            if include_storage:
                child["storageId"] = str(entry.stat(follow_symlinks=False).st_dev)
            children.append(child)
    return sorted(children, key=lambda entry: (entry["name"].casefold(), entry["name"]))


def manifest_entries(path, relative):
    with os.scandir(path) as entries:
        items = [
            {"name": entry.name, "path": f"{relative}/{entry.name}" if relative else entry.name}
            for entry in entries
            if not entry.name.startswith(".") and entry.name.lower().endswith(".mhl")
            and entry.is_file(follow_symlinks=False)
        ]
    return sorted(items, key=lambda entry: (entry["name"].casefold(), entry["name"]))


def disk_info(path):
    usage = shutil.disk_usage(path)
    return {"totalBytes": usage.total, "freeBytes": usage.free, "storageId": str(path.stat().st_dev)}


def nested_mounts(root):
    # Linux reports decoded mount trees for bind mounts inside this container's
    # namespace. Never enumerate host paths beyond the configured browser root.
    try:
        rows = Path("/proc/self/mountinfo").read_bytes().splitlines()
    except OSError:
        return []
    paths = set()
    for row in rows:
        cells = row.split(b" ", 5)
        if len(cells) < 6:
            continue
        field = re.sub(rb"\\([0-7]{3})", lambda match: bytes([int(match[1], 8)]), cells[4])
        try:
            relative = Path(field.decode("utf-8")).relative_to(root)
            if relative.parts and all(not part.startswith(".") for part in relative.parts):
                paths.add(relative.as_posix())
        except (UnicodeDecodeError, ValueError):
            continue
    return sorted(paths)


def source_fingerprint(root):
    """Check that every target belongs to the same mounted source revision."""
    digest = hashlib.sha256()
    pending = [root]
    seen = set()
    while pending:
        path = pending.pop()
        info = path.lstat()
        relative = path.relative_to(root).as_posix()
        if stat.S_ISDIR(info.st_mode):
            identity = (info.st_dev, info.st_ino)
            if identity in seen:
                raise ValueError("The source contains a repeated directory mount.")
            seen.add(identity)
            pending.extend(sorted(path.iterdir(), reverse=True))
            record = (relative, *identity)
        elif stat.S_ISREG(info.st_mode):
            record = (relative, info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns)
        else:
            raise ValueError("The source contains a symbolic link or special file.")
        digest.update(json.dumps(record, ensure_ascii=True).encode("ascii"))
        digest.update(b"\n")
    return digest.hexdigest()


class Console:
    def __init__(self, sources, archives, state, worker):
        self.sources, self.archives, self.state = [Path(p).resolve(strict=True) for p in (sources, archives, state)]
        self.worker = worker
        paths = [self.sources, self.archives, self.state]
        for i, path in enumerate(paths):
            if not path.is_dir():
                raise ValueError(f"Not a directory: {path}")
            for other in paths[i + 1:]:
                if path.samefile(other) or path in other.parents or other in path.parents:
                    raise ValueError("Source, archive and state directories must be separate.")
        self.lock = (self.state / "console.lock").open("a")
        try:
            fcntl.flock(self.lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            self.lock.close()
            raise RuntimeError("Another console is using this state directory.") from None
        self.db = self.state / "console.sqlite"
        with closing(sqlite3.connect(self.db)) as conn, conn:
            conn.execute("""CREATE TABLE IF NOT EXISTS jobs (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, state TEXT NOT NULL,
                source TEXT NOT NULL, archive TEXT NOT NULL, created TEXT NOT NULL,
                finished TEXT, detail TEXT NOT NULL DEFAULT '')""")
            columns = {row[1] for row in conn.execute("PRAGMA table_info(jobs)")}
            for name, declaration in [
                ("attempt", "INTEGER NOT NULL DEFAULT 1"),
                ("progress", "TEXT"),
                ("progress_attempt", "INTEGER NOT NULL DEFAULT 0"),
                ("progress_at", "REAL NOT NULL DEFAULT 0"),
                ("stable_id", "INTEGER NOT NULL DEFAULT 0"),
                ("archive_seen", "INTEGER NOT NULL DEFAULT 0"),
                ("name", "TEXT NOT NULL DEFAULT ''"),
                ("source_fingerprint", "TEXT"),
            ]:
                if name not in columns:
                    conn.execute(f"ALTER TABLE jobs ADD COLUMN {name} {declaration}")
            conn.execute("""CREATE TABLE IF NOT EXISTS submissions (
                token TEXT PRIMARY KEY, kind TEXT NOT NULL, value TEXT NOT NULL, job TEXT NOT NULL)""")
            conn.execute("""CREATE TABLE IF NOT EXISTS job_targets (
                id TEXT PRIMARY KEY, job TEXT NOT NULL REFERENCES jobs(id), position INTEGER NOT NULL,
                path TEXT NOT NULL, archive TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'queued',
                attempt INTEGER NOT NULL DEFAULT 0, archive_seen INTEGER NOT NULL DEFAULT 0,
                progress TEXT, progress_attempt INTEGER NOT NULL DEFAULT 0,
                progress_at REAL NOT NULL DEFAULT 0, detail TEXT NOT NULL DEFAULT '',
                UNIQUE(job, position))""")
            presets.initialize(conn)
            initialize_desktop_api(conn)
            conn.execute("""UPDATE jobs SET state='queued', attempt=attempt+1, finished=NULL, detail=''
                            WHERE state IN ('running','interrupted')""")
        self.wake = threading.Event()
        self.stopping = threading.Event()
        self.process_lock = threading.Lock()
        self.process = None
        self.process_job = None
        self.thread = threading.Thread(target=self.dispatch, name="nas-worker", daemon=True)
        self.thread.start()

    def cards(self):
        return [entry["name"] for entry in directory_entries(self.sources, "")]

    def directories(self, role, relative, extensions=None):
        roots = {"source": self.sources, "destination": self.archives}
        if role not in roots:
            raise RequestError(400, "Choose source or destination storage.")
        path = directory_under(roots[role], relative)
        response = {
            "path": relative, "parent": relative.rpartition("/")[0] if relative else None,
            "directories": directory_entries(path, relative, include_storage=True), **disk_info(path),
        }
        if extensions == "mhl" and role == "destination":
            response["files"] = manifest_entries(path, relative)
        elif extensions is not None:
            raise RequestError(400, "Only MHL files on destination storage can be listed.")
        return response

    def volumes(self):
        volumes = []
        for role, root in (("source", self.sources), ("destination", self.archives)):
            for relative in ["", *nested_mounts(root)]:
                try:
                    path = directory_under(root, relative)
                    volumes.append({"role": role, "name": path.name or role, "path": relative, **disk_info(path)})
                except (OSError, RequestError):
                    # A removable submount can disappear during enumeration.
                    if not relative:
                        raise
        return volumes

    def destination_paths(self, paths):
        if not isinstance(paths, list) or not 1 <= len(paths) <= 8:
            raise RequestError(400, "Choose between one and eight destination directories.")
        identities = set()
        for path in paths:
            info = directory_under(self.archives, path).stat()
            identity = (info.st_dev, info.st_ino)
            if identity in identities:
                raise RequestError(400, "Each destination directory must be different.")
            identities.add(identity)
        return paths

    def source_available(self, relative):
        try:
            return bool(relative) and directory_under(self.sources, relative).is_dir()
        except RequestError:
            return False

    def history(self):
        with closing(sqlite3.connect(self.db)) as conn:
            conn.row_factory = sqlite3.Row
            jobs = [dict(row) for row in conn.execute("""SELECT id, kind, state, source, archive, name, created,
                finished, detail, attempt, progress, progress_attempt, progress_at FROM jobs
                ORDER BY (state='running') DESC, (state='queued') DESC, (state='waiting_source') DESC,
                         rowid DESC LIMIT 100""")]
            targets_by_job = {job["id"]: [] for job in jobs}
            if jobs:
                placeholders = ",".join("?" for _ in jobs)
                for target in conn.execute(f"""SELECT * FROM job_targets WHERE job IN ({placeholders})
                                             ORDER BY position""", tuple(targets_by_job)):
                    targets_by_job[target["job"]].append(dict(target))
        for job in jobs:
            progress = visible_progress(job)
            del job["progress_attempt"], job["progress_at"]
            if job["state"] == "waiting_source":
                job["sourceAvailable"] = self.source_available(job["source"])
            targets = targets_by_job[job["id"]]
            if targets:
                job["destinations"] = [
                    {
                        "path": target["path"], "archive": target["archive"], "detail": target["detail"],
                        "state": "queued" if target["state"] == "running" and job["state"] != "running" else target["state"],
                        "progress": visible_progress(target, job["state"]),
                    }
                    for target in targets
                ]
                progress = aggregate_progress(job["destinations"], job["state"])
            else:
                if not progress and job["kind"] == "offload" and job["state"] == "completed":
                    # Beta 1 kept the final worker response but had no progress column.
                    try:
                        progress = completed_progress(json.loads(job["detail"]))
                    except ValueError:
                        pass
                job["destinations"] = [{"path": "", "archive": job["archive"], "state": job["state"],
                                         "detail": job["detail"], "progress": progress}]
            job["progress"] = progress
        return jobs

    def start(self, kind, value, request_id=None, attempt=None, destinations=None, name="", target=None):
        if not isinstance(value, str) or not value:
            raise RequestError(400, "Choose an available item.")
        if request_id is not None and (not isinstance(request_id, str) or not re.fullmatch(r"[a-fA-F0-9]{32}", request_id)):
            raise RequestError(400, "Invalid request ID.")
        if attempt is not None and (type(attempt) is not int or attempt < 1):
            raise RequestError(400, "Invalid attempt.")
        if not isinstance(name, str) or len(name) > 120 or any(ord(char) < 32 for char in name):
            raise RequestError(400, "Enter a task name of up to 120 characters.")
        try:
            name = name.strip()
            name.encode("utf-8")
        except UnicodeEncodeError as exc:
            raise RequestError(400, "Invalid task name.") from exc
        if target is not None and not isinstance(target, str):
            raise RequestError(400, "Invalid verification destination.")
        submission = value
        if kind == "offload" and (destinations is not None or name):
            submission = json.dumps([value, destinations, name], ensure_ascii=True)
        if kind == "verify" and target is not None:
            submission = json.dumps([value, target], ensure_ascii=True)
        with closing(sqlite3.connect(self.db)) as conn, conn:
            conn.row_factory = sqlite3.Row
            conn.execute("BEGIN IMMEDIATE")
            if request_id:
                prior = conn.execute("SELECT * FROM submissions WHERE token=?", (request_id,)).fetchone()
                if prior:
                    if (prior["kind"], prior["value"]) != (kind, submission):
                        raise RequestError(409, "Request ID already used.")
                    return prior["job"]
            busy = conn.execute("SELECT id FROM jobs WHERE state IN ('running','queued') LIMIT 1").fetchone()
            if kind == "retry":
                row = conn.execute("SELECT * FROM jobs WHERE id=?", (value,)).fetchone()
                if not row:
                    raise RequestError(404, "Job not found.")
                if attempt is not None and attempt > row["attempt"]:
                    raise RequestError(409, "Invalid attempt.")
                if row["state"] in ("running", "queued", "completed") or (attempt and attempt < row["attempt"]):
                    if request_id:
                        conn.execute("INSERT INTO submissions VALUES(?,?,?,?)", (request_id, kind, submission, value))
                    return value
                if busy:
                    raise RequestError(409, "Another job is running.")
                if row["kind"] == "offload" and not self.source_available(row["source"]):
                    raise RequestError(409, "Reconnect the original source card.")
                job_id = value
                conn.execute("""UPDATE jobs SET state='queued', attempt=attempt+1, detail='', finished=NULL
                                WHERE id=?""", (job_id,))
            else:
                if busy:
                    raise RequestError(409, "Another job is running.")
                job_id = uuid.uuid4().hex
                targets = []
                if kind == "offload":
                    try:
                        source_dir = directory_under(self.sources, value)
                    except RequestError as exc:
                        raise RequestError(400, "Source card is unavailable.") from exc
                    source = value
                    folder = f"{datetime.now(timezone.utc):%Y%m%dT%H%M%SZ}-{job_id}"
                    archive = folder
                    if destinations is not None:
                        paths = self.destination_paths(destinations)
                        for path in paths:
                            destination = directory_under(self.archives, path)
                            if destination.samefile(source_dir):
                                raise RequestError(400, "Source and destination must be different directories.")
                            targets.append((path, f"{path}/{folder}" if path else folder))
                        archive = targets[0][1]
                else:
                    row = conn.execute("""SELECT source,archive,name FROM jobs WHERE id=?
                                          AND kind='offload' AND state='completed'""", (value,)).fetchone()
                    if row is None:
                        raise RequestError(400, "Choose a completed offload.")
                    source, archive = row["source"], row["archive"]
                    candidates = list(conn.execute("""SELECT path,archive FROM job_targets
                                                      WHERE job=? AND state='completed' ORDER BY position""", (value,)))
                    if candidates:
                        targets = [(row["path"], row["archive"]) for row in candidates
                                   if target is None or row["path"] == target]
                        if not targets:
                            raise RequestError(400, "Choose a completed destination.")
                        archive = targets[0][1]
                    elif target not in (None, ""):
                        raise RequestError(400, "Choose a completed destination.")
                    for archive_path in [item[1] for item in targets] or [archive]:
                        try:
                            directory_under(self.archives, archive_path)
                        except RequestError as exc:
                            raise RequestError(400, "Archive directory is unavailable.") from exc
                    name = row["name"]
                conn.execute("""INSERT INTO jobs(id,kind,state,source,archive,created,stable_id,name)
                                VALUES(?,?,'queued',?,?,?,1,?)""", (job_id, kind, source, archive, timestamp(), name))
                conn.executemany("""INSERT INTO job_targets(id,job,position,path,archive)
                                    VALUES(?,?,?,?,?)""",
                                 [(job_id if index == 0 else f"{job_id}-{index+1}", job_id, index, path, archive)
                                  for index, (path, archive) in enumerate(targets)])
            if request_id:
                conn.execute("INSERT INTO submissions VALUES(?,?,?,?)", (request_id, kind, submission, job_id))
        self.wake.set()
        return job_id

    def claim(self):
        with closing(sqlite3.connect(self.db)) as conn, conn:
            conn.row_factory = sqlite3.Row
            conn.execute("BEGIN IMMEDIATE")
            for job in conn.execute("""SELECT * FROM jobs WHERE state IN ('queued','waiting_source')
                                       ORDER BY (state='queued') DESC, rowid""").fetchall():
                if job["kind"] == "offload" and not self.source_available(job["source"]):
                    if job["state"] != "waiting_source":
                        conn.execute("UPDATE jobs SET state='waiting_source', detail='' WHERE id=?", (job["id"],))
                    continue
                conn.execute("UPDATE jobs SET state='running', detail='', finished=NULL WHERE id=?", (job["id"],))
                return dict(job)
        return None

    def dispatch(self):
        while not self.stopping.is_set():
            self.wake.clear()
            try:
                job = self.claim()
                if job:
                    self.run(job)
                    continue
            except (OSError, sqlite3.Error) as exc:
                print(f"Job dispatcher: {exc}", flush=True)
            self.wake.wait(2)

    def job_is_running(self, job):
        parent_id = job.get("job", job["id"])
        parent_attempt = job.get("parent_attempt", job["attempt"])
        with closing(sqlite3.connect(self.db)) as conn:
            return conn.execute(
                "SELECT 1 FROM jobs WHERE id=? AND attempt=? AND state='running'",
                (parent_id, parent_attempt),
            ).fetchone() is not None

    def interrupt_job(self, job_id, state):
        if not isinstance(job_id, str) or not job_id or state not in ("paused", "terminated"):
            raise RequestError(400, "Choose a transfer to interrupt.")
        with self.process_lock:
            with closing(sqlite3.connect(self.db)) as conn, conn:
                conn.execute("BEGIN IMMEDIATE")
                job = conn.execute("SELECT kind, state FROM jobs WHERE id=?", (job_id,)).fetchone()
                if job is None:
                    raise RequestError(404, "Job not found.")
                if job[0] != "offload":
                    raise RequestError(400, "Only offload jobs can be paused or stopped.")
                if job[1] == state:
                    return True
                allowed = ("running", "queued") if state == "paused" else (
                    "running", "queued", "paused", "waiting_source",
                )
                if job[1] not in allowed:
                    raise RequestError(409, "This job has already finished.")
                finished = timestamp() if state == "terminated" else None
                conn.execute("UPDATE jobs SET state=?, finished=? WHERE id=?", (state, finished, job_id))
            if self.process_job == job_id and self.process and self.process.poll() is None:
                self.process.terminate()
        return True

    def worker_args(self, job):
        parent, _, folder = job["archive"].rpartition("/")
        if folder in ("", ".", ".."):
            raise ValueError("Invalid archive directory in job record.")
        dest = directory_under(self.archives, parent) / folder
        if dest.is_symlink() or (dest.exists() and not dest.is_dir()):
            raise ValueError("Archive path is not a real directory.")
        if job["kind"] == "verify":
            if not dest.is_dir():
                raise ValueError("Archive directory is unavailable.")
            return ["verify", dest]
        source = directory_under(self.sources, job["source"])
        database = self.state / "offloads.sqlite"
        mode = "offload"
        if job["attempt"] > 1:
            mode = "resume"
            # A durable request can be interrupted before the worker even makes
            # its directory. Only restart that unstarted, stable-ID request.
            if job["stable_id"] and not job["archive_seen"] and not dest.exists():
                checkpoint = False
                if database.is_file():
                    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as conn:
                        tables = {row[0] for row in conn.execute("SELECT name FROM sqlite_master WHERE type='table'")}
                        checkpoint = any(
                            table in tables and conn.execute(f"SELECT 1 FROM {table} WHERE {column}=?",
                                                             (job["id"],)).fetchone()
                            for table, column in (("jobs", "id"), ("nas_jobs", "job_id"))
                        )
                if not checkpoint:
                    mode = "offload"
        return [mode, source, dest, database]

    def run(self, job):
        with closing(sqlite3.connect(self.db)) as conn:
            conn.row_factory = sqlite3.Row
            targets = [dict(row) for row in conn.execute(
                "SELECT * FROM job_targets WHERE job=? ORDER BY position", (job["id"],))]
        if not targets:
            self.finish(job, *self.run_worker(job))
            return

        previous = next((t["id"] for t in targets if t["state"] == "completed"), None)
        target = None
        try:
            source = None
            fingerprint = None
            if job["kind"] == "offload" and len(targets) > 1:
                source = directory_under(self.sources, job["source"])
                fingerprint = job["source_fingerprint"]
                if fingerprint is None:
                    fingerprint = source_fingerprint(source)
                    with closing(sqlite3.connect(self.db)) as conn, conn:
                        conn.execute("UPDATE jobs SET source_fingerprint=? WHERE id=?", (fingerprint, job["id"]))

            for row in targets:
                target = None
                if row["state"] == "completed":
                    continue
                if not self.job_is_running(job):
                    return
                if source is not None and source_fingerprint(source) != fingerprint:
                    raise ValueError("The original source changed between destinations. Reconnect the same source.")
                with closing(sqlite3.connect(self.db)) as conn, conn:
                    conn.execute("UPDATE job_targets SET state='running', attempt=attempt+1 WHERE id=?", (row["id"],))
                row["attempt"] += 1
                target = row
                target.update(kind=job["kind"], source=job["source"], stable_id=1,
                              parent_attempt=job["attempt"])
                state, detail, progress = self.run_worker(target)
                if self.stopping.is_set():
                    return
                if not self.job_is_running(job):
                    self.finish(target, "queued", "", None)
                    return
                if state == "completed" and source is not None:
                    if source_fingerprint(source) != fingerprint or (
                        previous is not None and not self.same_verified_files(previous, target["id"])
                    ):
                        state = "failed"
                        detail = "Source or file hashes differ between destinations. Reconnect the original source."
                        progress = None
                    else:
                        previous = target["id"]
                self.finish(target, state, detail, progress)
                target["state"], target["detail"] = state, detail
                if state != "completed":
                    self.finish(job, state, detail, None)
                    return
        except (OSError, ValueError, RequestError, sqlite3.Error) as exc:
            state = "waiting_source" if job["kind"] == "offload" and not self.source_available(job["source"]) else "failed"
            if target is not None:
                self.finish(target, state, str(exc), None)
            self.finish(job, state, str(exc), None)
            return

        detail = targets[0]["detail"]
        if len(targets) > 1:
            detail = json.dumps({
                "success": True,
                "destinations": [
                    {"path": t["path"], "archive": t["archive"], "result": json_result(t["detail"])}
                    for t in targets
                ],
            }, ensure_ascii=False)
        self.finish(job, "completed", detail, None)

    def same_verified_files(self, first_id, second_id):
        database = (self.state / "offloads.sqlite").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(database, uri=True)) as conn:
            # Compare complete inventories and hashes in both directions.
            select = """SELECT source_path, file_size, hash_sha256 FROM copy_tasks
                        WHERE job_id=? AND status='completed' AND hash_sha256 IS NOT NULL"""
            for pair in ((first_id, second_id), (second_id, first_id)):
                if conn.execute(f"SELECT 1 FROM ({select} EXCEPT {select}) LIMIT 1", pair).fetchone():
                    return False
            return conn.execute(f"SELECT 1 FROM ({select}) LIMIT 1", (first_id,)).fetchone() is not None

    def run_worker(self, job):
        result = None
        tail = ""
        last_write = 0
        last_phase = None
        latest = None
        state = "failed"
        try:
            # An orphaned child can outlive its Python parent. This OS lock
            # travels with the child and prevents two writers to one archive.
            with (self.state / "worker.lock").open("a") as lease:
                fcntl.flock(lease, fcntl.LOCK_EX)
                args = self.worker_args(job)
                env = dict(os.environ, DIT_NAS_JOB_ID=job["id"], DIT_NAS_PROGRESS="1",
                           DIT_NAS_SOURCE_ROOT=str(self.sources), DIT_NAS_ARCHIVE_ROOT=str(self.archives))
                with self.process_lock:
                    if self.stopping.is_set():
                        return "failed", "Interrupted", None
                    if not self.job_is_running(job):
                        return "queued", "", None
                    self.process = subprocess.Popen([self.worker, *args], stdin=subprocess.DEVNULL,
                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env, pass_fds=(lease.fileno(),))
                    self.process_job = job.get("job", job["id"])
                with self.process as worker:
                    for line in worker.stdout:
                        text = line.decode("utf-8", "replace").strip()
                        if not text:
                            continue
                        tail = text[-4096:]
                        result = None
                        try:
                            data = json.loads(text)
                        except ValueError:
                            continue
                        if not isinstance(data, dict):
                            continue
                        if data.get("type") == "progress":
                            latest = clean_progress(data)
                            now = time.monotonic()
                            if latest and (now - last_write >= .4 or latest["phase"] != last_phase):
                                self.save_progress(job, latest)
                                last_write, last_phase = now, latest["phase"]
                        elif type(data.get("success")) is bool:
                            result = data
                    code = worker.wait()
                if latest:
                    self.save_progress(job, latest)
            if code == 0 and result is not None and result["success"]:
                state = "completed"
            detail = (json.dumps(result, ensure_ascii=False)[:4096] if result is not None
                      else f"Worker exited with status {code} without a final result. {tail}"[:4096])
        except (OSError, ValueError, RequestError, sqlite3.Error) as exc:
            detail = str(exc)
        finally:
            with self.process_lock:
                self.process = None
                self.process_job = None
        if state == "failed" and job["kind"] == "offload":
            try:
                if not self.source_available(job["source"]):
                    state = "waiting_source"
            except OSError as exc:
                detail += f" (Source directory unavailable: {exc})"
        final_progress = completed_progress(result) if state == "completed" and job["kind"] == "offload" else None
        return state, detail, final_progress

    def finish(self, job, state, detail, final_progress):
        is_target = "job" in job
        table = "job_targets" if is_target else "jobs"
        while not self.stopping.is_set():
            try:
                with closing(sqlite3.connect(self.db)) as conn, conn:
                    # A recovered, already sealed archive may never emit another
                    # copy event. Commit its authoritative totals with the outcome.
                    if final_progress:
                        conn.execute(f"""UPDATE {table} SET progress=?, progress_attempt=attempt, progress_at=?
                                        WHERE id=? AND attempt=? AND state='running'""",
                                     (json.dumps(final_progress), time.time(), job["id"], job["attempt"]))
                    if is_target:
                        conn.execute("""UPDATE job_targets SET state=?, detail=?
                                        WHERE id=? AND attempt=? AND state='running'""",
                                     (state, detail, job["id"], job["attempt"]))
                    else:
                        conn.execute("""UPDATE jobs SET state=?, detail=?, finished=?, attempt=attempt+? WHERE id=?
                                        AND attempt=? AND state='running'""",
                                     (state, detail, timestamp(), int(state == "waiting_source"), job["id"], job["attempt"]))
                break
            except sqlite3.OperationalError as exc:
                print(f"Could not save worker result: {exc}", flush=True)
                self.stopping.wait(1)

    def save_progress(self, job, progress):
        table = "job_targets" if "job" in job else "jobs"
        with closing(sqlite3.connect(self.db)) as conn, conn:
            conn.execute(f"""UPDATE {table} SET progress=?, progress_attempt=?, progress_at=?, archive_seen=MAX(archive_seen,?)
                            WHERE id=? AND attempt=? AND state='running'""",
                         (json.dumps(progress), job["attempt"], time.time(), int((self.archives / job["archive"]).is_dir()),
                          job["id"], job["attempt"]))

    def close(self):
        self.stopping.set()
        self.wake.set()
        with self.process_lock:
            worker = self.process
            if worker and worker.poll() is None:
                worker.terminate()
        if worker:
            try:
                worker.wait(timeout=3)
            except subprocess.TimeoutExpired:
                worker.kill()
        self.thread.join(timeout=4)
        self.lock.close()


def json_result(value):
    try:
        return json.loads(value)
    except ValueError:
        return {"message": value}


def visible_progress(row, parent_state=None):
    if not row["progress"]:
        return None
    progress = json.loads(row["progress"])
    this_attempt = row["progress_attempt"] == row["attempt"]
    if (row["state"] != "running" or parent_state not in (None, "running")
            or not this_attempt or time.time() - row["progress_at"] > 8):
        progress["bytesPerSecond"] = progress["etaSeconds"] = None
        if not this_attempt:
            progress["phase"] = "resuming"
    return progress


def aggregate_progress(targets, state):
    known = [target["progress"] for target in targets if target["progress"]]
    if not known:
        return None
    active = next((target for target in targets if target["state"] == "running"), None)
    baseline = max(known, key=lambda item: (item["totalFiles"], item["totalBytes"]))
    progress = dict(active["progress"] if active and active["progress"] else known[-1])
    progress["completedFiles"] = sum(item["completedFiles"] for item in known)
    progress["copiedBytes"] = sum(item["copiedBytes"] for item in known)
    # Every target copies the same source so the first known totals provide
    # the denominator even before the next target's worker has started.
    progress["totalFiles"] = sum(
        (t["progress"] or {}).get("totalFiles") or baseline["totalFiles"] for t in targets)
    progress["totalBytes"] = sum(
        (t["progress"] or {}).get("totalBytes") or baseline["totalBytes"] for t in targets)
    if not active or not active["progress"]:
        progress.update(
            phase="complete" if state == "completed" else "resuming",
            file=None, fileBytes=0, fileTotal=0, bytesPerSecond=None, etaSeconds=None,
        )
    progress["activeDestination"] = active["path"] if active else None
    return progress


def completed_progress(result):
    if not isinstance(result, dict) or result.get("success") is not True:
        return None
    count, size = result.get("totalFiles"), result.get("totalBytes")
    if type(count) is not int or type(size) is not int or count < 0 or size < 0:
        return None
    return {"phase": "complete", "file": None, "fileBytes": 0, "fileTotal": 0,
            "completedFiles": count, "totalFiles": count, "copiedBytes": size,
            "totalBytes": size, "bytesPerSecond": None, "etaSeconds": None}


def clean_progress(data):
    if not isinstance(data.get("phase"), str):
        return None
    result = {"phase": data["phase"], "file": data.get("file") if isinstance(data.get("file"), str) else None}
    for key in ("fileBytes", "fileTotal", "completedFiles", "totalFiles", "copiedBytes", "totalBytes"):
        value = data.get(key)
        if type(value) is not int or value < 0:
            return None
        result[key] = value
    for key in ("bytesPerSecond", "etaSeconds"):
        value = data.get(key)
        result[key] = value if (result["phase"] == "copying" and type(value) in (int, float)
                                and math.isfinite(value) and value >= 0) else None
    return result


class Handler(BaseHTTPRequestHandler):
    def send_bytes(self, status, data, content_type):
        self.send_response(status)
        self.send_header("Content-Type", content_type + "; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header(
            "Content-Security-Policy",
            "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; "
            "object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
        )
        self.end_headers()
        self.wfile.write(data)

    def reply(self, status, payload):
        self.send_bytes(status, json.dumps(payload, ensure_ascii=True).encode(), "application/json")

    def authorized(self):
        supplied = self.headers.get("Authorization", "").encode("utf-8")
        if not hmac.compare_digest(supplied, self.server.auth_header):
            raise RequestError(401, "Access token required.")

    def serve_desktop(self, path):
        root = self.server.desktop_root
        if root is None:
            return False
        if path == "/":
            self.send_bytes(200, self.server.desktop_index, "text/html")
            return True
        if not DESKTOP_ASSET.fullmatch(path):
            return False
        candidate = root / path.lstrip("/")
        if not candidate.is_file() or not candidate.resolve().is_relative_to(root):
            raise RequestError(404, "Not found.")
        kind = mimetypes.guess_type(candidate.name)[0] or "application/octet-stream"
        self.send_bytes(200, candidate.read_bytes(), kind)
        return True

    def do_GET(self):
        try:
            route = urlsplit(self.path)
            if self.serve_desktop(route.path):
                return
            if route.path in STATIC and not route.query:
                file, kind = STATIC[route.path]
                self.send_bytes(200, file.read_bytes(), kind)
            elif self.path == "/health":
                self.reply(200, {"ready": True})
            elif self.path == "/api/console":
                self.authorized()
                app = self.server.console
                self.reply(200, {"sources": app.cards(), "jobs": app.history(), "volumes": app.volumes(),
                                 "presets": presets.list_all(app.db)})
            elif route.path == "/api/directories":
                self.authorized()
                params = parse_qs(route.query, keep_blank_values=True, strict_parsing=True, max_num_fields=3)
                if (not {"role", "path"} <= params.keys() <= {"role", "path", "extensions"}
                        or any(len(items) != 1 for items in params.values())):
                    raise RequestError(400, "Provide one storage role and one directory path.")
                self.reply(200, self.server.console.directories(
                    params["role"][0], params["path"][0], params.get("extensions", [None])[0],
                ))
            else:
                self.reply(404, {"error": "Not found."})
        except RequestError as exc:
            self.reply(exc.status, {"error": str(exc)})
        except (ValueError, UnicodeError):
            self.reply(400, {"error": "Invalid request."})
        except (OSError, sqlite3.Error):
            self.reply(503, {"error": "Storage unavailable. Check mount access and free space."})

    def do_POST(self):
        try:
            if self.path not in (
                "/api/desktop", "/api/offload", "/api/verify", "/api/retry", "/api/presets", "/api/presets/delete",
            ):
                raise RequestError(404, "Not found.")
            self.authorized()
            host = self.headers.get("Host", "")
            if not host or self.headers.get("Origin") not in ("http://" + host, "https://" + host):
                raise RequestError(403, "Same-origin requests required.")
            if self.headers.get_content_type() != "application/json":
                raise RequestError(415, "JSON required.")
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 < length <= 65536:
                raise RequestError(400, "Invalid request size.")
            body = json.loads(self.rfile.read(length))
            if not isinstance(body, dict):
                raise RequestError(400, "Invalid request.")
            app = self.server.console
            if self.path == "/api/desktop":
                command, args = body.get("command"), body.get("args")
                if not isinstance(command, str) or not isinstance(args, dict):
                    raise RequestError(400, "Provide a command and its arguments.")
                self.reply(200, self.server.desktop_api.dispatch(command, args))
                return
            if self.path == "/api/presets":
                self.reply(200, presets.save(app.db, body, app.destination_paths))
                return
            if self.path == "/api/presets/delete":
                self.reply(200, presets.remove(app.db, body))
                return
            kind = self.path.rsplit("/", 1)[1]
            key = "source" if kind == "offload" else "job"
            if kind == "offload" and "destinations" in body and not isinstance(body["destinations"], list):
                raise RequestError(400, "Provide a list of destination directories.")
            job_id = app.start(
                kind, body.get(key), body.get("requestId"), body.get("attempt"),
                destinations=body.get("destinations") if kind == "offload" else None,
                name=body.get("name", "") if kind == "offload" else "",
                target=body.get("destination", body.get("target")) if kind == "verify" else None,
            )
            self.reply(202, {"id": job_id})
        except RequestError as exc:
            self.reply(exc.status, {"error": str(exc)})
        except (ValueError, UnicodeError):
            self.reply(400, {"error": "Invalid request."})
        except (OSError, sqlite3.Error, RuntimeError):
            self.reply(503, {"error": "Unable to start job. Check storage and container logs."})


def main():
    token = Path(os.getenv("DIT_TOKEN_FILE", "/run/secrets/dit_token")).read_text().strip()
    if len(token) < 32 or not token.isascii() or not token.isalnum():
        raise SystemExit("Configure a random ASCII alphanumeric access token of at least 32 characters.")
    desktop_setting = os.getenv("DIT_DESKTOP_DIST")
    desktop = Path(desktop_setting or "/app/desktop-dist")
    desktop_index = None
    if (desktop / "index.html").is_file():
        desktop = desktop.resolve(strict=True)
        desktop_index = (desktop / "index.html").read_bytes()
        if b"<head>" not in desktop_index or DESKTOP_META in desktop_index:
            raise SystemExit("DIT_DESKTOP_DIST must contain the unmodified Vite index.html.")
        desktop_index = desktop_index.replace(b"<head>", b"<head>\n    " + DESKTOP_META, 1)
    elif desktop_setting:
        raise SystemExit("DIT_DESKTOP_DIST must reference the shared Vite build directory.")
    with ThreadingHTTPServer((os.getenv("DIT_LISTEN", "0.0.0.0"), int(os.getenv("DIT_PORT", "8080"))), Handler) as http:
        console = Console(os.getenv("DIT_SOURCES", "/cards"), os.getenv("DIT_ARCHIVES", "/archive"),
                          os.getenv("DIT_STATE", "/state"), os.getenv("DIT_WORKER", "/usr/local/bin/dit-nas"))
        http.console = console
        http.desktop_api = DesktopAPI(console, directory_under)
        http.desktop_root = desktop if desktop_index is not None else None
        http.desktop_index = desktop_index
        http.auth_header = ("Bearer " + token).encode()
        def stop(_signal, _frame):
            console.stopping.set()
            raise SystemExit(0)

        signal.signal(signal.SIGTERM, stop)
        try:
            http.serve_forever()
        finally:
            console.close()


if __name__ == "__main__":
    main()

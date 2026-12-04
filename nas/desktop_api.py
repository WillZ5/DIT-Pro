"""Translate the desktop frontend's commands into NAS operations."""
from contextlib import closing
from copy import deepcopy
from functools import cached_property
import json
import os
from pathlib import Path
import sqlite3
import stat
import subprocess

import presets
from presets import RequestError

VERSION = "2.0.0"
PHASE = {
    "preflight": "PreFlight", "sourceVerify": "SourceVerify", "checking": "SourceVerify",
    "resuming": "PreFlight", "copying": "Copying", "verifying": "Verifying", "sealing": "Sealing",
    "complete": "Complete", "failed": "Failed",
}


def initialize(conn):
    conn.execute("""CREATE TABLE IF NOT EXISTS desktop_preset_descriptions (
        preset TEXT PRIMARY KEY,
        description TEXT NOT NULL
    )""")
    conn.execute("""CREATE TABLE IF NOT EXISTS desktop_settings (
        id INTEGER PRIMARY KEY CHECK(id=1),
        value TEXT NOT NULL
    )""")


def success(data):
    return {"success": True, "data": data, "error": None}


def failure(message):
    return {"success": False, "data": None, "error": message}


def virtual_path(prefix, suffix):
    return prefix + ("/" + suffix if suffix else "")


def relative_path(path, prefix, *, allow_root=True):
    if not isinstance(path, str):
        raise RequestError(400, "Choose a directory on mounted NAS storage.")
    if path in (prefix, prefix + "/") and allow_root:
        return ""
    if not path.startswith(prefix + "/") or path == prefix + "/":
        raise RequestError(400, "Choose a directory on mounted NAS storage.")
    return path[len(prefix) + 1:]


def number(data, key):
    value = data.get(key)
    return value if type(value) is int and value >= 0 else 0


def job_info(job):
    current = job.get("progress") or {}
    totals = number(current, "totalBytes")
    copied = number(current, "copiedBytes")
    state = job["state"]
    phase = PHASE.get(current.get("phase"), "PreFlight")
    status = {
        "queued": "pending", "waiting_source": "pending", "interrupted": "pending",
        "failed": "error", "completed": "completed", "paused": "paused", "terminated": "terminated",
    }.get(state, "verifying" if phase in ("Verifying", "Sealing") else "copying")
    targets = job.get("destinations", [])
    return {
        "id": job["id"], "name": job.get("name") or job["source"], "status": status,
        "sourcePath": virtual_path("/cards", job["source"]),
        "totalTasks": number(current, "totalFiles"), "completedTasks": number(current, "completedFiles"),
        "failedTasks": sum(value["state"] == "failed" for value in targets),
        "totalBytes": totals, "copiedBytes": copied,
        "progressPercent": 100 if status == "completed" else min(100, 100 * copied / totals) if totals else 0,
        "sourceAvailable": job.get("sourceAvailable", True),
        "nasProgress": {**current, "phase": phase} if current or state == "running" else None,
        "nasDestinations": [
            {"path": virtual_path("/archive", target["path"]),
             "archive": virtual_path("/archive", target["archive"]), "state": target["state"]}
            for target in targets
        ],
    }


class DesktopAPI:
    def __init__(self, console, directory_under):
        self.console = console
        self.directory_under = directory_under

    def source_path(self, path):
        relative = relative_path(path, "/cards", allow_root=False)
        return self.directory_under(self.console.sources, relative)

    def destination_paths(self, paths):
        if not isinstance(paths, list):
            raise RequestError(400, "Choose destination directories.")
        relatives = [relative_path(path, "/archive") for path in paths]
        return self.console.destination_paths(relatives)

    def get_job(self, job_id):
        job = next((job for job in self.console.history() if job["kind"] == "offload" and job["id"] == job_id), None)
        if job is None:
            raise RequestError(404, "Job not found.")
        return job

    def get_app_version(self, _args):
        return {"version": VERSION, "preRelease": None, "buildMeta": None, "channel": "stable",
                "fullString": VERSION, "gitHash": None, "buildTime": None}

    def check_for_update(self, _args):
        return {"hasUpdate": False, "latestVersion": VERSION, "currentVersion": VERSION,
                "releaseNotes": "", "releaseUrl": "https://ditpro.negdims.com/", "downloadUrl": None,
                "publishedAt": ""}

    def job_payload(self, job):
        payload = job_info(job)
        if job["state"] == "failed" and isinstance(job.get("detail"), str):
            detail = job["detail"]
            try:
                result = json.loads(detail)
            except json.JSONDecodeError:
                result = None
            if isinstance(result, dict):
                detail = result.get("error")
            if isinstance(detail, str) and detail:
                for root, virtual in (
                    (self.console.sources, "/cards"), (self.console.archives, "/archive"), (self.console.state, "/state"),
                ):
                    detail = detail.replace(str(root) + "/", virtual + "/")
                payload["nasError"] = detail.strip()[:500]
        return payload

    def list_jobs(self, _args):
        return success([self.job_payload(job) for job in self.console.history() if job["kind"] == "offload"])

    def list_volumes(self, _args):
        volumes = []
        for volume in self.console.volumes():
            source = volume["role"] == "source"
            path = virtual_path("/cards" if source else "/archive", volume["path"])
            capacity, free = volume["totalBytes"], volume["freeBytes"]
            volumes.append({
                "id": path, "name": volume["name"], "mountPoint": path, "totalBytes": capacity,
                "availableBytes": free, "deviceType": "Unknown", "fileSystem": None,
                "serialNumber": None, "isMounted": True, "usagePercent": 100 * (capacity - free) / capacity if capacity else 0,
                "isLow": bool(capacity and free < capacity / 10),
                "isCritical": bool(capacity and free < capacity / 20), "nasRole": volume["role"],
            })
        return success(volumes)

    def scan_source_size(self, args):
        source = self.source_path(args.get("sourcePath"))
        pending, seen, count, size = [source], set(), 0, 0
        while pending:
            parent = pending.pop()
            info = parent.lstat()
            key = (info.st_dev, info.st_ino)
            if not stat.S_ISDIR(info.st_mode) or key in seen:
                raise RequestError(400, "Source contains a repeated or invalid directory.")
            seen.add(key)
            with os.scandir(parent) as entries:
                for entry in entries:
                    if (entry.name in (".DS_Store", "Thumbs.db", "desktop.ini", "ascmhl")
                            or entry.name.endswith(".tmp") or entry.name.startswith("._")):
                        continue
                    if entry.is_dir(follow_symlinks=False):
                        pending.append(Path(entry.path))
                    elif entry.is_file(follow_symlinks=False):
                        count += 1
                        size += entry.stat(follow_symlinks=False).st_size
                    else:
                        raise RequestError(400, "Source contains a link or unsupported file.")
        if not count:
            return failure("No media files found in the selected source directory.")
        return success({"totalFiles": count, "totalBytes": size})

    def preflight_check(self, args):
        planned = args.get("destinations")
        if not isinstance(planned, list) or any(
            not isinstance(item, list) or len(item) != 2 or type(item[1]) is not int or item[1] < 0
            for item in planned
        ):
            raise RequestError(400, "Provide destination folders and byte requirements.")
        paths = self.destination_paths([item[0] for item in planned])
        by_volume = {}
        for relative, (path, size) in zip(paths, planned):
            disk = self.console.directories("destination", relative)
            key = disk["storageId"]
            if key not in by_volume:
                by_volume[key] = {"path": path, "availableBytes": disk["freeBytes"], "requiredBytes": 0}
            volume = by_volume[key]
            volume["requiredBytes"] += size
            volume["availableBytes"] = min(volume["availableBytes"], disk["freeBytes"])
        issues = [{**volume, "deficitBytes": volume["requiredBytes"] - volume["availableBytes"]}
                  for volume in by_volume.values() if volume["requiredBytes"] > volume["availableBytes"]]
        return success(issues)

    def detect_conflicts(self, args):
        self.source_path(args.get("sourcePath"))
        self.destination_paths(args.get("destPaths"))
        # Each offload reserves a fresh archive with its own job ID.
        return success([])

    def start_offload(self, args):
        request = args.get("request")
        if not isinstance(request, dict):
            raise RequestError(400, "Provide a transfer configuration.")
        problems = (
            request.get("hashAlgorithms", ["XXH64", "SHA256"]) not in (["XXH64", "SHA256"], ["SHA256", "XXH64"])
            or any(request.get(flag, True) is not True for flag in ("sourceVerify", "postVerify", "generateMhl"))
            or any(request.get(flag, False) for flag in ("cascade", "generateProxies", "conflictResolutions"))
        )
        if problems:
            return failure("NAS uses independent destinations, XXH64 and SHA-256, source and destination verification, and MHL.")
        source = relative_path(request.get("sourcePath"), "/cards", allow_root=False)
        self.source_path(request.get("sourcePath"))
        destinations = self.destination_paths(request.get("destPaths"))
        return success(self.console.start("offload", source, args.get("requestId"),
                                          destinations=destinations, name=request.get("name", "")))

    def recover_job(self, args):
        return success(self.job_payload(self.get_job(args.get("jobId"))))

    def resume_offload(self, args):
        return success(self.console.start("retry", args.get("jobId")))

    def pause_offload(self, args):
        return success(self.console.interrupt_job(args.get("jobId"), "paused"))

    def terminate_offload(self, args):
        return success(self.console.interrupt_job(args.get("jobId"), "terminated"))

    def resume_paused_offload(self, args):
        job = self.get_job(args.get("jobId"))
        if job["state"] not in ("paused", "queued", "running"):
            return failure("Choose a paused offload.")
        self.console.start("retry", job["id"])
        return success(True)

    def rerun_offload(self, args):
        job = self.get_job(args.get("originalJobId"))
        if job["kind"] != "offload":
            raise RequestError(400, "Choose an offload job to run again.")
        paths = [target["path"] for target in job["destinations"]]
        return success(self.console.start("offload", job["source"], args.get("requestId"),
                                          destinations=paths, name=job.get("name") or job["source"]))

    def preset_shape(self, item):
        return {
            "id": item["id"], "name": item["name"], "description": item.get("description", ""),
            "hashAlgorithms": ["XXH64", "SHA256"], "generateProxies": False,
            "proxyConfig": {"format": "H264", "width": 1920, "burnTimecode": True, "crf": 24},
            "autoExportReport": False, "sourceVerify": True, "postVerify": True, "generateMhl": True,
            "bufferSize": 4194304, "maxRetries": 3, "cascade": False,
            "defaultDestPaths": [virtual_path("/archive", path) for path in item["destinations"]],
            "createdAt": item["updatedAt"], "updatedAt": item["updatedAt"],
        }

    def list_presets(self, _args):
        with closing(sqlite3.connect(self.console.db)) as conn:
            data = conn.execute("SELECT preset, description FROM desktop_preset_descriptions").fetchall()
        descriptions = dict(data)
        return success([self.preset_shape({**p, "description": descriptions.get(p["id"], "")})
                        for p in presets.list_all(self.console.db)])

    def save_preset(self, args, update):
        preset = args.get("presetData")
        if not isinstance(preset, dict):
            raise RequestError(400, "Provide preset settings.")
        description = preset.get("description", "")
        if not isinstance(description, str) or len(description) > 2048:
            raise RequestError(400, "Preset description is too long.")
        description.encode("utf-8")
        paths = preset.get("defaultDestPaths")
        if not isinstance(paths, list):
            raise RequestError(400, "Choose default destination folders.")
        if (preset.get("cascade") or preset.get("generateProxies") or preset.get("autoExportReport")
                or preset.get("hashAlgorithms") not in (["XXH64", "SHA256"], ["SHA256", "XXH64"])
                or any(preset.get(flag) is not True for flag in ("sourceVerify", "postVerify", "generateMhl"))):
            return failure("This NAS preset uses fixed XXH64/SHA-256 verification with MHL.")
        relatives = self.destination_paths(paths) if paths else []
        body = {"name": preset.get("name"), "destinations": relatives}
        if update:
            preset_id = preset.get("id")
            if not isinstance(preset_id, str) or len(preset_id) != 32:
                raise RequestError(400, "Invalid preset ID.")
            body["id"] = preset_id
        with closing(sqlite3.connect(self.console.db)) as conn, conn:
            item = presets.save_on_connection(conn, body, lambda values: values)
            conn.execute("""INSERT INTO desktop_preset_descriptions VALUES(?, ?)
                            ON CONFLICT(preset) DO UPDATE SET description=excluded.description""",
                         (item["id"], description))
        return success(self.preset_shape({**item, "description": description}))

    def create_preset(self, args):
        return self.save_preset(args, False)

    def update_preset(self, args):
        return self.save_preset(args, True)

    def delete_preset(self, args):
        preset_id = args.get("presetId")
        with closing(sqlite3.connect(self.console.db)) as conn, conn:
            presets.remove_on_connection(conn, {"id": preset_id})
            conn.execute("DELETE FROM desktop_preset_descriptions WHERE preset=?", (preset_id,))
        return success(True)

    def save_job_as_preset(self, args):
        job = self.get_job(args.get("jobId"))
        selection = [target["path"] for target in job["destinations"]]
        item = presets.save(self.console.db, {"name": args.get("presetName"), "destinations": selection},
                            self.console.destination_paths)
        return success(self.preset_shape(item))

    def worker_json(self, *worker_args, timeout):
        env = dict(os.environ, DIT_NAS_PROGRESS="0", DIT_NAS_SOURCE_ROOT=str(self.console.sources),
                   DIT_NAS_ARCHIVE_ROOT=str(self.console.archives))
        try:
            process = subprocess.run([self.console.worker, *worker_args], capture_output=True,
                                     text=True, env=env, timeout=timeout, check=False)
        except subprocess.TimeoutExpired as exc:
            raise RequestError(503, "The NAS operation exceeded the request timeout.") from exc
        try:
            result = json.loads(process.stdout)
        except (ValueError, UnicodeError) as exc:
            raise RequestError(503, "The NAS engine did not return a valid result.") from exc
        if process.returncode:
            error = result.get("error") if isinstance(result, dict) else None
            raise RequestError(400, error or "The NAS engine could not complete this operation.")
        return result

    @cached_property
    def default_settings(self):
        settings = self.worker_json("settings-defaults", timeout=8)
        expected = ("offload", "ioScheduling", "email", "report", "sound", "notification", "cloud")
        if not isinstance(settings, dict) or any(key not in settings for key in expected):
            raise RequestError(503, "The NAS engine did not return settings defaults.")
        settings["offload"].update(hashAlgorithms=["XXH64", "SHA256"], sourceVerify=True,
                                   postVerify=True, generateMhl=True, cascade=False)
        settings["email"]["enabled"] = False
        settings["notification"]["enabled"] = False
        settings["cloud"]["enabled"] = False
        return settings

    def get_settings(self, _args):
        settings = deepcopy(self.default_settings)
        with closing(sqlite3.connect(self.console.db)) as conn:
            row = conn.execute("SELECT value FROM desktop_settings WHERE id=1").fetchone()
        if row:
            settings.update(json.loads(row[0]))
        return success(settings)

    def save_settings(self, args):
        settings = args.get("settings")
        if not isinstance(settings, dict):
            raise RequestError(400, "Provide settings.")
        changed = [key for key, value in self.default_settings.items()
                   if key not in ("report", "sound") and settings.get(key, value) != value]
        if changed:
            return failure("This NAS can save report and sound settings. Other engine settings are fixed.")
        report = settings.get("report")
        sound = settings.get("sound")
        if not isinstance(report, dict) or not isinstance(sound, dict):
            raise RequestError(400, "Provide report and sound settings.")
        path = report.get("defaultExportPath")
        if not isinstance(path, str):
            raise RequestError(400, "Invalid report export folder.")
        if path:
            self.directory_under(self.console.archives, relative_path(path, "/archive"))
        volume = sound.get("volume")
        if (report.get("exportFormat") not in ("html", "txt")
                or any(type(report.get(key)) is not bool for key in ("askPathEachTime", "askFormatEachTime"))
                or type(volume) not in (int, float) or not 0 <= volume <= 1
                or any(type(sound.get(key)) is not bool
                       for key in ("enabled", "taskComplete", "taskFailed", "sourceReleased", "warning"))):
            raise RequestError(400, "Invalid report or sound settings.")
        payload = {
            "report": {key: report[key] for key in self.default_settings["report"]},
            "sound": {key: sound[key] for key in self.default_settings["sound"]},
        }
        with closing(sqlite3.connect(self.console.db)) as conn, conn:
            conn.execute("""INSERT INTO desktop_settings VALUES(1,?)
                            ON CONFLICT(id) DO UPDATE SET value=excluded.value""", (json.dumps(payload),))
        return success(True)

    def reset_settings(self, _args):
        with closing(sqlite3.connect(self.console.db)) as conn, conn:
            conn.execute("DELETE FROM desktop_settings")
        return success(deepcopy(self.default_settings))

    def verify_mhl_path(self, args):
        path = relative_path(args.get("path"), "/archive")
        parent_path, _, name = path.rpartition("/")
        if name.lower().endswith(".mhl"):
            if not name or name.startswith(".") or "\x00" in name:
                raise RequestError(400, "Invalid MHL file name.")
            real = self.directory_under(self.console.archives, parent_path) / name
            try:
                mode = real.lstat().st_mode
            except FileNotFoundError as exc:
                raise RequestError(404, "MHL file is unavailable.") from exc
            if not stat.S_ISREG(mode):
                raise RequestError(400, "Choose a regular MHL file.")
        else:
            real = self.directory_under(self.console.archives, path)
        options = args.get("options", {})
        if not isinstance(options, dict):
            raise RequestError(400, "Invalid MHL options.")
        result = self.worker_json("verify-desktop", str(real), json.dumps(options), timeout=1800)
        result["summary"]["path"] = virtual_path("/archive", path)
        for entry in result.get("chainResults", []):
            try:
                entry["manifestPath"] = virtual_path(
                    "/archive", Path(entry["manifestPath"]).relative_to(self.console.archives).as_posix())
            except ValueError:
                entry["manifestPath"] = Path(entry["manifestPath"]).name
        return success(result)

    def dispatch(self, command, args):
        if command in COMMANDS:
            return getattr(self, command)(args)
        if command in REPORT_COMMANDS:
            from nas_readouts import dispatch_readout
            return dispatch_readout(self.console, command, args)
        return failure("This action is unavailable when DIT Pro is connected to NAS.")


COMMANDS = frozenset({
    "get_app_version", "check_for_update", "list_jobs", "list_volumes", "scan_source_size", "preflight_check",
    "detect_conflicts", "start_offload", "recover_job", "resume_offload", "rerun_offload",
    "list_presets", "create_preset", "update_preset", "delete_preset", "save_job_as_preset",
    "get_settings", "save_settings", "reset_settings", "verify_mhl_path",
    "pause_offload", "terminate_offload", "resume_paused_offload",
})
REPORT_COMMANDS = frozenset({
    "get_report_dates", "get_day_report", "get_job_report", "export_day_report", "export_job_report",
    "get_rushes_log", "export_rushes_log", "copy_rushes_log_clipboard",
})

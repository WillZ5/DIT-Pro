"""Expose the same Rust reports used by the desktop application for NAS jobs."""

import base64
import json
import sqlite3
import subprocess
from collections import defaultdict
from contextlib import closing
from datetime import date
from pathlib import Path
from tempfile import TemporaryDirectory

from presets import RequestError

READOUT_COMMANDS = frozenset({
    "get_report_dates", "get_day_report", "get_job_report", "export_day_report", "export_job_report",
    "get_rushes_log", "export_rushes_log", "copy_rushes_log_clipboard",
})

STATUS = {"completed": "completed", "failed": "failed", "running": "copying",
          "waiting_source": "paused", "interrupted": "paused", "paused": "paused",
          "terminated": "terminated", "queued": "pending"}
COUNTS = ("totalFiles", "completedFiles", "failedFiles", "totalBytes", "completedBytes")


def result(data):
    return {"success": True, "data": data, "error": None}


def read_worker(console, action, **data):
    try:
        proc = subprocess.run(
            [console.worker, "report-readout", str(console.state / "offloads.sqlite")],
            input=json.dumps({"action": action, **data}), capture_output=True, text=True,
            timeout=90, check=False,
        )
        if proc.returncode:
            raise RequestError(422, proc.stderr.strip()[:600] or "Report generation failed.")
        return json.loads(proc.stdout)
    except (OSError, subprocess.TimeoutExpired, ValueError) as exc:
        raise RequestError(503, "Reports are temporarily unavailable.") from exc


def select_jobs(console, column, value):
    clauses = {"date": "substr(created, 1, 10)=?", "id": "id=?"}
    with closing(sqlite3.connect(console.db)) as db:
        db.row_factory = sqlite3.Row
        jobs = [dict(row) for row in db.execute(
            f"SELECT * FROM jobs WHERE kind='offload' AND {clauses[column]} ORDER BY created, id",
            (value,),
        )]
    if column == "id" and not jobs:
        raise RequestError(404, "Offload not found.")
    return jobs


def worker_groups(console, jobs):
    """Map persisted console tasks, including beta.1 archives, to their Rust jobs."""
    ids = {job["id"] for job in jobs}
    groups = defaultdict(list)
    expected_targets = {}
    dates = set()
    database = console.state / "offloads.sqlite"
    if not ids or not database.is_file():
        return groups, dates, expected_targets
    with closing(sqlite3.connect(console.db)) as db:
        for parent, worker, archive in db.execute(
            "SELECT job,id,archive FROM job_targets ORDER BY position"
        ):
            if parent in ids:
                groups[parent].append((worker, archive))
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        # Older containers could choose a worker ID independently of the console.
        workers = {worker: (created, config) for worker, created, config in db.execute(
            "SELECT id,substr(created_at,1,10),config_json FROM jobs"
        )}
        by_archive = defaultdict(list)
        for worker, (_, config) in workers.items():
            if config:
                config = json.loads(config)
                for path in config.get("dest_paths", []):
                    by_archive[path].append(worker)
        for job in jobs:
            parent = job["id"]
            if not groups[parent]:
                groups[parent] = [(parent, job["archive"])]
            expected_targets[parent] = len(groups[parent])
            actual = []
            for worker, archive in groups[parent]:
                if worker not in workers:
                    matched = by_archive[str(console.archives / archive)]
                    if len(matched) != 1:
                        continue
                    worker = matched[0]
                dates.add(workers[worker][0])
                actual.append((worker, archive))
            groups[parent] = actual
    return groups, dates, expected_targets


def virtualize(path, root, mount):
    try:
        return str(Path(mount) / Path(path).relative_to(root))
    except (ValueError, TypeError):
        return path


def job_reports(console, jobs):
    groups, _, _ = worker_groups(console, jobs)
    worker_ids = list(dict.fromkeys(worker for group in groups.values() for worker, _ in group))
    batches = read_worker(console, "jobs", ids=worker_ids) if worker_ids else []
    reports = {report["summary"]["jobId"]: report for report in batches}
    output = []
    for job in jobs:
        group = groups[job["id"]]
        selected = [reports[worker] for worker, _ in group]
        # Keep the visible report ID and totals aligned with the parent task.
        summary = {
            "jobId": job["id"], "jobName": job.get("name") or Path(job["source"]).name,
            "sourcePath": str(Path("/cards") / job["source"]),
            "status": STATUS.get(job["state"], "pending"), "createdAt": job["created"],
        }
        for count in COUNTS:
            summary[count] = sum(part["summary"][count] for part in selected)
        tasks = []
        for part in selected:
            tasks.extend(part["tasks"])
        for task in tasks:
            task["sourcePath"] = virtualize(task["sourcePath"], console.sources, "/cards")
            task["destPath"] = virtualize(task["destPath"], console.archives, "/archive")
        output.append({"summary": summary, "tasks": tasks,
                       "destPaths": [str(Path("/archive") / archive) for _, archive in group]})
    return output


def rushes_report(console, day):
    jobs = select_jobs(console, "date", day)
    groups, dates, expected_targets = worker_groups(console, jobs)
    entries_by_worker = {}
    for worker_date in sorted(dates):
        payload = read_worker(console, "rushes", date=worker_date)
        entries_by_worker.update({entry["jobId"]: entry for entry in payload["entries"]})
    entries = []
    for job in jobs:
        group = groups[job["id"]]
        row = next((entries_by_worker[worker].copy() for worker, _ in group
                    if worker in entries_by_worker), None)
        if row is None:
            continue
        row.update(jobId=job["id"], jobName=job.get("name") or Path(job["source"]).name,
                   sourcePath=str(Path("/cards") / job["source"]),
                   destPaths=[str(Path("/archive") / archive) for _, archive in group],
                   thumbnailPath=None)
        row["mhlVerified"] = (
            job["state"] == "completed" and len(group) == expected_targets[job["id"]]
            and all(entries_by_worker.get(worker, {}).get("mhlVerified", False) for worker, _ in group)
        )
        if job["state"] != "completed":
            row["backupStatus"] = "Failed" if job["state"] == "failed" else "Pending"
        entries.append(row)
    summary = {"totalReels": len(entries)}
    for key, field in {
        "totalClips": "clipCount", "totalFiles": "totalFiles", "totalSize": "totalSize",
        "videoFiles": "videoFiles", "audioFiles": "audioFiles", "imageFiles": "imageFiles",
        "otherFiles": "otherFiles", "totalDurationSeconds": "durationSeconds",
    }.items():
        summary[key] = sum(entry[field] for entry in entries)
    summary["camerasUsed"] = sorted({entry["cameraBrand"] for entry in entries
                                     if entry["cameraBrand"] not in ("", "Unknown")})
    return {"shootDate": day, "generatedAt": date.today().isoformat(), "entries": entries, "summary": summary}


def parse_day(args):
    try:
        day = args["date"]
        if date.fromisoformat(day).isoformat() == day:
            return day
    except (KeyError, TypeError, ValueError):
        pass
    raise RequestError(400, "Choose a date in YYYY-MM-DD format.")


def dispatch_readout(console, command, args):
    if command == "get_report_dates":
        with closing(sqlite3.connect(console.db)) as db:
            dates = [row[0] for row in db.execute(
                "SELECT DISTINCT substr(created,1,10) FROM jobs WHERE kind='offload' ORDER BY 1 DESC"
            )]
        return result(dates)

    if command in ("get_job_report", "export_job_report"):
        job_id = args.get("jobId")
        if not isinstance(job_id, str) or not job_id:
            raise RequestError(400, "Choose an offload.")
        report = job_reports(console, select_jobs(console, "id", job_id))[0]
        if command == "get_job_report":
            return result(report)
        kind, suffix = "render-job", f"job-{job_id}"
    else:
        day = parse_day(args)
        if command in ("get_rushes_log", "export_rushes_log", "copy_rushes_log_clipboard"):
            report = rushes_report(console, day)
            if command == "get_rushes_log":
                return result(report)
            kind, suffix = "render-rushes", f"rushes-{day}"
        else:
            jobs = [entry["summary"] for entry in job_reports(console, select_jobs(console, "date", day))]
            report = {"date": day, "jobs": jobs, "totalJobs": len(jobs),
                      "completedJobs": sum(job["status"] == "completed" for job in jobs),
                      "failedJobs": sum(job["status"] == "failed" for job in jobs),
                      "totalFiles": sum(job["totalFiles"] for job in jobs),
                      "totalBytes": sum(job["totalBytes"] for job in jobs)}
            if command == "get_day_report":
                return result(report)
            kind, suffix = "render-day", f"day-{day}"

    style = "tsv" if command == "copy_rushes_log_clipboard" else args.get("format")
    formats = {"html": "text/html", "txt": "text/plain", "csv": "text/csv", "tsv": "text/tab-separated-values",
               "xlsx": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "pdf": "application/pdf"}
    allowed = ("csv", "tsv", "pdf", "xlsx") if kind == "render-rushes" else ("html", "txt")
    if style not in allowed:
        raise RequestError(400, "Choose a supported export format.")
    file_name = f"dit-{suffix}.{style}"
    locale = "zh" if args.get("locale") == "zh" else "en"
    if style in ("xlsx", "pdf"):
        with TemporaryDirectory(prefix="readout-", dir=console.state) as scratch:
            path = Path(scratch) / f"export.{style}"
            read_worker(console, kind, report=report, format=style, locale=locale, output=str(path))
            content = base64.b64encode(path.read_bytes()).decode("ascii")
        return result({"fileName": file_name, "content": content, "mimeType": formats[style], "encoding": "base64"})
    content = read_worker(console, kind, report=report, format=style, locale=locale)
    return result(content if command == "copy_rushes_log_clipboard" else
                  {"fileName": file_name, "content": content, "mimeType": formats[style]})

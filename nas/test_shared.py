"""Verify that the desktop React distribution uses a real NAS service."""

import argparse
import base64
import json
import secrets
import tempfile
from pathlib import Path

from test_console import Service, sha


def command(service, name, args=None):
    response = service.call("/api/desktop", {"command": name, "args": args or {}})
    assert response["success"], (name, response)
    return response["data"]


def check_assets(service, distribution):
    html = service.call("/")
    marker = b'\n    <meta name="dit-pro-runtime" content="nas">'
    assert html.count(marker) == 1
    original = (distribution / "index.html").read_bytes()
    assert html.replace(marker, b"") == original
    assets = list((distribution / "assets").rglob("*"))
    assets = [asset for asset in assets if asset.is_file()]
    assert assets, "Missing Vite assets"
    for asset in assets:
        relative = asset.relative_to(distribution).as_posix()
        assert service.call("/" + relative) == asset.read_bytes(), relative
    return len(assets)


def run(args):
    distribution = Path(args.dist).resolve()
    token = secrets.token_hex(32)
    with tempfile.TemporaryDirectory(prefix="dit-shared-") as directory:
        root = Path(directory)
        source = root / "cards" / "CAM A" / "Day 01"
        source.mkdir(parents=True)
        archive = root / "archive"
        (archive / "Main").mkdir(parents=True)
        (archive / "Backup").mkdir()
        (root / "state").mkdir()
        (root / "token").write_text(token)
        (root / "token").chmod(0o400)
        clip = source / "take.bin"
        clip.write_bytes(b"Shared frontend checksum fixture." * 3000)
        expected = sha(clip)
        service = Service(root, token, args.worker, args.image)
        if args.worker:
            service.env["DIT_DESKTOP_DIST"] = str(distribution)
        with service:
            assets = check_assets(service, distribution)
            service.call("/api/desktop", {"command": "list_jobs"}, auth=False, status=401)
            service.call("/api/desktop", {"command": "list_jobs"}, origin="https://different.invalid", status=403)
            data = command(service, "list_volumes")
            assert {v["mountPoint"] for v in data} >= {"/cards", "/archive"}, data
            settings = command(service, "get_settings")
            assert settings["offload"]["sourceVerify"] and settings["offload"]["postVerify"], settings
            scan = command(service, "scan_source_size", {"sourcePath": "/cards/CAM A/Day 01"})
            assert scan["totalFiles"] == 1 and scan["totalBytes"] == clip.stat().st_size
            job_id = command(service, "start_offload", {"request": {
                "name": "Day 01 Shared", "sourcePath": "/cards/CAM A/Day 01",
                "destPaths": ["/archive/Main", "/archive/Backup"], "hashAlgorithms": ["XXH64", "SHA256"],
                "sourceVerify": True, "postVerify": True, "generateMhl": True,
            }})
            parent = service.wait_job(job_id, "completed")
            displayed = next(job for job in command(service, "list_jobs") if job["id"] == job_id)
            assert displayed["status"] == "completed" and displayed["progressPercent"] == 100, displayed
            for target in parent["destinations"]:
                assert sha(archive / target["archive"] / clip.name) == expected
                checked = command(service, "verify_mhl_path", {"path": "/archive/" + target["archive"], "options": {
                    "chainOnly": False, "verifyAllGenerations": False,
                }})
                assert checked["summary"]["success"] and checked["summary"]["passed"] == 1, checked
            day = command(service, "get_report_dates")[0]
            report = command(service, "get_day_report", {"date": day})
            assert report["totalJobs"] == 1 and report["totalFiles"] == 2, report
            detail = command(service, "get_job_report", {"jobId": job_id})
            assert len(detail["tasks"]) == 2 and all(task["hashSha256"] == expected for task in detail["tasks"]), detail
            html = command(service, "export_job_report", {"jobId": job_id, "format": "html"})
            assert "Day 01 Shared" in html["content"] and expected[:16] in html["content"]
            rushes = command(service, "get_rushes_log", {"date": day})
            assert rushes["summary"]["totalReels"] == 1 and len(rushes["entries"][0]["destPaths"]) == 2, rushes
            csv = command(service, "export_rushes_log", {"date": day, "format": "csv", "locale": "en"})
            assert csv["fileName"].endswith(".csv") and "Reel" in csv["content"]
            for kind, magic in (("xlsx", b"PK\x03\x04"), ("pdf", b"%PDF-")):
                export = command(service, "export_rushes_log", {"date": day, "format": kind, "locale": "en"})
                assert export["encoding"] == "base64" and base64.b64decode(export["content"]).startswith(magic)
            chain = archive / parent["destinations"][-1]["archive"] / "ascmhl" / "ascmhl_chain.xml"
            detached = chain.with_suffix(".test-renamed")
            chain.rename(detached)
            try:
                rushes = command(service, "get_rushes_log", {"date": day})
                assert not rushes["entries"][0]["mhlVerified"], rushes
            finally:
                detached.rename(chain)
        print(json.dumps({"sharedAssetsMatched": assets, "archiveCopiesVerified": 2, "upload": False,
                          "reports": ["job", "day", "rushes"], "result": "pass"}))


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without Python optimization so assertions execute")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dist", default="dist")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--image")
    mode.add_argument("--worker")
    run(parser.parse_args())

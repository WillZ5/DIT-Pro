"""Exercise configured mounts, presets and real multi-target transfers."""

import argparse
import json
import secrets
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import urlencode

from test_console import Service, identity, sha


def browse(service, role, path=""):
    return service.call("/api/directories?" + urlencode({"role": role, "path": path}))


def restart_between_targets(root, token, worker, expected):
    """Pause just before invoking the second real worker in a separate new job."""
    ready = root / "state" / "second-worker-ready"
    relay = root / "worker-relay"
    relay.write_text(
        f"#!{sys.executable}\n"
        "import os, sys, time\n"
        "from pathlib import Path\n"
        f"ready = Path({str(ready)!r})\n"
        "if len(sys.argv) > 3 and Path(sys.argv[3]).parent.name == '副本' and not ready.exists():\n"
        "    ready.touch()\n"
        "    time.sleep(60)\n"
        f"worker = {str(Path(worker).resolve())!r}\n"
        "os.execv(worker, [worker, *sys.argv[1:]])\n"
    )
    relay.chmod(0o700)
    with Service(root, token, relay) as service:
        job_id = service.call("/api/offload", {
            "source": "A 机/Day 01", "destinations": ["主备份", "副本"],
        }, status=202)["id"]
        deadline = time.monotonic() + 10
        while not ready.exists() and time.monotonic() < deadline:
            time.sleep(.05)
        midway = service.job(job_id)
        assert ready.exists(), midway
        assert [target["state"] for target in midway["destinations"]] == ["completed", "running"], midway
        retained = root / "archive" / midway["destinations"][0]["archive"] / "clip.bin"
        old_identity = identity(retained)
        assert old_identity["sha256"] == expected
        killed = service.hard_kill()
        service.start()
        final = service.wait_job(job_id, "completed")
        assert identity(retained) == old_identity
        assert [target["archive"] for target in final["destinations"]] == [
            target["archive"] for target in midway["destinations"]
        ]
        verify = service.call("/api/verify", {"job": job_id}, status=202)["id"]
        results = json.loads(service.wait_job(verify, "completed")["detail"])["destinations"]
        assert [result["result"]["passed"] for result in results] == [1, 1]
        return {"job": job_id, "stop": killed, "unchangedFirstCopy": old_identity,
                "allTargetsVerified": len(results)}


def run(args):
    token = secrets.token_hex(32)
    with tempfile.TemporaryDirectory(prefix="dit-workspace-") as directory:
        root = Path(directory)
        card = root / "cards" / "A 机" / "Day 01"
        card.mkdir(parents=True)
        archive = root / "archive"
        (archive / "主备份").mkdir(parents=True)
        (archive / "副本").mkdir()
        (root / "state").mkdir()
        (root / "token").write_text(token)
        (root / "token").chmod(0o400)
        (root / "cards" / "link").symlink_to(root / "state", target_is_directory=True)
        (archive / "link").symlink_to(root / "state", target_is_directory=True)
        clip = card / "clip.bin"
        clip.write_bytes(b"DIT Pro verified dual destination fixture" * 4096)
        expected = sha(clip)
        with Service(root, token, args.worker, args.image) as service:
            service.call("/api/directories?role=source&path=", auth=False, status=401)
            assert {volume["role"] for volume in service.call("/api/console")["volumes"]} == {
                "source", "destination"
            }
            assert [entry["name"] for entry in browse(service, "source")["directories"]] == ["A 机"]
            assert browse(service, "source", "A 机")["directories"][0]["path"] == "A 机/Day 01"
            assert browse(service, "source", "A 机/Day 01")["parent"] == "A 机"
            assert {entry["path"] for entry in browse(service, "destination")["directories"]} == {"主备份", "副本"}
            service.call("/api/directories?" + urlencode({"role": "source", "path": "link"}), status=400)
            service.call("/api/directories?" + urlencode({"role": "destination", "path": ".."}), status=400)
            service.call("/api/offload", {"source": "A 机/Day 01", "destinations": ["link"]}, status=400)

            paths = ["主备份", "副本"]
            preset = service.call("/api/presets", {"name": "拍摄日双备份", "destinations": paths})
            assert preset["destinations"] == paths
            assert service.call("/api/console")["presets"][0]["id"] == preset["id"]
            renamed = service.call("/api/presets", {**preset, "name": "A 机双备份"})
            assert renamed["id"] == preset["id"]

            payload = {"source": "A 机/Day 01", "destinations": paths, "name": "Day 01 A 机",
                       "requestId": secrets.token_hex(16)}
            job_id = service.call("/api/offload", payload, status=202)["id"]
            assert service.call("/api/offload", payload, status=202)["id"] == job_id
            job = service.wait_job(job_id, "completed")
            assert job["name"] == payload["name"]
            assert len(job["destinations"]) == 2
            for path, destination in zip(paths, job["destinations"]):
                assert destination["state"] == "completed" and destination["path"] == path
                target = archive / destination["archive"]
                assert target.parent == archive / path
                assert sha(target / "clip.bin") == expected
                assert (target / "ascmhl" / "ascmhl_chain.xml").is_file()
                verification = service.call("/api/verify", {"job": job_id, "destination": path}, status=202)
                assert service.wait_job(verification["id"], "completed")["state"] == "completed"

        with Service(root, token, args.worker, args.image) as service:
            assert service.job(job_id)["state"] == "completed"
            assert service.call("/api/console")["presets"][0]["name"] == "A 机双备份"
            service.call("/api/presets/delete", {"id": preset["id"]})
            assert not service.call("/api/console")["presets"]
        evidence = {"status": "passed", "destinations": paths, "copiesVerified": 2,
                    "sourceSha256": expected, "historyPersisted": True}
        if args.worker:
            evidence["restartBetweenTargets"] = restart_between_targets(root, token, args.worker, expected)
        print(json.dumps(evidence, ensure_ascii=False))


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without Python optimization so assertions execute")
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--worker")
    mode.add_argument("--image")
    run(parser.parse_args())

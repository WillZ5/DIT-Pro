"""Persistent destination presets for the NAS workspace."""

import json
import sqlite3
import uuid
from contextlib import closing
from datetime import datetime, timezone


class RequestError(Exception):
    def __init__(self, status, message):
        super().__init__(message)
        self.status = status


def initialize(conn):
    conn.execute("""CREATE TABLE IF NOT EXISTS presets (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL COLLATE NOCASE UNIQUE,
        destinations TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )""")


def as_payload(row):
    preset_id, name, destinations, updated_at = row
    return {"id": preset_id, "name": name, "destinations": json.loads(destinations),
            "updatedAt": updated_at}


def list_all(database):
    with closing(sqlite3.connect(database)) as conn:
        rows = conn.execute("SELECT id, name, destinations, updated_at FROM presets ORDER BY name, id")
        return [as_payload(row) for row in rows]


def save(database, body, normalize):
    with closing(sqlite3.connect(database)) as conn, conn:
        return save_on_connection(conn, body, normalize)


def save_on_connection(conn, body, normalize):
    name = body.get("name")
    if not isinstance(name, str) or not name.strip() or len(name.strip()) > 80:
        raise RequestError(400, "Enter a preset name (up to 80 characters).")
    name = name.strip()
    if any(ord(character) < 32 for character in name):
        raise RequestError(400, "Preset names cannot contain control characters.")
    destinations = normalize(body.get("destinations"))
    payload = json.dumps(destinations, ensure_ascii=True)
    updated_at = datetime.now(timezone.utc).isoformat(timespec="microseconds")
    preset_id = body.get("id")
    try:
        if preset_id is not None:
            if not isinstance(preset_id, str) or len(preset_id) != 32:
                raise RequestError(400, "Invalid preset ID.")
            result = conn.execute(
                "UPDATE presets SET name=?, destinations=?, updated_at=? WHERE id=?",
                (name, payload, updated_at, preset_id),
            )
            if result.rowcount != 1:
                raise RequestError(404, "Preset not found.")
        else:
            preset_id = uuid.uuid4().hex
            conn.execute("INSERT INTO presets VALUES (?, ?, ?, ?)", (preset_id, name, payload, updated_at))
    except sqlite3.IntegrityError as exc:
        raise RequestError(409, "A preset already uses that name.") from exc
    return as_payload((preset_id, name, payload, updated_at))


def remove(database, body):
    with closing(sqlite3.connect(database)) as conn, conn:
        return remove_on_connection(conn, body)


def remove_on_connection(conn, body):
    preset_id = body.get("id")
    if not isinstance(preset_id, str) or len(preset_id) != 32:
        raise RequestError(400, "Invalid preset ID.")
    conn.execute("DELETE FROM presets WHERE id=?", (preset_id,))
    return {"id": preset_id}

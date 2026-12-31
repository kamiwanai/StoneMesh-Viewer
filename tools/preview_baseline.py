"""Bounded read-only baseline for SM-09 lazy previews.

Runs an already built StoneMeshViewer.exe in --headless mode on a small folder,
reads its STONEMESH_TRACE output, and records open/navigation timing, process
memory, process I/O counters and profile writes. No build, download, installer,
registry access, visible window or background process is left behind.

All inputs and the output directory must be on a local fixed drive, and the output directory
must not overlap the fixture folder (including nesting in either direction).
Only the explicit output directory is written; profile, cache, and temp paths
for the child process are redirected below it. Example:

  python tools/preview_baseline.py --exe <StoneMeshViewer.exe> \
      --folder <folder with 3 models> --out .work/agents/sm09-baseline/run1
"""
import argparse
import ctypes as c
import ctypes.wintypes as wt
import functools
import hashlib
import http.client
import json
import os
import socket
import statistics
import subprocess as sp
import time
from pathlib import Path

CREATE_NO_WINDOW = 0x08000000
MODEL_EXTENSIONS = {".obj", ".fbx", ".glb", ".gltf"}


class Memory(c.Structure):
    # PROCESS_MEMORY_COUNTERS_EX
    _fields_ = [("size", wt.DWORD), ("faults", wt.DWORD)] + [
        (name, c.c_size_t)
        for name in (
            "peak",
            "current",
            "quota_peak_paged",
            "quota_paged",
            "quota_peak_nonpaged",
            "quota_nonpaged",
            "pagefile",
            "peak_pagefile",
            "private",
        )
    ]


class IoCounters(c.Structure):
    _fields_ = [
        (name, c.c_ulonglong)
        for name in (
            "read_ops",
            "write_ops",
            "other_ops",
            "read_bytes",
            "write_bytes",
            "other_bytes",
        )
    ]


def memory(process):
    counters = Memory()
    counters.size = c.sizeof(counters)
    if not c.windll.psapi.GetProcessMemoryInfo(
        wt.HANDLE(int(process._handle)), c.byref(counters), counters.size
    ):
        raise OSError("GetProcessMemoryInfo failed")
    return {
        "peak_working_set_mib": round(counters.peak / 2**20, 2),
        "working_set_mib": round(counters.current / 2**20, 2),
        "private_mib": round(counters.private / 2**20, 2),
    }


def io_counters(process):
    counters = IoCounters()
    if not c.windll.kernel32.GetProcessIoCounters(
        wt.HANDLE(int(process._handle)), c.byref(counters)
    ):
        raise OSError("GetProcessIoCounters failed")
    return {
        "read_ops": counters.read_ops,
        "write_ops": counters.write_ops,
        "read_bytes": counters.read_bytes,
        "write_bytes": counters.write_bytes,
        "other_ops": counters.other_ops,
    }


def file_snapshot(path):
    items = []
    for entry in sorted(path.iterdir(), key=lambda item: item.name.lower()):
        if entry.is_file():
            digest = hashlib.sha256(entry.read_bytes()).hexdigest()
            stat = entry.stat()
            items.append(
                {
                    "name": entry.name,
                    "size": stat.st_size,
                    "mtime_ns": stat.st_mtime_ns,
                    "sha256": digest,
                }
            )
    return items


def directory_snapshot(path):
    if not path.exists():
        return []
    items = []
    for entry in sorted(path.rglob("*")):
        if entry.is_file():
            items.append(
                {
                    "path": entry.relative_to(path).as_posix(),
                    "size": entry.stat().st_size,
                }
            )
    return items


def require_local_drive(path, label):
    resolved = path.resolve()
    drive = resolved.drive
    if len(drive) != 2 or drive[1] != ":" or c.windll.kernel32.GetDriveTypeW(drive + "\\") != 3:
        raise SystemExit(f"{label} must be on a local fixed drive, got {resolved}")
    return resolved


def natural_compare(a, b):
    """Match src/library.rs::natural for already-lowercased names."""
    left = right = 0
    while left < len(a) and right < len(b):
        ca = a[left]
        cb = b[right]
        if ca.isascii() and ca.isdigit() and cb.isascii() and cb.isdigit():
            end_a = left
            while end_a < len(a) and a[end_a].isascii() and a[end_a].isdigit():
                end_a += 1
            end_b = right
            while end_b < len(b) and b[end_b].isascii() and b[end_b].isdigit():
                end_b += 1
            da = a[left:end_a]
            db = b[right:end_b]
            xa = da.lstrip("0")
            xb = db.lstrip("0")
            if len(xa) != len(xb):
                return -1 if len(xa) < len(xb) else 1
            if xa != xb:
                return -1 if xa < xb else 1
            if len(da) != len(db):
                return -1 if len(da) < len(db) else 1
            left = end_a
            right = end_b
        else:
            if ca != cb:
                return -1 if ca < cb else 1
            left += 1
            right += 1
    if left < len(a):
        return 1
    if right < len(b):
        return -1
    return 0


def compare_model_paths(a, b):
    order = natural_compare(a.name.lower(), b.name.lower())
    if order:
        return order
    left = str(a)
    right = str(b)
    return (left > right) - (left < right)


def supported_model(path):
    name = path.name.lower()
    if "." not in name:
        return False
    return "." + name.rsplit(".", 1)[1] in MODEL_EXTENSIONS


def list_models(folder):
    models = [
        item for item in folder.iterdir() if item.is_file() and supported_model(item)
    ]
    models.sort(key=functools.cmp_to_key(compare_model_paths))
    return models


def normalized_path(path):
    return os.path.normcase(os.path.realpath(str(path)))


def path_within(child, parent):
    child = normalized_path(child)
    parent = normalized_path(parent)
    try:
        return os.path.commonpath([child, parent]) == parent
    except ValueError:
        return False


def paths_overlap(a, b):
    return path_within(a, b) or path_within(b, a)


def isolated_env(out):
    profile = out / "profile"
    localappdata = out / "localappdata"
    temp = out / "tmp"
    env = dict(os.environ)
    env["APPDATA"] = str(profile)
    env["LOCALAPPDATA"] = str(localappdata)
    env["TEMP"] = str(temp)
    env["TMP"] = str(temp)
    env["STONEMESH_TRACE"] = "1"
    return env


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def request_json(port, method, path, body=None):
    payload = None if body is None else json.dumps(body).encode("utf-8")
    headers = {"Content-Type": "application/json"} if payload is not None else {}
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        connection.request(method, path, body=payload, headers=headers)
        response = connection.getresponse()
        raw = response.read()
        return response.status, json.loads(raw.decode("utf-8"))
    finally:
        connection.close()


class Trace:
    def __init__(self, path):
        self.path = path
        self.cursor = 0

    def read_new(self):
        if not self.path.exists():
            return []
        text = self.path.read_text("utf-8", errors="replace")
        complete = text[: text.rfind("\n") + 1] if "\n" in text else ""
        lines = complete.splitlines()
        if len(lines) <= self.cursor:
            return []
        new = lines[self.cursor :]
        self.cursor = len(lines)
        events = []
        for line in new:
            parts = line.split()
            if not parts:
                continue
            events.append(parts)
        return events


def wait_for(predicate, timeout, process, what):
    deadline = time.perf_counter() + timeout
    while time.perf_counter() < deadline:
        if process.poll() is not None:
            raise RuntimeError(
                f"viewer exited with code {process.returncode} while waiting for {what}"
            )
        result = predicate()
        if result:
            return result
        time.sleep(0.01)
    raise TimeoutError(f"timed out after {timeout}s waiting for {what}")


def parse_open_events(events):
    target = None
    ready = None
    idle = None
    loaded_full = []
    dispatched = []
    for event in events:
        kind = event[0]
        if kind == "target" and target is None:
            target = {
                "epoch_us": int(event[1]),
                "idx": int(event[2]),
                "cached": event[3] == "true",
            }
        elif kind == "dispatch":
            # dispatch has no timestamp: dispatch <current> <idx> <full> <slot>
            dispatched.append(
                {
                    "current": int(event[1]),
                    "idx": int(event[2]),
                    "full": event[3] == "true",
                    "slot": int(event[4]),
                }
            )
        elif kind == "loaded":
            loaded = {
                "epoch_us": int(event[1]),
                "idx": int(event[2]),
                "worker_ms": float(event[3]),
                "full": event[4] == "true",
                "cache_bytes": int(event[5]),
            }
            if loaded["full"]:
                loaded_full.append(loaded)
                if target is not None and ready is None and loaded["idx"] == target["idx"]:
                    ready = loaded
        elif kind == "idle" and target is not None:
            if int(event[1]) > target["epoch_us"]:
                idle = int(event[1])
                break
    if target is None or idle is None:
        return None
    result = {
        "target": target,
        "dispatched": dispatched,
        "loaded_full": loaded_full,
        "idle_epoch_us": idle,
        "loaded_all": loaded_full,
    }
    if ready is not None:
        result["ready_ms_from_target"] = round(
            (ready["epoch_us"] - target["epoch_us"]) / 1000.0, 3
        )
        result["target_worker_ms"] = ready["worker_ms"]
        result["loaded_full_before_idle"] = len(loaded_full)
        result["cache_bytes_after_idle"] = loaded_full[-1]["cache_bytes"]
    result["idle_ms_from_target"] = round((idle - target["epoch_us"]) / 1000.0, 3)
    if ready is not None:
        result["background_after_ready_ms"] = round(
            result["idle_ms_from_target"] - result["ready_ms_from_target"], 3
        )
    return result


def summarize(values):
    if not values:
        return None
    return {
        "count": len(values),
        "median": round(statistics.median(values), 3),
        "max": round(max(values), 3),
        "min": round(min(values), 3),
        "samples": [round(value, 3) for value in values],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--folder", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--expected-files", type=int, default=3)
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()

    exe = require_local_drive(args.exe, "executable")
    folder = require_local_drive(args.folder, "fixture folder")
    out = require_local_drive(args.out, "output directory")
    if not exe.is_file():
        raise SystemExit(f"executable not found: {exe}")
    if not folder.is_dir():
        raise SystemExit(f"fixture folder not found: {folder}")
    if paths_overlap(folder, out):
        raise SystemExit(
            f"output directory must not overlap fixture folder: {out} vs {folder}"
        )
    models = list_models(folder)
    if len(models) != args.expected_files:
        raise SystemExit(
            f"expected {args.expected_files} model files in {folder}, found {len(models)}"
        )
    if args.expected_files != 3:
        raise SystemExit("this bounded baseline expects exactly 3 model files")

    out.mkdir(parents=True, exist_ok=True)
    profile = out / "profile"
    localappdata = out / "localappdata"
    temp = out / "tmp"
    profile.mkdir(exist_ok=True)
    localappdata.mkdir(exist_ok=True)
    temp.mkdir(exist_ok=True)
    trace_path = out / "trace.log"
    trace_path.write_bytes(b"")

    before = file_snapshot(folder)
    port = free_port()
    env = isolated_env(out)
    startupinfo = sp.STARTUPINFO()
    startupinfo.dwFlags |= sp.STARTF_USESHOWWINDOW
    startupinfo.wShowWindow = 0  # SW_HIDE

    command = [str(exe), "--headless", f"--api-port={port}", str(folder)]
    result = {
        "schema": 1,
        "exe": str(exe),
        "exe_version": None,
        "folder": str(folder),
        "files": [item.name for item in models],
        "port": port,
        "headless": True,
        "note": "headless API baseline: no Present/visible-window timing",
        "opens": [],
        "cached_steps": [],
    }
    started = time.perf_counter()
    with open(trace_path, "wb") as trace_file:
        process = sp.Popen(
            command,
            stdout=sp.DEVNULL,
            stderr=trace_file,
            env=env,
            startupinfo=startupinfo,
            creationflags=CREATE_NO_WINDOW,
        )
        try:
            def health():
                try:
                    status, body = request_json(port, "GET", "/v1/health")
                    return body if status == 200 else None
                except (OSError, http.client.HTTPException):
                    return None

            health_body = wait_for(health, args.timeout, process, "API health")
            result["spawn_to_api_ready_ms"] = round(
                (time.perf_counter() - started) * 1000.0, 3
            )
            result["health"] = health_body
            status, info = request_json(port, "GET", "/v1/info")
            result["exe_version"] = info.get("version")
            result["initial_info_state"] = info.get("state")

            trace = Trace(trace_path)

            def next_open(timeout):
                collected = []
                deadline = time.perf_counter() + timeout
                while time.perf_counter() < deadline:
                    collected.extend(trace.read_new())
                    parsed = parse_open_events(collected)
                    if parsed is not None:
                        return parsed
                    if process.poll() is not None:
                        raise RuntimeError(
                            f"viewer exited with code {process.returncode} during open"
                        )
                    time.sleep(0.01)
                raise TimeoutError(f"open did not reach idle within {timeout}s")

            # Initial open via command-line folder argument.
            initial = next_open(args.timeout)
            wait_for(lambda: request_json(port, "GET", "/v1/info")[1], args.timeout, process, "info")
            initial_info = request_json(port, "GET", "/v1/info")[1]
            status, models_body = request_json(port, "GET", "/v1/models")
            result["models_status"] = status
            result["models_count"] = models_body.get("count")
            initial["info_state"] = initial_info.get("state")
            initial["info_index"] = (initial_info.get("file") or {}).get("index")
            initial["memory"] = memory(process)
            initial["io"] = io_counters(process)
            result["opens"].append(initial)

            # Open each of the other two files explicitly: this resets the
            # cache exactly like opening a file from Explorer, then reloads the
            # selected file and prefetches its neighbors.
            for target_index in (1, 2):
                status, opened = request_json(
                    port, "POST", "/v1/open", {"path": str(models[target_index])}
                )
                if status != 200:
                    raise RuntimeError(f"open failed: {status} {opened}")
                opened_events = next_open(args.timeout)
                info = request_json(port, "GET", "/v1/info")[1]
                opened_events["requested_index"] = target_index
                opened_events["info_state"] = info.get("state")
                opened_events["info_index"] = (info.get("file") or {}).get("index")
                opened_events["memory"] = memory(process)
                opened_events["io"] = io_counters(process)
                result["opens"].append(opened_events)

            # Cached navigation: every model is in RAM after the last open.
            # Headless mode has no Present, so this measures API response plus
            # the trace target only; no loaded event should appear.
            steps = [1, 1, -1]
            current_index = 2
            for delta in steps:
                before_io = io_counters(process)
                before_memory = memory(process)
                started_step = time.perf_counter()
                status, stepped = request_json(port, "POST", "/v1/step", {"delta": delta})
                api_ms = (time.perf_counter() - started_step) * 1000.0
                if status != 200:
                    raise RuntimeError(f"step failed: {status} {stepped}")
                current_index = (current_index + delta) % len(models)
                target_event = None
                step_events = []
                deadline = time.perf_counter() + 2.0
                while time.perf_counter() < deadline:
                    step_events.extend(trace.read_new())
                    target_event = next(
                        (event for event in step_events if event[0] == "target"), None
                    )
                    if target_event is not None:
                        break
                    time.sleep(0.005)
                if target_event is None:
                    raise TimeoutError("step did not produce a trace target")
                time.sleep(0.05)
                step_events.extend(trace.read_new())
                loaded = [event for event in step_events if event[0] == "loaded"]
                after_io = io_counters(process)
                after_memory = memory(process)
                pointer = (stepped.get("file") or {}).get("index")
                result["cached_steps"].append(
                    {
                        "delta": delta,
                        "requested_index": current_index,
                        "info_index": pointer,
                        "info_state": stepped.get("state"),
                        "target_cached": target_event[3] == "true",
                        "target_index": int(target_event[2]),
                        "api_ms": round(api_ms, 3),
                        "loaded_events_after_step": len(loaded),
                        "memory": after_memory,
                        "io_delta": {
                            key: after_io[key] - before_io[key] for key in after_io
                        },
                    }
                )

            # Quiet check: after cached navigation the idle process must not
            # keep scanning, loading or writing on its own.
            quiet_io_before = io_counters(process)
            quiet_trace = Trace(trace_path)
            quiet_trace.cursor = trace.cursor
            time.sleep(1.0)
            quiet_new_events = quiet_trace.read_new()
            quiet_io_after = io_counters(process)
            result["quiet_1s"] = {
                "new_events": len(quiet_new_events),
                "io_delta": {
                    key: quiet_io_after[key] - quiet_io_before[key]
                    for key in quiet_io_after
                },
                "memory": memory(process),
            }
            result["final_memory_peak_mib"] = memory(process)["peak_working_set_mib"]

            # Basic invariants for the bounded run.
            for sample in result["opens"]:
                if not sample.get("loaded_full_before_idle"):
                    raise RuntimeError("open did not report a full load before idle")
            for step in result["cached_steps"]:
                if not step["target_cached"] or step["loaded_events_after_step"]:
                    raise RuntimeError(f"expected cache hit, got {step}")

            # Ask the viewer to exit via WM_CLOSE would require finding its
            # hidden window; terminating only this own process handle is safe.
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(5)
                except sp.TimeoutExpired:
                    process.kill()
                    process.wait(5)
            result["exit_code_after_terminate"] = process.returncode

    after = file_snapshot(folder)
    result["fixtures"] = before
    result["fixtures_unchanged"] = before == after
    if before != after:
        raise RuntimeError("fixture folder changed during read-only baseline")
    result["profile_files"] = directory_snapshot(profile)
    result["localappdata_files"] = directory_snapshot(localappdata)
    result["trace_log_bytes"] = trace_path.stat().st_size

    opens = result["opens"]
    result["summary"] = {
        "version": result["exe_version"],
        "spawn_to_api_ready_ms": result["spawn_to_api_ready_ms"],
        "open_ready_ms": summarize(
            [sample["ready_ms_from_target"] for sample in opens if "ready_ms_from_target" in sample]
        ),
        "open_idle_ms": summarize([sample["idle_ms_from_target"] for sample in opens]),
        "open_worker_ms": summarize(
            [sample["target_worker_ms"] for sample in opens if "target_worker_ms" in sample]
        ),
        "cached_nav_api_ms": summarize(
            [step["api_ms"] for step in result["cached_steps"]]
        ),
        "peak_working_set_mib": result["final_memory_peak_mib"],
        "profile_files": result["profile_files"],
        "quiet_1s_new_events": result["quiet_1s"]["new_events"],
        "quiet_1s_write_bytes": result["quiet_1s"]["io_delta"]["write_bytes"],
        "fixtures_unchanged": result["fixtures_unchanged"],
        "sample_count": len(opens),
        "p95_note": "3 samples; report median/min/max, p95 not meaningful",
    }

    (out / "baseline.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(json.dumps(result["summary"], ensure_ascii=False, indent=2))
    print(f"result: {out / 'baseline.json'}")
    print(f"trace:  {trace_path}")


if __name__ == "__main__":
    main()

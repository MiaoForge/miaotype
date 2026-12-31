#!/usr/bin/env python3
"""Time synthetic PCM through the headless Linux daemon. Never open a microphone."""
import argparse
import json
import math
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import tomllib


def request(path, command):
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(5)
        conn.connect(str(path))
        conn.sendall(json.dumps(command).encode() + b"\n")
        with conn.makefile("rb") as reader:
            reply = json.loads(reader.readline())
        if not reply["ok"]:
            raise RuntimeError(f"{command} failed with code {reply['exit_code']}")
        return reply.get("status") or {}


def until(path, phase, process):
    deadline = time.monotonic() + 40
    while time.monotonic() < deadline and process.poll() is None:
        if path.exists():
            status = request(path, "status")
            if status["phase"].replace("_", "").lower() == phase:
                return time.monotonic()
        time.sleep(0.005)
    raise RuntimeError(f"daemon did not reach {phase}")


def benchmark(args, root):
    source = tomllib.loads(args.config.read_text())
    config = root / "config.toml"
    # Ignore all user settings except the two local ASR paths.
    config.write_text("".join(f"{key} = {json.dumps(source[key], ensure_ascii=False)}\n"
                              for key in ("model_dir", "asr_runtime_lib")))
    recorder = root / "pw-record"
    recorder.write_text("""#!/usr/bin/python3
import os, signal
from pathlib import Path
signal.signal(signal.SIGINT, lambda *_: exit(0))
data = Path(os.environ['SYNTHETIC_PCM']).read_bytes()
while data:
    data = data[os.write(1, data):]
Path(os.environ['HOME'], 'ready').touch()
signal.pause()
""")
    recorder.chmod(0o700)
    path = root / "daemon.sock"
    env = dict(HOME=str(root), PATH=str(root), XDG_RUNTIME_DIR=str(root),
               DBUS_SYSTEM_BUS_ADDRESS=f"unix:path={root}/none",
               DBUS_SESSION_BUS_ADDRESS=f"unix:path={root}/none",
               SYNTHETIC_PCM=str(args.synthetic_pcm.resolve()))
    start = time.monotonic()
    with subprocess.Popen([args.daemon.resolve(), "--headless", "--socket", path,
                           "--config", config], env=env, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL) as proc:
        try:
            cold = until(path, "idle", proc) - start
            rss = next(line.split()[1] for line in Path(f"/proc/{proc.pid}/status")
                       .read_text().splitlines() if line.startswith("VmRSS:"))
            times = {"first_frame": [], "stop_to_draft": []}
            for _ in range(args.samples):
                marker = root / "ready"
                marker.unlink(missing_ok=True)
                start = time.monotonic()
                request(path, "start")
                times["first_frame"].append(until(path, "recording", proc) - start)
                while not marker.exists():
                    if time.monotonic() - start > 10:
                        raise RuntimeError("synthetic PCM was not consumed")
                    time.sleep(0.005)
                start = time.monotonic()
                request(path, "stop")
                times["stop_to_draft"].append(until(path, "pendingdraft", proc) - start)
                request(path, "discard")
            print(f"n={args.samples} cold_to_idle_ms={cold*1000:.0f} idle_RSS_KiB={rss}")
            for key, values in times.items():
                for percentile in (50, 95):
                    seconds = sorted(values)[math.ceil(len(values)*percentile/100)-1]
                    print(f"{key}_p{percentile}_ms={seconds*1000:.0f}")
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--daemon", type=Path, default=Path("target/debug/miaotyped"))
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--synthetic-pcm", type=Path, required=True, help="16kHz mono s16le")
    parser.add_argument("--samples", type=int, default=20)
    args = parser.parse_args()
    if args.samples < 1 or not 0 < args.synthetic_pcm.stat().st_size <= 16000*2*30:
        parser.error("use a positive sample count and up to 30 seconds of synthetic PCM")
    with tempfile.TemporaryDirectory(prefix="miaotype-qa-") as tmp:
        benchmark(args, Path(tmp))

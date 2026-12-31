#!/usr/bin/env python3
"""Repeatable headless smoke test for MiaoType's ephemeral Tauri overlay binary.

Launches `overlay draft` with isolated temp XDG directories and synthetic JSON
frames over inherited stdin/stdout pipes:
1. Sends an `ExpandedDraftBar` synthetic frame.
2. Waits for `ready` on stdout (first presentation after layout measurement).
3. Sends `Hidden` to clear the surface.
4. Closes stdin and asserts clean exit code 0 within timeout.

Never touches real user config, real microphone, real clipboard, or real desktop.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import select
import subprocess
import sys
import tempfile
import time


DEFAULT_BIN = pathlib.Path(__file__).resolve().parent.parent / "apps/desktop/src-tauri/target/debug/miaotype-overlay"


def build_synthetic_draft_frame(seq: int) -> dict:
    return {
        "seq": seq,
        "snapshot": {
            "kind": "ExpandedDraftBar",
            "text": "合成草稿冒烟测试：请保留 50 秒超时设置，不要修改 prod。",
            "original_text": "合成草稿冒烟测试，超时五十秒，别改 prod",
            "showing_original": False,
            "risk_summaries": [],
            "pending_hint": None,
            "suggested_alias": None,
            "remaining_ttl_secs": 60,
            "editing": False,
            "delivery_attempts": 0,
            "capabilities": {
                "can_copy": True,
                "can_paste": False,
                "paste_blocked_reason": "冒烟测试不触发真实粘贴",
                "can_voice_edit": False,
                "voice_edit_blocked_reason": "冒烟测试无模型",
                "can_undo_voice_edit": False,
            },
        },
    }


def build_hidden_frame(seq: int) -> dict:
    return {
        "seq": seq,
        "snapshot": {
            "kind": "Hidden",
        },
    }


def write_frame(proc: subprocess.Popen[bytes], frame: dict) -> None:
    assert proc.stdin is not None
    payload = (json.dumps(frame, ensure_ascii=False) + "\n").encode("utf-8")
    proc.stdin.write(payload)
    proc.stdin.flush()


def wait_for_ready(proc: subprocess.Popen[bytes], timeout_secs: float) -> None:
    assert proc.stdout is not None
    fd = proc.stdout.fileno()
    deadline = time.monotonic() + timeout_secs
    buf = bytearray()
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            stderr_tail = ""
            if proc.stderr is not None:
                stderr_tail = proc.stderr.read().decode("utf-8", errors="replace").strip()
            raise RuntimeError(
                f"overlay exited prematurely with code {proc.returncode}"
                + (f": {stderr_tail}" if stderr_tail else "")
            )
        remaining = max(0.0, deadline - time.monotonic())
        readable, _, _ = select.select([fd], [], [], min(remaining, 0.2))
        if not readable:
            continue
        chunk = os.read(fd, 4096)
        if not chunk:
            raise RuntimeError("overlay closed stdout before emitting `ready`")
        buf.extend(chunk)
        while b"\n" in buf:
            line, _, rest = buf.partition(b"\n")
            buf = bytearray(rest)
            text = line.decode("utf-8", errors="replace").strip()
            if text == "ready":
                return

    raise TimeoutError(f"timed out after {timeout_secs:.1f}s waiting for `ready`")


def expect_visibility(pid: int, visible: bool) -> None:
    deadline = time.monotonic() + 4
    while time.monotonic() < deadline:
        result = subprocess.run(
            ["xdotool", "search", "--onlyvisible", "--all", "--pid", str(pid),
             "--name", "^MiaoType Draft$"],
            capture_output=True, timeout=2,
        )
        if result.returncode == int(not visible) and bool(result.stdout.strip()) == visible:
            return
        time.sleep(0.05)
    raise RuntimeError(f"expected visible={visible} for draft window")


def check_settings_size(binary: pathlib.Path, env: dict[str, str], timeout: float) -> None:
    """Verify the actual X11 size hints on the CI desktop at 100% scale."""
    with subprocess.Popen([str(binary)], env={**env, "LC_ALL": "C.UTF-8", "GDK_SCALE": "1"},
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as proc:
        try:
            window = subprocess.check_output(
                ["xdotool", "search", "--sync", "--onlyvisible", "--all", "--pid",
                 str(proc.pid), "--name", "^MiaoType Settings$"], timeout=timeout,
            ).splitlines()[0].decode()
            geometry = subprocess.check_output(
                ["xdotool", "getwindowgeometry", "--shell", window], text=True, timeout=3,
            ).splitlines()
            hints = subprocess.check_output(
                ["xprop", "-id", window, "WM_NORMAL_HINTS"], text=True, timeout=3,
                env={**env, "LC_ALL": "C"},
            )
            if not {"WIDTH=1000", "HEIGHT=760"}.issubset(geometry):
                raise RuntimeError(f"unexpected settings geometry: {geometry}")
            if "minimum size: 920 by 700" not in hints:
                raise RuntimeError(f"unexpected settings size hints: {hints}")
            print("ok: MiaoType Settings opened at 1000x760 with minimum 920x700")
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()


def run_smoke(binary: pathlib.Path, ready_timeout: float, exit_timeout: float,
              check_settings: bool = False) -> None:
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise FileNotFoundError(
            f"overlay binary not executable: {binary}\n"
            "Build it with: (cd apps/desktop/src-tauri && cargo build --bins --locked --features tauri/custom-protocol)"
        )

    with tempfile.TemporaryDirectory(prefix="miaotype-desktop-smoke-") as tmp_root:
        tmp = pathlib.Path(tmp_root)
        env = os.environ.copy()
        env.pop("WAYLAND_DISPLAY", None)
        env.pop("WAYLAND_SOCKET", None)
        env["GDK_BACKEND"] = "x11"
        env["HOME"] = str(tmp)
        for var, sub in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_CACHE_HOME", "cache"),
        ]:
            d = tmp / sub
            d.mkdir(parents=True, exist_ok=True)
            env[var] = str(d)
        env["MIAOTYPE_CONFIG"] = str(tmp / "config" / "miaotype" / "config.toml")
        env["MIAOTYPE_SOCKET"] = str(tmp / "nonexistent.sock")
        env["MIAOTYPE_DESKTOP_NO_MIC"] = "1"
        # Do not force sandbox bypass flags; rely on the host's Xvfb/D-Bus isolation.
        env.setdefault("LIBGL_ALWAYS_SOFTWARE", "1")

        if check_settings:
            check_settings_size(binary.with_name("miaotype-desktop"), env, ready_timeout)

        proc = subprocess.Popen(
            [str(binary), "draft"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
        )
        try:
            write_frame(proc, build_synthetic_draft_frame(1))
            wait_for_ready(proc, ready_timeout)
            expect_visibility(proc.pid, True)
            print("ok: draft first frame emitted `ready`")

            write_frame(proc, build_hidden_frame(2))
            expect_visibility(proc.pid, False)
            if proc.poll() is not None:
                raise RuntimeError(
                    f"overlay exited unexpectedly after Hidden frame (code {proc.returncode})"
                )
            print("ok: Hidden frame accepted while process stays alive")

            assert proc.stdin is not None
            proc.stdin.close()
            proc.stdin = None

            rc = proc.wait(timeout=exit_timeout)
            if rc != 0:
                stderr_tail = ""
                if proc.stderr is not None:
                    stderr_tail = proc.stderr.read().decode("utf-8", errors="replace").strip()
                raise RuntimeError(
                    f"overlay exited with non-zero code {rc}"
                    + (f": {stderr_tail}" if stderr_tail else "")
                )
            print("ok: overlay exited cleanly with code 0 after stdin EOF")
        except Exception:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=3)
            raise


def main() -> int:
    parser = argparse.ArgumentParser(description="Headless smoke test for MiaoType Tauri overlay.")
    parser.add_argument(
        "--bin",
        type=pathlib.Path,
        default=DEFAULT_BIN,
        help="Path to the compiled `miaotype-overlay` binary (default: apps/desktop/src-tauri/target/debug/miaotype-overlay).",
    )
    parser.add_argument(
        "--ready-timeout",
        type=float,
        default=15.0,
        help="Seconds to wait for `ready` after sending the initial draft frame.",
    )
    parser.add_argument(
        "--exit-timeout",
        type=float,
        default=10.0,
        help="Seconds to wait for clean exit after closing stdin.",
    )
    parser.add_argument(
        "--self-check",
        action="store_true",
        help="Validate synthetic JSON frame schema without launching a GUI process.",
    )
    parser.add_argument("--confirm-isolated-display", action="store_true")
    parser.add_argument("--check-settings", action="store_true",
                        help="Also verify settings geometry on a 1280x900 Xvfb desktop")
    args = parser.parse_args()

    if args.self_check:
        draft = build_synthetic_draft_frame(1)
        hidden = build_hidden_frame(2)
        assert draft["seq"] == 1 and draft["snapshot"]["kind"] == "ExpandedDraftBar"
        assert hidden["seq"] == 2 and hidden["snapshot"]["kind"] == "Hidden"
        print("ok: smoke script synthetic frames valid")
        return 0

    if not args.confirm_isolated_display or not os.environ.get("DISPLAY"):
        parser.error("use xvfb-run with --confirm-isolated-display")
    try:
        run_smoke(args.bin.resolve(), args.ready_timeout, args.exit_timeout, args.check_settings)
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

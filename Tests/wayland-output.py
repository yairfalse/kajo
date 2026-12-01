#!/usr/bin/env python3
"""Compare PTY output through compositor presentation in two isolated windows."""

import json
import os
from pathlib import Path
from queue import Empty, Queue
import re
import shutil
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time

SAMPLES = 20
WARMUP = 4
FONT = "Noto Sans Mono"
STAMP = struct.Struct("=Q")
OUTPUT_SOCKET = "KAJO_WAYLAND_OUTPUT_SOCKET"
SURFACE = re.compile(r"get_xdg_surface\(new id xdg_surface@(\d+), wl_surface@(\d+)")
TOPLEVEL = re.compile(r"xdg_surface@(\d+)\.get_toplevel\(")
CLOCK = re.compile(r"wp_presentation@\d+\.clock_id\((\d+)\)")
FEEDBACK = re.compile(r"wp_presentation@\d+\.feedback\(wl_surface@(\d+), new id wp_presentation_feedback@(\d+)\)")
ATTACH = re.compile(r"wl_surface@(\d+)\.attach\(wl_buffer@\d+")
COMMIT = re.compile(r"wl_surface@(\d+)\.commit\(\)")
PRESENTED = re.compile(r"wp_presentation_feedback@(\d+)\.presented\((\d+), (\d+), (\d+), (\d+),")
DISCARDED = re.compile(r"wp_presentation_feedback@(\d+)\.discarded\(\)")


def write_samples(path):
    if not os.isatty(1):
        raise RuntimeError("The workload needs a real PTY")
    with socket.socket(socket.AF_UNIX) as control:
        control.connect(path)
        while control.recv(1):
            sent = time.monotonic_ns()
            os.write(1, b"a")
            control.sendall(STAMP.pack(sent))


def watch_frames(stream, frames, clocks):
    surfaces, windows = {}, set()
    queued, submitted, attached = {}, {}, set()
    for raw in stream:
        observed = time.monotonic_ns()
        line = raw.replace("#", "@")
        if match := SURFACE.search(line):
            surfaces[match[1]] = match[2]
        elif match := TOPLEVEL.search(line):
            if match[1] in surfaces:
                windows.add(surfaces[match[1]])
        elif match := CLOCK.search(line):
            clocks.add(int(match[1]))
        elif match := FEEDBACK.search(line):
            if match[1] in windows:
                queued[match[1]] = match[2]
        elif match := ATTACH.search(line):
            if match[1] in windows:
                attached.add(match[1])
        elif match := COMMIT.search(line):
            surface = match[1]
            feedback = queued.pop(surface, None)
            if surface in attached:
                attached.remove(surface)
                if feedback is not None:
                    submitted[feedback] = observed
        elif match := PRESENTED.search(line):
            started = submitted.pop(match[1], None)
            if started is not None:
                seconds = (int(match[2]) << 32) + int(match[3])
                frames.put((started, seconds * 1_000_000_000 + int(match[4]), int(match[5])))
        elif match := DISCARDED.search(line):
            submitted.pop(match[1], None)


def wait_frame(frames, after):
    deadline = time.monotonic() + 2
    try:
        while True:
            frame = frames.get(timeout=max(0, deadline - time.monotonic()))
            if frame[0] >= after:
                return frame
            if time.monotonic() >= deadline:
                break
    except Empty:
        pass
    raise RuntimeError("No matching Wayland presentation. Keep the comparison window visible.")


def run(terminal, executable, directory):
    helper = Path(__file__).resolve()
    env = {
        **os.environ,
        OUTPUT_SOCKET: str(directory / "probe"),
        "GDK_BACKEND": "wayland",
        "WAYLAND_DEBUG": "client",
    }
    if terminal == "Kajo":
        (directory / "preferences.json").write_text(json.dumps({
            "version": 1,
            "terminal": {"font_family": FONT, "font_size": 13, "cursor": "bar"},
        }))
        env.update(KAJO_DATA_DIR=str(directory), SHELL=str(helper))
        args = [executable]
    else:
        args = [
            executable, "--gtk-single-instance=false", "--config-default-files=false",
            f"--font-family={FONT}", "--font-size=13", "--cursor-style=bar",
            "--cursor-style-blink=false", "--shell-integration=none", "-e", str(helper),
        ]
    with socket.socket(socket.AF_UNIX) as listener:
        listener.bind(env[OUTPUT_SOCKET])
        listener.listen(1)
        listener.settimeout(8)
        process = subprocess.Popen(
            args, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
        )
        frames, clocks = Queue(), set()
        reader = threading.Thread(target=watch_frames, args=(process.stderr, frames, clocks))
        reader.start()
        try:
            control, _ = listener.accept()
            with control:
                control.settimeout(2)
                with control.makefile("rb") as reports:
                    wait_frame(frames, 0)
                    if clocks != {time.CLOCK_MONOTONIC}:
                        raise RuntimeError(f"Expected a monotonic Wayland presentation clock, got {clocks}")
                    time.sleep(0.35)
                    samples = []
                    for index in range(WARMUP + SAMPLES):
                        control.sendall(b"x")
                        payload = reports.read(STAMP.size)
                        if len(payload) != STAMP.size:
                            raise RuntimeError("PTY sample writer stopped")
                        sent, = STAMP.unpack(payload)
                        submitted, presented, interval = wait_frame(frames, sent)
                        if index >= WARMUP:
                            samples.append(((submitted - sent) / 1e6, (presented - sent) / 1e6, interval))
                        time.sleep((39 + index * 13 % 47) / 1000)
                    return samples
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            reader.join()
            process.stderr.close()


def report(terminal, samples):
    refresh = {round(1e9 / interval) for _, _, interval in samples if interval}
    print(f"{terminal}, {len(samples)} samples, {sorted(refresh)} Hz")
    for label, values in [
        ("PTY write to observed buffer commit", [sample[0] for sample in samples]),
        ("PTY write to compositor presentation", [sample[1] for sample in samples]),
    ]:
        tail = statistics.quantiles(values, n=20, method="inclusive")[18]
        print(f"  {label}: {statistics.median(values):.2f} ms median, "
              f"{tail:.2f} ms p95, {max(values):.2f} ms max")


def compare(kajo, ghostty):
    executables = {"Kajo": kajo, "Ghostty": ghostty}
    measurements = {name: [] for name in executables}
    for order in [("Kajo", "Ghostty"), ("Ghostty", "Kajo")]:
        for name in order:
            executable = shutil.which(executables[name])
            if executable is None:
                raise RuntimeError(f"Cannot find {executables[name]}")
            print(f"Measuring {name} on Wayland…", flush=True)
            with tempfile.TemporaryDirectory(prefix="kajo-wayland-", dir="/tmp") as directory:
                measurements[name].extend(run(name, executable, Path(directory)))
    for name in measurements:
        report(name, measurements[name])


if __name__ == "__main__":
    try:
        if OUTPUT_SOCKET in os.environ:
            write_samples(os.environ[OUTPUT_SOCKET])
        elif len(sys.argv) == 3:
            compare(*sys.argv[1:])
        else:
            raise RuntimeError("Usage: wayland-output.py KAJO-DESKTOP GHOSTTY")
    except (OSError, RuntimeError) as error:
        raise SystemExit(f"Wayland output probe: {error}")

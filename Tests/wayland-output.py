#!/usr/bin/env python3
"""Compare PTY output through compositor presentation in two isolated windows."""

from bisect import bisect_left
from collections import deque
import errno
import json
import os
from pathlib import Path
import pty
from queue import Empty, Queue
import re
import select
import shutil
import signal
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
import tty

SAMPLES = 20
WARMUP = 4
FONT = "Noto Sans Mono"
STAMP = struct.Struct("=Q")
# Preferences choose only the shape. Blink redraws would add frames to a timing run.
STEADY_BAR = b"\x1b[6 q"
OUTPUT_SOCKET = "KAJO_WAYLAND_OUTPUT_SOCKET"
TYPING_SOCKET = "KAJO_WAYLAND_TYPING_SOCKET"
TYPING_SHELL = "KAJO_WAYLAND_TYPING_SHELL"
TIMING = struct.Struct("=cQ")
TYPING_SECONDS = 120
TYPING_EVENTS = 16_384
KEY_WRAP = 1 << 32
MODIFIERS = {29, 42, 54, 56, 58, 97, 100, 125, 126}
SURFACE = re.compile(r"get_xdg_surface\(new id xdg_surface@(\d+), wl_surface@(\d+)")
TOPLEVEL = re.compile(r"xdg_surface@(\d+)\.get_toplevel\(")
CLOCK = re.compile(r"wp_presentation@\d+\.clock_id\((\d+)\)")
FEEDBACK = re.compile(r"wp_presentation@\d+\.feedback\(wl_surface@(\d+), new id wp_presentation_feedback@(\d+)\)")
ATTACH = re.compile(r"wl_surface@(\d+)\.attach\(wl_buffer@\d+")
COMMIT = re.compile(r"wl_surface@(\d+)\.commit\(\)")
PRESENTED = re.compile(r"wp_presentation_feedback@(\d+)\.presented\((\d+), (\d+), (\d+), (\d+),")
DISCARDED = re.compile(r"wp_presentation_feedback@(\d+)\.discarded\(\)")
ENTER = re.compile(r"wl_keyboard@(\d+)\.enter\(\d+, wl_surface@(\d+)")
LEAVE = re.compile(r"wl_keyboard@(\d+)\.leave\(")
KEY = re.compile(r"wl_keyboard@(\d+)\.key\(\d+, (\d+), (\d+), 1\)")


def write_samples(path):
    if not os.isatty(1):
        raise RuntimeError("The workload needs a real PTY")
    os.write(1, STEADY_BAR)
    with socket.socket(socket.AF_UNIX) as control:
        control.connect(path)
        while control.recv(1):
            sent = time.monotonic_ns()
            os.write(1, b"a")
            control.sendall(STAMP.pack(sent))


def write_all(fd, data):
    remaining = memoryview(data)
    while remaining:
        remaining = remaining[os.write(fd, remaining):]


def relay_shell(path, shell):
    """Run the chosen shell on a real PTY and forward bytes without logging them."""
    original = termios.tcgetattr(0)
    os.write(1, STEADY_BAR)
    with socket.socket(socket.AF_UNIX) as control:
        control.connect(path)
        print("Kajo typing probe. Type here and exit the shell to finish.\r", flush=True)
        child, master = pty.fork()
        if child == 0:
            env = {**os.environ, "SHELL": shell}
            for name in (TYPING_SOCKET, TYPING_SHELL, "WAYLAND_DEBUG"):
                env.pop(name, None)
            os.execve(shell, [shell, "-i"], env)

        def resize(*_):
            termios.tcsetwinsize(master, termios.tcgetwinsize(0))

        signal.signal(signal.SIGWINCH, resize)
        try:
            tty.setraw(0)
            resize()
            polling = select.poll()
            for fd in (0, master):
                polling.register(fd, select.POLLIN)
            while True:
                for fd, _ in polling.poll():
                    try:
                        chunk = os.read(fd, 4096)
                    except OSError as error:
                        if fd != master or error.errno != errno.EIO:
                            raise
                        chunk = b""
                    if not chunk:
                        return
                    timestamp = time.monotonic_ns()
                    if fd == 0:
                        write_all(master, chunk)
                        kind = b"I"
                    else:
                        write_all(1, chunk)
                        kind = b"O"
                    control.sendall(TIMING.pack(kind, timestamp))
        finally:
            signal.signal(signal.SIGWINCH, signal.SIG_IGN)
            os.close(master)
            termios.tcsetattr(0, termios.TCSANOW, original)
            os.waitpid(child, 0)


def keyboard_timestamp(milliseconds, observed):
    observed_ms = observed // 1_000_000
    elapsed_ms = (observed_ms - milliseconds) % KEY_WRAP
    # The protocol leaves the key clock unspecified. Reject timestamps
    # that cannot be aligned to the local monotonic clock.
    if elapsed_ms <= 2_000:
        return (observed_ms - elapsed_ms) * 1_000_000
    return None


def watch_frames(stream, frames, clocks, keys=None):
    surfaces, windows = {}, set()
    queued, submitted, attached = {}, {}, set()
    focused = set()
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
        elif keys is not None:
            if match := ENTER.search(line):
                if match[2] in windows:
                    focused.add(match[1])
            elif match := LEAVE.search(line):
                focused.discard(match[1])
            elif match := KEY.search(line):
                if match[1] in focused and int(match[3]) not in MODIFIERS:
                    keys.append(keyboard_timestamp(int(match[2]), observed))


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


def stop_terminal(process, reader):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
    reader.join()
    process.stderr.close()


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
            stop_terminal(process, reader)


def first_before(sorted_times, start, end):
    index = bisect_left(sorted_times, start)
    if index < len(sorted_times) and sorted_times[index] < end:
        return index
    return None


def typing_samples(keys, inputs, outputs, frames):
    valid = sorted(key for key in keys if key is not None)
    frames = sorted(frames)
    commits = [frame[0] for frame in frames]
    samples = []
    for index, key in enumerate(valid):
        end = key + 2_000_000_000
        if index + 1 < len(valid):
            end = min(end, valid[index + 1])
        input_index = first_before(inputs, key, end)
        if input_index is None:
            continue
        received = inputs[input_index]
        output_index = first_before(outputs, received, end)
        if output_index is None:
            continue
        written = outputs[output_index]
        frame_index = first_before(commits, written, end)
        if frame_index is None:
            continue
        _, presented, _ = frames[frame_index]
        if written <= presented < key + 2_000_000_000:
            samples.append(((received - key) / 1e6, (written - received) / 1e6, (presented - written) / 1e6))
    return samples


def report_typing(keys, timings, frames):
    inputs = sorted(stamp for kind, stamp in timings if kind == b"I")
    outputs = sorted(stamp for kind, stamp in timings if kind == b"O")
    samples = typing_samples(keys, inputs, outputs, frames)
    print(f"Captured {len(keys)} keypresses, {len(inputs)} PTY input batches and {len(outputs)} output batches.")
    if None in keys:
        print(f"Could not align {keys.count(None)} keypresses to the monotonic clock.")
    if len(keys) == TYPING_EVENTS or len(timings) == TYPING_EVENTS:
        print("The capture reached its event limit. Results use the latest events.")
    if not samples:
        raise RuntimeError("No isolated keypresses matched a PTY response and presented frame.")
    print(f"Matched {len(samples)} keypresses to a response and a presented frame.")
    labels = ("Keypress to PTY input", "PTY input to child output", "Child output to presentation")
    for label, values in zip(labels, zip(*samples)):
        report_interval(label, values)
    report_interval("Keypress to presentation", [sum(sample) for sample in samples])


def probe_typing(executable):
    shell = os.environ.get("SHELL") or shutil.which("zsh") or "/bin/sh"
    if not Path(shell).is_absolute() or not os.access(shell, os.X_OK):
        raise RuntimeError("SHELL must name an absolute executable")
    with tempfile.TemporaryDirectory(prefix="kajo-typing-", dir="/tmp") as directory:
        profile = Path(directory)
        (profile / "preferences.json").write_text(json.dumps({
            "version": 1,
            "terminal": {"cursor": "bar"},
        }))
        helper = str(Path(__file__).resolve())
        env = {
            **os.environ,
            "KAJO_DATA_DIR": directory,
            "SHELL": helper,
            "GDK_BACKEND": "wayland",
            "WAYLAND_DEBUG": "client",
            TYPING_SOCKET: str(profile / "probe"),
            TYPING_SHELL: shell,
        }
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(env[TYPING_SOCKET])
            listener.listen(1)
            listener.settimeout(8)
            process = subprocess.Popen(
                [executable], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
            )
            frames, clocks = Queue(), set()
            keys, timings = (deque(maxlen=TYPING_EVENTS) for _ in range(2))
            reader = threading.Thread(target=watch_frames, args=(process.stderr, frames, clocks, keys))
            reader.start()
            try:
                control, _ = listener.accept()
                print("Type in the Kajo probe window. Exit its shell to finish, or wait two minutes.", flush=True)
                deadline = time.monotonic() + TYPING_SECONDS
                with control, control.makefile("rb") as reports:
                    while True:
                        remaining = deadline - time.monotonic()
                        if remaining <= 0:
                            break
                        control.settimeout(remaining)
                        try:
                            record = reports.read(TIMING.size)
                        except TimeoutError:
                            break
                        if not record:
                            break
                        if len(record) != TIMING.size:
                            raise RuntimeError("The PTY timing stream ended in the middle of a record")
                        timings.append(TIMING.unpack(record))
            finally:
                stop_terminal(process, reader)
            if clocks != {time.CLOCK_MONOTONIC}:
                raise RuntimeError(f"Expected a monotonic Wayland presentation clock, got {clocks}")
            presented = []
            while not frames.empty():
                presented.append(frames.get_nowait())
            report_typing(keys, timings, presented)


def report(terminal, samples):
    refresh = {round(1e9 / interval) for _, _, interval in samples if interval}
    print(f"{terminal}, {len(samples)} samples, {sorted(refresh)} Hz")
    for label, values in [
        ("PTY write to observed buffer commit", [sample[0] for sample in samples]),
        ("PTY write to compositor presentation", [sample[1] for sample in samples]),
    ]:
        report_interval(label, values)


def report_interval(label, values):
    tail = statistics.quantiles(values, n=20, method="inclusive")[18] if len(values) > 1 else values[0]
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
        if TYPING_SOCKET in os.environ:
            relay_shell(os.environ[TYPING_SOCKET], os.environ[TYPING_SHELL])
        elif OUTPUT_SOCKET in os.environ:
            write_samples(os.environ[OUTPUT_SOCKET])
        elif len(sys.argv) == 3 and sys.argv[1] == "--typing":
            probe_typing(sys.argv[2])
        elif len(sys.argv) == 3:
            compare(*sys.argv[1:])
        else:
            raise RuntimeError("Usage: wayland-output.py KAJO-DESKTOP GHOSTTY | --typing KAJO-DESKTOP")
    except (OSError, RuntimeError) as error:
        raise SystemExit(f"Wayland output probe: {error}")

#!/usr/bin/env python3
"""The boot-time helper of the QEMU sandbox backend (design 4.5, `qemu.rs`).

The image runs it as root at boot (see `qemu-install.sh`). It talks to the host over the virtio-serial port
`mm.relay`, using the relay frames of `relay.rs` (kind 1 byte | channel 4 | length 4, big-endian | payload):

  1. sends `hello` (Data on channel 99) and reads the run: the spec, the helper `guest.py`, the three folders as tar
     and the task's standard input, each as Data frames on its own channel ended by a Close, then Close on 99;
  2. unpacks the folders, writes the spec, and runs `guest.py` with the port as its standard input and output, so the
     rest of the run is the same relay session as the WSL backend's;
  3. when the task has ended, sends the three folders back as tar (same channels, each ended by a Close) and a final
     Close on 99, then powers the machine off.

The machine has no network device, no host share and a throw-away disk (`-snapshot`). Standard library only.
"""
import io
import os
import struct
import subprocess
import sys
import tarfile

PORT = "/dev/virtio-ports/mm.relay"
MAX_PAYLOAD = 64 * 1024
DATA, CLOSE = 2, 3
CH_CONTROL, CH_SPEC, CH_GUEST = 99, 100, 105
CH_FOLDERS = {101: "/work", 102: "/scratch", 103: "/output"}
CH_STDIN = 104
RUN = "/var/mm-run"


def read_exact(fd, n):
    buf = b""
    while len(buf) < n:
        chunk = os.read(fd, n - len(buf))
        if not chunk:
            return None
        buf += chunk
    return buf


def send(fd, kind, chan, data=b""):
    os.write(fd, struct.pack(">BII", kind, chan, len(data)) + data)


def send_stream(fd, chan, data):
    for start in range(0, len(data), MAX_PAYLOAD):
        send(fd, DATA, chan, data[start:start + MAX_PAYLOAD])
    send(fd, CLOSE, chan)


def poweroff():
    subprocess.run(["systemctl", "poweroff", "--force"], check=False)
    os._exit(0)


def receive(fd):
    streams = {}
    while True:
        head = read_exact(fd, 9)
        if head is None:
            poweroff()
        kind, chan, length = struct.unpack(">BII", head)
        if length > MAX_PAYLOAD:
            poweroff()
        data = read_exact(fd, length) if length else b""
        if kind == DATA:
            streams.setdefault(chan, bytearray()).extend(data)
        elif kind == CLOSE:
            if chan == CH_CONTROL:
                return streams
        else:
            poweroff()


def unpack(data, dest):
    if not hasattr(tarfile, "data_filter"):
        raise OSError("this Python cannot extract tar safely")
    with tarfile.open(fileobj=io.BytesIO(bytes(data))) as tar:
        tar.extractall(dest, filter="data")


def pack(src):
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w") as tar:
        tar.add(src, arcname=".")
    return out.getvalue()


def main():
    if os.geteuid() != 0:
        sys.exit(1)
    fd = os.open(PORT, os.O_RDWR)
    send(fd, DATA, CH_CONTROL, b"hello")
    streams = receive(fd)
    os.makedirs(RUN, exist_ok=True)
    os.makedirs("/opt/mm", exist_ok=True)
    try:
        for chan, folder in CH_FOLDERS.items():
            os.makedirs(folder, exist_ok=True)
            unpack(streams.get(chan, b""), folder)
        for chan, path in ((CH_SPEC, RUN + "/spec.json"), (CH_GUEST, "/opt/mm/guest.py"), (CH_STDIN, RUN + "/stdin")):
            if chan in streams:
                with open(path, "wb") as f:
                    f.write(bytes(streams[chan]))
    except (OSError, tarfile.TarError):
        poweroff()
    code = subprocess.call(["python3", "/opt/mm/guest.py"], stdin=fd, stdout=fd)
    if code == 0:
        # An end that was refused, or killed, returns nothing: the host takes no files from it.
        for chan, folder in CH_FOLDERS.items():
            send_stream(fd, chan, pack(folder))
    send(fd, CLOSE, CH_CONTROL)
    poweroff()


if __name__ == "__main__":
    main()

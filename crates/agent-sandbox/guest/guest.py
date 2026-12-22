#!/usr/bin/env python3
"""The guest helper of the WSL2 sandbox backend (design 4.5, `wsl.rs`).

It runs as root inside a throw-away distro, started as `unshare --net python3 /opt/mm/guest.py`, so the whole guest has
no network interface but loopback. Standard input and output are not the task's: they carry the relay frames of
`relay.rs` (kind 1 byte | channel 4 | length 4, big-endian | payload). The helper

  1. reads the run description from /var/mm-run/spec.json,
  2. brings loopback up and unmounts everything that is backed by the host,
  3. sets the memory, process and CPU caps in a cgroup,
  4. starts the task as the unprivileged user `mm` with exactly the environment the spec names,
  5. relays the guest-local listener (when the run has a route) and the task's output over the frames.

If any step cannot be made, nothing runs: the task is not started and the helper exits 126.
Standard library only.
"""
import fcntl
import json
import os
import pwd
import socket
import struct
import subprocess
import sys
import threading

SPEC = "/var/mm-run/spec.json"
STDIN_FILE = "/var/mm-run/stdin"
CGROUP = "/sys/fs/cgroup/mm-run"
FOLDERS = ("/work", "/scratch", "/output")
MAX_PAYLOAD = 64 * 1024
OPEN, DATA, CLOSE, STDOUT, STDERR, EXIT, READY = 1, 2, 3, 4, 5, 6, 7
HOST_MOUNT_TYPES = ("9p", "drvfs", "virtiofs")

out_lock = threading.Lock()
wire = sys.stdout.buffer
wire_in = sys.stdin.buffer


def send(kind, chan, data=b""):
    for start in range(0, max(len(data), 1), MAX_PAYLOAD):
        part = data[start:start + MAX_PAYLOAD]
        with out_lock:
            wire.write(struct.pack(">BII", kind, chan, len(part)) + part)
            wire.flush()


def read_exact(stream, n):
    buf = b""
    while len(buf) < n:
        chunk = stream.read(n - len(buf))
        if not chunk:
            return None
        buf += chunk
    return buf


def refuse(why):
    send(STDERR, 0, ("guest: " + why + "; the program was not run\n").encode())
    send(EXIT, 0, struct.pack(">i", 126))
    sys.exit(126)


def loopback_up():
    SIOCGIFFLAGS, SIOCSIFFLAGS, IFF_UP = 0x8913, 0x8914, 0x1
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        req = struct.pack("16sH14s", b"lo", 0, b"")
        flags = struct.unpack("16sH14s", fcntl.ioctl(s, SIOCGIFFLAGS, req))[1]
        fcntl.ioctl(s, SIOCSIFFLAGS, struct.pack("16sH14s", b"lo", flags | IFF_UP, b""))
    finally:
        s.close()


def host_mounts():
    found = []
    with open("/proc/mounts") as f:
        for line in f:
            parts = line.split()
            if len(parts) >= 3 and (parts[1].startswith("/mnt/") or parts[1].startswith("/usr/lib/wsl")
                                    or parts[2] in HOST_MOUNT_TYPES):
                found.append(parts[1])
    return found


def unmount_host():
    for mount in sorted(host_mounts(), reverse=True):
        subprocess.run(["umount", "-l", mount], stderr=subprocess.DEVNULL)
    left = host_mounts()
    if left:
        refuse("host mounts still present: " + ",".join(left))


def only_loopback():
    if sorted(os.listdir("/sys/class/net")) != ["lo"]:
        refuse("a network interface other than loopback is present")


def cgroup(limits):
    try:
        os.makedirs(CGROUP, exist_ok=True)
        with open("/sys/fs/cgroup/cgroup.subtree_control", "w") as f:
            f.write("+memory +pids +cpu")
    except OSError:
        pass  # already delegated, or the write below says what is missing
    caps = {
        "memory.max": str(limits["memory_bytes"]),
        "memory.swap.max": "0",
        "pids.max": str(limits["max_processes"]),
        "cpu.max": "%d 100000" % (limits["cpu_percent"] * 1000),
    }
    try:
        for name, value in caps.items():
            with open(os.path.join(CGROUP, name), "w") as f:
                f.write(value)
    except OSError as e:
        refuse("cannot set the limits (%s)" % e)


def relay_listener(port, stop):
    """Connections to 127.0.0.1:port become channels; frames from the host feed them."""
    server = socket.socket()
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("127.0.0.1", port))
    server.listen(16)
    conns = {}
    lock = threading.Lock()

    def pump(chan, conn):
        try:
            while True:
                data = conn.recv(MAX_PAYLOAD)
                if not data:
                    break
                send(DATA, chan, data)
        except OSError:
            pass
        send(CLOSE, chan)

    def accept():
        chan = 0
        while not stop.is_set():
            try:
                conn, _ = server.accept()
            except OSError:
                return
            chan += 1
            with lock:
                conns[chan] = conn
            send(OPEN, chan)
            threading.Thread(target=pump, args=(chan, conn), daemon=True).start()

    def inbound():
        while True:
            head = read_exact(wire_in, 9)
            if head is None:
                os._exit(125)  # the host went away: nothing is left to serve, and the task goes with the VM
            kind, chan, length = struct.unpack(">BII", head)
            data = read_exact(wire_in, length) if length else b""
            with lock:
                conn = conns.get(chan)
            if conn is None:
                continue
            try:
                if kind == DATA:
                    conn.sendall(data)
                elif kind == CLOSE:
                    conn.shutdown(socket.SHUT_RDWR)
                    with lock:
                        conns.pop(chan, None)
            except OSError:
                pass

    threading.Thread(target=accept, daemon=True).start()
    threading.Thread(target=inbound, daemon=True).start()


def host_gone():
    while wire_in.read(4096):
        pass
    os._exit(125)


def pump_stream(stream, kind):
    while True:
        data = stream.read1(MAX_PAYLOAD) if hasattr(stream, "read1") else stream.read(MAX_PAYLOAD)
        if not data:
            return
        send(kind, 0, data)


def main():
    if os.geteuid() != 0:
        refuse("not started as root")
    with open(SPEC) as f:
        spec = json.load(f)
    try:
        loopback_up()
    except OSError as e:
        refuse("cannot bring loopback up (%s)" % e)
    only_loopback()
    unmount_host()
    cgroup(spec["limits"])
    try:
        user = pwd.getpwnam(spec["user"])
    except KeyError:
        refuse("no user " + spec["user"])
    for folder in FOLDERS:
        subprocess.run(["chown", "-R", "%d:%d" % (user.pw_uid, user.pw_gid), folder], check=False)

    stop = threading.Event()
    route = spec.get("relay_port")
    if route:
        try:
            relay_listener(route, stop)
        except OSError as e:
            refuse("cannot listen for the relay (%s)" % e)
    else:
        # No route: the host sends nothing, and a closed pipe still ends the guest.
        threading.Thread(target=host_gone, daemon=True).start()

    def confine():
        os.setsid()
        with open(os.path.join(CGROUP, "cgroup.procs"), "w") as f:
            f.write("0")
        os.setgroups([])
        os.setgid(user.pw_gid)
        os.setuid(user.pw_uid)
        import ctypes
        if ctypes.CDLL(None, use_errno=True).prctl(38, 1, 0, 0, 0) != 0:  # PR_SET_NO_NEW_PRIVS
            raise OSError("no_new_privs")

    stdin = open(STDIN_FILE, "rb") if spec.get("stdin") else subprocess.DEVNULL
    try:
        task = subprocess.Popen(spec["argv"], env=spec["env"], cwd="/work", stdin=stdin, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, preexec_fn=confine, close_fds=True)
    except (OSError, subprocess.SubprocessError) as e:
        refuse("cannot start the program (%s)" % e)
    send(READY, 0)
    pumps = [threading.Thread(target=pump_stream, args=(task.stdout, STDOUT)),
             threading.Thread(target=pump_stream, args=(task.stderr, STDERR))]
    for t in pumps:
        t.start()
    code = task.wait()
    for t in pumps:
        t.join()
    stop.set()
    send(EXIT, 0, struct.pack(">i", code))
    os._exit(0)


if __name__ == "__main__":
    main()

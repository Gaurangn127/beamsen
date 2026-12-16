"""Embedded Linux helper. Run isolated with pkexec, with the GUI holding stdin open."""

import ipaddress
import json
import os
import re
import select
import signal
import subprocess
import sys
import time

PRIVATE = tuple(map(ipaddress.IPv4Network, ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")))
stopping = False


def tool(name):
    for directory in ("/usr/sbin/", "/usr/bin/"):
        if os.access(directory + name, os.X_OK):
            return directory + name
    raise FileNotFoundError(name)


def command(*args):
    return subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True,
                          env={"PATH": "/usr/sbin:/usr/bin", "LC_ALL": "C"}, timeout=8)


def lan(host):
    # Match the address in the QR code, not the first NIC or a guessed /24.
    result = command(tool("ip"), "-j", "-4", "addr", "show", "up")
    matches = []
    for nic in json.loads(result.stdout):
        # iproute2 may emit an empty object for a filtered-out, down interface.
        name = nic.get("ifname", "")
        if "BROADCAST" not in nic.get("flags", []) or not re.fullmatch(r"[a-zA-Z0-9_.-]{1,15}", name):
            continue
        for addr in nic.get("addr_info", []):
            if addr["local"] != host or addr["scope"] != "global":
                continue
            net = ipaddress.IPv4Interface((host, addr["prefixlen"])).network
            if net.prefixlen < 31 and any(net.subnet_of(p) for p in PRIVATE):
                matches.append((name, str(net)))
    return matches[0] if len(matches) == 1 else None


def stop(*_):
    # Don't interrupt an in-flight iptables update or its cleanup.
    global stopping
    stopping = True


def closed(timeout=0):
    if stopping:
        return True
    readable, _, _ = select.select([0], [], [], timeout)
    return stopping or bool(readable)


def serve(host, port):
    if not 1024 <= port <= 65535 or closed():
        return 10  # Stream already stopped while the authentication dialog was up.
    status = command(tool("ufw"), "status")
    if status.returncode:
        return 13
    if not status.stdout.startswith(b"Status: active\n"):
        return 11
    scope = lan(host)
    if not scope:
        return 12
    name, network = scope
    iptables = tool("iptables")
    # Append after existing user rules. Never modify UFW's persistent configuration.
    rule = ("ufw-user-input", "-i", name, "-s", network, "-d", host, "-p", "tcp",
            "--dport", str(port), "-m", "comment", "--comment",
            "Beamsen-" + os.urandom(12).hex(), "-j", "ACCEPT")

    def change(action):
        return command(iptables, "-w", "3", action, *rule).returncode

    if closed():
        return 10
    try:
        if change("-A") != 0:
            return 13
        print(network, flush=True)
        # EOF covers stop, normal exit, and unexpected death of the GUI.
        while not closed(5):
            if lan(host) != scope or change("-C") != 0:
                return 14
        return 0
    finally:
        for _ in range(3):
            try:
                if change("-D") == 0 or change("-C") == 1:
                    break
            except (OSError, subprocess.TimeoutExpired):
                pass
            time.sleep(0.25)
        else:
            raise SystemExit(15)


if __name__ == "__main__":
    for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(sig, stop)
    try:
        sys.exit(serve(str(ipaddress.IPv4Address(sys.argv[1])), int(sys.argv[2])))
    except (OSError, ValueError, KeyError, subprocess.SubprocessError):
        sys.exit(16)

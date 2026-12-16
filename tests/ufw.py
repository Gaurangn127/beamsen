"""Exercise the embedded helper without authentication or touching a firewall."""

import importlib.util
import json
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("helper", Path(__file__).parents[1] / "src/ufw.py")
helper = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helper)

HOST = "192.168.23.42"


class FirewallTest(unittest.TestCase):
    def setUp(self):
        self.changes = []
        self.devices = [{}, {
            "ifname": "wifi0", "flags": ["BROADCAST", "UP"],
            "addr_info": [{"local": HOST, "prefixlen": 23, "scope": "global"}]
        }]
        self.active = True
        mocks = patch.multiple(helper, command=self.command, tool=str)
        mocks.start()
        self.addCleanup(mocks.stop)

    def command(self, *args):
        if args[0] == "ufw":
            out = b"Status: active\n" if self.active else b"Status: inactive\n"
        elif args[0] == "ip":
            out = json.dumps(self.devices).encode()
        else:
            self.assertEqual(args[0], "iptables")
            self.changes.append(args[3:])
            out = b""
        return subprocess.CompletedProcess(args, 0, out)

    def test_scope_and_cleanup_on_gui_exit(self):
        with patch.object(helper, "closed", side_effect=[False, False, True]):
            self.assertEqual(helper.serve(HOST, 9172), 0)
        add, remove = self.changes
        self.assertEqual(add[:11], ("-A", "ufw-user-input", "-i", "wifi0",
                                     "-s", "192.168.22.0/23", "-d", HOST,
                                     "-p", "tcp", "--dport"))
        self.assertEqual(add[11], "9172")
        self.assertTrue(add[add.index("--comment") + 1].startswith("Beamsen-"))
        self.assertEqual(remove, ("-D", *add[1:]))

    def test_no_change_when_closed_inactive_or_unmatched(self):
        with patch.object(helper, "closed", side_effect=[False, True]):
            self.assertEqual(helper.serve(HOST, 9172), 10)
        with patch.object(helper, "closed", return_value=False):
            self.assertEqual(helper.serve("192.168.23.43", 9172), 12)
            self.devices[1]["addr_info"][0]["prefixlen"] = 8  # extends outside private range
            self.assertEqual(helper.serve(HOST, 9172), 12)
            self.active = False
            self.assertEqual(helper.serve(HOST, 9172), 11)
        self.assertEqual(self.changes, [])

    def test_network_change_removes_the_original_rule(self):
        with patch.object(helper, "closed", return_value=False), patch.object(
            helper, "lan", side_effect=[("wifi0", "192.168.22.0/23"), None]
        ):
            self.assertEqual(helper.serve(HOST, 8080), 14)
        add, remove = self.changes
        self.assertEqual(remove, ("-D", *add[1:]))


if __name__ == "__main__":
    unittest.main()

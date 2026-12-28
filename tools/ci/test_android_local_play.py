"""Run the Android invite policy on a JVM and check the shell capability boundary."""

from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
MAIN = ROOT / "mobile/shells/android/app/src/main"
JAVA = MAIN / "java/com/stasislang"


class AndroidLocalPlayTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which("javac") and shutil.which("java"), "requires JDK")
    def test_host_addresses_are_private_sorted_and_deduplicated(self):
        source = """
package com.stasislang.shell;
import java.net.InetAddress;
import java.util.ArrayList;
import java.util.Arrays;
public final class HostProbe {
    public static void main(String[] args) throws Exception {
        LocalHostAddresses host = new LocalHostAddresses();
        for (String address : new String[] {"127.0.0.1", "0.0.0.0", "169.254.10.2", "8.8.8.8",
                "172.15.0.1", "172.32.1.1", "224.0.0.1", "::1", "fd00::1"}) {
            host.add("excluded", InetAddress.getByName(address));
        }
        assert host.choices.isEmpty();
        host.add("wlan0", InetAddress.getByName("192.168.1.2"));
        assert host.choices.firstKey() == 0xC0A80102;
        host.add("wlan1", InetAddress.getByName("192.168.1.2"));
        assert host.choices.size() == 1;
        host.add("wlan0", InetAddress.getByName("10.0.2.16"));
        host.add("eth0", InetAddress.getByName("10.0.2.15"));
        host.add("vpn1", InetAddress.getByName("172.16.0.1"));
        host.add("vpn0", InetAddress.getByName("172.16.0.1"));
        assert new ArrayList<>(host.choices.keySet()).equals(Arrays.asList(
                0x0A00020F, 0x0A000210, 0xAC100001, 0xC0A80102));
        assert new ArrayList<>(host.choices.values()).equals(Arrays.asList(
                "10.0.2.15 (eth0)", "10.0.2.16 (wlan0)", "172.16.0.1 (vpn0)", "192.168.1.2 (wlan0)"));
    }
}
"""
        with tempfile.TemporaryDirectory() as directory:
            probe = Path(directory) / "HostProbe.java"
            probe.write_text(source, encoding="utf-8")
            subprocess.run(
                ["javac", "-d", directory, JAVA / "shell/LocalHostAddresses.java", probe],
                check=True, timeout=30,
            )
            subprocess.run(
                ["java", "-ea", "-cp", directory, "com.stasislang.shell.HostProbe"],
                check=True, timeout=30,
            )

    @unittest.skipUnless(shutil.which("javac") and shutil.which("java"), "requires JDK")
    def test_invite_endpoint_binding(self):
        source = """
package com.stasislang.shell;
public final class InviteProbe {
    public static void main(String[] args) {
        String key = "0A".repeat(32);
        String host = "http://192.168.1.2:5000/";
        String invite = host + "#secret=" + key;
        assert invite.equals(LocalInvite.validate(null, " " + invite + "\\n"));
        assert invite.equals(LocalInvite.validate(host, key));
        assert invite.equals(LocalInvite.validate(host, invite));
        assert LocalInvite.validate(null, key) == null;
        assert LocalInvite.validate("http://192.168.1.3:5000/", invite) == null;
        assert LocalInvite.validate("http://192.168.1.2:5001/", invite) == null;
        assert LocalInvite.validate(host, key.substring(1)) == null;
        assert LocalInvite.validate(host, key.substring(1) + "x") == null;
        assert LocalInvite.validate(host, invite + "&debug=1") == null;
        assert LocalInvite.validate(null, invite.replace("http:", "https:")) == null;
        for (String addr : new String[] {"10.0.0.1:1", "172.16.0.1:65535", "172.31.2.3:80"}) {
            assert LocalInvite.port("http://" + addr + "/") > 0;
        }
        for (String addr : new String[] {"172.15.1.1:80", "172.32.1.1:80", "8.8.8.8:80",
                "127.0.0.1:80", "169.254.2.4:80", "10.1.2.3:0", "10.1.2.3:65536",
                "10.1.2.3:001", "10.1.02.3:99", "10.1.2.256:80", "evil@10.1.2.3:80",
                "host.local:5000", "10.1.2.3:80/path", "10.1.2.3:80?data"}) {
            assert LocalInvite.validate(null, "http://" + addr + "/#secret=" + key) == null : addr;
        }
    }
}
"""
        with tempfile.TemporaryDirectory() as directory:
            probe = Path(directory) / "InviteProbe.java"
            probe.write_text(source, encoding="utf-8")
            subprocess.run(
                ["javac", "-d", directory, JAVA / "shell/LocalInvite.java", probe],
                check=True, timeout=30,
            )
            subprocess.run(
                ["java", "-ea", "-cp", directory, "com.stasislang.shell.InviteProbe"],
                check=True, timeout=30,
            )

    def test_local_play_is_dual_only_and_invites_are_private(self):
        activity = (JAVA / "game/MainActivity.java").read_text(encoding="utf-8")
        picker = (JAVA / "shell/LocalPlay.java").read_text(encoding="utf-8")
        bridge = (MAIN / "cpp/stasis_android_assets.c").read_text(encoding="utf-8")
        self.assertIn("STASIS_NETWORK_ENABLED && STASIS_NETWORK_CLIENT_ENABLED", activity)
        self.assertIn("trusted = STASIS_NETWORK_CLIENT_ENABLED && !STASIS_NETWORK_ENABLED", activity)
        self.assertIn("NetworkJoinPolicy.acceptsComponent", activity)
        self.assertIn("if (localPlay != null) localPlay.pause()", activity)
        self.assertIn("stasis_mobile_lan_request(role, url", bridge)
        self.assertIn("MainActivity::nativeRequestLocalHost", activity)
        self.assertIn("stasis_mobile_lan_request_host((uint32_t)bind_ipv4)", bridge)
        self.assertIn("item == 0 && hostPort == 0", picker)
        self.assertIn("startHost(addresses.choices.firstKey())", picker)
        self.assertIn("startHost(ips[index])", picker)
        self.assertIn('"onLocalPlayEvent", "(IILjava/lang/String;)V"', bridge)
        self.assertIn('"_stasis._tcp"', picker)
        self.assertIn("info.setPort(hostPort)", picker)
        self.assertNotIn("setAttribute(", picker)
        self.assertNotIn("Log.", picker)
        self.assertIn("FLAG_SECURE", picker)
        self.assertIn("EXTRA_IS_SENSITIVE", picker)
        self.assertIn("LocalInvite.validate(endpoint,", picker)
        self.assertIn("nsd.stopServiceDiscovery", picker)
        self.assertIn("nsd.unregisterService", picker)


if __name__ == "__main__":
    unittest.main()

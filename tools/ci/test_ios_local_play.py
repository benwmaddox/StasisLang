"""Exercise the actual iOS shell guards and, on macOS, UIKit and invite parsing."""

from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
IOS = ROOT / "mobile/shells/ios"
SOURCE = IOS / "StasisMobile/stasis_ios_network.m"
HOST = "-DSTASIS_NETWORK_ENABLED=1"
CLIENT = "-DSTASIS_NETWORK_CLIENT_ENABLED=1"
ROLES = [(), (HOST,), (CLIENT,), (HOST, CLIENT)]


class LocalPlayTests(unittest.TestCase):
    def compiler(self):
        clang = shutil.which("clang") or shutil.which("cc")
        if not clang and Path("C:/Program Files/LLVM/bin/clang.exe").is_file():
            clang = "C:/Program Files/LLVM/bin/clang.exe"
        if not clang:
            self.skipTest("C compiler not installed")
        return clang

    def test_native_secret_and_lifecycle_boundaries(self):
        text = SOURCE.read_text(encoding="utf-8")
        for forbidden in ("NSLog", "printf", "NSUserDefaults", "setTXTRecordData:",
                          "dictionaryFromTXTRecordData:", "generalPasteboard.string"):
            self.assertNotIn(forbidden, text)
        for expected in ("UIPasteboardOptionLocalOnly:@YES", "UIPasteboardOptionExpirationDate",
                         "field.secureTextEntry = YES", "UIApplicationDidEnterBackgroundNotification",
                         "UIApplicationDidBecomeActiveNotification", "[self.publisher stop]",
                         "[self.browser stop]", "[self.resolver stop]", "stasis_mobile_lan_request("):
            self.assertIn(expected, text)
        self.assertIn('@"_stasis._tcp."', text)
        self.assertIn("name:self.serviceName port:self.hostPort", text)
        self.assertIn("NSUUID.UUID.UUIDString", text)
        project = (IOS / "StasisMobile.xcodeproj/project.pbxproj").read_text(encoding="utf-8")
        self.assertRegex(project, r'stasis_ios_network\.m in Sources .*COMPILER_FLAGS = "-fobjc-arc"')

    def test_role_boundaries(self):
        clang = self.compiler()
        body = "\n".join(line for line in SOURCE.read_text(encoding="utf-8").splitlines()
                         if not line.startswith(("#import", "#include")))
        for flags in ROLES:
            with self.subTest(flags=flags):
                output = subprocess.run([clang, "-E", "-P", "-x", "c", *flags, "-"],
                                        input=body, encoding="utf-8", capture_output=True, check=True).stdout
                self.assertEqual("stasis_mobile_network_present_join_url" in output, flags == (HOST,))
                self.assertEqual("stasis_mobile_lan_present" in output, CLIENT in flags)
                self.assertEqual("stasis_mobile_lan_result" in output, CLIENT in flags)
                self.assertEqual("searchForServicesOfType:" in output, CLIENT in flags)
                self.assertEqual("request:STASIS_LAN_HOST" in output, len(flags) == 2)
                self.assertEqual("getifaddrs(" in output, len(flags) == 2)
                self.assertEqual("stasis_mobile_lan_request_host(" in output, len(flags) == 2)
                if len(flags) == 2:
                    self.assertIn("if (self.role == STASIS_LAN_HOST) [self request:STASIS_LAN_HOST invite:nil]", output)
                    self.assertIn("[self hostAt:addresses.firstObject.unsignedIntValue]", output)
                    self.assertIn("[self hostAt:address]", output)
                self.assertEqual("[self.publisher publish]" in output, len(flags) == 2)
                if not flags:
                    self.assertFalse(output.strip())

    def test_native_wire_format(self):
        """Exercise the exact invite parser even on machines without UIKit."""
        clang = self.compiler()
        source = SOURCE.read_text(encoding="utf-8")
        parser = source[source.index("static int stasis_private_address"):
                        source.index("static NSString *stasis_invite")]
        host_filter = source[source.index("static uint32_t stasis_host_ipv4"):
                             source.index("static NSArray<NSNumber *> *stasis_host_addresses")]
        fixture = r"""
#ifdef _WIN32
#include <winsock2.h>
#include <ws2tcpip.h>
#ifndef IFF_RUNNING
#define IFF_RUNNING 0x40
#endif
struct ifaddrs { struct sockaddr *ifa_addr; unsigned ifa_flags; };
#else
#include <arpa/inet.h>
#include <ifaddrs.h>
#include <net/if.h>
#endif
#include <assert.h>
#include <stdint.h>
#include <string.h>
""" + parser + host_filter + r"""
#define KEY "0123456789abcdefABCDEF0123456789" "0123456789abcdefABCDEF0123456789"
#define URL(host) "http://" host "/#secret=" KEY
#define CHECK(url, endpoint) stasis_valid_invite(url, sizeof(url) - 1, endpoint)
int main(void) {
    struct sockaddr_in local = {0};
    local.sin_family = AF_INET;
    local.sin_addr.s_addr = htonl(0xc0a80102u);
    struct ifaddrs entry = {0};
    entry.ifa_addr = (struct sockaddr *)&local;
    entry.ifa_flags = IFF_UP | IFF_RUNNING;
    assert(stasis_host_ipv4(&entry) == 0xc0a80102u);
    entry.ifa_flags |= IFF_LOOPBACK;
    assert(!stasis_host_ipv4(&entry));
    entry.ifa_flags = IFF_UP;
    assert(!stasis_host_ipv4(&entry));
    entry.ifa_flags = IFF_RUNNING;
    assert(!stasis_host_ipv4(&entry));
    entry.ifa_flags |= IFF_UP;
    local.sin_addr.s_addr = htonl(0x08080808u);
    assert(!stasis_host_ipv4(&entry));
    local.sin_addr.s_addr = htonl(0x0a000001u);
    local.sin_family = AF_INET6;
    assert(!stasis_host_ipv4(&entry));
    entry.ifa_addr = NULL;
    assert(!stasis_host_ipv4(&entry));
    assert(CHECK(URL("10.0.0.1:1"), NULL));
    assert(CHECK(URL("172.16.1.1:65535"), NULL));
    assert(CHECK(URL("172.31.0.1:443"), NULL));
    assert(CHECK(URL("192.168.1.2:32000"), "192.168.1.2:32000"));
    assert(!CHECK(URL("192.168.1.2:32000"), "192.168.1.2:32"));
    assert(!CHECK(URL("192.168.1.2:32000"), "192.168.1.3:32000"));
    assert(!CHECK(URL("127.0.0.1:9"), NULL));
    assert(!CHECK(URL("172.32.0.1:9"), NULL));
    assert(!CHECK(URL("172.15.0.1:9"), NULL));
    assert(!CHECK(URL("8.8.8.8:9"), NULL));
    assert(!CHECK(URL("10.0.0.1:0"), NULL));
    assert(!CHECK(URL("10.0.0.1:01"), NULL));
    assert(!CHECK(URL("10.0.0.1:65536"), NULL));
    assert(!CHECK(URL("10.0.0.1:90000000000000000000"), NULL));
    assert(!CHECK(URL("name:9"), NULL));
    assert(!CHECK(URL("user@10.0.0.1:9"), NULL));
    assert(!CHECK(URL("10.0.0.1:9?"), NULL));
    assert(!CHECK(URL("10.0.0.1:9") "\0suffix", NULL));
    assert(!CHECK(URL("10.0.0.1:9") "a", NULL));
    assert(!CHECK("http://10.0.0.1:9/#secret=A", NULL));
    char invalid[] = URL("10.0.0.1:9");
    invalid[sizeof(invalid) - 2] = 'z';
    assert(!CHECK(invalid, NULL));
    return 0;
}
"""
        with tempfile.TemporaryDirectory() as folder:
            exe = Path(folder) / ("verify.exe" if sys.platform == "win32" else "verify")
            source_file = Path(folder) / "verify.c"
            source_file.write_text(fixture, encoding="utf-8")
            libs = ["-lws2_32"] if sys.platform == "win32" else []
            subprocess.run([clang, str(source_file), "-o", str(exe), *libs], check=True, cwd=folder)
            subprocess.run([str(exe)], check=True, cwd=folder)

    @unittest.skipUnless(sys.platform == "darwin", "requires the iOS SDK")
    def test_apple_sdk_builds_all_roles(self):
        sdk = subprocess.check_output(["xcrun", "--sdk", "iphoneos", "--show-sdk-path"], text=True).strip()
        for flags in ROLES:
            with self.subTest(flags=flags):
                subprocess.run(["xcrun", "--sdk", "iphoneos", "clang", "-isysroot", sdk,
                                "-target", "arm64-apple-ios15.0", "-fobjc-arc", "-fsyntax-only",
                                "-I", str(ROOT / "runtime"), *flags, str(SOURCE)], check=True)

    @unittest.skipUnless(sys.platform == "darwin", "requires Apple Foundation")
    def test_native_invite_validation(self):
        source = SOURCE.read_text(encoding="utf-8")
        parser = source[source.index("static int stasis_private_address"):
                        source.index("static NSString *const StasisService")]
        addresses = source[source.index("static uint32_t stasis_host_ipv4"):
                           source.index("#endif", source.index("static uint32_t stasis_host_ipv4"))]
        fixture = r"""
#import <Foundation/Foundation.h>
#import <arpa/inet.h>
#import <netinet/in.h>
#import <ifaddrs.h>
#import <net/if.h>
#include <assert.h>
#include <string.h>
""" + parser + addresses + r"""
int main(void) {
    @autoreleasepool {
        assert(stasis_host_addresses(NULL).count == 0);
        struct sockaddr_in ips[3] = {0};
        struct ifaddrs list[3] = {0};
        for (int i = 0; i < 3; ++i) {
            ips[i].sin_family = AF_INET;
            ips[i].sin_addr.s_addr = htonl(i == 1 ? 0x0a000002u : 0xc0a80102u);
            list[i].ifa_flags = IFF_UP | IFF_RUNNING;
            list[i].ifa_addr = (struct sockaddr *)&ips[i];
            if (i) list[i-1].ifa_next = &list[i];
        }
        NSArray<NSNumber *> *found = stasis_host_addresses(list);
        assert(found.count == 2);
        assert(found[0].unsignedIntValue == 0x0a000002u);
        assert(found[1].unsignedIntValue == 0xc0a80102u);
        assert(stasis_host_addresses(&list[2]).count == 1);
        NSString *secret = [@"aB01" stringByPaddingToLength:64 withString:@"aB01" startingAtIndex:0];
        NSString *endpoint = @"192.168.1.2:32000";
        NSString *valid = [@"http://192.168.1.2:32000/#secret=" stringByAppendingString:secret];
        assert([stasis_invite(valid, nil) isEqualToString:valid]);
        assert([stasis_invite(secret, endpoint) isEqualToString:valid]);
        assert([stasis_invite(valid, endpoint) isEqualToString:valid]);
        assert(!stasis_invite(secret, nil));
        assert(!stasis_invite(valid, @"192.168.1.2:32001"));
        assert(!stasis_invite(valid, @"192.168.1.3:32000"));
        assert(!stasis_invite([valid substringToIndex:valid.length - 1], nil));
        assert(!stasis_invite([valid stringByAppendingString:@"0"], nil));
        assert(!stasis_invite([secret stringByReplacingOccurrencesOfString:@"a" withString:@"x"], endpoint));
        for (NSString *address in @[@"10.0.0.1:1", @"172.16.1.2:65535", @"172.31.1.2:80"]) {
            assert(stasis_invite(secret, address));
        }
        for (NSString *address in @[@"127.0.0.1:9", @"172.32.1.1:9", @"172.15.1.1:9", @"10.0.0.1:0",
                                    @"10.0.0.1:65536", @"10.0.0.1:01", @"invalid:9", @"8.8.8.8:9",
                                    @"user@10.0.0.1:9", @"10.0.0.1:9/path", @"10.0.0.1:9?q=1"]) {
            assert(!stasis_invite(secret, address));
        }
    }
}
"""
        with tempfile.TemporaryDirectory() as folder:
            exe = Path(folder) / "verify"
            subprocess.run(["xcrun", "clang", "-x", "objective-c", "-fobjc-arc",
                            "-framework", "Foundation", "-o", str(exe), "-"],
                           input=fixture, text=True, check=True)
            subprocess.run([str(exe)], check=True)


if __name__ == "__main__":
    unittest.main()

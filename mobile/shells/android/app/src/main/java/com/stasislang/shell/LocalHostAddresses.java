package com.stasislang.shell;

import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.net.SocketException;
import java.util.Enumeration;
import java.util.SortedMap;
import java.util.TreeMap;

/** One choice per private IPv4 address, in unsigned network-byte order. */
final class LocalHostAddresses {
    final SortedMap<Integer, String> choices = new TreeMap<>(Integer::compareUnsigned);

    void add(String name, InetAddress address) {
        if (!(address instanceof Inet4Address) || !address.isSiteLocalAddress()) return;
        int ip = 0;
        for (byte octet : address.getAddress()) ip = (ip << 8) | (octet & 255);
        String label = address.getHostAddress() + " (" + name + ")";
        // If two interfaces expose one address, use a stable representative.
        String previous = choices.get(ip);
        if (previous == null || label.compareTo(previous) < 0) choices.put(ip, label);
    }

    static LocalHostAddresses available() throws SocketException {
        LocalHostAddresses result = new LocalHostAddresses();
        Enumeration<NetworkInterface> interfaces = NetworkInterface.getNetworkInterfaces();
        while (interfaces != null && interfaces.hasMoreElements()) {
            NetworkInterface network = interfaces.nextElement();
            if (!network.isUp() || network.isLoopback()) continue;
            for (Enumeration<InetAddress> addresses = network.getInetAddresses();
                    addresses.hasMoreElements();) {
                result.add(network.getName(), addresses.nextElement());
            }
        }
        return result;
    }
}

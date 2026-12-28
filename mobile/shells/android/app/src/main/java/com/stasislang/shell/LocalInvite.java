package com.stasislang.shell;

import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** Canonical IPv4 join cards emitted by Stasis mobile hosts. No DNS resolution. */
final class LocalInvite {
    private static final Pattern ENDPOINT = Pattern.compile(
            "http://((?:[0-9]{1,3}\\.){3}[0-9]{1,3}):([1-9][0-9]{0,4})/");
    private static final Pattern SECRET = Pattern.compile("[0-9a-fA-F]{64}");

    private LocalInvite() {}

    static int port(String endpoint) {
        Matcher match = ENDPOINT.matcher(endpoint);
        if (!match.matches()) return 0;
        String[] octets = match.group(1).split("\\.");
        for (String part : octets) {
            if ((part.length() > 1 && part.startsWith("0")) || Integer.parseInt(part) > 255) {
                return 0;
            }
        }
        int first = Integer.parseInt(octets[0]);
        int second = Integer.parseInt(octets[1]);
        if (!(first == 10 || (first == 172 && second >= 16 && second <= 31)
                || (first == 192 && second == 168))) return 0;
        int port = Integer.parseInt(match.group(2));
        return port <= 65535 ? port : 0;
    }

    static String validate(String selected, String value) {
        String input = value.trim();
        if (selected != null && SECRET.matcher(input).matches()) {
            input = selected + "#secret=" + input;
        }
        int split = input.indexOf("#secret=");
        if (split < 0 || !SECRET.matcher(input.substring(split + 8)).matches()) return null;
        String endpoint = input.substring(0, split);
        if ((selected != null && !selected.equals(endpoint)) || port(endpoint) == 0) return null;
        return input;
    }
}

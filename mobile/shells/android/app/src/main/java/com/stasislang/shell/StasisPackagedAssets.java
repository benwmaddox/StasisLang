package com.stasislang.shell;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;

/**
 * Verifies the release asset tree where it ships, inside the installed package.
 * The native runtime reads the same files from there; nothing is extracted. Every
 * manifest entry is hashed once per install and the result is remembered in a
 * marker of a few hundred bytes.
 */
public final class StasisPackagedAssets {
    public static final String MARKER_SCHEMA = "stasis.android.packaged-assets";
    public static final int MARKER_VERSION = 1;
    public static final String MARKER_NAME = ".stasis_packaged_assets.v1";
    public static final int MAX_MANIFEST_BYTES = 1024 * 1024;
    public static final int MAX_MANIFEST_ASSETS = 4096;
    public static final long MAX_ASSET_BYTES = 128L * 1024L * 1024L;
    public static final long MAX_TOTAL_ASSET_BYTES = 150L * 1024L * 1024L;
    public static final int MAX_DIAGNOSTIC_BYTES = 384;
    private static final int MAX_DIAGNOSTIC_CODE_BYTES = 64;
    private static final int MAX_DIAGNOSTIC_PATH_BYTES = 160;
    private static final int MAX_MARKER_BYTES = 4096;

    /** Stable IT-022 failure identifiers shared by Java, native, and seam logs. */
    public static final String ERROR_MALFORMED_MANIFEST = "malformed_manifest";
    public static final String ERROR_MISSING_ASSET = "missing_asset";
    public static final String ERROR_TAMPERED_ASSET = "tampered_asset";
    public static final String ERROR_TRAVERSAL_PATH = "traversal_path";
    public static final String ERROR_DUPLICATE_ASSET = "duplicate_asset";
    public static final String ERROR_OVERSIZED_ASSET = "oversized_asset";

    private static final String PACKAGED_ROOT = "stasis_game";
    private static final String MANIFEST_PATH = "assets/manifest.json";
    /** Matches STASIS_ASSET_PACKAGE_PREFIX in the native runtime. */
    private static final String PACKAGE_PREFIX = "apk:";

    /* Names earlier releases extracted into the files directory. */
    private static final String[] EXTRACTION_LEFTOVERS = {
            ".stasis_game.staging", ".stasis_game.previous", ".stasis_game.previous.2"
    };
    private static final String[] EXTRACTED_ROOT_ENTRIES = {
            ".stasis_asset_cache.v1", "assets", "stasis_provenance.json",
            "stasis_asset_base.marker", "network_guest.bundle"
    };

    public interface AssetSource {
        InputStream open(String path) throws IOException;
    }

    /** A bounded, machine-readable preparation failure with a stable asset path. */
    public static final class VerificationException extends IOException {
        private final String code;
        private final String path;

        VerificationException(String code, String path, String detail, Throwable cause) {
            super(formatDiagnostic(code, path, detail), cause);
            this.code = code;
            this.path = path;
        }

        public String getCode() {
            return code;
        }

        public String getPath() {
            return path;
        }

        public String getDiagnostic() {
            return getMessage();
        }
    }

    private static String formatDiagnostic(String code, String path, String detail) {
        String safeCode = code == null || code.isEmpty() ? "unknown" : code;
        String safePath = path == null || path.isEmpty() ? MANIFEST_PATH : path;
        String safeDetail = detail == null || detail.isEmpty() ? "rejected" : detail;
        String boundedCode = truncateUtf8(safeCode, MAX_DIAGNOSTIC_CODE_BYTES);
        String boundedPath = truncateUtf8(safePath, MAX_DIAGNOSTIC_PATH_BYTES);
        int grammarBytes = "code= path= detail=".getBytes(StandardCharsets.UTF_8).length;
        int detailBudget = Math.max(0, MAX_DIAGNOSTIC_BYTES - grammarBytes
                - boundedCode.getBytes(StandardCharsets.UTF_8).length
                - boundedPath.getBytes(StandardCharsets.UTF_8).length);
        String boundedDetail = truncateUtf8(safeDetail, detailBudget);
        return "code=" + boundedCode + " path=" + boundedPath + " detail=" + boundedDetail;
    }

    /** Keep externally forwarded diagnostics bounded without dropping the field grammar. */
    public static String boundDiagnostic(String diagnostic) {
        if (diagnostic == null || diagnostic.getBytes(StandardCharsets.UTF_8).length
                <= MAX_DIAGNOSTIC_BYTES) {
            return diagnostic;
        }
        int pathMarker = diagnostic.indexOf(" path=");
        int detailMarker = pathMarker < 0 ? -1 : diagnostic.indexOf(" detail=", pathMarker);
        if (diagnostic.startsWith("code=") && pathMarker >= 0 && detailMarker >= 0) {
            return formatDiagnostic(
                    diagnostic.substring("code=".length(), pathMarker),
                    diagnostic.substring(pathMarker + " path=".length(), detailMarker),
                    diagnostic.substring(detailMarker + " detail=".length()));
        }
        return truncateUtf8(diagnostic, MAX_DIAGNOSTIC_BYTES);
    }

    private static String truncateUtf8(String value, int maxBytes) {
        if (maxBytes <= 0 || value.isEmpty()) return "";
        StringBuilder bounded = new StringBuilder();
        int usedBytes = 0;
        for (int index = 0; index < value.length();) {
            int codePoint = value.codePointAt(index);
            String character = new String(Character.toChars(codePoint));
            int characterBytes = character.getBytes(StandardCharsets.UTF_8).length;
            if (usedBytes + characterBytes > maxBytes) break;
            bounded.append(character);
            usedBytes += characterBytes;
            index += Character.charCount(codePoint);
        }
        return bounded.toString();
    }

    private static VerificationException verificationFailure(
            String code, String path, String detail) {
        return new VerificationException(code, path, detail, null);
    }

    private static VerificationException verificationFailure(
            String code, String path, String detail, Throwable cause) {
        return new VerificationException(code, path, detail, cause);
    }

    public static final class Result {
        private final boolean reused;
        private final long readBytes;
        private final String manifestSha256;
        private final List<String> assetPaths;

        private Result(boolean reused, long readBytes, String manifestSha256,
                List<String> assetPaths) {
            this.reused = reused;
            this.readBytes = readBytes;
            this.manifestSha256 = manifestSha256;
            this.assetPaths = assetPaths;
        }

        /** The native asset root for a base directory inside the packaged tree. */
        public String getAssetRoot(String base) {
            String root = PACKAGE_PREFIX + PACKAGED_ROOT;
            return base.equals(".") ? root : root + "/" + base;
        }

        /** True when this install was already verified by an earlier launch. */
        public boolean isReused() {
            return reused;
        }

        public long getReadBytes() {
            return readBytes;
        }

        /** SHA-256 of the packaged manifest. */
        public String getManifestSha256() {
            return manifestSha256;
        }

        public List<String> getAssetPaths() {
            return assetPaths;
        }
    }

    private final AssetSource source;
    private final File filesDir;
    private final String packageName;
    private final String releaseIdentity;
    private final long maxAssetBytes;
    private long readBytes;

    public StasisPackagedAssets(AssetSource source, File filesDir, String packageName,
            String releaseIdentity) {
        this(source, filesDir, packageName, releaseIdentity, MAX_ASSET_BYTES);
    }

    /** Test-only bound override; production callers always use MAX_ASSET_BYTES. */
    public StasisPackagedAssets(AssetSource source, File filesDir, String packageName,
            String releaseIdentity, long maxAssetBytes) {
        if (source == null || filesDir == null || packageName == null || releaseIdentity == null
                || maxAssetBytes <= 0) {
            throw new IllegalArgumentException("packaged asset arguments must be non-null");
        }
        this.source = source;
        this.filesDir = filesDir;
        this.packageName = packageName;
        this.releaseIdentity = releaseIdentity;
        this.maxAssetBytes = maxAssetBytes;
    }

    public Result prepare() throws IOException {
        readBytes = 0;
        removeExtractedAssets();
        byte[] manifestBytes;
        Manifest manifest;
        try {
            manifestBytes = readPackagedManifest();
            manifest = Manifest.parse(manifestBytes);
        } catch (VerificationException error) {
            throw error;
        } catch (IOException error) {
            throw verificationFailure(ERROR_MALFORMED_MANIFEST, MANIFEST_PATH,
                    error.getMessage(), error);
        }
        String manifestHash = sha256(manifestBytes);
        List<String> paths = new ArrayList<>();
        for (AssetEntry entry : manifest.assets) paths.add(entry.path);
        byte[] expected = markerBytes(manifestHash);
        File marker = new File(filesDir, MARKER_NAME);
        boolean reused = markerMatches(marker, expected);
        if (!reused) {
            verifyAssets(manifest);
            writeMarker(marker, expected);
        }
        return new Result(reused, readBytes, manifestHash,
                Collections.unmodifiableList(paths));
    }

    /*
     * The runtime opens package files through SDL, which looks in the files
     * directory first. An extracted copy left by an earlier release would hide
     * the new files, so a copy that cannot be removed stops startup.
     */
    private void removeExtractedAssets() throws IOException {
        for (String name : EXTRACTION_LEFTOVERS) {
            try {
                deleteTree(new File(filesDir, name));
            } catch (IOException ignored) {
                // Never read by the runtime; a later launch retries.
            }
        }
        File root = new File(filesDir, PACKAGED_ROOT);
        for (String name : EXTRACTED_ROOT_ENTRIES) {
            if (new File(root, name).exists()) {
                deleteTree(root);
                return;
            }
        }
    }

    private byte[] readPackagedManifest() throws IOException {
        try (InputStream input = source.open(PACKAGED_ROOT + "/" + MANIFEST_PATH)) {
            ByteArrayOutputStream output = new ByteArrayOutputStream(16 * 1024);
            byte[] buffer = new byte[16 * 1024];
            int count;
            while ((count = input.read(buffer)) != -1) {
                if (output.size() + count > MAX_MANIFEST_BYTES) {
                    throw new IOException("bounded asset read exceeded its limit");
                }
                readBytes += count;
                output.write(buffer, 0, count);
            }
            return output.toByteArray();
        }
    }

    private void verifyAssets(Manifest manifest) throws IOException {
        long totalBytes = 0;
        byte[] buffer = new byte[16 * 1024];
        for (AssetEntry entry : manifest.assets) {
            MessageDigest digest = newDigest();
            long length = 0;
            try (InputStream input = source.open(PACKAGED_ROOT + "/" + entry.path)) {
                int count;
                while ((count = input.read(buffer)) != -1) {
                    length += count;
                    totalBytes += count;
                    readBytes += count;
                    if (length > maxAssetBytes) {
                        throw verificationFailure(ERROR_OVERSIZED_ASSET, entry.path,
                                "asset exceeds the per-file byte limit", null);
                    }
                    if (totalBytes > MAX_TOTAL_ASSET_BYTES) {
                        throw verificationFailure(ERROR_OVERSIZED_ASSET, entry.path,
                                "assets exceed the total byte limit", null);
                    }
                    digest.update(buffer, 0, count);
                }
            } catch (VerificationException error) {
                throw error;
            } catch (IOException error) {
                throw verificationFailure(ERROR_MISSING_ASSET, entry.path,
                        error.getMessage(), error);
            }
            if (!entry.sha256.equals(hex(digest.digest()))) {
                throw verificationFailure(ERROR_TAMPERED_ASSET, entry.path,
                        "asset hash does not match the manifest", null);
            }
        }
    }

    private byte[] markerBytes(String manifestHash) {
        return ("schema=" + MARKER_SCHEMA + "\n"
                + "version=" + MARKER_VERSION + "\n"
                + "package_name=" + packageName + "\n"
                + "release_identity=" + releaseIdentity + "\n"
                + "max_asset_bytes=" + maxAssetBytes + "\n"
                + "manifest_sha256=" + manifestHash + "\n").getBytes(StandardCharsets.UTF_8);
    }

    private static boolean markerMatches(File marker, byte[] expected) {
        if (!marker.isFile() || marker.length() != expected.length
                || expected.length > MAX_MARKER_BYTES) {
            return false;
        }
        try (FileInputStream input = new FileInputStream(marker)) {
            byte[] actual = new byte[expected.length];
            int total = 0;
            while (total < actual.length) {
                int count = input.read(actual, total, actual.length - total);
                if (count < 0) return false;
                total += count;
            }
            return MessageDigest.isEqual(actual, expected);
        } catch (IOException error) {
            return false;
        }
    }

    private void writeMarker(File marker, byte[] bytes) throws IOException {
        if (!filesDir.isDirectory() && !filesDir.mkdirs()) {
            throw new IOException("unable to create " + filesDir);
        }
        File staged = new File(filesDir, MARKER_NAME + ".tmp");
        try (FileOutputStream output = new FileOutputStream(staged)) {
            output.write(bytes);
            output.getFD().sync();
        }
        if (marker.exists() && !marker.delete()) throw new IOException("unable to replace " + marker);
        if (!staged.renameTo(marker)) throw new IOException("unable to publish " + marker);
    }

    private static void deleteTree(File path) throws IOException {
        if (!path.exists()) return;
        File[] children = path.listFiles();
        if (children != null) {
            for (File child : children) deleteTree(child);
        }
        if (!path.delete()) throw new IOException("unable to remove " + path);
    }

    private static MessageDigest newDigest() throws IOException {
        try {
            return MessageDigest.getInstance("SHA-256");
        } catch (NoSuchAlgorithmException error) {
            throw new IOException("SHA-256 is unavailable", error);
        }
    }

    private static String sha256(byte[] bytes) throws IOException {
        try {
            return hex(MessageDigest.getInstance("SHA-256").digest(bytes));
        } catch (NoSuchAlgorithmException error) {
            throw new IOException("SHA-256 is unavailable", error);
        }
    }

    private static String hex(byte[] bytes) {
        StringBuilder result = new StringBuilder(bytes.length * 2);
        for (byte value : bytes) {
            int unsigned = value & 0xff;
            if (unsigned < 16) result.append('0');
            result.append(Integer.toHexString(unsigned));
        }
        return result.toString();
    }

    private static boolean isSafeAssetPath(String path) {
        if (path == null || !path.startsWith("assets/") || path.endsWith("/")
                || path.indexOf('\\') >= 0 || path.indexOf('\0') >= 0 || path.contains("//")
                || path.contains("/../") || path.endsWith("/..") || path.contains("/./")
                || path.endsWith("/.")) {
            return false;
        }
        for (int index = 0; index < path.length(); index++) {
            if (path.charAt(index) < 0x20 || path.charAt(index) == 0x7f) return false;
        }
        return true;
    }

    private static final class AssetEntry {
        final String path;
        final String sha256;

        AssetEntry(String path, String sha256) {
            this.path = path;
            this.sha256 = sha256;
        }
    }

    private static final class Manifest {
        final List<AssetEntry> assets;

        private Manifest(List<AssetEntry> assets) {
            this.assets = assets;
        }

        static Manifest parse(byte[] bytes) throws IOException {
            Object value = new JsonParser(new String(bytes, StandardCharsets.UTF_8)).parse();
            if (!(value instanceof Map)) {
                throw verificationFailure(ERROR_MALFORMED_MANIFEST, MANIFEST_PATH,
                        "manifest is not an object");
            }
            Map<?, ?> object = (Map<?, ?>) value;
            if (!(object.get("schema") instanceof String)
                    || !"stasis-assets".equals(object.get("schema"))) {
                throw verificationFailure(ERROR_MALFORMED_MANIFEST, MANIFEST_PATH,
                        "unsupported manifest schema");
            }
            Object version = object.get("version");
            if (!(version instanceof Long)
                    || (((Long) version).longValue() != 1L && ((Long) version).longValue() != 2L)) {
                throw verificationFailure(ERROR_MALFORMED_MANIFEST, MANIFEST_PATH,
                        "unsupported manifest version");
            }
            Object rawAssets = object.get("assets");
            if (!(rawAssets instanceof List) || ((List<?>) rawAssets).size() > MAX_MANIFEST_ASSETS) {
                throw verificationFailure(ERROR_OVERSIZED_ASSET, MANIFEST_PATH,
                        "manifest exceeds the entry limit");
            }
            Set<String> ids = new HashSet<>();
            Set<String> paths = new HashSet<>();
            List<AssetEntry> assets = new ArrayList<>();
            for (Object raw : (List<?>) rawAssets) {
                if (!(raw instanceof Map)) {
                    throw verificationFailure(ERROR_MALFORMED_MANIFEST, MANIFEST_PATH,
                            "manifest entry is not an object");
                }
                Map<?, ?> entry = (Map<?, ?>) raw;
                Object id = entry.get("id");
                Object path = entry.get("path");
                Object hash = entry.get("content_sha256");
                if (!(id instanceof String) || ((String) id).isEmpty()) {
                    throw verificationFailure(ERROR_MALFORMED_MANIFEST, MANIFEST_PATH,
                            "manifest entry id is invalid");
                }
                if (!(path instanceof String)) {
                    throw verificationFailure(ERROR_MALFORMED_MANIFEST, MANIFEST_PATH,
                            "manifest entry path is invalid");
                }
                if (!isSafeAssetPath((String) path)) {
                    throw verificationFailure(ERROR_TRAVERSAL_PATH, (String) path,
                            "manifest entry path is outside the assets directory");
                }
                if (!paths.add((String) path)) {
                    throw verificationFailure(ERROR_DUPLICATE_ASSET, (String) path,
                            "manifest entry path is duplicated");
                }
                if (!ids.add((String) id)) {
                    throw verificationFailure(ERROR_DUPLICATE_ASSET, (String) path,
                            "manifest entry id is duplicated");
                }
                if (!(hash instanceof String) || !((String) hash).matches("[0-9a-f]{64}")) {
                    throw verificationFailure(ERROR_MALFORMED_MANIFEST, (String) path,
                            "manifest entry hash is invalid");
                }
                assets.add(new AssetEntry((String) path, (String) hash));
            }
            return new Manifest(assets);
        }
    }

    private static final class JsonParser {
        private final String text;
        private int index;

        JsonParser(String text) {
            this.text = text;
        }

        Object parse() throws IOException {
            Object value = value(0);
            whitespace();
            if (index != text.length()) throw error("trailing JSON");
            return value;
        }

        private Object value(int depth) throws IOException {
            if (depth > 32) throw error("JSON nesting limit exceeded");
            whitespace();
            if (index >= text.length()) throw error("unexpected end of JSON");
            char current = text.charAt(index);
            if (current == '{') return object(depth + 1);
            if (current == '[') return array(depth + 1);
            if (current == '"') return string();
            if (text.startsWith("true", index)) { index += 4; return Boolean.TRUE; }
            if (text.startsWith("false", index)) { index += 5; return Boolean.FALSE; }
            if (text.startsWith("null", index)) { index += 4; return null; }
            return number();
        }

        private Map<String, Object> object(int depth) throws IOException {
            Map<String, Object> result = new HashMap<>();
            index++;
            whitespace();
            if (take('}')) return result;
            while (true) {
                whitespace();
                if (index >= text.length() || text.charAt(index) != '"') {
                    throw error("object key is not a string");
                }
                String key = string();
                whitespace();
                require(':');
                if (result.containsKey(key)) throw error("duplicate JSON object key");
                result.put(key, value(depth));
                whitespace();
                if (take('}')) return result;
                require(',');
            }
        }

        private List<Object> array(int depth) throws IOException {
            List<Object> result = new ArrayList<>();
            index++;
            whitespace();
            if (take(']')) return result;
            while (true) {
                result.add(value(depth));
                whitespace();
                if (take(']')) return result;
                require(',');
            }
        }

        private String string() throws IOException {
            require('"');
            StringBuilder result = new StringBuilder();
            while (index < text.length()) {
                char current = text.charAt(index++);
                if (current == '"') return result.toString();
                if (current == '\\') {
                    if (index >= text.length()) throw error("unterminated escape");
                    char escaped = text.charAt(index++);
                    switch (escaped) {
                        case '"': case '\\': case '/': result.append(escaped); break;
                        case 'b': result.append('\b'); break;
                        case 'f': result.append('\f'); break;
                        case 'n': result.append('\n'); break;
                        case 'r': result.append('\r'); break;
                        case 't': result.append('\t'); break;
                        case 'u':
                            String digits = hexDigits(4);
                            try {
                                result.append((char)Integer.parseInt(digits, 16));
                            } catch (NumberFormatException error) {
                                throw error("invalid JSON unicode escape");
                            }
                            break;
                        default: throw error("invalid JSON escape");
                    }
                } else {
                    if (current < 0x20) throw error("control character in JSON string");
                    result.append(current);
                }
            }
            throw error("unterminated JSON string");
        }

        private String hexDigits(int count) throws IOException {
            if (index + count > text.length()) throw error("short JSON unicode escape");
            String result = text.substring(index, index + count);
            index += count;
            return result;
        }

        private Number number() throws IOException {
            int start = index;
            while (index < text.length() && "-+0123456789.eE".indexOf(text.charAt(index)) >= 0) {
                index++;
            }
            try {
                String value = text.substring(start, index);
                if (!value.matches("-?(0|[1-9][0-9]*)(\\.[0-9]+)?([eE][+-]?[0-9]+)?")) {
                    throw new NumberFormatException();
                }
                if (value.indexOf('.') >= 0 || value.indexOf('e') >= 0
                        || value.indexOf('E') >= 0) {
                    return Double.valueOf(value);
                }
                return Long.valueOf(value);
            } catch (Exception parseError) {
                throw error("invalid JSON number");
            }
        }

        private void whitespace() {
            while (index < text.length() && Character.isWhitespace(text.charAt(index))) index++;
        }

        private boolean take(char expected) {
            if (index < text.length() && text.charAt(index) == expected) { index++; return true; }
            return false;
        }

        private void require(char expected) throws IOException {
            if (!take(expected)) throw error("expected '" + expected + "'");
        }

        private IOException error(String message) {
            return new IOException(message + " at byte " + index);
        }
    }
}

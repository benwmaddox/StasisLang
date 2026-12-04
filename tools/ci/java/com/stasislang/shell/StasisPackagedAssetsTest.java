package com.stasislang.shell;

import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;

public final class StasisPackagedAssetsTest {
    private static final String PACKAGE = "com.example.packaged";
    private static final String RELEASE = "7:1.0:100";

    public static void main(String[] args) throws Exception {
        Path temp = Files.createTempDirectory("stasis-packaged-assets-test");
        try {
            Path packaged = temp.resolve("packaged");
            Path files = temp.resolve("files");
            Files.createDirectories(packaged.resolve("stasis_game/assets"));
            Path token = packaged.resolve("stasis_game/assets/token.txt");
            Files.write(token, bytes("original"));
            writeManifest(packaged, "token.txt");
            CountingSource source = new CountingSource(packaged.toFile());

            StasisPackagedAssets.Result first = assets(source, files, RELEASE).prepare();
            check(!first.isReused(), "first launch of an install verifies");
            check(source.openCount == 2, "verification reads the manifest and every entry");
            check(first.getManifestSha256().matches("[0-9a-f]{64}"), "manifest identity");
            check(first.getAssetPaths().size() == 1
                    && first.getAssetPaths().get(0).equals("assets/token.txt"), "asset paths");
            check(first.getAssetRoot(".").equals("apk:stasis_game"), "package asset root");
            check(first.getAssetRoot("game").equals("apk:stasis_game/game"), "nested asset base");
            check(!Files.exists(files.resolve("stasis_game")), "nothing is extracted");
            String[] written = files.toFile().list();
            check(written.length == 1 && written[0].equals(StasisPackagedAssets.MARKER_NAME),
                    "only the marker is written");
            check(Files.size(files.resolve(StasisPackagedAssets.MARKER_NAME)) < 512,
                    "marker stays small");

            source.reset();
            StasisPackagedAssets.Result again = assets(source, files, RELEASE).prepare();
            check(again.isReused(), "later launches trust the verified install");
            check(source.openCount == 1, "later launches read only the manifest");
            check(again.getAssetPaths().equals(first.getAssetPaths()), "paths survive reuse");

            check(!assets(source, files, "7:1.0:200").prepare().isReused(),
                    "a reinstall verifies again");
            Files.write(files.resolve(StasisPackagedAssets.MARKER_NAME), bytes("corrupt"));
            check(!assets(source, files, RELEASE).prepare().isReused(),
                    "a corrupt marker verifies again");

            // What an extracting release leaves behind would hide the packaged files.
            Path save = files.resolve("my_game/park.ascii");
            Files.createDirectories(save.getParent());
            Files.write(save, bytes("save"));
            for (String leftover : new String[] {".stasis_game.staging",
                    ".stasis_game.previous", ".stasis_game.previous.2", "stasis_game"}) {
                Files.createDirectories(files.resolve(leftover + "/assets"));
                Files.write(files.resolve(leftover + "/assets/token.txt"), bytes("stale"));
            }
            Files.write(files.resolve("stasis_game/.stasis_asset_cache.v1"), bytes("old"));
            assets(source, files, RELEASE).prepare();
            for (String leftover : new String[] {".stasis_game.staging",
                    ".stasis_game.previous", ".stasis_game.previous.2", "stasis_game"}) {
                check(!Files.exists(files.resolve(leftover)), leftover + " is removed");
            }
            check(Files.exists(save), "saves are kept");

            Path unrelated = files.resolve("stasis_game/high_score.i32");
            Files.createDirectories(unrelated.getParent());
            Files.write(unrelated, bytes("12"));
            assets(source, files, RELEASE).prepare();
            check(Files.exists(unrelated), "a storage folder with that name is kept");

            Files.write(token, bytes("tampered"));
            expectFailure(assets(source, temp.resolve("tampered"), RELEASE),
                    StasisPackagedAssets.ERROR_TAMPERED_ASSET, "assets/token.txt");
            check(!Files.exists(temp.resolve("tampered/" + StasisPackagedAssets.MARKER_NAME)),
                    "a rejected package is never marked verified");

            Files.delete(token);
            expectFailure(assets(source, temp.resolve("missing"), RELEASE),
                    StasisPackagedAssets.ERROR_MISSING_ASSET, "assets/token.txt");

            Files.write(token, bytes("original"));
            expectFailure(new StasisPackagedAssets(source, temp.resolve("oversized").toFile(),
                            PACKAGE, RELEASE, 1L),
                    StasisPackagedAssets.ERROR_OVERSIZED_ASSET, "assets/token.txt");

            String tokenHash = hex(MessageDigest.getInstance("SHA-256").digest(bytes("original")));
            String entry = "{\"id\":\"token\",\"path\":\"assets/token.txt\",\"content_sha256\":\""
                    + tokenHash + "\"}";
            writeRawManifest(packaged, entry + "," + entry);
            expectFailure(assets(source, temp.resolve("duplicate"), RELEASE),
                    StasisPackagedAssets.ERROR_DUPLICATE_ASSET, "assets/token.txt");
            writeRawManifest(packaged, entry.replace("assets/token.txt", "assets/../escape"));
            expectFailure(assets(source, temp.resolve("traversal"), RELEASE),
                    StasisPackagedAssets.ERROR_TRAVERSAL_PATH, "assets/../escape");
            writeRawManifest(packaged,
                    entry.replace("\"token\"", "\"" + (char) 92 + "uZZZZ\""));
            expectFailure(assets(source, temp.resolve("malformed"), RELEASE),
                    StasisPackagedAssets.ERROR_MALFORMED_MANIFEST, "assets/manifest.json");

            String bounded = StasisPackagedAssets.boundDiagnostic("code=test path=assets/x detail="
                    + repeat("x", 4096));
            check(bounded.getBytes(StandardCharsets.UTF_8).length
                    <= StasisPackagedAssets.MAX_DIAGNOSTIC_BYTES,
                    "diagnostic forwarding remains bounded");
            check(bounded.startsWith("code=test path=assets/x detail="),
                    "bounded diagnostic keeps the shared protocol prefix");
            String unicode = new StasisPackagedAssets.VerificationException(
                    "missing_asset", "assets/" + repeat("\u754c", 256),
                    repeat("\u8a73\u7d30", 256), null).getDiagnostic();
            check(unicode.startsWith("code=missing_asset path=assets/")
                    && unicode.contains(" detail="), "diagnostic keeps its fields");
            check(unicode.getBytes(StandardCharsets.UTF_8).length
                    <= StasisPackagedAssets.MAX_DIAGNOSTIC_BYTES,
                    "Unicode diagnostic remains UTF-8 bounded");

            System.out.println("stasis packaged assets JVM scenarios ok");
        } finally {
            delete(temp.toFile());
        }
    }

    private static StasisPackagedAssets assets(CountingSource source, Path files, String release) {
        return new StasisPackagedAssets(source, files.toFile(), PACKAGE, release);
    }

    private static void expectFailure(StasisPackagedAssets assets, String code, String path)
            throws IOException {
        try {
            assets.prepare();
        } catch (StasisPackagedAssets.VerificationException expected) {
            check(code.equals(expected.getCode()), code + " expected, got " + expected.getCode());
            check(path.equals(expected.getPath()), path + " expected, got " + expected.getPath());
            return;
        }
        throw new AssertionError(code + " was not rejected");
    }

    private static void writeManifest(Path packaged, String fileName) throws Exception {
        byte[] file = Files.readAllBytes(packaged.resolve("stasis_game/assets/" + fileName));
        String hash = hex(MessageDigest.getInstance("SHA-256").digest(file));
        writeRawManifest(packaged, "{\"id\":\"token\",\"path\":\"assets/" + fileName
                + "\",\"content_sha256\":\"" + hash + "\"}");
    }

    private static void writeRawManifest(Path packaged, String entries) throws IOException {
        Files.write(packaged.resolve("stasis_game/assets/manifest.json"), bytes(
                "{\"schema\":\"stasis-assets\",\"version\":1,\"assets\":[" + entries + "]}"));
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

    private static byte[] bytes(String value) {
        return value.getBytes(StandardCharsets.UTF_8);
    }

    private static String repeat(String value, int count) {
        StringBuilder result = new StringBuilder(value.length() * count);
        for (int index = 0; index < count; index++) result.append(value);
        return result.toString();
    }

    private static void check(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }

    private static void delete(File file) throws IOException {
        if (!file.exists()) return;
        File[] children = file.listFiles();
        if (children != null) for (File child : children) delete(child);
        if (!file.delete()) throw new IOException("unable to delete " + file);
    }

    private static final class CountingSource implements StasisPackagedAssets.AssetSource {
        private final File root;
        int openCount;

        CountingSource(File root) {
            this.root = root;
        }

        void reset() {
            openCount = 0;
        }

        @Override
        public InputStream open(String path) throws IOException {
            openCount++;
            return new FileInputStream(new File(root, path));
        }
    }
}

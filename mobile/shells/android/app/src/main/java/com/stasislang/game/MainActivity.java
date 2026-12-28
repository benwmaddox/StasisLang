package @STASIS_PACKAGE_ID@;

import android.content.res.AssetManager;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.ComponentName;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageInfo;
import android.content.ActivityNotFoundException;
import android.graphics.Color;
import android.graphics.Insets;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Log;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.view.WindowInsets;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;
import com.stasislang.shell.StasisPackagedAssets;
import com.stasislang.shell.StasisLoadingGate;
import com.stasislang.shell.NetworkJoinPolicy;
import com.stasislang.shell.LocalPlay;
import com.stasislang.shell.StasisReplaySaf;
import org.libsdl.app.SDLActivity;
import org.libsdl.app.SDLSurface;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;

public final class MainActivity extends SDLActivity {
    private static final String STASIS_ANDROID_ORIENTATION = "@STASIS_ANDROID_ORIENTATION@";
    private static final boolean STASIS_PERFORMANCE_HUD = @STASIS_PERFORMANCE_HUD@;
    private static final String INVALID_ASSET_ROOT = ".stasis_asset_root_unavailable";
    private static final long HUD_UPDATE_INTERVAL_MS = 200L;
    private static final long REPLAY_RECEIPT_POLL_INTERVAL_MS = 16L;
    private static final long LOADING_POLL_INTERVAL_MS = 33L;
    private static final double FRAME_BUDGET_MILLIS = 1000.0 / 60.0;
    private static final boolean STASIS_NETWORK_ENABLED = @STASIS_NETWORK_ENABLED@ != 0;
    private static final boolean STASIS_NETWORK_CLIENT_ENABLED =
            @STASIS_NETWORK_CLIENT_ENABLED@ != 0;
    private static final String NETWORK_JOIN_URL_EXTRA = "stasis.network_join_url";
    private static final String REPLAY_URI_EXTRA = "stasis.replay_uri";
    static final String REPLAY_RESULT_EXTRA = "stasis.replay_result";
    private static final int REQUEST_REPLAY_IMPORT = 4801;
    private static final int REQUEST_REPLAY_EXPORT = 4802;

    private static native void nativeSetAssetRoot(String path);
    private static native void nativeSetAssetVerificationError(String diagnostic);
    private static native void nativeSetAssetManifestSha256(String sha256);
    private static native void nativeSetReplayPath(String path);
    private static native void nativeSetReplayImportError(String diagnostic);
    private static native void nativeSetSeamTestId(String testId);
    private static native void nativeSetGenericsBoundsProbeIndex(int index);
    private static native boolean nativeReadPerformanceMetrics(float[] output);
    private static native void nativeSetPerformanceMetricsEnabled(boolean enabled);
    private static native String nativeReadRuntimeError();
    private static native boolean nativeReadLoadingProgress(int[] output);
    private static native String nativeReadReplayReceipt();
    private static native String nativeReadNetworkJoinUrl();
    private static native int nativeProvisionNetworkClient(String joinUrl);
    private static native int nativeSetNetworkClientBackground(boolean background);
    private static native void nativeShutdownNetworkClient();
    private static native int nativeRequestLocalPlay(int role, String invite);
    private static native int nativeRequestLocalHost(int bindIpv4);

    private final Handler hudHandler = new Handler(Looper.getMainLooper());
    private final float[] nativePerformance = new float[14];
    private final RollingMetric[] phaseMetrics = new RollingMetric[] {
            new RollingMetric(), new RollingMetric(), new RollingMetric(), new RollingMetric(),
            new RollingMetric(), new RollingMetric(), new RollingMetric(), new RollingMetric()
    };
    private final RollingMetric frameWorst = new RollingMetric();
    private final StringBuilder hudText = new StringBuilder(420);
    private FrameLayout diagnosticLayer;
    private TextView performanceHud;
    private TextView runtimeError;
    private TextView runtimeStatus;
    private LocalPlay localPlay;
    private Button localPlayButton;

    // Called from the SDL game thread only for combined host/client packages.
    public void onLocalPlayEvent(int role, int status, String invite) {
        runOnUiThread(() -> {
            if (localPlay != null && !isFinishing() && !isDestroyed()) {
                if (role == -1) localPlayButton.setVisibility(View.VISIBLE);
                localPlay.event(role, status, invite);
            }
        });
    }

    private TextView joinUrl;
    private String joinUrlValue;
    private Runnable hudUpdater;
    private Runnable replayReceiptUpdater;
    private StasisLoadingGate loadingGate = new StasisLoadingGate();
    private final int[] nativeLoading = new int[3];
    private View loadingPage;
    private View loadingFill;
    private Runnable loadingUpdater;
    private boolean terminalReplayResultLaunched;
    private String displayedRuntimeError;
    private String displayedReplayReceipt;
    private String startupAssetVerificationDiagnostic;
    private String startupReplayImportDiagnostic;
    private File stagedReplayFile;
    private File pendingReplayExportSource;
    private volatile boolean externalUrlHostActive;

    @Override
    public void setOrientationBis(int width, int height, boolean resizable, String hint) {
        int requestedOrientation;
        switch (STASIS_ANDROID_ORIENTATION) {
            case "sensorLandscape":
                requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE;
                break;
            case "sensorPortrait":
                requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT;
                break;
            case "fullSensor":
                requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR;
                break;
            default:
                super.setOrientationBis(width, height, resizable, hint);
                return;
        }
        setRequestedOrientation(requestedOrientation);
    }

    @Override
    protected void onCreate(Bundle state) {
        File startupReplay = stageStartupReplay(getIntent());
        String startupReplayDiagnostic = startupReplayImportDiagnostic;
        System.loadLibrary("main");
        nativeSetReplayImportError(null);
        nativeSetReplayPath(startupReplay == null ? null : startupReplay.getAbsolutePath());
        if (startupReplayDiagnostic != null) {
            nativeSetReplayImportError(startupReplayDiagnostic);
        }
        if (STASIS_NETWORK_CLIENT_ENABLED) nativeSetNetworkClientBackground(true);
        if (STASIS_NETWORK_ENABLED && STASIS_NETWORK_CLIENT_ENABLED) {
            localPlay = new LocalPlay(this, MainActivity::nativeRequestLocalPlay,
                    MainActivity::nativeRequestLocalHost);
        }
        provisionNetworkClient(getIntent());
        String seamTestId = getIntent().getStringExtra("stasis.seam_test_id");
        String assetVariant = getIntent().getStringExtra("stasis.asset_variant");
        if (BuildConfig.STASIS_SEAM_TESTS && seamTestId != null) {
            nativeSetSeamTestId(seamTestId);
            if ("ANDROID-GENERICS".equals(seamTestId)
                    && getIntent().hasExtra("stasis.generics_bounds_index")) {
                nativeSetGenericsBoundsProbeIndex(
                        getIntent().getIntExtra("stasis.generics_bounds_index", Integer.MIN_VALUE));
            }
        }
        File invalidAssetRoot = new File(getFilesDir(), INVALID_ASSET_ROOT + "."
                + Long.toHexString(System.nanoTime()));
        while (invalidAssetRoot.exists()) {
            invalidAssetRoot = new File(getFilesDir(), INVALID_ASSET_ROOT + "."
                    + Long.toHexString(System.nanoTime()));
        }
        nativeSetAssetRoot(invalidAssetRoot.getAbsolutePath());
        nativeSetAssetVerificationError(null);
        String startupError = null;
        try {
            PackageInfo packageInfo = getPackageManager().getPackageInfo(getPackageName(), 0);
            long versionCode = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P
                    ? packageInfo.getLongVersionCode() : packageInfo.versionCode;
            String releaseIdentity = versionCode + ":" + packageInfo.versionName + ":"
                    + packageInfo.lastUpdateTime;
            long startedNanos = System.nanoTime();
            StasisPackagedAssets.Result result = new StasisPackagedAssets(
                    new AndroidAssetSource(getAssets()), getFilesDir(), getPackageName(),
                    releaseIdentity,
                    BuildConfig.STASIS_SEAM_TESTS && "IT-022".equals(seamTestId)
                            && "oversized".equals(assetVariant)
                            ? 1L : StasisPackagedAssets.MAX_ASSET_BYTES).prepare();
            long elapsedMillis = (System.nanoTime() - startedNanos) / 1_000_000L;
            Log.i("Stasis", "Packaged assets mode=" + (result.isReused() ? "trusted" : "verified")
                    + " elapsed_ms=" + elapsedMillis
                    + " files=" + result.getAssetPaths().size()
                    + " read_bytes=" + result.getReadBytes());
            nativeSetAssetRoot(result.getAssetRoot("@STASIS_ASSET_BASE@"));
            loadingGate = new StasisLoadingGate(
                    StasisLoadingGate.countLoadableAssets(result.getAssetPaths()));
            if (BuildConfig.STASIS_SEAM_TESTS && "IT-021".equals(seamTestId)) {
                nativeSetAssetManifestSha256(result.getManifestSha256());
            }
        } catch (Exception error) {
            Log.e("Stasis", "Packaged asset verification failed before runtime startup", error);
            String diagnostic;
            if (error instanceof StasisPackagedAssets.VerificationException) {
                diagnostic = error.getMessage();
            } else {
                diagnostic = StasisPackagedAssets.boundDiagnostic(
                        "code=asset_cache_failure path=assets/manifest.json detail="
                                + error.getMessage());
            }
            startupAssetVerificationDiagnostic = diagnostic;
            nativeSetAssetVerificationError(diagnostic);
            startupError = "Asset verification failed\n" + diagnostic;
        }
        super.onCreate(state);
        // Seam tests and replays capture the game's own first frames.
        if (startupError == null && startupReplay == null
                && !(BuildConfig.STASIS_SEAM_TESTS && seamTestId != null)) {
            installLoadingPage();
        }
        installDiagnosticOverlay();
        if (startupError != null) showRuntimeError(startupError);
        if (startupReplayDiagnostic != null) {
            showRuntimeError("Replay import failed\n" + startupReplayDiagnostic);
        }
        if (startupReplay != null) showRuntimeStatus("Replay loaded for startup.");
        if (STASIS_PERFORMANCE_HUD) startPerformanceHudUpdates();
        if (startupReplay != null) startReplayReceiptUpdates();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        provisionNetworkClient(intent);
        stageWarmReplay(intent);
    }

    /** Opens the bounded SAF picker; the selected replay is staged for the next launch. */
    public void requestReplayImport() {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        intent.putExtra(Intent.EXTRA_MIME_TYPES,
                new String[] {"application/json", "application/octet-stream"});
        try {
            startActivityForResult(intent, REQUEST_REPLAY_IMPORT);
        } catch (ActivityNotFoundException | SecurityException error) {
            showRuntimeError("Replay import is unavailable");
        }
    }

    /** Exports a copy of the staged replay through a bounded SAF document provider. */
    public void requestReplayExport() {
        if (stagedReplayFile == null || !stagedReplayFile.isFile()) {
            showRuntimeError("No staged replay is available to export");
            return;
        }
        pendingReplayExportSource = stagedReplayFile;
        Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("application/json");
        intent.putExtra(Intent.EXTRA_TITLE, "stasis-replay.json");
        try {
            startActivityForResult(intent, REQUEST_REPLAY_EXPORT);
        } catch (ActivityNotFoundException | SecurityException error) {
            pendingReplayExportSource = null;
            showRuntimeError("Replay export is unavailable");
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQUEST_REPLAY_EXPORT) {
            File source = pendingReplayExportSource;
            pendingReplayExportSource = null;
            if (resultCode != RESULT_OK || data == null || data.getData() == null
                    || source == null) return;
            try {
                StasisReplaySaf.exportReplay(getContentResolver(), data.getData(), source);
                showRuntimeStatus(
                        "Replay copy exported. It is the imported replay; no new recording was created.");
            } catch (IOException error) {
                showRuntimeError("Replay export failed\n" + StasisReplaySaf.boundDiagnostic(error));
            }
            return;
        }
        if (resultCode != RESULT_OK || data == null || data.getData() == null) return;
        Uri uri = data.getData();
        if (requestCode == REQUEST_REPLAY_IMPORT) {
            try {
                stagedReplayFile = StasisReplaySaf.importReplay(
                        getContentResolver(), uri, getFilesDir());
                nativeSetReplayImportError(null);
                if (markReplayPendingForNextLaunch()) {
                    showRuntimeStatus("Replay imported. Restart the game to play it.");
                } else {
                    showRuntimeError(
                            "Replay imported but could not be queued. Open it again after restarting the game.");
                }
            } catch (IOException error) {
                nativeSetReplayImportError(StasisReplaySaf.boundDiagnostic(error));
                showRuntimeError("Replay import failed\n" + StasisReplaySaf.boundDiagnostic(error));
            }
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (STASIS_NETWORK_CLIENT_ENABLED) nativeSetNetworkClientBackground(false);
        externalUrlHostActive = true;
        if (localPlay != null) localPlay.resume();
    }

    @Override
    protected void onPause() {
        externalUrlHostActive = false;
        if (STASIS_NETWORK_CLIENT_ENABLED) nativeSetNetworkClientBackground(true);
        showTerminalReplayResultIfAvailable();
        if (localPlay != null) localPlay.pause();
        super.onPause();
    }

    @Override
    protected void onStop() {
        showTerminalReplayResultIfAvailable();
        super.onStop();
    }

    public boolean openExternalUrlFromNative(byte[] utf8Url) {
        if (!externalUrlHostActive || utf8Url == null || utf8Url.length == 0
                || utf8Url.length > 2048 || isFinishing()
                || (Build.VERSION.SDK_INT >= Build.VERSION_CODES.JELLY_BEAN_MR1
                        && isDestroyed())) {
            return false;
        }
        final String url = new String(utf8Url, StandardCharsets.UTF_8);
        final Intent intent = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
        intent.addCategory(Intent.CATEGORY_BROWSABLE);
        try {
            if (intent.resolveActivity(getPackageManager()) == null) return false;
        } catch (RuntimeException error) {
            return false;
        }
        runOnUiThread(() -> {
            if (!externalUrlHostActive || isFinishing()
                    || (Build.VERSION.SDK_INT >= Build.VERSION_CODES.JELLY_BEAN_MR1
                            && isDestroyed())) return;
            try {
                startActivity(intent);
            } catch (ActivityNotFoundException | SecurityException error) {
                Log.w("Stasis", "External URL request was blocked", error);
            }
        });
        return true;
    }

    @Override
    public boolean dispatchTouchEvent(MotionEvent event) {
        if (STASIS_PERFORMANCE_HUD && event.getActionMasked() == MotionEvent.ACTION_POINTER_DOWN
                && event.getPointerCount() >= 3) {
            togglePerformanceHud();
        }
        return super.dispatchTouchEvent(event);
    }

    @Override
    protected void onDestroy() {
        externalUrlHostActive = false;
        nativeSetPerformanceMetricsEnabled(false);
        showTerminalReplayResultIfAvailable();
        stopReplayReceiptUpdates();
        stopPerformanceHudUpdates();
        hideLoadingPage();
        if (localPlay != null) {
            localPlay.pause();
            localPlay = null;
        } else if (STASIS_NETWORK_CLIENT_ENABLED) nativeShutdownNetworkClient();
        super.onDestroy();
    }

    private void provisionNetworkClient(Intent intent) {
        if (intent == null || !intent.hasExtra(NETWORK_JOIN_URL_EXTRA)) return;
        ComponentName component = intent.getComponent();
        // Android enforces the signature permission on the NetworkJoin alias.
        // The public launcher activity must never consume provisioning extras.
        boolean trusted = STASIS_NETWORK_CLIENT_ENABLED && !STASIS_NETWORK_ENABLED
                && component != null
                && NetworkJoinPolicy.acceptsComponent(getPackageName(),
                        component.getPackageName(), component.getClassName());
        String joinUrl = trusted ? intent.getStringExtra(NETWORK_JOIN_URL_EXTRA) : null;
        intent.removeExtra(NETWORK_JOIN_URL_EXTRA);
        if (joinUrl != null && !joinUrl.isEmpty()) nativeProvisionNetworkClient(joinUrl);
    }

    private File stageStartupReplay(Intent intent) {
        Uri source = startupReplayUri(intent);
        if (source == null) {
            if (!StasisReplaySaf.isReplayPending(getFilesDir())) return null;
            File pending = new File(getFilesDir(), "stasis_replay.json");
            if (!pending.isFile() || pending.length() <= 0L
                    || pending.length() > StasisReplaySaf.MAX_REPLAY_BYTES) {
                startupReplayImportDiagnostic = StasisReplaySaf.boundDiagnostic(
                        new IOException("queued replay is missing or outside the bounded file limit"));
                clearReplayPendingLaunch();
                return null;
            }
            if (!clearReplayPendingLaunch()) {
                startupReplayImportDiagnostic = StasisReplaySaf.boundDiagnostic(
                        new IOException("queued replay could not be consumed for startup"));
                return null;
            }
            stagedReplayFile = pending;
            startupReplayImportDiagnostic = null;
            return pending;
        }
        try {
            if (!clearReplayPendingLaunch()) {
                throw new IOException("previous replay selection could not be cleared");
            }
            stagedReplayFile = StasisReplaySaf.importReplay(
                    getContentResolver(), source, getFilesDir());
            startupReplayImportDiagnostic = null;
            return stagedReplayFile;
        } catch (IOException error) {
            startupReplayImportDiagnostic = StasisReplaySaf.boundDiagnostic(error);
            return null;
        }
    }

    private void stageWarmReplay(Intent intent) {
        Uri source = startupReplayUri(intent);
        if (source == null) return;
        try {
            stagedReplayFile = StasisReplaySaf.importReplay(
                    getContentResolver(), source, getFilesDir());
            if (markReplayPendingForNextLaunch()) {
                showRuntimeStatus("Replay imported. Restart the game to play it.");
            } else {
                showRuntimeError(
                        "Replay imported but could not be queued. Open it again after restarting the game.");
            }
        } catch (IOException error) {
            showRuntimeError("Replay import failed\n" + StasisReplaySaf.boundDiagnostic(error));
        }
    }

    private boolean markReplayPendingForNextLaunch() {
        try {
            StasisReplaySaf.markReplayPending(getFilesDir());
            return true;
        } catch (IOException error) {
            return false;
        }
    }

    private boolean clearReplayPendingLaunch() {
        return StasisReplaySaf.clearReplayPending(getFilesDir());
    }

    private static Uri startupReplayUri(Intent intent) {
        if (intent == null) return null;
        String extra = intent.getStringExtra(REPLAY_URI_EXTRA);
        if (extra != null && !extra.isEmpty()) {
            try {
                return Uri.parse(extra);
            } catch (RuntimeException ignored) {
                return null;
            }
        }
        String action = intent.getAction();
        if (Intent.ACTION_VIEW.equals(action)
                || Intent.ACTION_OPEN_DOCUMENT.equals(action)
                || Intent.ACTION_GET_CONTENT.equals(action)) {
            return intent.getData();
        }
        return null;
    }

    private void installDiagnosticOverlay() {
        diagnosticLayer = new FrameLayout(this);
        diagnosticLayer.setOnApplyWindowInsetsListener((view, insets) -> {
            int left = insets.getSystemWindowInsetLeft();
            int top = insets.getSystemWindowInsetTop();
            int right = insets.getSystemWindowInsetRight();
            int bottom = insets.getSystemWindowInsetBottom();
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && insets.getDisplayCutout() != null) {
                left = Math.max(left, insets.getDisplayCutout().getSafeInsetLeft());
                top = Math.max(top, insets.getDisplayCutout().getSafeInsetTop());
                right = Math.max(right, insets.getDisplayCutout().getSafeInsetRight());
                bottom = Math.max(bottom, insets.getDisplayCutout().getSafeInsetBottom());
            }
            view.setPadding(left, top, right, bottom);
            return insets;
        });
        addContentView(diagnosticLayer, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        if (STASIS_PERFORMANCE_HUD) {
            performanceHud = new TextView(this);
            performanceHud.setTextColor(Color.WHITE);
            performanceHud.setTextSize(10.0f);
            performanceHud.setSingleLine(false);
            performanceHud.setPadding(dp(6), dp(4), dp(6), dp(4));
            performanceHud.setBackgroundColor(Color.argb(150, 20, 28, 38));
            performanceHud.setContentDescription("Stasis performance timing overlay");
            performanceHud.setVisibility(View.GONE);
            FrameLayout.LayoutParams params = new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    Gravity.TOP | Gravity.START);
            params.setMargins(dp(4), dp(4), dp(4), 0);
            diagnosticLayer.addView(performanceHud, params);
        }

        runtimeStatus = new TextView(this);
        runtimeStatus.setTextColor(Color.rgb(220, 255, 230));
        runtimeStatus.setTextSize(12.0f);
        runtimeStatus.setPadding(dp(10), dp(8), dp(10), dp(8));
        runtimeStatus.setBackgroundColor(Color.argb(220, 12, 64, 42));
        runtimeStatus.setContentDescription("Stasis replay status");
        runtimeStatus.setVisibility(View.GONE);
        FrameLayout.LayoutParams statusParams = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP | Gravity.CENTER_HORIZONTAL);
        statusParams.setMargins(dp(8), dp(64), dp(8), 0);
        diagnosticLayer.addView(runtimeStatus, statusParams);

        runtimeError = new TextView(this);
        runtimeError.setTextColor(Color.rgb(255, 210, 210));
        runtimeError.setTextSize(12.0f);
        runtimeError.setPadding(dp(10), dp(8), dp(10), dp(8));
        runtimeError.setBackgroundColor(Color.argb(220, 90, 0, 0));
        runtimeError.setContentDescription("Stasis runtime error");
        runtimeError.setVisibility(View.GONE);
        FrameLayout.LayoutParams errorParams = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM | Gravity.START);
        errorParams.setMargins(dp(8), 0, dp(8), dp(8));
        diagnosticLayer.addView(runtimeError, errorParams);
        if (localPlay != null) {
            Button play = new Button(this);
            localPlayButton = play;
            // Only a live, non-replay runtime sends the chooser-ready callback.
            play.setVisibility(View.GONE);
            play.setText("Local play");
            play.setAllCaps(false);
            play.setTextSize(13);
            play.setTextColor(Color.WHITE);
            play.setMinHeight(dp(48));
            play.setPadding(dp(12), 0, dp(12), 0);
            GradientDrawable pill = new GradientDrawable();
            pill.setColor(Color.argb(205, 20, 28, 38));
            pill.setCornerRadius(dp(24));
            play.setBackground(pill);
            play.setOnClickListener(v -> localPlay.choose());
            FrameLayout.LayoutParams position = new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT,
                    Gravity.TOP | Gravity.END);
            position.setMargins(dp(8), dp(8), dp(8), 0);
            diagnosticLayer.addView(play, position);
        }
        if (STASIS_NETWORK_ENABLED && !STASIS_NETWORK_CLIENT_ENABLED) {
            joinUrl = new TextView(this);
            joinUrl.setTextColor(Color.WHITE);
            joinUrl.setTextSize(14.0f);
            joinUrl.setPadding(dp(10), dp(8), dp(10), dp(8));
            joinUrl.setBackgroundColor(Color.argb(220, 20, 28, 38));
            joinUrl.setText("Waiting for local network host…");
            joinUrl.setContentDescription("Manual network join URL");
            joinUrl.setTextIsSelectable(true);
            joinUrl.setOnClickListener(view -> {
                if (joinUrlValue == null || joinUrlValue.isEmpty()) return;
                ClipboardManager clipboard =
                        (ClipboardManager)getSystemService(CLIPBOARD_SERVICE);
                if (clipboard != null) {
                    clipboard.setPrimaryClip(ClipData.newPlainText("Stasis join URL", joinUrlValue));
                    joinUrl.setText("Join URL copied\n" + joinUrlValue);
                }
            });
            FrameLayout.LayoutParams joinParams = new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    Gravity.TOP | Gravity.CENTER_HORIZONTAL);
            joinParams.setMargins(dp(8), dp(8), dp(8), 0);
            diagnosticLayer.addView(joinUrl, joinParams);
        }
        diagnosticLayer.requestApplyInsets();
    }

    // The loading page covers the game from launch until startup assets have
    // settled. It takes no touches, so input still reaches the game beneath.
    private void installLoadingPage() {
        LinearLayout page = new LinearLayout(this);
        page.setOrientation(LinearLayout.VERTICAL);
        page.setGravity(Gravity.CENTER);
        page.setBackground(new GradientDrawable(
                GradientDrawable.Orientation.TL_BR,
                new int[] {
                        Color.rgb(0x10, 0x2a, 0x24), Color.rgb(0x0b, 0x1d, 0x1a),
                        Color.rgb(0x07, 0x13, 0x1d)
                }));
        page.setPadding(dp(32), dp(24), dp(32), dp(24));
        page.setContentDescription("Loading");

        int gold = Color.rgb(0xd8, 0xba, 0x70);
        TextView title = new TextView(this);
        title.setText(getApplicationInfo().loadLabel(getPackageManager()));
        title.setAllCaps(true);
        title.setTextColor(gold);
        title.setTextSize(34.0f);
        title.setTypeface(Typeface.SERIF);
        title.setLetterSpacing(0.055f);
        title.setGravity(Gravity.CENTER);
        page.addView(title, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        TextView status = new TextView(this);
        status.setText("Loading assets…");
        status.setAllCaps(true);
        status.setTextColor(Color.rgb(0xb9, 0xc2, 0xb5));
        status.setTextSize(12.0f);
        status.setLetterSpacing(0.1f);
        LinearLayout.LayoutParams statusParams = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        statusParams.setMargins(0, dp(18), 0, dp(14));
        page.addView(status, statusParams);

        GradientDrawable trackShape = new GradientDrawable();
        trackShape.setColor(Color.argb(0x33, 0xc7, 0xb4, 0x7b));
        trackShape.setCornerRadius(dp(2));
        FrameLayout track = new FrameLayout(this);
        track.setBackground(trackShape);
        track.setClipToOutline(true);
        loadingFill = new View(this);
        loadingFill.setBackgroundColor(gold);
        loadingFill.setPivotX(0.0f);
        loadingFill.setScaleX(loadingGate.fraction());
        track.addView(loadingFill, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        page.addView(track, new LinearLayout.LayoutParams(dp(320), dp(4)));

        loadingPage = page;
        addContentView(page, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        loadingUpdater = new Runnable() {
            @Override public void run() {
                if (loadingUpdater == null) return;
                if (nativeReadLoadingProgress(nativeLoading)
                        && loadingGate.update(nativeLoading[0], nativeLoading[1],
                                nativeLoading[2] != 0, SystemClock.uptimeMillis())) {
                    Log.i("Stasis", "Loading page hidden after asset_loads=" + nativeLoading[0]);
                    hideLoadingPage();
                    return;
                }
                loadingFill.setScaleX(loadingGate.fraction());
                hudHandler.postDelayed(this, LOADING_POLL_INTERVAL_MS);
            }
        };
        hudHandler.post(loadingUpdater);
    }

    private void hideLoadingPage() {
        if (loadingUpdater != null) hudHandler.removeCallbacks(loadingUpdater);
        loadingUpdater = null;
        if (loadingPage != null) loadingPage.setVisibility(View.GONE);
    }

    private void togglePerformanceHud() {
        if (performanceHud == null) return;
        boolean show = performanceHud.getVisibility() != View.VISIBLE;
        nativeSetPerformanceMetricsEnabled(show);
        performanceHud.setVisibility(show ? View.VISIBLE : View.GONE);
        if (show) {
            for (RollingMetric metric : phaseMetrics) metric.clear();
            frameWorst.clear();
            updatePerformanceHud();
        }
    }

    private void startPerformanceHudUpdates() {
        if (hudUpdater != null) return;
        hudUpdater = new Runnable() {
            @Override public void run() {
                updatePerformanceHud();
                updateRuntimeError();
                updateReplayReceipt();
                updateJoinUrl();
                if (hudUpdater != null) {
                    hudHandler.postDelayed(this, HUD_UPDATE_INTERVAL_MS);
                }
            }
        };
        hudHandler.postDelayed(hudUpdater, HUD_UPDATE_INTERVAL_MS);
    }

    private void startReplayReceiptUpdates() {
        if (replayReceiptUpdater != null) return;
        replayReceiptUpdater = new Runnable() {
            @Override public void run() {
                updateRuntimeError();
                if (updateReplayReceipt()) {
                    replayReceiptUpdater = null;
                    return;
                }
                if (replayReceiptUpdater != null) {
                    hudHandler.postDelayed(this, REPLAY_RECEIPT_POLL_INTERVAL_MS);
                }
            }
        };
        hudHandler.post(replayReceiptUpdater);
    }

    private void stopReplayReceiptUpdates() {
        if (replayReceiptUpdater == null) return;
        hudHandler.removeCallbacks(replayReceiptUpdater);
        replayReceiptUpdater = null;
    }

    private void stopPerformanceHudUpdates() {
        if (hudUpdater == null) return;
        hudHandler.removeCallbacks(hudUpdater);
        hudUpdater = null;
    }

    private void updatePerformanceHud() {
        if (performanceHud == null || performanceHud.getVisibility() != View.VISIBLE
                || !nativeReadPerformanceMetrics(nativePerformance)) return;
        long now = System.nanoTime();
        for (int index = 0; index < phaseMetrics.length; index++) {
            if (nativePerformance[index] >= 0.0f) phaseMetrics[index].add(now, nativePerformance[index]);
        }
        if (nativePerformance[6] >= 0.0f) frameWorst.add(now, nativePerformance[6]);
        int budgetPercent = nativePerformance[6] < 0.0f ? 0 : Math.max(0,
                (int)((nativePerformance[6] * 100.0 / FRAME_BUDGET_MILLIS) + 0.5));
        hudText.setLength(0);
        hudText.append("SDL · Android\n");
        appendPhase(hudText, "tick", nativePerformance[0], phaseMetrics[0].worst());
        appendPhase(hudText, "guest render", nativePerformance[1], phaseMetrics[1].worst());
        appendPhase(hudText, "host replay", nativePerformance[2], phaseMetrics[2].worst());
        appendPhase(hudText, "render prep", nativePerformance[3], phaseMetrics[3].worst());
        appendPhase(hudText, "GPU submit", nativePerformance[4], phaseMetrics[4].worst());
        appendPhase(hudText, "GPU execution", nativePerformance[5], phaseMetrics[5].worst());
        appendPhase(hudText, "frame work", nativePerformance[6], frameWorst.worst());
        appendPhase(hudText, "present wait", nativePerformance[7], phaseMetrics[7].worst());
        if (nativePerformance[6] >= 0.0f) {
            hudText.append(nativePerformance[6] <= FRAME_BUDGET_MILLIS ? "UNDER" : "OVER")
                    .append(" 16.67 ms · ");
        }
        appendWorkload(hudText, "commands", nativePerformance[9], true);
        appendWorkload(hudText, "lines", nativePerformance[10], false);
        appendWorkload(hudText, "rects", nativePerformance[11], false);
        appendWorkload(hudText, "sprites", nativePerformance[12], false);
        appendWorkload(hudText, "text", nativePerformance[13], false);
        performanceHud.setTextColor(debugColorForBudget(budgetPercent));
        performanceHud.setText(hudText.toString());
    }

    private static void appendPhase(StringBuilder builder, String name, float current, double worst) {
        if (current < 0.0f) return;
        builder.append(name).append(' ');
        appendMillis(builder, current); builder.append(" (worst "); appendMillis(builder, worst); builder.append(')');
        builder.append('\n');
    }

    private static void appendWorkload(StringBuilder builder, String label, float value, boolean first) {
        if (value < 0.0f) return;
        builder.append(first ? "workload " : " · ").append(label).append(' ')
                .append((int)(value + 0.5f));
    }

    private void updateRuntimeError() {
        String message = nativeReadRuntimeError();
        if (message != null && !message.isEmpty()
                && !(startupAssetVerificationDiagnostic != null
                && message.equals(startupAssetVerificationDiagnostic)
                && displayedRuntimeError != null
                && displayedRuntimeError.equals(
                        "Asset verification failed\n" + startupAssetVerificationDiagnostic))
                && !(startupReplayImportDiagnostic != null
                && message.equals(startupReplayImportDiagnostic)
                && displayedRuntimeError != null
                && displayedRuntimeError.equals(
                        "Replay import failed\n" + startupReplayImportDiagnostic))) {
            showRuntimeError(message);
        }
    }

    private boolean updateReplayReceipt() {
        String receipt = nativeReadReplayReceipt();
        if (receipt == null || receipt.isEmpty()) return false;
        if (isVerifiedReplayCompletionReceipt(receipt)) {
            showRuntimeStatus(receipt);
        } else {
            showRuntimeError(formatReplayReceiptForDisplay(receipt));
        }
        return true;
    }

    private void showTerminalReplayResultIfAvailable() {
        if (terminalReplayResultLaunched) return;
        String receipt = nativeReadReplayReceipt();
        if (receipt == null || receipt.isEmpty()) return;
        terminalReplayResultLaunched = true;
        if (isVerifiedReplayCompletionReceipt(receipt)) {
            showRuntimeStatus(receipt);
        } else {
            showRuntimeError(formatReplayReceiptForDisplay(receipt));
        }
        Intent result = new Intent(this, ReplayResultActivity.class);
        result.putExtra(REPLAY_RESULT_EXTRA, formatReplayReceiptForDisplay(receipt));
        try {
            startActivity(result);
        } catch (RuntimeException error) {
            Toast.makeText(getApplicationContext(),
                    formatReplayReceiptForDisplay(receipt), Toast.LENGTH_LONG).show();
        }
    }

    static boolean isVerifiedReplayCompletionReceipt(String receipt) {
        return receipt != null && receipt.startsWith("Replay complete at tick ");
    }

    static String formatReplayReceiptForDisplay(String receipt) {
        if (receipt == null) return "";
        String prefix = "Replay replay_";
        if (!receipt.startsWith(prefix)) return receipt;
        int tickMarker = receipt.indexOf(" at tick ", prefix.length());
        if (tickMarker <= prefix.length()) return receipt;
        String code = receipt.substring(prefix.length(), tickMarker).replace('_', ' ');
        return "Replay " + code + receipt.substring(tickMarker);
    }

    private void updateJoinUrl() {
        if (!STASIS_NETWORK_ENABLED || joinUrl == null) return;
        String candidate = nativeReadNetworkJoinUrl();
        if (candidate == null || candidate.isEmpty()) {
            if (joinUrlValue == null) joinUrl.setText("Waiting for local network host…");
            return;
        }
        if (!isUsableJoinUrl(candidate)) {
            joinUrlValue = null;
            joinUrl.setText("Local network address unavailable");
            return;
        }
        if (!candidate.equals(joinUrlValue)) {
            joinUrlValue = candidate;
            joinUrl.setText("Tap to copy join URL\n" + candidate);
        }
    }

    private static boolean isUsableJoinUrl(String value) {
        String lower = value.toLowerCase(java.util.Locale.ROOT);
        return lower.startsWith("http://")
                && !lower.contains("localhost")
                && !lower.contains("127.0.0.1")
                && !lower.contains("0.0.0.0");
    }

    private void showRuntimeStatus(String message) {
        if (runtimeStatus == null || message == null || message.equals(displayedReplayReceipt)) return;
        displayedReplayReceipt = message;
        String displayMessage = "Stasis replay status\n" + message;
        runtimeStatus.setText(displayMessage);
        runtimeStatus.setContentDescription(displayMessage);
        runtimeStatus.setVisibility(View.VISIBLE);
        runtimeStatus.announceForAccessibility(displayMessage);
    }

    private void showRuntimeError(String message) {
        if (runtimeError == null || message == null || message.equals(displayedRuntimeError)) return;
        displayedRuntimeError = message;
        hideLoadingPage();
        String displayMessage = "Release runtime error\n" + message;
        runtimeError.setText(displayMessage);
        runtimeError.setContentDescription("Stasis runtime error\n" + displayMessage);
        runtimeError.setVisibility(View.VISIBLE);
        runtimeError.announceForAccessibility(displayMessage);
    }

    private static int debugColorForBudget(int budgetPercent) {
        if (budgetPercent >= 100) return Color.rgb(186, 104, 255);
        if (budgetPercent >= 80) return Color.rgb(255, 91, 91);
        if (budgetPercent >= 50) return Color.rgb(255, 214, 102);
        return Color.WHITE;
    }

    private static void appendMillis(StringBuilder builder, double millis) {
        int hundredths = Math.max(0, (int)(millis * 100.0 + 0.5));
        builder.append(hundredths / 100).append('.');
        int fraction = hundredths % 100;
        if (fraction < 10) builder.append('0');
        builder.append(fraction);
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }

    private static final class AndroidAssetSource implements StasisPackagedAssets.AssetSource {
        private final AssetManager assets;

        AndroidAssetSource(AssetManager assets) {
            this.assets = assets;
        }

        @Override
        public InputStream open(String path) throws IOException {
            return assets.open(path);
        }
    }

    @Override
    protected SDLSurface createSDLSurface(Context context) {
        return new GameSurface(context);
    }

    /**
     * Keeps the game clear of cutouts and visible system bars only. SDL also
     * reserves edge-swipe zones and hidden bars, which cover nothing on screen.
     */
    private static final class GameSurface extends SDLSurface {
        GameSurface(Context context) {
            super(context);
        }

        @Override
        public WindowInsets onApplyWindowInsets(View view, WindowInsets insets) {
            WindowInsets visible = insets;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                visible = new WindowInsets.Builder(insets)
                        .setInsets(WindowInsets.Type.systemGestures()
                                | WindowInsets.Type.mandatorySystemGestures()
                                | WindowInsets.Type.tappableElement(), Insets.NONE)
                        .build();
            }
            super.onApplyWindowInsets(view, visible);
            return insets;
        }
    }

    @Override
    protected String[] getLibraries() {
        return new String[] {"main"};
    }

    private static final class RollingMetric {
        private static final long WINDOW_NANOS = 5_000_000_000L;
        private static final int CAPACITY = 32;
        private final long[] times = new long[CAPACITY];
        private final double[] values = new double[CAPACITY];
        private int next;
        private int count;

        void add(long now, double value) {
            times[next] = now;
            values[next] = value;
            next = (next + 1) % CAPACITY;
            if (count < CAPACITY) count++;
        }

        void clear() {
            next = 0;
            count = 0;
        }

        double average() {
            long cutoff = System.nanoTime() - WINDOW_NANOS;
            double total = 0.0;
            int samples = 0;
            for (int i = 0; i < count; i++) {
                if (times[i] >= cutoff) {
                    total += values[i];
                    samples++;
                }
            }
            return samples == 0 ? 0.0 : total / samples;
        }

        double worst() {
            long cutoff = System.nanoTime() - WINDOW_NANOS;
            double result = -1.0;
            for (int i = 0; i < count; i++) {
                if (times[i] >= cutoff && values[i] > result) result = values[i];
            }
            return result < 0.0 ? 0.0 : result;
        }
    }
}

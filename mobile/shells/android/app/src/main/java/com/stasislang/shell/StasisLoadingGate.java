package com.stasislang.shell;

import java.io.File;
import java.util.Locale;

/**
 * Decides how full the loading bar is and when the loading page may hide.
 *
 * The first share of the bar is the code already loaded when the page appears.
 * The rest advances as asset loads settle, measured against the number of
 * packaged assets so the bar moves evenly when loads arrive one at a time.
 * The page hides once main() has
 * returned and no load has been outstanding for a quiet period, so a game that
 * requests assets from early ticks keeps the page until they settle.
 */
public final class StasisLoadingGate {
    public static final float CODE_SHARE = 0.3f;
    public static final long QUIET_MILLIS = 200L;

    private final int expected;
    private float fraction = CODE_SHARE;
    private long quietSince = -1L;
    private boolean released;

    public StasisLoadingGate() {
        this(0);
    }

    /** expected is the packaged asset count, or 0 when it is unknown. */
    public StasisLoadingGate(int expected) {
        this.expected = Math.max(0, expected);
    }

    /** Counts packaged sprite, font, and audio files below root. */
    public static int countLoadableAssets(File root) {
        File[] children = root == null ? null : root.listFiles();
        if (children == null) return 0;
        int count = 0;
        for (File child : children) {
            if (child.isDirectory()) {
                count += countLoadableAssets(child);
                continue;
            }
            String name = child.getName().toLowerCase(Locale.ROOT);
            int dot = name.lastIndexOf('.');
            String extension = dot < 0 ? "" : name.substring(dot + 1);
            switch (extension) {
                case "png": case "jpg": case "jpeg": case "webp": case "svg":
                case "ttf": case "otf": case "wav": case "mp3": case "ogg": case "opus":
                    count += 1;
                    break;
                default:
                    break;
            }
        }
        return count;
    }

    /** Returns true once the page should hide. Later calls keep returning true. */
    public boolean update(int started, int outstanding, boolean running, long nowMillis) {
        if (released) return true;
        int settled = Math.max(0, started - Math.max(0, outstanding));
        // Without an expected total, a spare slot keeps the bar short of full
        // until the page hides.
        float next = CODE_SHARE + (1.0f - CODE_SHARE) * settled
                / Math.max(expected, Math.max(0, started) + 1);
        if (next > fraction) fraction = next;
        if (!running || outstanding > 0) {
            quietSince = -1L;
            return false;
        }
        if (quietSince < 0L) quietSince = nowMillis;
        if (nowMillis - quietSince < QUIET_MILLIS) return false;
        fraction = 1.0f;
        released = true;
        return true;
    }

    /** Bar fill from 0 to 1. It never moves backward. */
    public float fraction() {
        return fraction;
    }
}

package com.stasislang.shell;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import java.io.File;

import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

public final class StasisLoadingGateTest {
    private static final float EPSILON = 0.001f;
    @Rule public final TemporaryFolder temporaryFolder = new TemporaryFolder();

    @Test
    public void packagedAssetCountSpreadsSequentialLoadsEvenly() throws Exception {
        File root = temporaryFolder.newFolder("assets");
        File art = new File(root, "art");
        assertTrue(art.mkdir());
        for (String name : new String[] {"a.png", "b.SVG", "c.ttf", "d.wav", "manifest.json"}) {
            assertTrue(new File(art, name).createNewFile());
        }
        assertEquals(4, StasisLoadingGate.countLoadableAssets(root));
        assertEquals(0, StasisLoadingGate.countLoadableAssets(new File(root, "missing")));

        StasisLoadingGate gate = new StasisLoadingGate(4);
        assertFalse(gate.update(1, 1, false, 0L));
        assertEquals(0.3f, gate.fraction(), EPSILON);
        assertFalse(gate.update(2, 1, false, 10L));
        assertEquals(0.3f + 0.7f / 4.0f, gate.fraction(), EPSILON);
        assertFalse(gate.update(3, 1, false, 20L));
        assertEquals(0.3f + 0.7f * 2.0f / 4.0f, gate.fraction(), EPSILON);
        assertFalse("more loads than packaged files still stays short of full",
                gate.update(9, 1, false, 30L));
        assertEquals(0.3f + 0.7f * 8.0f / 10.0f, gate.fraction(), EPSILON);
    }

    @Test
    public void blockingLoadsInMainAdvanceTheBarAndHoldThePage() {
        StasisLoadingGate gate = new StasisLoadingGate();
        assertEquals(0.3f, gate.fraction(), EPSILON);

        assertFalse(gate.update(1, 1, false, 0L));
        assertEquals(0.3f, gate.fraction(), EPSILON);
        assertFalse(gate.update(2, 1, false, 5_000L));
        assertEquals(0.3f + 0.7f / 3.0f, gate.fraction(), EPSILON);
        assertFalse("main() has not returned", gate.update(2, 0, false, 9_000L));
        assertEquals(0.3f + 0.7f * 2.0f / 3.0f, gate.fraction(), EPSILON);

        assertFalse(gate.update(2, 0, true, 9_100L));
        assertFalse(gate.update(2, 0, true, 9_299L));
        assertTrue(gate.update(2, 0, true, 9_300L));
        assertEquals(1.0f, gate.fraction(), EPSILON);
    }

    @Test
    public void requestsFromEarlyTicksRestartTheQuietPeriod() {
        StasisLoadingGate gate = new StasisLoadingGate();
        assertFalse(gate.update(0, 0, true, 0L));
        assertFalse(gate.update(1, 1, true, 150L));
        assertFalse("an outstanding request holds the page regardless of elapsed time",
                gate.update(1, 1, true, 60_000L));
        assertFalse(gate.update(1, 0, true, 60_100L));
        assertEquals(0.65f, gate.fraction(), EPSILON);
        assertFalse(gate.update(2, 1, true, 60_250L));
        assertEquals("the bar never moves backward", 0.65f, gate.fraction(), EPSILON);
        assertFalse(gate.update(2, 0, true, 60_400L));
        assertTrue(gate.update(2, 0, true, 60_600L));
    }

    @Test
    public void gameWithoutAssetsHidesAfterTheQuietPeriodAndStaysHidden() {
        StasisLoadingGate gate = new StasisLoadingGate();
        assertFalse(gate.update(0, 0, true, 10L));
        assertTrue(gate.update(0, 0, true, 210L));
        assertTrue("gameplay-time requests never bring the page back",
                gate.update(5, 3, true, 400L));
        assertEquals(1.0f, gate.fraction(), EPSILON);
    }
}

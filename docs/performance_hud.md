# Stasis performance HUD contract

The development performance HUD uses the same phase order on Web, desktop,
Android, and iOS:

1. **tick** — guest simulation/update code.
2. **guest render** — guest code building the render command buffer.
3. **host replay** — host validation, decoding, and interpretation of that
   command buffer. A backend may include inseparable host-side draw work here.
4. **render prep** — CPU batching, vertex/instance assembly, and buffer upload
   when the backend can measure that boundary independently.
5. **GPU submit** — CPU time issuing graphics API calls when measurable.
6. **GPU execution** — nonblocking hardware timestamp timing. This is
   unavailable
   until a backend can read delayed queries without a per-frame fence.
7. **frame work** — active CPU work: tick plus the available render phases.
8. **present wait** — swap, vsync, compositor, or presentation duration;
   it is never included in frame work or the 60 FPS budget verdict.

Unavailable or unreliable measurements retain an explicit unavailable
sentinel in the snapshot contract and are omitted from the rendered HUD,
never substituted with zero. SDL commonly omits render prep and GPU submit;
WebGL2 reports instance, batch, draw-submission, texture-bind, atlas-transition,
and uploaded-byte counts for its single visible path. Its composite count is
always zero. Native sprite counts are sprites, not GPU
instances, unless a backend actually performs instanced drawing.

The budget verdict compares current active frame work with 16.67 ms. The
displayed worst value is bounded to the most recent five seconds, so it can
recover after a transient spike. Workload details (commands, lines,
rectangles, sprites, text, instances, batches, draws, and uploaded bytes when
available) explain why a phase is expensive.

The Web development HUD is hidden by default. Press **F3** to toggle it, or add
`?stasis-hud=1` to the package URL to start it visible for automation and
mobile-browser testing. The toggle changes only the diagnostic overlay:
performance timing and body-dataset telemetry continue to update while it is
hidden. In native development builds, press **F3** on desktop or use the
three-finger gesture on Android and iOS. Published packages keep the overlay
hidden across Web, desktop, Android, and iOS.

Desktop `stasis play --profile-output` exports the same v1 native phase snapshot
for each metrics-published submission attempt. Those rows share a frame ID with
the guest tick/render sample; publication records that the runtime finished a
metrics sample, not that presentation succeeded. A failed `SDL_RenderPresent`
can still publish a row, so consumers should read `frame_semantics` in the JSON
report. `present_wait` remains separate from `frame_work`. The profiler resets
and requests each sample independently of the visible HUD; toggling the HUD
does not preserve hidden CLI profiling collection after its window ends.

The native runtime keeps two copies of the last published sample. The profiler
re-arm clears only the copy the snapshot getters return, so a sample read after
a re-arm was always published after it. The visible HUD draws from its own
copy, which only a HUD toggle clears: the HUD keeps showing the previous
frame's numbers through a profiling window, and a reopened HUD shows only the
backend line until the next sample is published.

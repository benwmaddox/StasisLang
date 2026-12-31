(() => {
  "use strict";
  // The packager specializes these literals before minifying release bundles.
  // Direct consumers of this source (including the playground) keep the defaults.
  const RELEASE_WEB_HOST = false;
  const WEB_REPLAY_RUNTIME = true;
  const WEB_PORTAL_RUNTIME = true;
  const WEB_COMMAND_BUFFER = true;
  const canvas = document.getElementById("stasis-canvas");
  const hud = RELEASE_WEB_HOST ? null : document.getElementById("stasis-hud");
  const performanceHudQueryEnabled = () => {
    if (!globalThis.location || typeof globalThis.location.search !== "string"
      || typeof URLSearchParams !== "function") return false;
    const value = new URLSearchParams(globalThis.location.search).get("stasis-hud");
    return ["1", "true", "on"].includes(String(value || "").trim().toLowerCase());
  };
  let performanceHudVisible = hud ? performanceHudQueryEnabled() : false;
  const setPerformanceHudVisible = visible => {
    performanceHudVisible = Boolean(visible);
    if (!hud) return;
    hud.hidden = !performanceHudVisible;
    if (hud.dataset) hud.dataset.visible = String(performanceHudVisible);
    if (typeof hud.setAttribute === "function") hud.setAttribute("aria-hidden", String(!performanceHudVisible));
  };
  if (hud) setPerformanceHudVisible(performanceHudVisible);
  const errorBox = document.getElementById("stasis-error");
  const loadingBox = document.getElementById("stasis-loading");
  const loadingStatus = document.getElementById("stasis-loading-status");
  const adControls = WEB_PORTAL_RUNTIME && document.getElementById("stasis-ad-controls");
  const adWatchButton = WEB_PORTAL_RUNTIME && document.getElementById("stasis-ad-watch");
  const adCancelButton = WEB_PORTAL_RUNTIME && document.getElementById("stasis-ad-cancel");
  const adStatus = WEB_PORTAL_RUNTIME && document.getElementById("stasis-ad-status");
  const setLoading = (message, state = "loading") => {
    if (!loadingBox) return;
    if (loadingStatus) loadingStatus.textContent = message;
    else loadingBox.textContent = message;
    loadingBox.dataset.failed = state === "failed" ? "true" : "false";
    loadingBox.dataset.hidden = state === "ready" ? "true" : "false";
  };
  // Startup progress: the Wasm download owns the first share of the bar and
  // settled startup assets own the rest. The bar never moves backward.
  const loadingProgress = document.getElementById("stasis-loading-progress");
  const LOADING_CODE_SHARE = 0.3;
  let loadingFraction = 0;
  const setLoadingProgress = fraction => {
    if (!(fraction > loadingFraction)) return;
    loadingFraction = Math.min(1, fraction);
    if (!loadingProgress) return;
    loadingProgress.setAttribute?.("aria-valuenow", String(Math.round(loadingFraction * 100)));
    loadingProgress.style?.setProperty?.("--stasis-loading-progress", String(loadingFraction));
  };
  // Every asset requested before the shell hides counts toward the bar,
  // whether main() loaded it or an early tick requested it. The packaged
  // asset count is the expected total, so the bar moves evenly even when
  // requests arrive one at a time. Without it, a spare slot keeps the bar
  // short of full until the shell actually hides.
  const startupLoadsExpected = () => Object.keys(game.asset_urls || {}).length;
  let startupLoadTotal = 0;
  let startupLoadSettled = 0;
  let loadingReleased = false;
  const trackStartupLoad = () => {
    if (loadingReleased) return () => {};
    startupLoadTotal += 1;
    let settled = false;
    return () => {
      if (settled) return;
      settled = true;
      startupLoadSettled += 1;
      setLoadingProgress(LOADING_CODE_SHARE + (1 - LOADING_CODE_SHARE) * startupLoadSettled
        / Math.max(startupLoadsExpected(), startupLoadTotal + 1));
    };
  };
  // After startup the game runs behind the shell, which stays up until no
  // tracked asset request has been outstanding for this long. Games that
  // request assets from tick() therefore keep the bar until those settle.
  const LOADING_QUIET_MS = 200;
  let loadingQuietSince = null;
  let loadingHolding = false;
  const beginLoadingHold = () => {
    loadingHolding = true;
    if (loadingBox?.dataset) loadingBox.dataset.holding = "true";
  };
  const advanceLoadingHold = timestamp => {
    if (!loadingHolding) return;
    if (startupLoadSettled < startupLoadTotal) {
      loadingQuietSince = null;
      return;
    }
    if (loadingQuietSince === null) loadingQuietSince = timestamp;
    if (timestamp - loadingQuietSince < LOADING_QUIET_MS) return;
    loadingHolding = false;
    loadingReleased = true;
    setLoadingProgress(1);
    setLoading("", "ready");
  };
  const keys = new Set();
  const heldScancodes = new Map();
  // HostFrame v4 reserves slot zero for mouse / primary touch compatibility.
  const pointers = Array.from({ length: 8 }, () => ({
    id: 0, x: 0, y: 0, clientX: null, clientY: null,
    dx: 0, dy: 0, hover: false, down: false, wentDown: false, wentUp: false, cancelPending: false
  }));
  const pointer = pointers[0];
  let externalActionGeneration = 0;
  let pendingExternalActionGeneration = 0;
  const commands = [];
  const playgroundBoot = RELEASE_WEB_HOST ? null : window.STASIS_PLAYGROUND_BOOT || null;
  const playgroundEnabled = playgroundBoot !== null;
  let playgroundMetadata = playgroundBoot?.metadata || null;
  let game = playgroundMetadata?.config || window.STASIS_GAME || { strings: {}, memory: {}, assets: {} };
  const hostKeyBase = 32;
  const hostKeyEnd = hostKeyBase + 512;
  const hostPointerI32End = hostKeyEnd + pointers.length * 4;
  const hostPointerF32End = pointers.length * 6;
  let inputSlots = observedInputSlots(game);
  let cachedHostFrameViews = null;
  const PLAYGROUND_PURE_IMPORTS = new Set([
    "sin_fast", "cos_fast", "stasis_jit_sin_fast", "stasis_jit_cos_fast",
  ]);
  const PLAYGROUND_REJECT_IMPORTS = new Set(["reject_code_swap", "stasis_jit_reject_code_swap"]);
  const PLAYGROUND_ALLOWED_IMPORTS = new Set([
    "sin_fast", "cos_fast", "stasis_jit_sin_fast", "stasis_jit_cos_fast",
    "print_i32", "print_int", "print_char", "print_string",
    "stasis_jit_print_i32", "stasis_jit_print_string",
    "sys_memcpy_i32", "sys_memcpy_f32",
    "sys_memmove_i32", "sys_memmove_f32",
    "stasis_jit_sys_memcpy_i32", "stasis_jit_sys_memcpy_f32",
    "stasis_jit_sys_memmove_i32", "stasis_jit_sys_memmove_f32",
    // @stasis-import web_input_axis begin
    "web_input_axis",
    // @stasis-import web_input_axis end
    // @stasis-import web_input_fire begin
    "web_input_fire",
    // @stasis-import web_input_fire end
    // @stasis-import web_pointer_x begin
    "web_pointer_x",
    // @stasis-import web_pointer_x end
    // @stasis-import web_pointer_down begin
    "web_pointer_down",
    // @stasis-import web_pointer_down end
    "web_begin_frame", "web_draw_rect", "web_draw_text",
    "gfx_load_sprite", "stasis_gfx_load_sprite", "gfx_release_sprite",
    "stasis_gfx_release_sprite", "stasis_jit_gfx_release_sprite",
    "gfx_release_font", "stasis_gfx_release_font", "stasis_jit_gfx_release_font",
    "font_status", "stasis_font_status", "stasis_jit_font_status",
    "stasis_jit_asset_request_sprite",
    "stasis_jit_asset_task_poll", "stasis_jit_asset_task_take_handle", "stasis_jit_asset_task_cancel",
    "load_font", "stasis_load_font", "measure_text", "stasis_measure_text", "stasis_jit_measure_text",
    "stasis_jit_sprite_load_path", "stasis_jit_sprite_from_indexed", "stasis_jit_sprite_from_rgba",
    "stasis_jit_gfx_published_generation",
    // @stasis-import stasis_jit_scene3d begin
    "stasis_jit_scene3d",
    // @stasis-import stasis_jit_scene3d end
    "stasis_jit_gfx_cache_text",
    "stasis_jit_text_run_load", "stasis_jit_text_run_replace",
    "reject_code_swap", "stasis_jit_reject_code_swap",
  ]);
  let playgroundGeneration = 0;
  let playgroundPaused = false;
  let playgroundSteps = 0;
  const PLAYGROUND_TICK_MS = 1000 / 60;
  const PLAYGROUND_MAX_CATCH_UP_TICKS = 5;
  const PLAYGROUND_RENDER_EARLY_TOLERANCE_MS = 1;
  let playgroundClockLastTimestamp = null;
  let playgroundClockAccumulator = 0;
  let playgroundClockSimulationTimestamp = null;
  let playgroundRenderDeadline = null;
  let playgroundRequestId = 0;
  let pendingPlaygroundSwap = null;
  const playgroundSnapshotScratch = new WeakMap();
  let resolvePlaygroundReady;
  let rejectPlaygroundReady;
  if (playgroundEnabled) {
    const playgroundReady = new Promise((resolve, reject) => {
      resolvePlaygroundReady = resolve;
      rejectPlaygroundReady = reject;
    });
    void playgroundReady.catch(() => {});
    window.STASIS_PLAYGROUND = Object.freeze({
      ready: playgroundReady,
      swap: request => queuePlaygroundSwap(request),
      pause: value => pausePlayground(value),
      step: () => stepPlayground(),
      snapshot: () => snapshotPlaygroundState(),
      get generation() { return playgroundGeneration; },
    });
  }
  const AD_STATE_FAILED = 4;
  const AD_PROVIDERS = WEB_PORTAL_RUNTIME && new Set(["crazygames", "gamemonetize", "gamedistribution", "poki"]);
  const portalProfile = WEB_PORTAL_RUNTIME && (game.portal && typeof game.portal === "object" ? game.portal : { provider: "none" });
  const portalProvider = WEB_PORTAL_RUNTIME && typeof portalProfile.provider === "string" && AD_PROVIDERS.has(portalProfile.provider)
    ? portalProfile.provider : "none";
  const unavailableAdLifecycle = WEB_PORTAL_RUNTIME && Object.freeze({
    request: () => 0,
    poll: () => AD_STATE_FAILED,
    gameplayBlocked: () => 0,
    takeReward: () => 0,
    release() {},
    lifecycle() {},
  });
  let adLifecycle = unavailableAdLifecycle;
  let setAdAudioPauseReason = () => {};
  let adGameplayBlocked = false;
  let currentAdGesture = null;
  const clearGameplayInput = () => {
    keys.clear();
    heldScancodes.clear();
    for (const p of pointers) {
      p.hover = p.down = p.wentDown = p.wentUp = p.cancelPending = false;
      p.clientX = p.clientY = null;
      p.x = p.y = p.dx = p.dy = 0;
    }
  };
  const isAdGameplayBlocked = () => {
    if (adGameplayBlocked) return true;
    try { return (adLifecycle.gameplayBlocked() | 0) !== 0; }
    catch { return false; }
  };
  const setAdGameplayBlocked = blocked => {
    adGameplayBlocked = Boolean(blocked);
    if (adGameplayBlocked) clearGameplayInput();
    if (document.body?.dataset) document.body.dataset.adGameplayBlocked = String(adGameplayBlocked);
  };
  const setAdStatus = message => {
    const text = String(message || "").slice(0, 256);
    if (adStatus) {
      adStatus.textContent = text;
      adStatus.hidden = !text;
    }
    if (document.body?.dataset) document.body.dataset.adStatus = text;
  };
  const updateAdGesture = gesture => {
    currentAdGesture = gesture && gesture.visible !== false ? gesture : null;
    if (adControls) adControls.hidden = !currentAdGesture;
    if (adWatchButton) {
      adWatchButton.disabled = !currentAdGesture || typeof currentAdGesture.activate !== "function";
      adWatchButton.textContent = currentAdGesture?.label || "Watch ad (touch or mouse required)";
    }
    if (!currentAdGesture && gesture?.visible === false) setAdStatus(gesture.message || "");
    else if (currentAdGesture) setAdStatus(gesture.message || "Use a mouse or touch to start this ad.");
  };
  WEB_PORTAL_RUNTIME && adWatchButton?.addEventListener("pointerup", event => {
    const activate = currentAdGesture?.activate;
    if (typeof activate !== "function") return;
    try {
      if (activate(event) !== true) {
        setAdStatus("Use the mouse or touch button to start the ad.");
      }
    }
    catch (error) { setAdStatus(`Ad could not start. ${String(error?.message || error)}`); }
  });
  WEB_PORTAL_RUNTIME && adWatchButton?.addEventListener("click", event => {
    if (event.detail === 0 && currentAdGesture) {
      setAdStatus("This portal requires a mouse or touch release to start the ad. You can cancel it with the button below.");
    }
  });
  WEB_PORTAL_RUNTIME && adCancelButton?.addEventListener("click", () => {
    try { currentAdGesture?.cancel?.(); }
    catch (error) { setAdStatus(`Ad request could not be canceled. ${String(error?.message || error)}`); }
  });
  const STRING_LITERAL_TABLE_VERSION = 1;
  let stringLiteralTableVersion = game.stringLiteralTableVersion ?? 1;
  const replaySource = (() => {
    if (!globalThis.location || typeof URLSearchParams !== "function") return null;
    return new URLSearchParams(globalThis.location.search).get("stasis-replay");
  })();
  const boundedReplayDiagnostic = error => String(error?.message || error || "replay failed").slice(0, 512);
  const publishReplayFailure = error => {
    const diagnostic = boundedReplayDiagnostic(error);
    if (document.body?.dataset) {
      document.body.dataset.replayState = "failed";
      document.body.dataset.replayError = diagnostic;
    }
    if (errorBox) errorBox.textContent = diagnostic;
    setLoading(`Replay stopped. ${diagnostic}`, "failed");
  };
  class StasisGpuError extends Error {
    constructor(message, cause) {
      super(message);
      // Keep the existing Error: text receipt while carrying an explicit
      // runtime type for failures that must never become a placeholder.
      this.name = "Error";
      this.stasisGpuError = true;
      if (cause !== undefined) this.cause = cause;
    }
  }
  class StasisConfigError extends Error {
    constructor(message) {
      super(message);
      this.name = "Error";
      this.stasisConfigError = true;
    }
  }
  const isGpuError = error => Boolean(error?.stasisGpuError);
  const isVisibleRuntimeError = error => isGpuError(error) || Boolean(error?.stasisConfigError);
  const gpuFailure = (message, cause) => isGpuError(cause)
    ? cause : new StasisGpuError(message || String(cause || "WebGL failure"), cause);
  const activeGpuErrors = new Map();
  const publishGpuError = (error, owner = "runtime") => {
    if (!error) return;
    activeGpuErrors.set(owner, error);
    if (document.body?.dataset) document.body.dataset.gpuError = String(error);
    if (errorBox) errorBox.textContent = String(error?.stack || error);
  };
  const clearGpuError = owner => {
    activeGpuErrors.delete(owner);
    const current = Array.from(activeGpuErrors.values()).at(-1);
    if (current) {
      if (document.body?.dataset) document.body.dataset.gpuError = String(current);
      if (errorBox) errorBox.textContent = String(current?.stack || current);
    } else {
      if (document.body?.dataset) delete document.body.dataset.gpuError;
      if (errorBox) errorBox.textContent = "";
    }
  };
  const hasAtlasBudget = Object.prototype.hasOwnProperty.call(game, "atlasBudgetBytes");
  const atlasBudgetBytes = hasAtlasBudget && Number.isSafeInteger(game.atlasBudgetBytes)
    && game.atlasBudgetBytes > 0 ? game.atlasBudgetBytes : null;
  const atlasBudgetError = hasAtlasBudget && atlasBudgetBytes === null
    ? new StasisConfigError("web.atlas_budget_bytes must be a positive JavaScript safe integer") : null;
  const hasSpriteAtlasPageSize = Object.prototype.hasOwnProperty.call(game, "spriteAtlasPageSize");
  const spriteAtlasPageSize = hasSpriteAtlasPageSize ? game.spriteAtlasPageSize : 2048;
  const spriteAtlasPageSizeError = !Number.isInteger(spriteAtlasPageSize)
    || spriteAtlasPageSize < 256 || spriteAtlasPageSize > 4096
    || (spriteAtlasPageSize & (spriteAtlasPageSize - 1)) !== 0
    ? new StasisConfigError("graphics.sprite_atlas_page_size must be a power of two between 256 and 4096") : null;
  const COLLECTION_VIEW_ABI_VERSION = 3;
  const collectionViewAbiVersion = game.collectionViewAbiVersion ?? 1;
  const sprites = new Map();
  const fonts = new Map();
  const fontLoads = new Map();
  const cachedText = new Map();
  const immutableTextHandles = new Map();
  // Keep these values aligned with the public AssetState enum in asset_tasks.stasis.
  const ASSET_STATE_NONE = 0;
  const ASSET_STATE_PENDING = 1;
  const ASSET_STATE_LOADING = 2;
  const ASSET_STATE_LOADED = 3;
  const ASSET_STATE_FAILED = 4;
  const ASSET_STATE_CANCELLED = 5;
  const TEXT_RUN_MAX_ENTRIES = 4096;
  const TEXT_RUN_MAX_BYTES = 262144;
  const DYNAMIC_TEXT_MAX_BYTES = 4096;
  let cachedTextBytes = 0;
  const preparedText = new Map();
  const PREPARED_TEXT_MAX_ENTRIES = 256;
  const PREPARED_TEXT_MAX_BYTES = 8 * 1024 * 1024;
  let preparedTextBytes = 0;
  let activeFrameTextCache = null;
  let activeFrameTextResources = null;
  const DISPLAY_MAX_DPR = 4;
  const DISPLAY_MIN_DPR = 0.5;
  const DISPLAY_MAX_BACKING_WIDTH = 8192;
  const DISPLAY_MAX_BACKING_HEIGHT = 8192;
  const DISPLAY_MAX_LOGICAL_DIMENSION = 8192;
  const DISPLAY_MAX_BACKING_BYTES = 64 * 1024 * 1024;
  const DISPLAY_MAX_RASTER_BYTES = 64 * 1024 * 1024;
  const DISPLAY_DENSITY_TIERS = Object.freeze([1, 1.25, 1.5, 2, 3, 4, 6, 8]);
  const RASTER_OPTIONS = "contain-center-high-smoothing-v1";
  const SPRITE_CACHE_MAX_BYTES = 64 * 1024 * 1024;
  const initialBackingDimension = (value, fallback) => {
    const number = Number(value);
    return Number.isFinite(number) && number >= 1 ? Math.round(number) : fallback;
  };
  const initialLogicalDimension = (name, backing) => {
    const attribute = `data-logical-${name.toLowerCase()}`;
    const value = Number(canvas.dataset?.[`logical${name}`] ?? canvas.getAttribute?.(attribute));
    return Number.isInteger(value) && value >= 1 && value <= DISPLAY_MAX_LOGICAL_DIMENSION
      ? value
      : Math.min(DISPLAY_MAX_LOGICAL_DIMENSION, backing);
  };
  const initialBackingWidth = initialBackingDimension(canvas.width, 640);
  const initialBackingHeight = initialBackingDimension(canvas.height, 360);
  const initialLogicalWidth = initialLogicalDimension("Width", initialBackingWidth);
  const initialLogicalHeight = initialLogicalDimension("Height", initialBackingHeight);
  const display = {
    logicalWidth: initialLogicalWidth,
    logicalHeight: initialLogicalHeight,
    availableWidth: 1,
    availableHeight: 1,
    cssWidth: 0,
    cssHeight: 0,
    backingWidth: initialBackingWidth,
    backingHeight: initialBackingHeight,
    rawDpr: 1,
    effectiveDpr: 1,
    scaleX: 1,
    scaleY: 1,
    contentScale: 1,
    rasterScale: 1,
    textRasterScale: 1,
    spriteRasterScale: 1,
    densityTier: 1,
    displayGeneration: 1,
    densityGeneration: 1,
    backingBytes: 0,
    fallback: "none",
    densityKey: "1",
    rasterScaleKey: "1",
  };
  let resizeGenerationPending = true;
  let logicalExtentPending = false;
  let onDensityChange = () => {};
  let onSpriteRasterScaleChange = () => {};
  let onTextRasterScaleChange = () => {};
  let spriteTierCache = new Map();
  let spriteCacheHits = 0;
  let spriteRasterCount = 0;
  let spriteDecodedCount = 0;
  let spriteStaleCount = 0;
  const spriteDecodedSources = new Set();
  let spriteCacheBytes = 0;
  let latestAssetResource;
  const MAX_SPRITE_CACHE_ENTRIES = 128;
  let nextHandle = 1;
  let instance;
  let replayController = null;
  let replayTick = 1;
  // @stasis-feature network begin
  const NETWORK_MAX_MESSAGE = 64 * 1024;
  const NETWORK_MAX_BUFFERED = 1024 * 1024;
  const networkClient = {
    socket: null, state: 0, error: 0, queue: [], queuedBytes: 0,
    outbound: [], outboundBytes: 0,
    resume: null, desiredSeat: -1, lastSequence: 0
  };
  const networkLocation = () => globalThis.location || null;
  const networkBytesFromHex = value => {
    if (typeof value !== "string" || value.length !== 32 || !/^[0-9a-f]{32}$/i.test(value)) return null;
    const bytes = new Uint8Array(16);
    for (let index = 0; index < bytes.length; index += 1) bytes[index] = parseInt(value.slice(index * 2, index * 2 + 2), 16);
    return bytes;
  };
  const networkResumeCredential = () => {
    const key = `stasis:resume:${networkLocation()?.origin || "unknown"}`;
    let value = null;
    try { value = localStorage.getItem(key); } catch (_) { value = null; }
    if (!networkBytesFromHex(value)) {
      const bytes = new Uint8Array(16);
      crypto.getRandomValues(bytes);
      value = Array.from(bytes, byte => byte.toString(16).padStart(2, "0")).join("");
      try { localStorage.setItem(key, value); } catch (_) { /* ephemeral storage is valid */ }
    }
    return value;
  };
  const networkCheckpointKey = credential => {
    // Keep the raw resume credential out of storage keys and all Wasm-visible
    // values while still separating metadata between adapter identities.
    let hash = 2166136261;
    const source = `${networkLocation()?.origin || "unknown"}:${credential}`;
    for (let index = 0; index < source.length; index += 1) {
      hash = Math.imul(hash ^ source.charCodeAt(index), 16777619) | 0;
    }
    return `stasis:checkpoint:${(hash >>> 0).toString(16).padStart(8, "0")}`;
  };
  const networkLoadCheckpoint = () => {
    // Non-network runtime tests and ordinary packages may not provide a
    // browser location/WebSocket.  Do not allocate adapter credentials there.
    if (!networkLocation() || typeof WebSocket !== "function") return;
    const credential = networkResumeCredential();
    let raw = null;
    try { raw = localStorage.getItem(networkCheckpointKey(credential)); } catch (_) { raw = null; }
    try {
      const checkpoint = JSON.parse(raw || "null");
      if (checkpoint && Number.isInteger(checkpoint.seat) && checkpoint.seat >= -1 && checkpoint.seat < 8
          && Number.isInteger(checkpoint.lastSequence) && checkpoint.lastSequence >= 0
          && checkpoint.lastSequence <= 0x7fffffff) {
        networkClient.desiredSeat = checkpoint.seat;
        networkClient.lastSequence = checkpoint.lastSequence;
      }
    } catch (_) {
      // Malformed adapter metadata falls back to a fresh seat/sequence.
    }
  };
  const networkPairingSecret = () => {
    const currentLocation = networkLocation();
    if (!currentLocation) return null;
    const fragment = new URLSearchParams(currentLocation.hash.startsWith("#") ? currentLocation.hash.slice(1) : currentLocation.hash);
    const secret = fragment.get("secret");
    return typeof secret === "string" && /^[0-9a-f]{32,128}$/i.test(secret) ? secret.toLowerCase() : null;
  };
  const networkEnqueue = bytes => {
    if (!(bytes instanceof Uint8Array) || bytes.byteLength > NETWORK_MAX_MESSAGE
      || bytes.byteLength + networkClient.queuedBytes > NETWORK_MAX_BUFFERED
      || networkClient.queue.length >= 256) { networkClient.error = -3; return false; }
    networkClient.queue.push(bytes.slice());
    networkClient.queuedBytes += bytes.byteLength;
    return true;
  };
  const networkConnect = () => {
    if (networkClient.socket && (networkClient.socket.readyState === WebSocket.OPEN || networkClient.socket.readyState === WebSocket.CONNECTING)) return 0;
    const secret = networkPairingSecret();
    const currentLocation = networkLocation();
    if (!secret || !currentLocation || typeof WebSocket !== "function") { networkClient.state = -4; networkClient.error = -4; return -4; }
    const credential = networkResumeCredential();
    const protocol = `stasis-resume-v1.${credential}`;
    const socketUrl = `${currentLocation.protocol === "https:" ? "wss:" : "ws:"}//${currentLocation.host}/session`;
    try {
      const socket = new WebSocket(socketUrl, ["stasis-v1", secret, protocol]);
      socket.binaryType = "arraybuffer";
      socket.onopen = () => {
        networkClient.state = 1;
        networkClient.error = 0;
        while (networkClient.outbound.length > 0) {
          const bytes = networkClient.outbound.shift();
          networkClient.outboundBytes -= bytes.byteLength;
          try { socket.send(bytes); } catch (_) { networkClient.error = -2; break; }
        }
      };
      socket.onmessage = event => {
        const bytes = event.data instanceof ArrayBuffer ? new Uint8Array(event.data) : null;
        if (bytes) networkEnqueue(bytes);
        else networkClient.error = -2;
      };
      socket.onerror = () => { networkClient.state = -2; networkClient.error = -2; };
      socket.onclose = () => { networkClient.state = 0; networkClient.socket = null; };
      networkClient.socket = socket;
      networkClient.state = 2;
      return 0;
    } catch (_) { networkClient.state = -2; networkClient.error = -2; return -2; }
  };
  const networkPoll = (data, len, _lengthAddr, _charLengthAddr, capacity) => {
    const buffer = arrayWindow(data, len);
    if (!buffer || !Number.isInteger(capacity) || capacity < 0 || capacity > len) return -1;
    const next = networkClient.queue[0];
    if (!next) return networkClient.error || 0;
    if (next.byteLength > capacity) return -1;
    new Uint8Array(buffer, data, next.byteLength).set(next);
    networkClient.queue.shift();
    networkClient.queuedBytes -= next.byteLength;
    return next.byteLength;
  };
  const networkSend = (data, len, _lengthAddr, _charLengthAddr, length) => {
    const buffer = arrayWindow(data, len);
    if (!buffer || !Number.isInteger(length) || length < 0 || length > NETWORK_MAX_MESSAGE || length > len) return -1;
    const bytes = new Uint8Array(buffer, data, length).slice();
    if (!networkClient.socket || networkClient.socket.readyState === WebSocket.CONNECTING) {
      if (networkClient.outboundBytes + length > NETWORK_MAX_BUFFERED || networkClient.outbound.length >= 256) return -3;
      networkClient.outbound.push(bytes);
      networkClient.outboundBytes += length;
      return 0;
    }
    if (networkClient.socket.readyState !== WebSocket.OPEN) return -2;
    try { networkClient.socket.send(bytes); return 0; } catch (_) { networkClient.error = -2; return -2; }
  };
  const networkCheckpoint = (seat, lastSequence) => {
    if (!Number.isInteger(seat) || seat < -1 || seat >= 8
        || !Number.isInteger(lastSequence) || lastSequence < 0
        || lastSequence > 0x7fffffff) {
      networkClient.error = -1;
      return -1;
    }
    networkClient.desiredSeat = seat;
    networkClient.lastSequence = lastSequence;
    try {
      localStorage.setItem(networkCheckpointKey(networkResumeCredential()), JSON.stringify({ seat, lastSequence }));
    } catch (_) {
      // Storage denial leaves the in-memory checkpoint valid for this page.
    }
    return 0;
  };
  if (!playgroundEnabled) networkLoadCheckpoint();
  // @stasis-feature network end
  // @stasis-feature audio begin
  for (const name of [
    "web_play_tone",
    "stasis_jit_asset_request_audio",
    "audio_init", "audio_shutdown", "audio_is_available", "audio_get_sample_rate",
    "audio_get_channels", "audio_get_queued_frames", "audio_get_underruns", "audio_push_f32_interleaved",
    "stasis_jit_audio_init", "stasis_jit_audio_shutdown", "stasis_jit_audio_is_available",
    "stasis_jit_audio_get_sample_rate", "stasis_jit_audio_get_channels",
    "stasis_jit_audio_get_queued_frames", "stasis_jit_audio_get_underruns",
    "stasis_jit_audio_push_f32_interleaved", "audio_load_wav", "audio_release", "audio_play",
    "audio_stop", "audio_voice_is_playing", "audio_voice_set_paused", "audio_voice_set_volume_pan",
    "stasis_jit_audio_play", "stasis_jit_audio_stop", "stasis_jit_audio_voice_is_playing",
    "stasis_jit_audio_voice_set_paused", "stasis_jit_audio_voice_set_volume_pan",
    "stasis_jit_audio_load_music", "stasis_jit_audio_load_effect", "stasis_jit_audio_play_music",
    "stasis_jit_audio_play_effect", "stasis_jit_audio_stop_music", "stasis_jit_audio_pause_music",
    "stasis_jit_audio_set_music_volume",
  ]) PLAYGROUND_ALLOWED_IMPORTS.add(name);
  let audioContext;
  let audioEnablePromise;
  let audioEvents = 0;
  let audioSampleRate = 48000;
  let audioChannels = 2;
  let audioNextStart = 0;
  let audioUnderruns = 0;
  const audioStreamSources = new Set();
  let audioStreamActive = false;
  let audioStreamCapacity = 8192;
  const audioLifecycleReasons = new Set();
  let audioWasRunningBeforeLifecycleSuspend = false;
  let audioLifecycleResumeInFlight = false;
  let audioLifecycleResumeToken = 0;
  let audioResumeRequestedByGesture = false;
  let pendingAudioFrames = 0;
  let nextAudioVoiceHandle = 1;
  let nextAudioVoiceGeneration = 1;
  const audioAssets = new Map();
  const audioVoices = new Map();
  const pendingAudio = [];
  // Keep pre-gesture PCM short enough to unlock without replaying stale gameplay.
  const PENDING_AUDIO_SECONDS = 0.1;
  const PENDING_AUDIO_ENTRY_LIMIT = 32;
  const MAX_AUDIO_VOICES = 32;
  const MAX_AUDIO_VOICE_HANDLE = 0x7fffffff;
  // @stasis-feature audio end
  const assetTasks = new Map();
  let nextAssetTask = 1;
  const volatileStorage = new Map();
  let clipboardText = "";
  let frames = 0;
  let tickIndex = 0;
  let resized = true;
  let lastWindowRequest = -1;
  let pendingFullscreen;
  let worstTick = 0;
  let worstRender = 0;
  let worstWasmRender = 0;
  let worstBrowserReplay = 0;
  let worstFrameWork = 0;
  const PERF_ROLLING_CAPACITY = 1200;
  const performanceWorstTimes = hud ? new Float64Array(PERF_ROLLING_CAPACITY) : null;
  const performanceWorstValues = hud ? Array.from({ length: 5 }, () => new Float64Array(PERF_ROLLING_CAPACITY)) : null;
  let performanceWorstNext = 0;
  let performanceWorstCount = 0;
  const recordPerformanceWorst = (now, tick, render, wasm, replay, frameWork) => {
    performanceWorstTimes[performanceWorstNext] = now;
    performanceWorstValues[0][performanceWorstNext] = tick;
    performanceWorstValues[1][performanceWorstNext] = render;
    performanceWorstValues[2][performanceWorstNext] = wasm;
    performanceWorstValues[3][performanceWorstNext] = replay;
    performanceWorstValues[4][performanceWorstNext] = frameWork;
    performanceWorstNext = (performanceWorstNext + 1) % PERF_ROLLING_CAPACITY;
    if (performanceWorstCount < PERF_ROLLING_CAPACITY) performanceWorstCount += 1;
    const cutoff = now - 5000;
    for (let metric = 0; metric < 5; metric += 1) {
      let maximum = 0;
      for (let sample = 0; sample < performanceWorstCount; sample += 1) {
        if (performanceWorstTimes[sample] >= cutoff) maximum = Math.max(maximum, performanceWorstValues[metric][sample]);
      }
      if (metric === 0) worstTick = maximum;
      else if (metric === 1) worstRender = maximum;
      else if (metric === 2) worstWasmRender = maximum;
      else if (metric === 3) worstBrowserReplay = maximum;
      else worstFrameWork = maximum;
    }
  };
  const performanceWorkload = {
    commands: 0, lines: 0, rectangles: 0, sprites: 0, text: 0,
    instances: 0, batches: 0, drawCalls: 0, composites: 0,
    renderSubmissions: 0, uploadedBytes: 0,
    textureBinds: 0, atlasTransitions: 0, pipelineBoundaries: 0,
    atlasPages: -1, atlasLiveEntries: -1, atlasAllocatedBytes: -1,
    atlasUploadCount: -1, atlasUploadBytes: -1
  };
  let performanceBackend = "WebGL2";
  let gpuBatcher;
  let webglLifecycleInstalled = false;
  let loseWebGlRenderer = () => {};
  // Keep the production gfx_cmd decoder values named and mechanically checked
  // against runtime/stasis_render_contract.h by the ABI gate.
  const GFX_CMD_MAGIC = 0x47584631;
  const GFX_CMD_VERSION = 8;
  const GFX_CMD_LEGACY_VERSION = 7;
  const GFX_FLAG_CLEAR = 1;
  const GFX_FLAG_PRESENT = 2;
  const GFX_I_MAGIC = 0;
  const GFX_I_VERSION = 1;
  const GFX_I_FLAGS = 2;
  const GFX_I_LINE_COUNT = 3;
  const GFX_I_SPRITE_COUNT = 4;
  const GFX_I_TEXT_COUNT = 7;
  const GFX_I_TEXT_BYTES_USED = 9;
  const GFX_I_ORDER_COUNT = 22;
  const GFX_I_RECT_COUNT = 24;
  const GFX_I_CLIP_COUNT = 27;
  const GFX_I_SPRITE_RUN_COUNT = 29;
  const GFX_I_SPRITE_BASE = 32;
  const GFX_I_TEXT_BASE = 12320;
  const GFX_I_SPRITE_RUN_BASE = 18464;
  const GFX_I_ORDER_BASE = 51232;
  const GFX_F_CLEAR_BASE = 0;
  const GFX_F_LINE_BASE = 4;
  const GFX_F_SPRITE_BASE = 80004;
  const GFX_F_RECT_REVERSE_BASE = 79996;
  const GFX_F_TEXT_BASE = 133252;
  const GFX_F_CLIP_BASE = 145540;
  const GFX_MAX_GEOMETRY = 10000;
  const GFX_GEOMETRY_STRIDE_F32 = 8;
  const GFX_MAX_LINES = GFX_MAX_GEOMETRY;
  const GFX_LINE_STRIDE_F32 = GFX_GEOMETRY_STRIDE_F32;
  const GFX_MAX_SPRITES = 4096;
  const GFX_SPRITE_STRIDE_I32 = 3;
  const GFX_SPRITE_INSTANCE_FULL_SOURCE = 1;
  const GFX_SPRITE_STRIDE_F32 = 13;
  const GFX_MAX_SPRITE_RUNS = 4096;
  const GFX_SPRITE_RUN_STRIDE_I32 = 8;
  const GFX_MAX_TEXT = 2048;
  const GFX_TEXT_STRIDE_I32 = 3;
  const GFX_TEXT_STRIDE_F32 = 6;
  const GFX_TEXT_MAX_BYTES = 65536;
  const GFX_MAX_CLIPS = 256;
  const GFX_CLIP_STRIDE_F32 = 4;
  const GFX_MAX_ORDER = GFX_MAX_LINES + GFX_MAX_SPRITES + GFX_MAX_TEXT + GFX_MAX_CLIPS * 2;
  const GFX_ORDER_KIND_SCALE = 16384;
  const GFX_ORDER_LINE = 1;
  const GFX_ORDER_SPRITE = 2;
  const GFX_ORDER_TEXT = 3;
  const GFX_ORDER_RECT = 4;
  const GFX_ORDER_CLIP_PUSH = 5;
  const GFX_ORDER_CLIP_POP = 6;
  const SPRITE_CAP = GFX_MAX_SPRITES;
  const spriteScratch = new Float32Array(SPRITE_CAP * 16);
  // WebGL exposes MAX_TEXTURE_SIZE on real contexts; retain the historical
  // fallback only for test/minimal contexts that do not expose the query.
  const ATLAS_PAGE_MAX = 4096;
  const ATLAS_PAGE_MIN = 256;
  const TEXT_ATLAS_PAGE_SIZE = 512;
  const ATLAS_PADDING = 2;
  const startedAt = performance.now();

  let preparationCanvas;
  let preparationContext;
  let missingSpriteResource;
  const resourcePreparationContext = () => {
    preparationCanvas ||= document.createElement?.("canvas");
    preparationContext ||= preparationCanvas?.getContext?.("2d", { alpha: true });
    if (!preparationCanvas || !preparationContext) throw new Error("Canvas2D resource preparation unavailable");
    return { canvas: preparationCanvas, context: preparationContext };
  };
  const deterministicMissingSprite = () => {
    if (missingSpriteResource) return missingSpriteResource;
    const surface = document.createElement?.("canvas");
    const preparation = surface?.getContext?.("2d", { alpha: true });
    if (!surface || !preparation) throw new Error("Canvas2D placeholder resource preparation unavailable");
    surface.width = 2;
    surface.height = 2;
    preparation.fillStyle = "#ff00ff";
    preparation.fillRect(0, 0, 2, 2);
    preparation.fillStyle = "#111111";
    preparation.fillRect(1, 0, 1, 1);
    preparation.fillRect(0, 1, 1, 1);
    missingSpriteResource = {
      ready: true, drawable: surface, width: 2, height: 2, generation: 1,
      missing: true
    };
    return missingSpriteResource;
  };
  // Array and text arguments of an env import arrive as four i32 words:
  // data (memory offset of element 0), len (capacity), lengthAddr and
  // charLengthAddr (offsets of the i32 `.length` / `.char_length` cells, or 0).
  const linearBuffer = () => {
    const buffer = instance?.exports?.memory?.buffer;
    return buffer && typeof buffer.byteLength === "number" ? buffer : null;
  };
  const arrayWindow = (data, len, elementBytes = 1) => {
    const buffer = linearBuffer();
    if (!buffer || !Number.isSafeInteger(data) || !Number.isSafeInteger(len)
      || data < 0 || len < 0 || data + len * elementBytes > buffer.byteLength) return null;
    return buffer;
  };
  const cellAddressOk = (buffer, address) =>
    Number.isSafeInteger(address) && address > 0 && address + 4 <= buffer.byteLength;
  const textBytes = (data, len, lengthAddr) => {
    const buffer = arrayWindow(data, len);
    if (!buffer || !cellAddressOk(buffer, lengthAddr)) return null;
    const length = new DataView(buffer).getInt32(lengthAddr, true);
    return length >= 0 && length <= len ? new Uint8Array(buffer, data, length) : null;
  };
  const textValue = (data, len, lengthAddr, maxBytes = Number.POSITIVE_INFINITY) => {
    const bytes = textBytes(data, len, lengthAddr);
    if (!bytes || bytes.length > maxBytes) return null;
    try {
      return { text: new TextDecoder("utf-8", { fatal: true }).decode(bytes), bytes: bytes.length };
    } catch {
      return null;
    }
  };
  const stringValue = (data, len, lengthAddr) => textValue(data, len, lengthAddr)?.text ?? "";
  // Writes at most `len` bytes, then the length cell and, when it is a separate
  // cell, the char-length cell.
  const writeTextBytes = (data, len, lengthAddr, charLengthAddr, bytes, chars) => {
    const buffer = arrayWindow(data, len);
    if (!buffer || bytes.length > len) return false;
    new Uint8Array(buffer, data, bytes.length).set(bytes);
    const view = new DataView(buffer);
    if (cellAddressOk(buffer, lengthAddr)) view.setInt32(lengthAddr, bytes.length, true);
    if (charLengthAddr !== lengthAddr && cellAddressOk(buffer, charLengthAddr)) {
      view.setInt32(charLengthAddr, chars, true);
    }
    return true;
  };
  const assetKey = value => {
    if (value === "/assets") return "assets";
    if (value.startsWith("/assets/")) return value.slice(1);
    return value.replace(/^(?:\.\.\/|\.\/)+/, "");
  };
  const assetValue = path => {
    const key = assetKey(path);
    const overrides = game.assets || {};
    if (Object.prototype.hasOwnProperty.call(overrides, key)) return overrides[key];
    const urls = game.asset_urls || {};
    if (Object.prototype.hasOwnProperty.call(urls, key)) return urls[key];
    return playgroundEnabled ? "data:," : key;
  };
  const assetMetadata = path => {
    const key = assetKey(path);
    return game.asset_metadata?.[key] || game.assetMetadata?.[key] || null;
  };
  const finitePositive = (value, fallback = 0) =>
    Number.isFinite(Number(value)) && Number(value) > 0 ? Number(value) : fallback;
  const boundedInteger = (value, minimum, maximum, fallback, floorValue = false) => {
    const number = Number(value);
    return Number.isFinite(number)
      ? Math.max(minimum, Math.min(maximum, floorValue ? Math.floor(number) : Math.round(number)))
      : fallback;
  };
  const displayNumber = value => Number.isFinite(value) ? String(Number(value.toFixed(6))) : "0";
  const setCanvasMetadata = (name, value) => {
    const text = String(value);
    if (canvas.dataset && canvas.dataset[name] !== text) canvas.dataset[name] = text;
    else if (!canvas.dataset && typeof canvas.setAttribute === "function") {
      const attribute = `data-${name.replace(/[A-Z]/g, letter => `-${letter.toLowerCase()}`)}`;
      if (canvas.getAttribute?.(attribute) !== text) canvas.setAttribute(attribute, text);
    }
  };
  const publishDisplayReceipt = () => {
    if (!document.body?.dataset) return;
    const data = document.body.dataset;
    data.logicalWidth = displayNumber(display.logicalWidth);
    data.logicalHeight = displayNumber(display.logicalHeight);
    data.availableWidth = displayNumber(display.availableWidth);
    data.availableHeight = displayNumber(display.availableHeight);
    data.cssWidth = displayNumber(display.cssWidth);
    data.cssHeight = displayNumber(display.cssHeight);
    data.backingWidth = String(display.backingWidth);
    data.backingHeight = String(display.backingHeight);
    data.backingBytes = String(display.backingBytes);
    data.devicePixelRatio = displayNumber(display.rawDpr);
    data.effectiveDpr = displayNumber(display.effectiveDpr);
    data.contentScale = displayNumber(display.contentScale);
    data.rasterScale = displayNumber(display.rasterScale);
    data.textRasterScale = displayNumber(display.textRasterScale);
    data.densityTier = displayNumber(display.densityTier);
    data.displayGeneration = String(display.displayGeneration);
    data.densityGeneration = String(display.densityGeneration);
    data.backingFallback = display.fallback;
    data.backingCap = display.fallback === "none" ? "none" : "capped";
    data.spriteCacheHits = String(spriteCacheHits);
    data.spriteRasterCount = String(spriteRasterCount);
    data.spriteDecodedCount = String(spriteDecodedCount);
    data.spriteStaleCount = String(spriteStaleCount);
    data.assetCacheBytes = String(spriteCacheBytes);
    data.assetCacheFallback = spriteCacheBytes > SPRITE_CACHE_MAX_BYTES ? "memory-cap" : "none";
    if (latestAssetResource) {
      const resource = latestAssetResource;
      const metadata = resource.metadata || {};
      data.assetSource = resource.source;
      data.assetSourceIdentity = resource.sourceIdentity || "";
      data.assetSourceWidth = String(resource.sourceWidth || metadata.source_width || 0);
      data.assetSourceHeight = String(resource.sourceHeight || metadata.source_height || 0);
      data.assetSourceBytes = String(resource.sourceBytes || metadata.source_bytes || 0);
      data.assetPreparedWidth = String(resource.width || 0);
      data.assetPreparedHeight = String(resource.height || 0);
      data.assetPreparedBytes = String((resource.width || 0) * (resource.height || 0) * 4);
      data.assetPreparedFileBytes = String(metadata.prepared_bytes || 0);
      data.assetPreparedTier = displayNumber(resource.tier || 0);
      data.assetLogicalWidth = String(resource.logicalWidth || 0);
      data.assetLogicalHeight = String(resource.logicalHeight || 0);
      data.assetTierKey = resource.tierKey || "";
      data.assetFallback = resource.fallback || "none";
      data.assetDecodedWidth = String(resource.decodedWidth || 0);
      data.assetDecodedHeight = String(resource.decodedHeight || 0);
      data.assetDecodedBytes = String(resource.decodedBytes || 0);
      data.assetGeneration = String(resource.generation || 0);
      data.assetReady = resource.ready ? "true" : "false";
      data.assetRefreshState = resource.refreshing
        ? "pending" : resource.refreshError ? "failed" : "none";
      data.assetRefresh = data.assetRefreshState;
      data.assetRefreshError = resource.refreshError
        ? String(resource.refreshError?.message || resource.refreshError) : "";
      data.assetRefreshFallback = resource.refreshFallback || "none";
    }
    const atlas = gpuBatcher?.metrics?.();
    data.assetAtlasWidth = String(atlas?.width || 0);
    data.assetAtlasHeight = String(atlas?.height || 0);
    data.assetAtlasBytes = String(atlas?.allocatedBytes || 0);
    data.assetAtlasGeneration = String(atlas?.generation || 0);
    data.assetAtlasFallback = document.body.dataset.atlasFallback || "none";
  };
  const displayCssExtent = (bounds = canvas.getBoundingClientRect?.() || {}) => {
    const width = finitePositive(bounds.width)
      || finitePositive(canvas.clientWidth)
      || display.cssWidth
      || display.logicalWidth;
    const height = finitePositive(bounds.height)
      || finitePositive(canvas.clientHeight)
      || display.cssHeight
      || display.logicalHeight;
    return { width, height };
  };
  const availablePresentationExtent = () => {
    const published = window.STASIS_AVAILABLE_VIEWPORT;
    const visual = window.visualViewport;
    const styles = typeof getComputedStyle === "function" ? getComputedStyle(document.body) : null;
    const inset = side => {
      const value = styles && parseFloat(styles.getPropertyValue(`padding-${side}`));
      return Number.isFinite(value) && value > 0 ? value : 0;
    };
    const bounded = value => Math.max(1, Math.min(0x7fffffff, finitePositive(value, 1)));
    const viewportWidth = finitePositive(published?.width)
      || finitePositive(visual?.width)
      || finitePositive(document.documentElement?.clientWidth)
      || finitePositive(window.innerWidth)
      || finitePositive(globalThis.screen?.width) / finitePositive(globalThis.devicePixelRatio, 1);
    const viewportHeight = finitePositive(published?.height)
      || finitePositive(visual?.height)
      || finitePositive(document.documentElement?.clientHeight)
      || finitePositive(window.innerHeight)
      || finitePositive(globalThis.screen?.height) / finitePositive(globalThis.devicePixelRatio, 1);
    if (finitePositive(published?.width) && finitePositive(published?.height)) {
      return { width: bounded(published.width), height: bounded(published.height) };
    }
    return {
      width: bounded(viewportWidth - inset("left") - inset("right")),
      height: bounded(viewportHeight - inset("top") - inset("bottom"))
    };
  };
  const densityTierFor = scale =>
    DISPLAY_DENSITY_TIERS.find(tier => tier + 1e-9 >= scale) || DISPLAY_DENSITY_TIERS.at(-1);
  const requestDisplaySync = () => {
    resized = true;
  };
  const syncDisplayState = bounds => {
    // Older test hosts without a dataset had no separate logical metadata.
    // Preserve their explicit intrinsic resize behavior while real browsers
    // always use the data-logical-* contract above the physical backing.
    if (!canvas.dataset && !logicalExtentPending
      && (canvas.width !== display.backingWidth || canvas.height !== display.backingHeight)) {
      display.logicalWidth = boundedInteger(canvas.width, 1, DISPLAY_MAX_BACKING_WIDTH, display.logicalWidth);
      display.logicalHeight = boundedInteger(canvas.height, 1, DISPLAY_MAX_BACKING_HEIGHT, display.logicalHeight);
      logicalExtentPending = true;
    }
    const extent = displayCssExtent(bounds);
    const available = availablePresentationExtent();
    const requestedDpr = finitePositive(globalThis.devicePixelRatio, 1);
    // Keep the browser's requested DPR observable for host metrics and
    // receipts. Backing allocation has its own bounded DPR so an unusually
    // dense display cannot bypass the physical-size and byte caps below.
    const backingDpr = Math.max(DISPLAY_MIN_DPR, Math.min(DISPLAY_MAX_DPR, requestedDpr));
    const requestedWidth = Math.max(1, Math.round(extent.width * backingDpr));
    const requestedHeight = Math.max(1, Math.round(extent.height * backingDpr));
    const requestedBytes = requestedWidth * requestedHeight * 4;
    const dimensionScale = Math.min(
      1,
      DISPLAY_MAX_BACKING_WIDTH / requestedWidth,
      DISPLAY_MAX_BACKING_HEIGHT / requestedHeight
    );
    const byteScale = requestedBytes > DISPLAY_MAX_BACKING_BYTES
      ? Math.sqrt(DISPLAY_MAX_BACKING_BYTES / requestedBytes)
      : 1;
    const capScale = Math.min(1, dimensionScale, byteScale);
    const effectiveDpr = backingDpr * capScale;
    let backingWidth = boundedInteger(
      extent.width * effectiveDpr, 1, DISPLAY_MAX_BACKING_WIDTH, 1
    );
    let backingHeight = boundedInteger(
      extent.height * effectiveDpr, 1, DISPLAY_MAX_BACKING_HEIGHT, 1
    );
    while (backingWidth * backingHeight * 4 > DISPLAY_MAX_BACKING_BYTES
      && (backingWidth > 1 || backingHeight > 1)) {
      const correction = Math.sqrt(DISPLAY_MAX_BACKING_BYTES / (backingWidth * backingHeight * 4));
      const nextWidth = Math.max(1, Math.floor(backingWidth * correction));
      const nextHeight = Math.max(1, Math.floor(backingHeight * correction));
      if (nextWidth === backingWidth && nextHeight === backingHeight) {
        if (backingWidth >= backingHeight) backingWidth -= 1;
        else backingHeight -= 1;
      } else {
        backingWidth = nextWidth;
        backingHeight = nextHeight;
      }
    }
    const scaleX = backingWidth / Math.max(1, display.logicalWidth);
    const scaleY = backingHeight / Math.max(1, display.logicalHeight);
    const contentScale = Math.min(scaleX, scaleY);
    const rasterScale = Math.max(1, Math.min(8, contentScale));
    const densityTier = densityTierFor(rasterScale);
    // Prepared pixels must cover both axes of the actual framebuffer transform.
    // Round up to a reusable tier where possible, then use the true scale above
    // it. Resource limits and insufficient source detail remain explicit outcomes.
    const physicalScale = Math.max(1, scaleX, scaleY);
    const textRasterScale = Math.max(physicalScale, densityTierFor(physicalScale));
    const textRasterScaleChanged = display.textRasterScale !== textRasterScale;
    const spriteRasterScaleChanged = display.spriteRasterScale !== textRasterScale;
    const fallback = [
      requestedDpr !== backingDpr ? "dpr" : "",
      dimensionScale < 1 ? "dimension" : "",
      byteScale < 1 ? "bytes" : ""
    ].filter(Boolean).join(",") || "none";
    const extentChanged = logicalExtentPending
      || display.cssWidth !== extent.width
      || display.cssHeight !== extent.height
      || display.availableWidth !== available.width
      || display.availableHeight !== available.height
      || display.backingWidth !== backingWidth
      || display.backingHeight !== backingHeight
      || display.logicalWidth <= 0 || display.logicalHeight <= 0;
    const densityTierChanged = display.densityKey !== String(densityTier);
    const rasterScaleKey = String(rasterScale);
    const rasterScaleChanged = display.rasterScaleKey !== rasterScaleKey;
    display.cssWidth = extent.width;
    display.cssHeight = extent.height;
    display.availableWidth = available.width;
    display.availableHeight = available.height;
    display.rawDpr = requestedDpr;
    display.effectiveDpr = effectiveDpr;
    display.backingWidth = backingWidth;
    display.backingHeight = backingHeight;
    display.scaleX = scaleX;
    display.scaleY = scaleY;
    display.contentScale = contentScale;
    display.rasterScale = rasterScale;
    display.textRasterScale = textRasterScale;
    display.spriteRasterScale = textRasterScale;
    display.densityTier = densityTier;
    display.backingBytes = backingWidth * backingHeight * 4;
    display.fallback = fallback || "none";
    if (extentChanged && !resizeGenerationPending) {
      display.displayGeneration += 1;
      resizeGenerationPending = true;
    } else if (extentChanged) {
      resized = true;
    }
    if (rasterScaleChanged) {
      display.rasterScaleKey = rasterScaleKey;
      display.densityGeneration += 1;
      resized = true;
    }
    if (densityTierChanged) {
      display.densityKey = String(densityTier);
      onDensityChange();
    }
    if (spriteRasterScaleChanged) onSpriteRasterScaleChange();
    if (textRasterScaleChanged) onTextRasterScaleChange();
    if (canvas.width !== backingWidth) canvas.width = backingWidth;
    if (canvas.height !== backingHeight) canvas.height = backingHeight;
    logicalExtentPending = false;
    setCanvasMetadata("logicalWidth", display.logicalWidth);
    setCanvasMetadata("logicalHeight", display.logicalHeight);
    publishDisplayReceipt();
    return display;
  };
  const setLogicalCanvas = (width, height) => {
    const nextWidth = boundedInteger(width, 1, DISPLAY_MAX_BACKING_WIDTH, display.logicalWidth);
    const nextHeight = boundedInteger(height, 1, DISPLAY_MAX_BACKING_HEIGHT, display.logicalHeight);
    if (display.logicalWidth === nextWidth && display.logicalHeight === nextHeight) {
      syncDisplayState();
      return;
    }
    display.logicalWidth = nextWidth;
    display.logicalHeight = nextHeight;
    logicalExtentPending = true;
    setCanvasMetadata("logicalWidth", nextWidth);
    setCanvasMetadata("logicalHeight", nextHeight);
    window.STASIS_REFIT_VIEWPORT?.();
    syncDisplayState();
  };
  const displaySnapshot = () => ({
    logicalWidth: display.logicalWidth,
    logicalHeight: display.logicalHeight,
    availableWidth: display.availableWidth,
    availableHeight: display.availableHeight,
    cssWidth: display.cssWidth,
    cssHeight: display.cssHeight,
    backingWidth: display.backingWidth,
    backingHeight: display.backingHeight,
    rawDpr: display.rawDpr,
    effectiveDpr: display.effectiveDpr,
    scaleX: display.scaleX,
    scaleY: display.scaleY,
    contentScale: display.contentScale,
    rasterScale: display.rasterScale,
    densityTier: display.densityTier,
    displayGeneration: display.displayGeneration,
    densityGeneration: display.densityGeneration,
    backingBytes: display.backingBytes,
    fallback: display.fallback,
  });
  const hostDesktopDimension = (screenExtent, cssExtent) => {
    const fallback = finitePositive(cssExtent, 1);
    const extent = finitePositive(screenExtent);
    const pixels = extent > 0 ? extent * display.rawDpr : fallback;
    return boundedInteger(pixels, 1, 0x7fffffff, Math.round(fallback));
  };
  setCanvasMetadata("logicalWidth", display.logicalWidth);
  setCanvasMetadata("logicalHeight", display.logicalHeight);
  window.STASIS_DISPLAY_RECEIPT = displaySnapshot;
  if (globalThis.STASIS_CHARACTERIZATION_TEST === true) {
    window.__STASIS_DISPLAY__ = displaySnapshot;
  }
  const storageKey = (scope, key) => {
    const scopeText = textValue(...scope);
    const keyText = textValue(...key);
    return scopeText && keyText ? `stasis:${scopeText.text}:${keyText.text}` : null;
  };
  const storageGet = key => {
    try { return localStorage.getItem(key); } catch (_) { return volatileStorage.get(key) ?? null; }
  };
  const storageSet = (key, value) => {
    try { localStorage.setItem(key, value); } catch (_) { volatileStorage.set(key, value); }
    return 1;
  };
  // Keep the browser runtime as the source of truth for characterization.  The
  // hook is opt-in and only exists in deterministic test VMs; published pages
  // do not expose internal storage or network state.
  if (globalThis.STASIS_CHARACTERIZATION_TEST === true) {
    window.__STASIS_CHARACTERIZATION__ = {
      storageKey,
      storageGet,
      storageSet,
      networkCheckpoint,
      networkCheckpointKey,
      networkLoadCheckpoint,
      networkConnect,
      networkPoll,
      networkSend,
      networkClient,
    };
  }
  const readAscii = (data, len, length) => {
    const buffer = arrayWindow(data, len);
    if (!buffer || !Number.isInteger(length) || length < 0 || length > len) return "";
    return String.fromCharCode(...new Uint8Array(buffer, data, length));
  };
  const readPrintableAscii = (data, len, length) => {
    const buffer = arrayWindow(data, len);
    if (!buffer || !Number.isSafeInteger(length) || length < 0 || length > len) return null;
    const bytes = new Uint8Array(buffer, data, length);
    for (const byte of bytes) if (byte < 32 || byte > 126) return null;
    return String.fromCharCode(...bytes);
  };
  const writeAscii = (data, len, lengthAddr, charLengthAddr, capacity, value) => {
    const buffer = arrayWindow(data, len);
    if (!buffer || !Number.isInteger(capacity) || capacity <= 0 || capacity > len) return -1;
    const bytes = Array.from(value, character => character.codePointAt(0));
    if (bytes.some(value => value < 32 || value > 126) || bytes.length >= capacity) return -1;
    new Uint8Array(buffer, data, capacity).fill(0);
    return writeTextBytes(data, len, lengthAddr, charLengthAddr, Uint8Array.from(bytes), bytes.length)
      ? bytes.length : -1;
  };
  // An i32[] or f32[] argument: `len` four-byte elements at `data`.
  const typedMemory = (data, len) => {
    if (!Number.isSafeInteger(len) || len < 0) return null;
    if (len === 0) return { view: null, data, len };
    const buffer = arrayWindow(data, len, 4);
    return buffer ? { view: new DataView(buffer), data, len } : null;
  };
  const readTyped = (memory, index, typeId) => {
    if (!memory || !Number.isInteger(index) || index < 0 || index >= memory.len) return 0;
    const offset = memory.data + index * 4;
    return typeId === 1
      ? memory.view.getInt32(offset, true)
      : memory.view.getFloat32(offset, true);
  };
  const writeTyped = (memory, index, value, typeId) => {
    if (!memory || !Number.isInteger(index) || index < 0 || index >= memory.len) return;
    const offset = memory.data + index * 4;
    if (typeId === 1) memory.view.setInt32(offset, value, true);
    else memory.view.setFloat32(offset, value, true);
  };
  const sysMemcpyTyped = (typeId, dst, dstIndex, src, srcIndex, count) => {
    if (!Number.isInteger(count) || count <= 0) return;
    const source = typedMemory(src[0], src[1]);
    const values = typeId === 1 ? new Int32Array(count) : new Float32Array(count);
    for (let offset = 0; offset < count; offset += 1) {
      values[offset] = readTyped(source, srcIndex + offset, typeId);
    }
    const destination = typedMemory(dst[0], dst[1]);
    for (let offset = 0; offset < count; offset += 1) {
      writeTyped(destination, dstIndex + offset, values[offset], typeId);
    }
  };
  const sysMemcpyI32 = (dd, dl, _da, _dc, dstIndex, sd, sl, _sa, _sc, srcIndex, count) => {
    sysMemcpyTyped(1, [dd, dl], dstIndex, [sd, sl], srcIndex, count);
  };
  const sysMemcpyF32 = (dd, dl, _da, _dc, dstIndex, sd, sl, _sa, _sc, srcIndex, count) => {
    sysMemcpyTyped(2, [dd, dl], dstIndex, [sd, sl], srcIndex, count);
  };
  // A text run's cells are Wasm offsets of its font, handle, height, and width
  // fields. They stay valid only for the instance and code generation that passed them.
  const textRunCells = (fontAddr, handleAddr, heightAddr, widthAddr) => {
    const memory = instance?.exports.memory;
    if (!memory) return null;
    const addrs = [fontAddr, handleAddr, heightAddr, widthAddr];
    if (!addrs.every(addr => addr > 0 && addr + 4 <= memory.buffer.byteLength)) return null;
    return { instance, swap: playgroundGeneration, fontAddr, handleAddr, heightAddr, widthAddr };
  };
  const textRunView = cells => (cells.instance === instance && cells.swap === playgroundGeneration
    && instance?.exports.memory ? new DataView(instance.exports.memory.buffer) : null);
  const storeTextRun = (cells, font, handle, width, height) => {
    const view = textRunView(cells);
    view.setInt32(cells.fontAddr, font, true);
    view.setInt32(cells.handleAddr, handle, true);
    view.setFloat32(cells.widthAddr, width, true);
    view.setFloat32(cells.heightAddr, height, true);
  };
  // Returns the run's view only while its cells still hold this font and handle.
  const ownedTextRunView = run => {
    const view = textRunView(run.cells);
    if (!view) return null;
    return view.getInt32(run.cells.fontAddr, true) === run.font
      && view.getInt32(run.cells.handleAddr, true) === run.handle ? view : null;
  };
  const setTextRunSize = (view, run, width, height) => {
    view.setFloat32(run.cells.widthAddr, width, true);
    view.setFloat32(run.cells.heightAddr, height, true);
  };
  const EXTERNAL_URL_MAX_BYTES = 2048;
  const publishExternalUrlResult = result => {
    if (document.body?.dataset) document.body.dataset.externalUrlResult = result;
  };
  const markExternalActionGesture = () => {
    externalActionGeneration += 1;
    pendingExternalActionGeneration = externalActionGeneration;
  };
  const clearExternalActionGesture = () => { pendingExternalActionGeneration = 0; };
  const validExternalUrlPort = value => /^\d{1,5}$/.test(value)
    && Number(value) >= 1 && Number(value) <= 65535;
  const validExternalUrlDnsHost = value => {
    if (value.length < 1 || value.length > 253 || value.startsWith(".") || value.endsWith(".")) return false;
    const labels = value.split(".");
    if (labels.some(label => label.length < 1 || label.length > 63
        || label.startsWith("-") || label.endsWith("-") || !/^[a-zA-Z0-9-]+$/.test(label))) return false;
    if (!labels.every(label => /^\d+$/.test(label))) return true;
    return labels.length === 4 && labels.every(label => label.length <= 3
      && (label.length === 1 || !label.startsWith("0")) && Number(label) <= 255);
  };
  const validExternalUrlAuthority = value => {
    if (value.length < 1 || value.includes("@") || /[^\x00-\x7f]/.test(value)) return false;
    if (value.startsWith("[")) {
      const close = value.indexOf("]");
      if (close <= 1 || !/^[0-9a-fA-F:]+$/.test(value.slice(1, close))) return false;
      return close === value.length - 1
        || (value[close + 1] === ":" && validExternalUrlPort(value.slice(close + 2)));
    }
    const colon = value.indexOf(":");
    if (colon !== value.lastIndexOf(":")) return false;
    const host = colon < 0 ? value : value.slice(0, colon);
    return validExternalUrlDnsHost(host)
      && (colon < 0 || validExternalUrlPort(value.slice(colon + 1)));
  };
  const validatedExternalUrl = (data, len, lengthAddr) => {
    const value = textValue(data, len, lengthAddr, EXTERNAL_URL_MAX_BYTES);
    if (!value || value.bytes < 1 || value.bytes > EXTERNAL_URL_MAX_BYTES
        || /[\u0000-\u0020\u007f-\u009f]/u.test(value.text)
        || value.text.includes("\\") || /%(?![0-9a-fA-F]{2})/.test(value.text)
        || !/^(?:http|https):\/\//.test(value.text)) return null;
    try {
      const bytes = new TextEncoder().encode(value.text);
      if (bytes.length !== value.bytes
          || new TextDecoder("utf-8", { fatal: true }).decode(bytes) !== value.text) return null;
      const authority = value.text.slice(value.text.indexOf("//") + 2).split(/[/?#]/, 1)[0];
      if (!validExternalUrlAuthority(authority)) return null;
      const parsed = new URL(value.text);
      if ((parsed.protocol !== "http:" && parsed.protocol !== "https:")
          || parsed.username !== "" || parsed.password !== "" || parsed.hostname === "") return null;
      return value.text;
    } catch (_) {
      return null;
    }
  };
  const openExternalUrl = (data, len, lengthAddr) => {
    const url = validatedExternalUrl(data, len, lengthAddr);
    if (url === null) { publishExternalUrlResult("invalid"); return -1; }
    if (pendingExternalActionGeneration === 0) {
      publishExternalUrlResult("ignored");
      return 0;
    }
    clearExternalActionGesture();
    const userActivation = globalThis.navigator?.userActivation;
    if (globalThis.STASIS_HEADLESS === true || globalThis.STASIS_RECORDING === true
        || game.headless === true || game.recording === true
        || userActivation?.isActive !== true || typeof window.open !== "function") {
      publishExternalUrlResult("unavailable");
      return 0;
    }
    let opened;
    try {
      opened = window.open("about:blank", "_blank");
      if (!opened) { publishExternalUrlResult("blocked"); return 0; }
      opened.opener = null;
      const link = opened.document?.createElement?.("a");
      if (!link) {
        opened.close?.();
        publishExternalUrlResult("blocked");
        return 0;
      }
      link.href = url;
      link.target = "_self";
      link.rel = "noopener noreferrer";
      link.referrerPolicy = "no-referrer";
      opened.document.body?.append?.(link);
      link.click();
      link.remove?.();
      publishExternalUrlResult("opened");
      return 1;
    } catch (_) {
      opened?.close?.();
      publishExternalUrlResult("blocked");
      return 0;
    }
  };
  if (globalThis.STASIS_CHARACTERIZATION_TEST === true) {
    Object.assign(window.__STASIS_CHARACTERIZATION__, {
      openExternalUrl,
      validatedExternalUrl,
      markExternalActionGesture,
      clearExternalActionGesture,
    });
  }
  const spriteDimensions = (width, height) => {
    const valid = value => Number.isFinite(value) && value > 0 && value <= DISPLAY_MAX_BACKING_WIDTH;
    if (!valid(width) || !valid(height)) return null;
    return { width: Math.max(1, Math.round(width)), height: Math.max(1, Math.round(height)) };
  };
  const spriteEncoding = request => String(request.metadata?.encoding || "").toLowerCase();
  const spriteMetadataDimensions = metadata => {
    const width = finitePositive(
      metadata?.prepared_width ?? metadata?.source_width ?? metadata?.width
    );
    const height = finitePositive(
      metadata?.prepared_height ?? metadata?.source_height ?? metadata?.height
    );
    return width && height ? {
      width: Math.max(1, Math.round(width)), height: Math.max(1, Math.round(height))
    } : null;
  };
  const spriteSourceIdentity = value => [
    String(value.source ?? ""),
    value.metadata?.source_sha256 || "",
    value.metadata?.prepared_sha256 || "",
  ].join("|");
  const spriteTierKey = request => [
    request.sourceIdentity,
    request.logicalWidth || 0,
    request.logicalHeight || 0,
    request.width || 0,
    request.height || 0,
    request.tier || 0,
    request.fallback || "none",
    RASTER_OPTIONS,
  ].join(":");
  const publishAssetReceipt = resource => {
    if (!document.body?.dataset || !resource) return;
    latestAssetResource = resource;
    publishDisplayReceipt();
  };
  const spriteRasterRequest = resource => {
    const metadata = resource.metadata || {};
    const metadataDimensions = spriteMetadataDimensions(metadata);
    const logical = resource.requested || (
      finitePositive(metadata.logical_width) && finitePositive(metadata.logical_height)
        ? {
            width: Number(metadata.logical_width), height: Number(metadata.logical_height)
          }
        : metadataDimensions
    );
    const tier = display.spriteRasterScale;
    const requestedWidth = logical ? logical.width * tier : metadataDimensions?.width || 0;
    const requestedHeight = logical ? logical.height * tier : metadataDimensions?.height || 0;
    const uncappedWidth = finitePositive(requestedWidth, metadataDimensions?.width || 1);
    const uncappedHeight = finitePositive(requestedHeight, metadataDimensions?.height || 1);
    const dimensionScale = Math.min(
      1,
      DISPLAY_MAX_BACKING_WIDTH / uncappedWidth,
      DISPLAY_MAX_BACKING_HEIGHT / uncappedHeight
    );
    const dimensionWidth = uncappedWidth * dimensionScale;
    const dimensionHeight = uncappedHeight * dimensionScale;
    const dimensionBytes = dimensionWidth * dimensionHeight * 4;
    const byteScale = dimensionBytes > DISPLAY_MAX_RASTER_BYTES
      ? Math.sqrt(DISPLAY_MAX_RASTER_BYTES / dimensionBytes)
      : 1;
    const capped = dimensionScale < 1 || byteScale < 1;
    const finalScale = dimensionScale * byteScale;
    const quantize = value => capped ? Math.floor(value) : Math.ceil(value);
    const width = boundedInteger(
      quantize(uncappedWidth * finalScale), 1, DISPLAY_MAX_BACKING_WIDTH,
      metadataDimensions?.width || 1,
      capped
    );
    const height = boundedInteger(
      quantize(uncappedHeight * finalScale), 1, DISPLAY_MAX_BACKING_HEIGHT,
      metadataDimensions?.height || 1,
      capped
    );
    const fallback = byteScale < 1
      ? "raster-bytes"
      : dimensionScale < 1 ? "raster-dimension" : "none";
    const request = {
      source: String(resource.source ?? ""),
      metadata: Object.freeze({ ...metadata }),
      sourceIdentity: spriteSourceIdentity(resource),
      sourceDimensions: metadataDimensions,
      sourceBytes: finitePositive(metadata.source_bytes),
      encoding: spriteEncoding({ metadata }),
      logicalWidth: logical?.width ? Math.max(1, Math.round(logical.width)) : 0,
      logicalHeight: logical?.height ? Math.max(1, Math.round(logical.height)) : 0,
      width, height, tier, fallback,
      hasDimensions: Boolean(logical || metadataDimensions),
      loadImage: () => ensureSpriteImage(resource),
    };
    request.key = spriteTierKey(request);
    return Object.freeze(request);
  };
  const resultForSprite = (request, drawable, width, height, fallback,
    sourceWidth, sourceHeight, decodedWidth = sourceWidth, decodedHeight = sourceHeight,
    sourceDrawable = null, sourceDrawableWidth = 0, sourceDrawableHeight = 0,
    sourceDrawableOwned = false) => ({
    drawable, width, height, fallback: fallback || "none",
    sourceDrawable, sourceDrawableWidth, sourceDrawableHeight,
    sourceDrawableOwned,
    sourceWidth, sourceHeight,
    sourceBytes: request.sourceBytes || 0,
    decodedWidth: decodedWidth || 0,
    decodedHeight: decodedHeight || 0,
    decodedBytes: (decodedWidth || 0) * (decodedHeight || 0) * 4,
  });
  const spriteVariantFor = (resource, partial) =>
    partial && resource.sourceDrawable && resource.sourceDrawableWidth && resource.sourceDrawableHeight
      ? {
          key: "source", drawable: resource.sourceDrawable,
          width: resource.sourceDrawableWidth, height: resource.sourceDrawableHeight
        }
      : { key: "full", drawable: resource.drawable, width: resource.width, height: resource.height };
  const rasterSprite = async request => {
    const bitmapFactory = globalThis.createImageBitmap;
    const sourceDimensions = request.sourceDimensions;
    const targetWidth = Math.max(1, Math.min(DISPLAY_MAX_BACKING_WIDTH, request.width || sourceDimensions?.width || 1));
    const targetHeight = Math.max(1, Math.min(DISPLAY_MAX_BACKING_HEIGHT, request.height || sourceDimensions?.height || 1));
    const fitScale = sourceDimensions
      ? Math.min(targetWidth / sourceDimensions.width, targetHeight / sourceDimensions.height)
      : 1;
    const fitWidth = sourceDimensions
      ? Math.max(1, Math.min(targetWidth, Math.round(sourceDimensions.width * fitScale)))
      : targetWidth;
    const fitHeight = sourceDimensions
      ? Math.max(1, Math.min(targetHeight, Math.round(sourceDimensions.height * fitScale)))
      : targetHeight;
    const rasterFallback = request.fallback !== "none" ? request.fallback : "bitmap-resize-unavailable";
    const rasterOptions = {
      resizeWidth: fitWidth,
      resizeHeight: fitHeight,
      resizeQuality: "high",
    };
    // A prepared physical source is sufficient to use the direct Blob path. It
    // avoids constructing a full Image and lets the browser decode only the
    // requested tier. Raster sources are never enlarged; SVG is vector-backed.
    const canResizeSource = sourceDimensions && (
      request.encoding === "svg"
      || (fitWidth <= sourceDimensions.width && fitHeight <= sourceDimensions.height)
    );
    if (typeof bitmapFactory === "function" && typeof fetch === "function"
        && request.source && canResizeSource) {
      try {
        const response = await fetch(request.source);
        if (response?.ok !== false && typeof response.blob === "function") {
          const blob = await response.blob();
          const bitmap = await bitmapFactory(blob, rasterOptions);
          if (bitmap) {
            const decodedWidth = boundedInteger(bitmap.width, 1, targetWidth, fitWidth);
            const decodedHeight = boundedInteger(bitmap.height, 1, targetHeight, fitHeight);
            if (decodedWidth === targetWidth && decodedHeight === targetHeight) {
              return resultForSprite(request, bitmap, targetWidth, targetHeight,
                request.fallback, sourceDimensions.width, sourceDimensions.height,
                decodedWidth, decodedHeight);
            }
            const surface = document.createElement?.("canvas");
            const surfaceContext = surface?.getContext?.("2d");
            if (!surface || !surfaceContext) {
              closeSpriteDrawable(bitmap);
              throw new Error("sprite contain surface unavailable");
            }
            surface.width = targetWidth;
            surface.height = targetHeight;
            try {
              surfaceContext.save?.();
              surfaceContext.clearRect?.(0, 0, targetWidth, targetHeight);
              surfaceContext.imageSmoothingEnabled = true;
              if ("imageSmoothingQuality" in surfaceContext) {
                surfaceContext.imageSmoothingQuality = "high";
              }
              surfaceContext.drawImage(bitmap,
                (targetWidth - decodedWidth) / 2,
                (targetHeight - decodedHeight) / 2,
                decodedWidth, decodedHeight);
              surfaceContext.restore?.();
            } catch (error) {
              closeSpriteDrawable(bitmap);
              throw error;
            }
            return resultForSprite(request, surface, targetWidth, targetHeight,
              request.fallback, sourceDimensions.width, sourceDimensions.height,
              decodedWidth, decodedHeight, bitmap, decodedWidth, decodedHeight, true);
          }
        }
      } catch (_) {
        // Fall through to the genuine Image.decode/canvas fallback and expose
        // the reason on the resulting receipt.
      }
    }
    const image = await request.loadImage();
    const sourceWidth = finitePositive(image.naturalWidth, sourceDimensions?.width || 0);
    const sourceHeight = finitePositive(image.naturalHeight, sourceDimensions?.height || 0);
    if (!sourceWidth || !sourceHeight) throw new Error("sprite image is unavailable");
    const underprovisioned = ["png", "jpeg", "jpg", "webp"].includes(request.encoding) &&
      (targetWidth > sourceWidth || targetHeight > sourceHeight);
    if (underprovisioned) {
      const raster = document.createElement?.("canvas");
      const rasterContext = raster?.getContext?.("2d");
      if (!raster || !rasterContext) throw new Error("sprite contain surface unavailable");
      raster.width = targetWidth;
      raster.height = targetHeight;
      rasterContext.save?.();
      rasterContext.clearRect?.(0, 0, targetWidth, targetHeight);
      rasterContext.imageSmoothingEnabled = true;
      if ("imageSmoothingQuality" in rasterContext) rasterContext.imageSmoothingQuality = "high";
      const logicalWidth = finitePositive(request.logicalWidth, targetWidth);
      const logicalHeight = finitePositive(request.logicalHeight, targetHeight);
      const physicalPerLogical = Math.min(
        targetWidth / logicalWidth,
        targetHeight / logicalHeight
      );
      const scale = Math.min(
        physicalPerLogical,
        targetWidth / sourceWidth,
        targetHeight / sourceHeight
      );
      const drawWidth = Math.max(1, Math.min(targetWidth, Math.round(sourceWidth * scale)));
      const drawHeight = Math.max(1, Math.min(targetHeight, Math.round(sourceHeight * scale)));
      rasterContext.drawImage(image, (targetWidth - drawWidth) / 2, (targetHeight - drawHeight) / 2,
        drawWidth, drawHeight);
      rasterContext.restore?.();
      return resultForSprite(request, raster, targetWidth, targetHeight,
        "source-underprovisioned", sourceWidth, sourceHeight,
        sourceWidth, sourceHeight, image, sourceWidth, sourceHeight);
    }
    if (!request.hasDimensions) {
      return resultForSprite(request, image, sourceWidth, sourceHeight,
        request.fallback, sourceWidth, sourceHeight);
    }
    const raster = document.createElement?.("canvas");
    const rasterContext = raster?.getContext?.("2d");
    if (!raster || !rasterContext) throw new Error("sprite raster canvas unavailable");
    raster.width = targetWidth;
    raster.height = targetHeight;
    rasterContext.save?.();
    rasterContext.clearRect?.(0, 0, targetWidth, targetHeight);
    rasterContext.imageSmoothingEnabled = true;
    if ("imageSmoothingQuality" in rasterContext) rasterContext.imageSmoothingQuality = "high";
    const scale = Math.min(targetWidth / sourceWidth, targetHeight / sourceHeight);
    const drawWidth = sourceWidth * scale;
    const drawHeight = sourceHeight * scale;
    rasterContext.drawImage(image, (targetWidth - drawWidth) / 2, (targetHeight - drawHeight) / 2,
      drawWidth, drawHeight);
    rasterContext.restore?.();
    return resultForSprite(request, raster, targetWidth, targetHeight,
      rasterFallback, sourceWidth, sourceHeight);
  };
  const closeSpriteDrawable = drawable => drawable?.close?.();
  const disposeSpriteCacheEntry = entry => {
    if (!entry || entry.closed || entry.pending > 0 || entry.users > 0 || !entry.evicted) return;
    if (spriteTierCache.get(entry.key) === entry) spriteTierCache.delete(entry.key);
    if (!entry.result) {
      if (entry.error) entry.closed = true;
      return;
    }
    entry.closed = true;
    closeSpriteDrawable(entry.result.drawable);
    if (entry.result.sourceDrawableOwned
        && entry.result.sourceDrawable
        && entry.result.sourceDrawable !== entry.result.drawable) {
      closeSpriteDrawable(entry.result.sourceDrawable);
    }
    spriteCacheBytes = Math.max(0, spriteCacheBytes - (entry.byteLength || 0));
    entry.byteLength = 0;
  };
  const evictSpriteCacheEntry = entry => {
    if (!entry) return;
    entry.evicted = true;
    if (spriteTierCache.get(entry.key) === entry) spriteTierCache.delete(entry.key);
    disposeSpriteCacheEntry(entry);
  };
  const releaseSpriteCacheEntry = entry => {
    if (!entry) return;
    entry.users = Math.max(0, entry.users - 1);
    if (entry.pending === 0 && entry.users === 0) entry.evicted = true;
    disposeSpriteCacheEntry(entry);
  };
  const trimSpriteCache = protectedEntry => {
    while (spriteCacheBytes > SPRITE_CACHE_MAX_BYTES) {
      let candidate;
      for (const entry of spriteTierCache.values()) {
        if (entry !== protectedEntry && entry.pending === 0 && entry.users === 0) {
          candidate = entry;
          break;
        }
      }
      if (!candidate) break;
      evictSpriteCacheEntry(candidate);
    }
  };
  const spritePreparationEntry = request => {
    let cached = spriteTierCache.get(request.key);
    if (cached?.evicted || cached?.closed) {
      if (spriteTierCache.get(request.key) === cached) spriteTierCache.delete(request.key);
      cached = null;
    }
    if (cached) {
      spriteCacheHits += 1;
      return cached;
    }
    cached = {
      key: request.key, promise: null, result: null, pending: 0, users: 0,
      evicted: false, closed: false
    };
    cached.promise = rasterSprite(request).then(result => {
      cached.result = result;
      cached.byteLength = (result.width || 0) * (result.height || 0) * 4
        + (result.sourceDrawableOwned
          && result.sourceDrawable
          && result.sourceDrawable !== result.drawable
          ? (result.sourceDrawableWidth || 0) * (result.sourceDrawableHeight || 0) * 4
          : 0);
      spriteCacheBytes += cached.byteLength;
      disposeSpriteCacheEntry(cached);
      return result;
    }).catch(error => {
      cached.error = error;
      if (cached.evicted && spriteTierCache.get(cached.key) === cached) spriteTierCache.delete(cached.key);
      throw error;
    });
    spriteTierCache.set(request.key, cached);
    while (spriteTierCache.size > MAX_SPRITE_CACHE_ENTRIES) {
      const oldest = spriteTierCache.keys().next().value;
      if (oldest === request.key) break;
      const evicted = spriteTierCache.get(oldest);
      evictSpriteCacheEntry(evicted);
    }
    spriteRasterCount += request.hasDimensions ? 1 : 0;
    return cached;
  };
  const noteSpriteDecoded = (request, result) => {
    if (!result?.decodedWidth || spriteDecodedSources.has(request.sourceIdentity)) return;
    spriteDecodedSources.add(request.sourceIdentity);
    spriteDecodedCount += 1;
  };
  // Return a preparation promise plus its cache entry without touching the
  // live resource. The caller performs the generation/key-checked commit.
  const prepareSprite = request => {
    const entry = spritePreparationEntry(request);
    entry.pending += 1;
    let activeLease = true;
    const lease = {
      commit: () => {
        if (!activeLease) return false;
        activeLease = false;
        entry.pending = Math.max(0, entry.pending - 1);
        entry.users += 1;
        disposeSpriteCacheEntry(entry);
        return true;
      },
      cancel: () => {
        if (!activeLease) return false;
        activeLease = false;
        entry.pending = Math.max(0, entry.pending - 1);
        if (entry.pending === 0 && entry.users === 0) entry.evicted = true;
        disposeSpriteCacheEntry(entry);
        return true;
      },
    };
    return {
      entry,
      lease,
      promise: entry.promise.then(result => {
        noteSpriteDecoded(request, result);
        return { request, result, entry, lease };
      }),
    };
  };
  const ensureSpriteImage = resource => {
    if (resource.imagePromise) return resource.imagePromise;
    if (typeof Image !== "function") return Promise.reject(new Error("Image API unavailable"));
    const image = new Image();
    resource.image = image;
    const decoded = typeof image.decode === "function"
      ? () => image.decode()
      : () => new Promise((resolve, reject) => {
        image.addEventListener?.("load", resolve, { once: true });
        image.addEventListener?.("error", () => reject(new Error("sprite image failed to load")), { once: true });
        if (image.complete && image.naturalWidth) resolve();
      });
    resource.imagePromise = Promise.resolve().then(decoded).then(() => {
      if (!image.naturalWidth || !image.naturalHeight) throw new Error("sprite image is unavailable");
      return image;
    });
    image.src = resource.source;
    return resource.imagePromise;
  };
  const commitSpritePreparation = (resource, prepared) => {
    const { request, result, entry, lease } = prepared;
    const oldCacheEntry = resource.cacheEntry;
    const retained = Boolean(resource.ready && resource.drawable && oldCacheEntry);
    const renderer = getGpuBatcher();
    if (!renderer) throw gpuFailure("WebGL2 renderer unavailable during sprite publication");
    const candidate = {
      ...resource,
      drawable: result.drawable,
      width: result.width,
      height: result.height,
      fallback: result.fallback || "none",
      sourceIdentity: request.sourceIdentity,
      sourceDrawable: result.sourceDrawable || null,
      sourceDrawableWidth: result.sourceDrawableWidth || 0,
      sourceDrawableHeight: result.sourceDrawableHeight || 0,
      sourceDrawableOwned: Boolean(result.sourceDrawableOwned),
      sourceWidth: result.sourceWidth || 0,
      sourceHeight: result.sourceHeight || 0,
      sourceBytes: result.sourceBytes || 0,
      decodedWidth: result.decodedWidth || 0,
      decodedHeight: result.decodedHeight || 0,
      decodedBytes: result.decodedBytes || 0,
      logicalWidth: request.logicalWidth,
      logicalHeight: request.logicalHeight,
      tier: request.tier,
      tierKey: request.key,
      cacheEntry: entry,
      refreshing: false,
      refreshError: null,
      refreshFallback: "none",
      pendingLease: null,
      pendingEntry: null,
      error: null,
      ready: true
    };
    const variants = [spriteVariantFor(candidate, false)];
    if (candidate.sourceDrawable && candidate.sourceDrawableWidth && candidate.sourceDrawableHeight) {
      variants.push(spriteVariantFor(candidate, true));
    }
    const transaction = renderer.stageResource(resource, candidate, variants);
    if (!lease.commit()) {
      transaction.rollback();
      return false;
    }
    transaction.commit();
    Object.assign(resource, candidate);
    trimSpriteCache(entry);
    if (oldCacheEntry) releaseSpriteCacheEntry(oldCacheEntry);
    clearGpuError(resource);
    publishAssetReceipt(resource);
    return { retained };
  };
  const publishFailedPreparation = (resource, request, result) => {
    // Keep the prepared dimensions and source receipt useful for diagnostics
    // even when the first GPU publication is rejected. The resource remains
    // unready and its cache lease is still cancelled by the caller.
    Object.assign(resource, {
      drawable: result.drawable,
      width: result.width,
      height: result.height,
      fallback: result.fallback || "none",
      sourceIdentity: request.sourceIdentity,
      sourceDrawable: result.sourceDrawable || null,
      sourceDrawableWidth: result.sourceDrawableWidth || 0,
      sourceDrawableHeight: result.sourceDrawableHeight || 0,
      sourceDrawableOwned: Boolean(result.sourceDrawableOwned),
      sourceWidth: result.sourceWidth || 0,
      sourceHeight: result.sourceHeight || 0,
      sourceBytes: result.sourceBytes || 0,
      decodedWidth: result.decodedWidth || 0,
      decodedHeight: result.decodedHeight || 0,
      decodedBytes: result.decodedBytes || 0,
      logicalWidth: request.logicalWidth,
      logicalHeight: request.logicalHeight,
      tier: request.tier,
      tierKey: request.key
    });
  };
  const startSpritePreparation = (resource, onReady) => {
    const retained = Boolean(resource.ready && resource.drawable && resource.cacheEntry);
    resource.pendingLease?.cancel();
    resource.pendingLease = null;
    resource.pendingEntry = null;
    const generation = resource.generation;
    const request = spriteRasterRequest(resource);
    resource.pendingTierKey = request.key;
    resource.refreshing = retained;
    resource.refreshError = retained ? null : resource.refreshError;
    resource.refreshFallback = retained ? "pending" : resource.refreshFallback;
    if (!retained) {
      resource.ready = false;
      resource.error = null;
    }
    const preparation = prepareSprite(request);
    resource.pendingLease = preparation.lease;
    resource.pendingEntry = preparation.entry;
    resource.readyPromise = preparation.promise
      .then(prepared => {
        const current = resource.generation === generation
          && resource.pendingTierKey === request.key;
        if (!current) {
          prepared.lease.cancel();
          spriteStaleCount += 1;
          publishDisplayReceipt();
          return resource;
        }
        const committed = commitSpritePreparation(resource, prepared);
        if (committed && !committed.retained) onReady?.(resource, true);
        return resource;
      })
      .catch(error => {
        const current = resource.generation === generation
          && resource.pendingTierKey === request.key;
        if (!current) {
          preparation.lease.cancel();
          spriteStaleCount += 1;
          publishDisplayReceipt();
          return resource;
        }
        preparation.lease.cancel();
        resource.pendingLease = null;
        if (resource.pendingEntry === preparation.entry) resource.pendingEntry = null;
        if (retained && resource.ready && resource.drawable && resource.cacheEntry) {
          resource.refreshing = false;
          resource.refreshError = error;
          resource.refreshFallback = request.fallback === "none"
            ? "refresh-error" : request.fallback;
          if (isVisibleRuntimeError(error)) publishGpuError(error, resource);
          publishAssetReceipt(resource);
          return resource;
        }
        resource.error = error;
        resource.ready = false;
        if (preparation.entry?.result) {
          publishFailedPreparation(resource, request, preparation.entry.result);
        }
        resource.fallback = request.fallback || "bitmap-resize-unavailable";
        if (isVisibleRuntimeError(error)) publishGpuError(error, resource);
        publishAssetReceipt(resource);
        onReady?.(resource, false);
        return resource;
      });
    return resource.readyPromise;
  };
  const createSpriteResource = (path, width, height, onReady) => {
    const source = assetValue(path);
    const resource = {
      image: null, imagePromise: null, source, metadata: assetMetadata(path), sourceIdentity: source,
      drawable: null, sourceDrawable: null, sourceDrawableWidth: 0, sourceDrawableHeight: 0,
      sourceDrawableOwned: false,
      requested: spriteDimensions(width, height),
      logicalWidth: 0, logicalHeight: 0, tier: 1, tierKey: "", pendingTierKey: "",
      width: 0, height: 0, sourceWidth: 0, sourceHeight: 0, sourceBytes: 0,
      decodedWidth: 0, decodedHeight: 0, decodedBytes: 0,
      ready: false, error: null, generation: 1, cacheEntry: null, pendingEntry: null,
      pendingLease: null,
      refreshing: false, refreshError: null, refreshFallback: "none",
      fallback: "none", readyPromise: null, onReady
    };
    startSpritePreparation(resource, onReady);
    return resource;
  };
  // A sprite from guest-painted straight RGBA bytes. It skips raster
  // preparation and density refresh: one painted pixel is one texel.
  const publishPixelSprite = (rgba, width, height) => {
    const renderer = getGpuBatcher();
    if (!renderer || typeof document === "undefined") return 0;
    const canvas = document.createElement("canvas");
    canvas.width = width;
    canvas.height = height;
    const context = canvas.getContext("2d");
    if (!context) return 0;
    context.putImageData(new ImageData(rgba, width, height), 0, 0);
    const resource = {
      image: null, imagePromise: null, source: null, metadata: null, sourceIdentity: null,
      drawable: null, sourceDrawable: null, sourceDrawableWidth: 0, sourceDrawableHeight: 0,
      sourceDrawableOwned: false, requested: spriteDimensions(width, height),
      logicalWidth: width, logicalHeight: height, tier: 1, tierKey: "", pendingTierKey: "",
      width: 0, height: 0, sourceWidth: width, sourceHeight: height, sourceBytes: 0,
      decodedWidth: width, decodedHeight: height, decodedBytes: rgba.length,
      ready: false, error: null, generation: 1, cacheEntry: null, pendingEntry: null,
      pendingLease: null, refreshing: false, refreshError: null, refreshFallback: "none",
      fallback: "none", readyPromise: null, onReady: null, published: true
    };
    const candidate = { ...resource, drawable: canvas, width, height, ready: true };
    try {
      renderer.stageResource(resource, candidate, [spriteVariantFor(candidate, false)]).commit();
    } catch (error) {
      publishGpuError(error, resource);
      return 0;
    }
    Object.assign(resource, candidate);
    resource.readyPromise = Promise.resolve(resource);
    const handle = nextHandle++;
    sprites.set(handle, resource);
    return handle;
  };
  // Packed 0xRRGGBBAA colors to straight RGBA bytes, or null when a source
  // range is not inside its global array or an index is outside the palette.
  const publishedPixelCount = (width, height) =>
    Number.isInteger(width) && Number.isInteger(height) && width > 0 && height > 0
      && width * height <= 16 * 1024 * 1024 ? width * height : 0;
  const putPackedColor = (rgba, pixel, color) => {
    rgba[pixel * 4] = (color >>> 24) & 255;
    rgba[pixel * 4 + 1] = (color >>> 16) & 255;
    rgba[pixel * 4 + 2] = (color >>> 8) & 255;
    rgba[pixel * 4 + 3] = color & 255;
  };
  const indexedPixelsToRgba = (indices, at, width, height, palette) => {
    const count = publishedPixelCount(width, height);
    const buffer = arrayWindow(indices[0], indices[1]);
    const colors = typedMemory(palette[0], palette[1]);
    if (!count || !buffer || !colors || !Number.isInteger(at) || at < 0
      || at + count > indices[1]) return null;
    const source = new Uint8Array(buffer, indices[0], indices[1]);
    const rgba = new Uint8ClampedArray(count * 4);
    for (let pixel = 0; pixel < count; pixel += 1) {
      const index = source[at + pixel];
      if (index >= colors.len) return null;
      putPackedColor(rgba, pixel, readTyped(colors, index, 1));
    }
    return rgba;
  };
  const packedPixelsToRgba = (pixels, at, width, height) => {
    const count = publishedPixelCount(width, height);
    const source = typedMemory(pixels[0], pixels[1]);
    if (!count || !source || !Number.isInteger(at) || at < 0 || at + count > source.len) return null;
    const rgba = new Uint8ClampedArray(count * 4);
    for (let pixel = 0; pixel < count; pixel += 1) {
      putPackedColor(rgba, pixel, readTyped(source, at + pixel, 1));
    }
    return rgba;
  };
  // Loads and publishes return the new sprite, or 0; the guest stores it and
  // releases the sprite it replaces.
  const publishedSprite = (rgba, width, height) => rgba ? publishPixelSprite(rgba, width, height) || 0 : 0;
  const loadSprite = (path, width, height) => {
    const handle = nextHandle++;
    sprites.set(handle, createSpriteResource(path, width, height));
    return handle;
  };
  onSpriteRasterScaleChange = () => {
    let invalidated = 0;
    for (const resource of sprites.values()) {
      // Published pixels are kept exactly as painted; they have no source to re-prepare.
      if (resource.published) continue;
      resource.generation += 1;
      resource.pendingLease?.cancel();
      resource.pendingLease = null;
      resource.pendingEntry = null;
      startSpritePreparation(resource, resource.onReady);
      invalidated += 1;
    }
    if (document.body?.dataset) {
      document.body.dataset.assetDensityInvalidations = String(invalidated);
      document.body.dataset.assetDensityGeneration = String(display.densityGeneration);
    }
  };
  onDensityChange = () => {
    for (const font of fonts.values()) {
      font.densityTier = display.densityTier;
      font.densityGeneration = display.densityGeneration;
      font.cacheKey = [font.source, font.size, display.densityTier, RASTER_OPTIONS].join(":");
    }
  };
  onTextRasterScaleChange = () => {
    for (const font of fonts.values()) invalidatePreparedTextForFont(font.handle);
    // Direct fallback text follows the same sampling lifetime as owned fonts.
    invalidatePreparedTextForFont(0);
  };
  const setPreparationFont = (context, font, size = font.renderSize) => {
    context.font = `${size}px ${font.family}`;
    context.textBaseline = "alphabetic";
    if ("fontKerning" in context) context.fontKerning = "none";
  };
  const measureTextRun = (font, text) => {
    const { context } = resourcePreparationContext();
    let metrics;
    context.save();
    try {
      setPreparationFont(context, font);
      metrics = context.measureText(text);
    } finally {
      context.restore();
    }
    const descent = Number.isFinite(metrics.actualBoundingBoxDescent)
      ? Math.max(0, metrics.actualBoundingBoxDescent)
      : Math.max(0, font.size - font.baseline);
    return { width: metrics.width, height: font.baseline + descent };
  };
  const invalidatePreparedTextForFont = fontHandle => {
    for (const [key, resource] of preparedText) {
      if (resource.fontHandle !== fontHandle) continue;
      preparedText.delete(key);
      preparedTextBytes = Math.max(0, preparedTextBytes - resource.byteLength);
      clearGpuError(resource);
      gpuBatcher?.releaseResource(resource);
    }
  };
  const clearPendingTextRuns = font => {
    for (const run of font.pendingRuns) {
      const entry = cachedText.get(run.handle);
      if (!entry || entry.generation !== run.generation) continue;
      const view = ownedTextRunView(run);
      if (!view) continue;
      entry.width = 0;
      entry.height = 0;
      setTextRunSize(view, run, 0, 0);
    }
    font.pendingRuns.length = 0;
  };
  const refreshTextRun = run => {
    const font = fonts.get(run.font);
    if (font?.status !== ASSET_STATE_LOADED || !font.ready) return;
    const entry = cachedText.get(run.handle);
    if (!entry || entry.generation !== run.generation) return;
    const view = ownedTextRunView(run);
    if (!view) return;
    const metrics = measureTextRun(font, run.text);
    entry.width = metrics.width;
    entry.height = metrics.height;
    entry.calibrationGeneration = font.calibrationGeneration;
    setTextRunSize(view, run, metrics.width, metrics.height);
  };
  const queuePendingTextRun = (font, run) => {
    const prior = font.pendingRuns.findIndex(
      pending => pending.cells.handleAddr === run.cells.handleAddr,
    );
    if (prior >= 0) font.pendingRuns[prior] = run;
    else font.pendingRuns.push(run);
  };
  const settleTextRun = (font, run) => {
    if (font.status === ASSET_STATE_LOADED && font.ready) {
      refreshTextRun(run);
      return;
    }
    if (font.status === ASSET_STATE_PENDING || font.status === ASSET_STATE_LOADING) {
      queuePendingTextRun(font, run);
      return;
    }
    if (font.status !== ASSET_STATE_FAILED) return;
    const entry = cachedText.get(run.handle);
    if (!entry || entry.generation !== run.generation) return;
    const view = ownedTextRunView(run);
    if (!view) return;
    entry.width = 0;
    entry.height = 0;
    setTextRunSize(view, run, 0, 0);
  };
  const calibrateFont = font => {
    if (font.status === ASSET_STATE_LOADED && font.ready) return true;
    const { context } = resourcePreparationContext();
    let metrics;
    context.save();
    try {
      setPreparationFont(context, font, 1000);
      metrics = context.measureText("Mg");
    } finally {
      context.restore();
    }
    const ascent = Number.isFinite(metrics.fontBoundingBoxAscent)
      ? metrics.fontBoundingBoxAscent
      : 1000;
    const descent = Number.isFinite(metrics.fontBoundingBoxDescent)
      ? metrics.fontBoundingBoxDescent
      : 0;
    const nativeHeight = ascent + descent;
    const scale = nativeHeight > 0 ? font.size / nativeHeight : font.size / 1000;
    font.renderSize = 1000 * scale;
    font.baseline = ascent * scale;
    font.calibrationGeneration += 1;
    font.ready = true;
    font.status = ASSET_STATE_LOADED;
    invalidatePreparedTextForFont(font.handle);
    const pendingRuns = font.pendingRuns.splice(0);
    try {
      pendingRuns.forEach(refreshTextRun);
    } catch (error) {
      font.pendingRuns.push(...pendingRuns);
      throw error;
    }
    return true;
  };
  const failFont = (font, error) => {
    font.ready = false;
    font.status = ASSET_STATE_FAILED;
    font.error = error;
    if (font.registered && font.face && document.fonts?.delete) {
      document.fonts.delete(font.face);
      font.registered = false;
    }
    clearPendingTextRuns(font);
    invalidatePreparedTextForFont(font.handle);
    if (document.body?.dataset) {
      document.body.dataset.fontStatus = "failed";
      document.body.dataset.fontError = String(error?.message || error);
    }
  };
  const fontStatus = handle => fonts.get(handle)?.status ?? ASSET_STATE_NONE;
  const publishLoadedFont = (handle, fontInfo, loaded) => {
    if (!loaded || fonts.get(handle) !== fontInfo || fontInfo.released) return loaded;
    document.fonts.add(loaded);
    fontInfo.registered = true;
    calibrateFont(fontInfo);
    if (document.body?.dataset) {
      document.body.dataset.fontSource = fontInfo.source;
      document.body.dataset.fontRasterTier = displayNumber(fontInfo.densityTier);
      document.body.dataset.fontDensityGeneration = String(fontInfo.densityGeneration);
      document.body.dataset.fontStatus = "loaded";
    }
    return loaded;
  };
  const loadFont = (path, size) => {
    const handle = nextHandle++;
    const family = `stasis-font-${handle}`;
    const source = assetValue(path);
    const font = new FontFace(family, `url(${source})`);
    const fontInfo = {
      handle, face: font, family, size, renderSize: size, baseline: size, ready: false,
      status: ASSET_STATE_PENDING, error: null, released: false, registered: false,
      calibrationGeneration: 0,
      pendingRuns: [], source, metadata: assetMetadata(path),
      densityTier: display.densityTier, densityGeneration: display.densityGeneration,
      cacheKey: [source, size, display.densityTier, RASTER_OPTIONS].join(":")
    };
    fonts.set(handle, fontInfo);
    let loadResult;
    if (fonts.get(handle) !== fontInfo || fontInfo.released) {
      loadResult = Promise.resolve(null);
    } else {
      fontInfo.status = ASSET_STATE_LOADING;
      try {
        loadResult = Promise.resolve(font.load());
      } catch (error) {
        loadResult = Promise.reject(error);
      }
    }
    const load = loadResult
      .then(loaded => {
        if (!loaded) {
          if (fonts.get(handle) !== fontInfo || fontInfo.released) return null;
          throw new Error("FontFace.load returned no face");
        }
        return publishLoadedFont(handle, fontInfo, loaded);
      })
      .catch(error => {
        if (fonts.get(handle) === fontInfo && !fontInfo.released) failFont(fontInfo, error);
        throw error;
      });
    // Startup still observes the rejection through fontLoads, while this handler
    // prevents a post-bootstrap rejected load from becoming an unhandled promise.
    void load.catch(() => {});
    fontLoads.set(handle, load);
    return handle;
  };
  const releaseFont = handle => {
    const font = fonts.get(handle);
    if (!font) return;
    font.released = true;
    font.status = ASSET_STATE_CANCELLED;
    for (const [runHandle, run] of cachedText) {
      if (run.font !== handle) continue;
      cachedText.delete(runHandle);
      cachedTextBytes = Math.max(0, cachedTextBytes - run.bytes);
      for (const [key, immutableHandle] of immutableTextHandles) {
        if (immutableHandle === runHandle) immutableTextHandles.delete(key);
      }
    }
    invalidatePreparedTextForFont(handle);
    font.pendingRuns.length = 0;
    fontLoads.delete(handle);
    if (font.registered && font.face && document.fonts?.delete) document.fonts.delete(font.face);
    fonts.delete(handle);
  };
  const measureText = (fontHandle, text) => {
    const font = fonts.get(fontHandle);
    if (!font) return 0;
    const { context } = resourcePreparationContext();
    context.save();
    setPreparationFont(context, font);
    const width = context.measureText(text).width;
    context.restore();
    return width;
  };
  const releaseSprite = handle => {
    const resource = sprites.get(handle);
    if (resource) {
      clearGpuError(resource);
      resource.generation += 1;
      resource.pendingLease?.cancel();
      resource.pendingLease = null;
      resource.pendingEntry = null;
      releaseSpriteCacheEntry(resource.cacheEntry);
      resource.cacheEntry = null;
      trimSpriteCache(null);
      resource.ready = false;
      resource.drawable = null;
      resource.sourceDrawable = null;
      resource.sourceDrawableWidth = 0;
      resource.sourceDrawableHeight = 0;
      resource.sourceDrawableOwned = false;
      resource.refreshing = false;
      resource.refreshError = null;
      resource.refreshFallback = "none";
      sprites.delete(handle);
      gpuBatcher?.releaseResource(resource);
      resource.image = null;
      resource.imagePromise = null;
      if (latestAssetResource === resource) {
        // Publish the terminal state while the receipt still points at this
        // resource, then drop the diagnostic reference so its decoded Image
        // cannot be retained after release. The already-published asset
        // fields remain in the body dataset for later display receipts.
        publishDisplayReceipt();
        latestAssetResource = undefined;
      }
    }
  };
  const requestSprite = (path, width, height) => {
    const task = nextAssetTask++;
    const handle = nextHandle++;
    const entry = { state: 1, handle, kind: "sprite", settle: trackStartupLoad() };
    assetTasks.set(task, entry);
    entry.state = 2;
    sprites.set(handle, createSpriteResource(path, width, height,
      (_resource, ready) => {
        if (entry.state < 3) entry.state = ready ? 3 : 4;
        entry.settle();
      }));
    return task;
  };
  // @stasis-feature audio begin
  const ensureAudio = () => {
    audioContext ||= new AudioContext();
    return audioContext;
  };
  const scheduledAudioFrames = () => {
    if (!audioContext) return 0;
    let frames = 0;
    for (const entry of audioStreamSources) {
      frames += Math.max(0, Math.round((entry.end - Math.max(entry.start, audioContext.currentTime)) * audioSampleRate));
    }
    return frames;
  };
  const queuedAudioFrames = () => scheduledAudioFrames() + pendingAudioFrames;
  const pendingAudioFrameLimit = () => Math.max(1, Math.round(audioSampleRate * PENDING_AUDIO_SECONDS));
  const queuePendingAudio = (start, frames = 0) => {
    if (pendingAudio.length >= PENDING_AUDIO_ENTRY_LIMIT) return false;
    pendingAudio.push({ start, frames });
    pendingAudioFrames += frames;
    return true;
  };
  const flushPendingAudio = () => {
    if (!audioContext || audioContext.state !== "running") return;
    const ready = pendingAudio.splice(0);
    pendingAudioFrames = 0;
    for (const entry of ready) {
      if (entry.start() === false) break;
    }
  };
  const loadAudio = path => {
    const handle = nextHandle++;
    const uri = assetValue(path);
    const decoded = fetch(uri)
      .then(response => response.arrayBuffer())
      .then(bytes => ensureAudio().decodeAudioData(bytes));
    audioAssets.set(handle, decoded);
    return handle;
  };
  const requestAudio = path => {
    const task = nextAssetTask++;
    const handle = nextHandle++;
    const entry = { state: 2, handle, kind: "audio", settle: trackStartupLoad() };
    assetTasks.set(task, entry);
    fetch(assetValue(path))
      .then(response => response.arrayBuffer())
      .then(bytes => ensureAudio().decodeAudioData(bytes))
      .then(decoded => {
        if (entry.state >= 3) return;
        audioAssets.set(handle, Promise.resolve(decoded));
        entry.state = 3;
      })
      .catch(() => { if (entry.state < 3) entry.state = 4; })
      .then(() => entry.settle());
    return task;
  };
  const clampAudioVolume = volume => Math.max(0, Math.min(1, volume));
  const clampAudioPan = pan => Math.max(-1, Math.min(1, pan));
  const allocateAudioVoiceHandle = () => {
    if (audioVoices.size >= MAX_AUDIO_VOICES) return 0;
    for (let attempt = 0; attempt <= MAX_AUDIO_VOICES; attempt += 1) {
      const handle = nextAudioVoiceHandle;
      nextAudioVoiceHandle = handle >= MAX_AUDIO_VOICE_HANDLE ? 1 : handle + 1;
      if (!audioVoices.has(handle)) return handle;
    }
    return 0;
  };
  const allocateAudioVoiceGeneration = () => {
    const generation = nextAudioVoiceGeneration;
    nextAudioVoiceGeneration = generation >= Number.MAX_SAFE_INTEGER ? 1 : generation + 1;
    return generation;
  };
  const setPanValue = (voice, pan) => {
    voice.pan = clampAudioPan(pan);
    if (voice.panner) {
      voice.panner.pan.value = voice.pan;
    } else if (voice.leftGain && voice.rightGain) {
      const angle = (voice.pan + 1) * Math.PI * 0.25;
      voice.leftGain.gain.value = Math.cos(angle);
      voice.rightGain.gain.value = Math.sin(angle);
    }
  };
  const connectVoiceOutput = (audio, voice) => {
    const gain = audio.createGain();
    gain.gain.value = voice.volume;
    voice.gain = gain;
    if (typeof audio.createStereoPanner === "function") {
      voice.panner = audio.createStereoPanner();
      gain.connect(voice.panner).connect(audio.destination);
    } else if (typeof audio.createChannelMerger === "function") {
      voice.leftGain = audio.createGain();
      voice.rightGain = audio.createGain();
      voice.merger = audio.createChannelMerger(2);
      gain.connect(voice.leftGain).connect(voice.merger, 0, 0);
      gain.connect(voice.rightGain).connect(voice.merger, 0, 1);
      voice.merger.connect(audio.destination);
    } else {
      gain.connect(audio.destination);
    }
    setPanValue(voice, voice.pan);
  };
  const forgetAudioVoice = (handle, voice) => {
    if (audioVoices.get(handle) !== voice) return;
    audioVoices.delete(handle);
  };
  const startAudio = (assetHandle, loop, volume, pan = 0) => {
    if (!audioAssets.has(assetHandle)) return 0;
    const handle = allocateAudioVoiceHandle();
    if (!handle) return 0;
    const voice = {
      assetHandle,
      generation: allocateAudioVoiceGeneration(),
      source: undefined,
      gain: undefined,
      paused: false,
      volume: clampAudioVolume(volume),
      pan: clampAudioPan(pan),
    };
    audioVoices.set(handle, voice);
    const start = async () => {
      const generation = voice.generation;
      try {
        const audio = ensureAudio();
        const buffer = await audioAssets.get(assetHandle);
        if (!buffer || audioVoices.get(handle) !== voice || voice.generation !== generation) return false;
        const source = audio.createBufferSource();
        source.buffer = buffer;
        source.loop = Boolean(loop);
        voice.source = source;
        connectVoiceOutput(audio, voice);
        source.connect(voice.gain);
        if (voice.paused && source.playbackRate) source.playbackRate.value = 0;
        source.addEventListener("ended", () => {
          if (voice.source === source) forgetAudioVoice(handle, voice);
        });
        source.start();
        audioEvents += 1;
        document.body.dataset.audioEvents = String(audioEvents);
        return true;
      } catch (_) {
        forgetAudioVoice(handle, voice);
        return false;
      }
    };
    if (!audioContext || audioContext.state !== "running") {
      if (!queuePendingAudio(start)) {
        forgetAudioVoice(handle, voice);
        return 0;
      }
      return handle;
    }
    void start();
    return handle;
  };
  const stopAudio = handle => {
    const voice = audioVoices.get(handle);
    if (!voice) return;
    forgetAudioVoice(handle, voice);
    if (voice.source) voice.source.stop();
  };
  const setAudioVoicePaused = (handle, paused) => {
    const voice = audioVoices.get(handle);
    if (!voice || voice.paused === Boolean(paused)) return;
    voice.paused = Boolean(paused);
    if (!voice.source) return;
    if (voice.source.playbackRate) {
      voice.source.playbackRate.value = voice.paused ? 0 : 1;
    } else if (voice.paused) {
      voice.source.disconnect();
    } else {
      voice.source.connect(voice.gain);
    }
  };
  const setAudioVoiceVolumePan = (handle, volume, pan) => {
    const voice = audioVoices.get(handle);
    if (!voice) return;
    voice.volume = clampAudioVolume(volume);
    if (voice.gain) voice.gain.gain.value = voice.volume;
    setPanValue(voice, pan);
  };
  const stopAudioAsset = assetHandle => {
    for (const [handle, voice] of Array.from(audioVoices.entries())) {
      if (voice.assetHandle === assetHandle) stopAudio(handle);
    }
  };
  const setAudioAssetPaused = (assetHandle, paused) => {
    for (const [handle, voice] of audioVoices.entries()) {
      if (voice.assetHandle === assetHandle) setAudioVoicePaused(handle, paused);
    }
  };
  const setAudioAssetVolume = (assetHandle, volume) => {
    for (const [handle, voice] of audioVoices.entries()) {
      if (voice.assetHandle === assetHandle) setAudioVoiceVolumePan(handle, volume, voice.pan);
    }
  };
  const updateAudioState = () => {
    document.body.dataset.audioState = audioContext?.state || "closed";
  };
  const setAudioLifecycleReason = (reason, active) => {
    if (typeof reason !== "string" || !reason) return;
    const hadReasons = audioLifecycleReasons.size > 0;
    if (active) audioLifecycleReasons.add(reason);
    else audioLifecycleReasons.delete(reason);
    const hasReasons = audioLifecycleReasons.size > 0;
    if (hadReasons === hasReasons) return;
    if (hasReasons) {
      if (!audioLifecycleResumeInFlight) {
        audioWasRunningBeforeLifecycleSuspend = audioContext?.state === "running"
          || Boolean(audioEnablePromise && audioResumeRequestedByGesture);
      }
      if (audioContext?.state === "running") {
        void audioContext.suspend().then(updateAudioState).catch(() => {});
      }
      updateAudioState();
      return;
    }
    if (!audioWasRunningBeforeLifecycleSuspend || !audioContext || audioContext.state === "closed") {
      audioWasRunningBeforeLifecycleSuspend = false;
      updateAudioState();
      return;
    }
    const resumingContext = audioContext;
    const resumeToken = ++audioLifecycleResumeToken;
    audioLifecycleResumeInFlight = true;
    void resumingContext.resume().then(async () => {
      if (resumingContext !== audioContext) return;
      if (audioLifecycleReasons.size > 0) {
        if (resumingContext.state === "running") await resumingContext.suspend();
        updateAudioState();
        return;
      }
      if (resumeToken !== audioLifecycleResumeToken) return;
      audioWasRunningBeforeLifecycleSuspend = false;
      flushPendingAudio();
      updateAudioState();
    }).catch(() => {
      if (resumingContext === audioContext) updateAudioState();
    }).finally(() => {
      if (resumeToken === audioLifecycleResumeToken) audioLifecycleResumeInFlight = false;
    });
  };
  if (WEB_PORTAL_RUNTIME) setAdAudioPauseReason = paused => setAudioLifecycleReason("ad", Boolean(paused));
  const enableWebAudio = (userGesture = false) => {
    if (audioLifecycleReasons.size > 0) {
      if (audioContext?.state === "running") {
        void audioContext.suspend().then(updateAudioState).catch(() => {});
      }
      updateAudioState();
      return Promise.resolve(false);
    }
    if (userGesture) audioResumeRequestedByGesture = true;
    let audio;
    try { audio = ensureAudio(); }
    catch { updateAudioState(); return Promise.resolve(false); }
    if (audio.state === "running") {
      audioResumeRequestedByGesture = false;
      flushPendingAudio();
      updateAudioState();
      return Promise.resolve(true);
    }
    // A pre-gesture resume can stay pending under browser autoplay policy.
    // A trusted gesture must issue its own resume attempt instead of waiting
    // on that promise; identity checks below keep older attempts from clearing it.
    if (audioEnablePromise && !userGesture) return audioEnablePromise;
    const attempt = audio.resume().then(() => {
      if (audioLifecycleReasons.size > 0) {
        if (audio === audioContext && audio.state === "running") {
          return audio.suspend().then(() => { updateAudioState(); return false; });
        }
        updateAudioState();
        return false;
      }
      if (audio === audioContext && audio.state === "running") {
        audioResumeRequestedByGesture = false;
        flushPendingAudio();
        updateAudioState();
        return true;
      }
      updateAudioState();
      return false;
    }).catch(() => {
      updateAudioState();
      return false;
    }).finally(() => {
      if (audioEnablePromise === attempt) audioEnablePromise = undefined;
      if (audioLifecycleReasons.size === 0) audioResumeRequestedByGesture = false;
    });
    audioEnablePromise = attempt;
    return attempt;
  };
  const suspendWebAudio = () => {
    setAudioLifecycleReason("visibility", true);
  };
  const resumeWebAudio = () => {
    setAudioLifecycleReason("visibility", false);
  };
  const shutdownWebAudio = () => {
    audioStreamActive = false;
    for (const entry of audioStreamSources) {
      try { entry.source.stop(); } catch {}
      entry.source.disconnect();
    }
    audioStreamSources.clear();
    audioWasRunningBeforeLifecycleSuspend = false;
    audioLifecycleResumeInFlight = false;
    audioLifecycleResumeToken += 1;
    audioResumeRequestedByGesture = false;
    pendingAudio.length = 0;
    pendingAudioFrames = 0;
    for (const handle of Array.from(audioVoices.keys())) stopAudio(handle);
    const closingContext = audioContext;
    audioContext = undefined;
    audioEnablePromise = undefined;
    audioNextStart = 0;
    audioUnderruns = 0;
    if (closingContext && closingContext.state !== "closed") void closingContext.close().catch(() => {});
    updateAudioState();
  };
  const pushAudio = (data, len, _lengthAddr, _charLengthAddr, frameCount) => {
    if (!audioStreamAvailable() || frameCount <= 0) return 0;
    const sampleMemory = typedMemory(data, len);
    if (!sampleMemory || !sampleMemory.view) return 0;
    const suspended = !audioContext || audioContext.state !== "running";
    const acceptedFrames = suspended
      ? Math.min(frameCount, Math.max(0, Math.min(audioStreamCapacity, pendingAudioFrameLimit()) - queuedAudioFrames()))
      : Math.min(frameCount, Math.max(0, audioStreamCapacity - queuedAudioFrames()));
    if (acceptedFrames <= 0 || (suspended && pendingAudio.length >= PENDING_AUDIO_ENTRY_LIMIT)) return 0;
    const sampleCount = acceptedFrames * audioChannels;
    if (sampleCount > sampleMemory.len) return 0;
    const byteOffset = sampleMemory.data;
    if (byteOffset % 4 !== 0) return 0;
    if (byteOffset < 0 || byteOffset + sampleCount * 4 > instance.exports.memory.buffer.byteLength) return 0;
    const samples = new Float32Array(instance.exports.memory.buffer, byteOffset, sampleCount).slice();
    const start = () => {
      try {
        const audio = ensureAudio();
        const buffer = audio.createBuffer(audioChannels, acceptedFrames, audioSampleRate);
        for (let channel = 0; channel < audioChannels; channel += 1) {
          const output = buffer.getChannelData(channel);
          for (let frame = 0; frame < acceptedFrames; frame += 1) output[frame] = samples[frame * audioChannels + channel];
        }
        const source = audio.createBufferSource();
        source.buffer = buffer;
        source.connect(audio.destination);
        const earliest = audio.currentTime + 0.005;
        if (audioNextStart > 0 && audioNextStart < audio.currentTime) audioUnderruns += 1;
        const startAt = Math.max(earliest, audioNextStart);
        source.start(startAt);
        audioNextStart = startAt + acceptedFrames / audioSampleRate;
        const entry = { source, start: startAt, end: audioNextStart };
        audioStreamSources.add(entry);
        source.onended = () => {
          audioStreamSources.delete(entry);
          source.disconnect();
        };
        audioEvents += 1;
        document.body.dataset.audioEvents = String(audioEvents);
        document.body.dataset.audioMode = "stream";
        return true;
      } catch {
        shutdownWebAudio();
        return false;
      }
    };
    if (suspended) queuePendingAudio(start, acceptedFrames);
    else if (!start()) return 0;
    return acceptedFrames;
  };
  const audioStreamAvailable = () => audioStreamActive && audioContext && audioContext.state !== "closed" ? 1 : 0;
  const initAudioStream = (sampleRate, channels, targetLatencyFrames = 2048) => {
    if ((channels !== 0 && channels !== 2) || targetLatencyFrames > (1 << 20)) return 0;
    shutdownWebAudio();
    audioSampleRate = Math.max(8000, Math.min(sampleRate || 48000, 192000));
    audioChannels = 2;
    audioStreamCapacity = Math.max(8192, Math.max(512, targetLatencyFrames > 0 ? targetLatencyFrames : 2048) * 4);
    try {
      ensureAudio();
      audioStreamActive = true;
      return audioStreamAvailable();
    } catch {
      return 0;
    }
  };
  // @stasis-feature audio end
  const cancelAssetTask = task => {
    const entry = assetTasks.get(task);
    if (!entry) return;
    entry.state = 5;
    entry.settle();
    if (entry.kind === "sprite") releaseSprite(entry.handle);
    else audioAssets.delete(entry.handle);
    assetTasks.delete(task);
  };
  const callAdNumber = (method, fallback, ...args) => {
    try {
      const value = adLifecycle?.[method]?.(...args);
      const number = Number(value);
      return Number.isFinite(number) ? number | 0 : fallback;
    } catch (error) {
      setAdStatus(`Portal adapter error: ${String(error?.message || error)}`);
      return fallback;
    }
  };
  const callAdVoid = (method, ...args) => {
    try { adLifecycle?.[method]?.(...args); }
    catch (error) { setAdStatus(`Portal adapter error: ${String(error?.message || error)}`); }
  };
  const AD_LIFECYCLE_IMPORT_TIMEOUT_MS = 2000;
  const initializeAdLifecycle = async () => {
    if (portalProvider === "none") return;
    const moduleUrl = typeof game.adLifecycleUrl === "string" ? game.adLifecycleUrl : "";
    if (!moduleUrl) {
      setAdStatus("This portal adapter is missing from the package; ads are unavailable.");
      return;
    }
    let timer;
    try {
      const existingFactory = globalThis.STASIS_AD_LIFECYCLE || window.STASIS_AD_LIFECYCLE;
      const modulePromise = existingFactory?.createAdLifecycle
        ? Promise.resolve(existingFactory)
        : import(new URL(moduleUrl, globalThis.location?.href || document.baseURI || "http://localhost/").href)
          .then(() => globalThis.STASIS_AD_LIFECYCLE || window.STASIS_AD_LIFECYCLE);
      const factory = await Promise.race([
        modulePromise,
        new Promise((_, reject) => {
          timer = setTimeout(() => reject(new Error("ad lifecycle module import timed out")), AD_LIFECYCLE_IMPORT_TIMEOUT_MS);
        }),
      ]);
      clearTimeout(timer);
      if (typeof factory?.createAdLifecycle !== "function") {
        throw new Error("ad lifecycle module did not register its factory");
      }
      const manager = factory.createAdLifecycle({
        provider: portalProvider,
        game_id: typeof portalProfile.game_id === "string" ? portalProfile.game_id : undefined,
        windowObject: globalThis,
        documentObject: document,
        setTimeoutFn: setTimeout,
        clearTimeoutFn: clearTimeout,
        nowFn: () => globalThis.performance?.now?.() ?? Date.now(),
        onGameplayBlocked: setAdGameplayBlocked,
        onAudioPaused: setAdAudioPauseReason,
        onGestureNeeded: updateAdGesture,
        onDiagnostic: setAdStatus,
      });
      if (!manager || typeof manager !== "object") throw new Error("ad lifecycle factory returned no manager");
      adLifecycle = manager;
      if (manager.ready && typeof manager.ready.then === "function") {
        void Promise.resolve(manager.ready).then(result => {
          if (result?.diagnostic) setAdStatus(result.diagnostic);
        }).catch(error => setAdStatus(`Portal SDK initialization failed: ${String(error?.message || error)}`));
      }
    } catch (error) {
      clearTimeout(timer);
      adLifecycle = unavailableAdLifecycle;
      setAdGameplayBlocked(false);
      setAdAudioPauseReason(false);
      setAdStatus("Ads are unavailable. You can keep playing.");
    }
  };
  // @stasis-import stasis_jit_scene3d begin
  let sceneGeneration = 1;
  // v5 appends pitch and roll to each v3 mesh instance. Billboards stay at nine floats.
  const sceneMeshStride = version => version === 5 ? 9 : 7;
  // Views borrow guest memory only for this import. Never retain them across memory.grow.
  const publishScene3d = (target, source, vp, vn, _vl, _vc, fp, fn, _fl, _fc, width, height) => {
    const buffer = arrayWindow(fp, fn, 4);
    if (!buffer || !arrayWindow(vp, vn, 4) || ((fp | vp) & 3) !== 0 || fn < 11 ||
        width < 1 || width > 4096 || height < 1 || height > 4096 || width * height > 4194304) return 0;
    const data = new Float32Array(buffer, fp, fn);
    const meshes = data[7], count = data[8], vertices = data[9], upload = data[10];
    const version = data[0], extended = version === 3 || version === 4 || version === 5;
    const stride = sceneMeshStride(version);
    const start = 11 + meshes * stride;
    const end = start + count * 9;
    const trailer = extended ? 12 : version === 2 ? 4 : 0;
    if ((!extended && version !== 1 && version !== 2) || data[6] <= 0 ||
        !Number.isInteger(meshes) || meshes < 0 || meshes > 4096 ||
        !Number.isInteger(count) || count < 0 || count > 4096 || end + trailer > fn ||
        !Number.isInteger(vertices) || vertices < 0 || vertices > (extended ? 1048575 : 65535) ||
        vertices % 3 || (upload !== 0 && upload !== 1)) return 0;
    const flags = extended ? data[end] : 0;
    const distance = extended ? data[end+1] : 0;
    const low = extended ? data[end+2] : 0, high = extended ? data[end+3] : 0;
    if (!Number.isInteger(flags) || flags < 0 || flags > 15 ||
        !Number.isFinite(distance) || (distance !== 0 && distance < Math.fround(0.01)) ||
        !Number.isInteger(low) || low < 0 || low > 65535 ||
        !Number.isInteger(high) || high < 0 || high > 32767) return 0;
    const asset = low + high * 65536;
    const direct = !!(flags & 4);
    if (version === 4 && (target || source || flags || asset || meshes || count ||
        !upload || !vertices || width !== 1 || height !== 1)) return 0;
    if (asset ? upload || asset === target || sprites.get(asset)?.sceneGeometry?.count !== vertices
              : vertices * 6 > vn || (!target && !upload) || (direct && vertices)) return 0;
    for (let i = 1; i < end; i++) if (!Number.isFinite(data[i])) return 0;
    for (let i = 11; i < start; i += stride) {
      if (data[i] < 0 || data[i] % 3 || data[i + 1] <= 0 || data[i + 1] % 3 ||
          data[i] + data[i + 1] > vertices || data[i + 6] <= 0) return 0;
    }
    for (let i = start; i < end; i += 9) {
      if (data[i + 3] <= 0 || data[i + 4] <= 0 || data[i + 5] === data[i + 7] ||
          data[i + 6] === data[i + 8]) return 0;
      for (let j = i + 5; j < i + 9; j++) if (data[j] < 0 || data[j] > 1) return 0;
    }
    const geometry = upload ? new Float32Array(buffer, vp, vertices * 6) : null;
    if (geometry) for (let i = 0; i < geometry.length; i++) {
      if (!Number.isFinite(geometry[i]) || (i % 6 >= 3 && (geometry[i] < 0 || geometry[i] > 1))) return 0;
    }
    const old = sprites.get(target);
    if (target && (!old?.scene || old.width !== width || old.height !== height ||
        old.scene.direct !== direct)) return 0;
    if (!asset && !upload && vertices !== (old?.scene?.local?.count ?? 0)) return 0;
    const sprite = count ? sprites.get(source) : null;
    if (count && (source === target || !sprite?.ready || sprite.scene?.direct)) return 0;
    const renderer = getGpuBatcher();
    if (!renderer || width > renderer.maxTextureSize || height > renderer.maxTextureSize) return 0;
    try {
      if (version === 4) {
        const mesh = renderer.uploadSceneGeometry(geometry);
        const handle = nextHandle++;
        sprites.set(handle, { sceneGeometry: mesh, published: true, generation: 1, ready: false });
        data[end+2] = handle & 65535;
        data[end+3] = handle >>> 16;
        data[end+8] = mesh.unique;
        data[end+9] = data[end+10] = mesh.bytes;
        data[end+11] = 0;
        return handle;
      }
      const scene = renderer.renderScene3d(old?.scene, sprite, data, geometry, width, height);
      if (!scene) return 0;
      if (old) return target;
      const handle = nextHandle++;
      const resource = { scene, width, height, logicalWidth: width, logicalHeight: height,
        drawable: scene.page.texture, published: true, generation: 1, ready: true };
      sprites.set(handle, resource);
      return handle;
    } catch (error) {
      publishGpuError(error, "scene3d");
      return 0;
    }
  };
  // @stasis-import stasis_jit_scene3d end
  const imports = { env: {
    sin_fast: value => Math.sin(value),
    cos_fast: value => Math.cos(value),
    stasis_jit_sin_fast: value => Math.sin(value),
    stasis_jit_cos_fast: value => Math.cos(value),
    print_i32: value => console.log(value),
    print_int: value => console.log(value),
    print_char: value => console.log(String.fromCodePoint(value)),
    print_string: (data, len, lengthAddr) => console.log(stringValue(data, len, lengthAddr)),
    stasis_jit_print_i32: value => console.log(value),
    stasis_jit_print_string: (data, len, lengthAddr) => console.log(stringValue(data, len, lengthAddr)),
    sys_memcpy_i32: sysMemcpyI32,
    sys_memcpy_f32: sysMemcpyF32,
    sys_memmove_i32: sysMemcpyI32,
    sys_memmove_f32: sysMemcpyF32,
    stasis_jit_sys_memcpy_i32: sysMemcpyI32,
    stasis_jit_sys_memcpy_f32: sysMemcpyF32,
    stasis_jit_sys_memmove_i32: sysMemcpyI32,
    stasis_jit_sys_memmove_f32: sysMemcpyF32,
    reject_code_swap: () => { throw new Error("candidate rejected code swap"); },
    stasis_jit_reject_code_swap: () => { throw new Error("candidate rejected code swap"); },
    stasis_jit_ad_request: kind => WEB_PORTAL_RUNTIME ? callAdNumber("request", 0, kind | 0) : 0,
    stasis_jit_ad_poll: handle => WEB_PORTAL_RUNTIME ? callAdNumber("poll", AD_STATE_FAILED, handle | 0) : AD_STATE_FAILED,
    stasis_jit_ad_gameplay_blocked: () => WEB_PORTAL_RUNTIME && callAdNumber("gameplayBlocked", 0) ? 1 : 0,
    stasis_jit_ad_take_reward: handle => WEB_PORTAL_RUNTIME && callAdNumber("takeReward", 0, handle | 0) ? 1 : 0,
    stasis_jit_ad_release: handle => { if (WEB_PORTAL_RUNTIME) callAdVoid("release", handle | 0); },
    stasis_jit_portal_lifecycle: event => { if (WEB_PORTAL_RUNTIME) callAdVoid("lifecycle", event | 0); },
    // @stasis-feature network begin
    stasis_web_network_supported: () => typeof WebSocket === "function" ? 1 : 0,
    stasis_web_network_connect: networkConnect,
    stasis_web_network_status: () => networkClient.state,
    stasis_web_network_poll: networkPoll,
    stasis_web_network_send: networkSend,
    stasis_web_network_checkpoint: networkCheckpoint,
    stasis_web_network_resume_seat: () => networkClient.desiredSeat,
    stasis_web_network_last_sequence: () => networkClient.lastSequence,
    // @stasis-feature network end
    // @stasis-import web_input_axis begin
    web_input_axis: () => WEB_PORTAL_RUNTIME && isAdGameplayBlocked() ? 0
      : (keys.has("ArrowRight") || keys.has("KeyD") ? 1 : 0) - (keys.has("ArrowLeft") || keys.has("KeyA") ? 1 : 0),
    // @stasis-import web_input_axis end
    // @stasis-import web_input_fire begin
    web_input_fire: () => !(WEB_PORTAL_RUNTIME && isAdGameplayBlocked()) && (keys.has("Space") || (pointer.down && !pointer.cancelPending)) ? 1 : 0,
    // @stasis-import web_input_fire end
    // @stasis-import web_pointer_x begin
    web_pointer_x: () => WEB_PORTAL_RUNTIME && isAdGameplayBlocked() ? 0 : pointer.x | 0,
    // @stasis-import web_pointer_x end
    // @stasis-import web_pointer_down begin
    web_pointer_down: () => !(WEB_PORTAL_RUNTIME && isAdGameplayBlocked()) && pointer.down && !pointer.cancelPending ? 1 : 0,
    // @stasis-import web_pointer_down end
    // @stasis-import stasis_jit_open_external_url begin
    stasis_jit_open_external_url: openExternalUrl,
    // @stasis-import stasis_jit_open_external_url end
    web_begin_frame: (r, g, b) => { commands.length = 0; commands.push([0, r, g, b]); },
    web_draw_rect: (x, y, width, height, r, g, b) => commands.push([1, x, y, width, height, r, g, b]),
    web_draw_text: (x, y, value) => commands.push([2, x, y, value]),
    // @stasis-feature audio begin
    web_play_tone: (frequency, durationMs) => {
      if (!audioContext || audioContext.state !== "running") return;
      const oscillator = audioContext.createOscillator();
      const gain = audioContext.createGain();
      const duration = Math.max(20, Math.min(durationMs, 1000)) / 1000;
      oscillator.frequency.value = Math.max(40, Math.min(frequency, 4000));
      gain.gain.setValueAtTime(0.08, audioContext.currentTime);
      gain.gain.exponentialRampToValueAtTime(0.0001, audioContext.currentTime + duration);
      oscillator.connect(gain).connect(audioContext.destination);
      oscillator.start();
      oscillator.stop(audioContext.currentTime + duration);
      audioEvents += 1;
      document.body.dataset.audioEvents = String(audioEvents);
    },
    // @stasis-feature audio end
    gfx_load_sprite: (data, len, lengthAddr, _chars, width, height) =>
      loadSprite(stringValue(data, len, lengthAddr), width, height),
    stasis_gfx_load_sprite: (data, len, lengthAddr, _chars, width, height) =>
      loadSprite(stringValue(data, len, lengthAddr), width, height),
    gfx_release_sprite: handle => releaseSprite(handle),
    stasis_gfx_release_sprite: handle => releaseSprite(handle),
    stasis_jit_gfx_release_sprite: handle => releaseSprite(handle),
    gfx_release_font: handle => releaseFont(handle),
    stasis_gfx_release_font: handle => releaseFont(handle),
    stasis_jit_gfx_release_font: handle => releaseFont(handle),
    font_status: handle => fontStatus(handle),
    stasis_font_status: handle => fontStatus(handle),
    stasis_jit_font_status: handle => fontStatus(handle),
    stasis_jit_asset_request_sprite: (data, len, lengthAddr, _chars, width, height) =>
      requestSprite(stringValue(data, len, lengthAddr), width, height),
    // @stasis-feature audio begin
    stasis_jit_asset_request_audio: (data, len, lengthAddr) =>
      requestAudio(stringValue(data, len, lengthAddr)),
    // @stasis-feature audio end
    stasis_jit_asset_task_poll: task => assetTasks.get(task)?.state || 0,
    stasis_jit_asset_task_take_handle: task => {
      const entry = assetTasks.get(task);
      if (!entry || entry.state !== 3) return 0;
      assetTasks.delete(task);
      return entry.handle;
    },
    stasis_jit_asset_task_cancel: task => cancelAssetTask(task),
    load_font: (data, len, lengthAddr, _chars, size) =>
      loadFont(stringValue(data, len, lengthAddr), size),
    stasis_load_font: (data, len, lengthAddr, _chars, size) =>
      loadFont(stringValue(data, len, lengthAddr), size),
    measure_text: (font, data, len, lengthAddr) =>
      measureText(font, stringValue(data, len, lengthAddr)),
    stasis_measure_text: (font, data, len, lengthAddr) =>
      measureText(font, stringValue(data, len, lengthAddr)),
    stasis_jit_measure_text: (font, data, len, lengthAddr) =>
      measureText(font, stringValue(data, len, lengthAddr)),
    stasis_jit_gfx_published_generation: () => 1,
    // @stasis-import stasis_jit_scene3d begin
    stasis_jit_scene3d: publishScene3d,
    // @stasis-import stasis_jit_scene3d end
    stasis_jit_sprite_from_indexed: (id, il, _ia, _ic, at, width, height, pd, pl) =>
      publishedSprite(indexedPixelsToRgba([id, il], at, width, height, [pd, pl]), width, height),
    stasis_jit_sprite_from_rgba: (data, dataLen, _a, _c, at, width, height) =>
      publishedSprite(packedPixelsToRgba([data, dataLen], at, width, height), width, height),
    stasis_jit_sprite_load_path: (data, dataLen, lengthAddr, _chars, width, height) => {
      if (!(width > 0 && height > 0)) return 0;
      const path = stringValue(data, dataLen, lengthAddr);
      return path ? loadSprite(path, width, height) : 0;
    },
    stasis_jit_gfx_cache_text: (font, data, len, lengthAddr) => {
      if (!fonts.has(font)) return 0;
      const value = textValue(data, len, lengthAddr);
      if (!value) return 0;
      const { text, bytes } = value;
      const key = `${font}:${text}`;
      const prior = immutableTextHandles.get(key);
      if (prior) return prior;
      if (cachedText.size >= TEXT_RUN_MAX_ENTRIES || cachedTextBytes + bytes > TEXT_RUN_MAX_BYTES) return 0;
      const handle = nextHandle++;
      cachedText.set(handle, { font, text, bytes, replaceable: false, generation: 0 });
      immutableTextHandles.set(key, handle);
      cachedTextBytes += bytes;
      return handle;
    },
    stasis_jit_text_run_load: (fontAddr, handleAddr, heightAddr, widthAddr, font, data, dataLen, lengthAddr) => {
      const cells = textRunCells(fontAddr, handleAddr, heightAddr, widthAddr);
      if (!cells) return 0;
      const value = textValue(data, dataLen, lengthAddr);
      if (!value) return 0;
      const fontInfo = fonts.get(font);
      if (!fontInfo) return 0;
      const { text } = value;
      const key = `${font}:${text}`;
      let handle = immutableTextHandles.get(key);
      if (!handle) {
        const bytes = value.bytes;
        if (cachedText.size >= TEXT_RUN_MAX_ENTRIES || cachedTextBytes + bytes > TEXT_RUN_MAX_BYTES) return 0;
        handle = nextHandle++;
        cachedText.set(handle, { font, text, bytes, replaceable: false, generation: 0 });
        immutableTextHandles.set(key, handle);
        cachedTextBytes += bytes;
      }
      storeTextRun(cells, font, handle, text.length * fontInfo.size * 0.6, fontInfo.size);
      settleTextRun(fontInfo, { cells, font, text, handle, generation: 0 });
      return 1;
    },
    stasis_jit_text_run_replace: (fontAddr, handleAddr, heightAddr, widthAddr, font, data, dataLen, lengthAddr) => {
      if (font <= 0) return 0;
      const cells = textRunCells(fontAddr, handleAddr, heightAddr, widthAddr);
      if (!cells) return 0;
      const value = textValue(data, dataLen, lengthAddr);
      if (!value) return 0;
      const { text, bytes } = value;
      if (bytes === 0 || bytes > DYNAMIC_TEXT_MAX_BYTES) return 0;
      const fontInfo = fonts.get(font);
      if (!fontInfo) return 0;
      const oldHandle = textRunView(cells).getInt32(handleAddr, true);
      const old = cachedText.get(oldHandle);
      const reuse = old?.replaceable === true;
      if (!reuse && cachedText.size >= TEXT_RUN_MAX_ENTRIES) return 0;
      const priorBytes = reuse ? old.bytes : 0;
      if (cachedTextBytes - priorBytes + bytes > TEXT_RUN_MAX_BYTES) return 0;
      const handle = reuse ? oldHandle : nextHandle++;
      const generation = reuse ? old.generation + 1 : 1;
      const entry = { font, text, bytes, replaceable: true, generation,
        width: text.length * fontInfo.size * 0.6, height: fontInfo.size };
      cachedText.set(handle, entry);
      cachedTextBytes += bytes - priorBytes;
      storeTextRun(cells, font, handle, entry.width, entry.height);
      settleTextRun(fontInfo, { cells, font, text, handle, generation });
      return 1;
    },
    storage_load_i32: (sd, sl, sa, _sc, kd, kl, ka, _kc, fallback) => {
      const name = storageKey([sd, sl, sa], [kd, kl, ka]);
      const value = name === null ? null : storageGet(name);
      if (value === null || !/^-?\d+$/.test(value)) return fallback;
      const parsed = Number(value);
      return Number.isSafeInteger(parsed) ? parsed | 0 : fallback;
    },
    storage_save_i32: (sd, sl, sa, _sc, kd, kl, ka, _kc, value) => {
      const name = storageKey([sd, sl, sa], [kd, kl, ka]);
      return name === null ? 0 : storageSet(name, String(value | 0));
    },
    stasis_jit_storage_load_ascii: (sd, sl, sa, _sc, kd, kl, ka, _kc, od, ol, oa, oc, capacity) => {
      const name = storageKey([sd, sl, sa], [kd, kl, ka]);
      const value = name === null ? null : storageGet(name);
      return value === null ? -1 : writeAscii(od, ol, oa, oc, capacity, value);
    },
    stasis_jit_storage_save_ascii: (sd, sl, sa, _sc, kd, kl, ka, _kc, vd, vl, _va, _vc, length) => {
      const name = storageKey([sd, sl, sa], [kd, kl, ka]);
      const text = readPrintableAscii(vd, vl, length);
      return name === null || text === null ? 0 : storageSet(name, text);
    },
    stasis_jit_clipboard_load_ascii: (data, len, lengthAddr, charLengthAddr, capacity) =>
      clipboardText ? writeAscii(data, len, lengthAddr, charLengthAddr, capacity, clipboardText) : -1,
    stasis_jit_clipboard_save_ascii: (data, len, _lengthAddr, _charLengthAddr, length) => {
      clipboardText = readAscii(data, len, length);
      if (navigator.clipboard?.writeText) void navigator.clipboard.writeText(clipboardText).catch(() => {});
      return 1;
    },
    // @stasis-feature audio begin
    audio_init: initAudioStream,
    audio_shutdown: shutdownWebAudio,
    audio_is_available: audioStreamAvailable,
    audio_get_sample_rate: () => audioSampleRate,
    audio_get_channels: () => audioChannels,
    audio_get_queued_frames: () => queuedAudioFrames(),
    audio_get_underruns: () => audioUnderruns,
    audio_push_f32_interleaved: pushAudio,
    stasis_jit_audio_init: initAudioStream,
    stasis_jit_audio_shutdown: shutdownWebAudio,
    stasis_jit_audio_is_available: audioStreamAvailable,
    stasis_jit_audio_get_sample_rate: () => audioSampleRate,
    stasis_jit_audio_get_channels: () => audioChannels,
    stasis_jit_audio_get_queued_frames: () => queuedAudioFrames(),
    stasis_jit_audio_get_underruns: () => audioUnderruns,
    stasis_jit_audio_push_f32_interleaved: pushAudio,
    audio_load_wav: (data, len, lengthAddr) => loadAudio(stringValue(data, len, lengthAddr)),
    audio_release: handle => { audioAssets.delete(handle); stopAudioAsset(handle); },
    audio_play: (handle, loop, volume, pan) => startAudio(handle, loop, volume, pan),
    audio_stop: handle => stopAudio(handle),
    audio_voice_is_playing: handle => audioVoices.has(handle) ? 1 : 0,
    audio_voice_set_paused: (handle, paused) => setAudioVoicePaused(handle, paused),
    audio_voice_set_volume_pan: (handle, volume, pan) => setAudioVoiceVolumePan(handle, volume, pan),
    stasis_jit_audio_play: (handle, loop, volume, pan) => startAudio(handle, loop, volume, pan),
    stasis_jit_audio_stop: handle => stopAudio(handle),
    stasis_jit_audio_voice_is_playing: handle => audioVoices.has(handle) ? 1 : 0,
    stasis_jit_audio_voice_set_paused: (handle, paused) => setAudioVoicePaused(handle, paused),
    stasis_jit_audio_voice_set_volume_pan: (handle, volume, pan) => setAudioVoiceVolumePan(handle, volume, pan),
    stasis_jit_audio_load_music: (data, len, lengthAddr) => loadAudio(stringValue(data, len, lengthAddr)),
    stasis_jit_audio_load_effect: (data, len, lengthAddr) => loadAudio(stringValue(data, len, lengthAddr)),
    stasis_jit_audio_play_music: (handle, loop, volume) => {
      stopAudioAsset(handle);
      const voice = startAudio(handle, loop, volume, 0);
      return voice ? 1 : 0;
    },
    stasis_jit_audio_play_effect: (handle, volume) => startAudio(handle, false, volume, 0) ? 1 : 0,
    stasis_jit_audio_stop_music: handle => stopAudioAsset(handle),
    stasis_jit_audio_pause_music: (handle, paused) => setAudioAssetPaused(handle, paused),
    stasis_jit_audio_set_music_volume: (handle, volume) => setAudioAssetVolume(handle, volume),
    // @stasis-feature audio end
  }};

  let activePlaygroundGate = null;
  let activeHostFunctions = new Map();
  let playgroundStepWaiters = [];
  const stablePlaygroundJson = value => {
    if (Array.isArray(value)) return `[${value.map(stablePlaygroundJson).join(",")}]`;
    if (value && typeof value === "object") {
      return `{${Object.keys(value).sort().map(key => `${JSON.stringify(key)}:${stablePlaygroundJson(value[key])}`).join(",")}}`;
    }
    return JSON.stringify(value);
  };
  // @stasis-import stasis_jit_scene3d begin
  imports.env.stasis_jit_gfx_published_generation = () => sceneGeneration;
  // @stasis-import stasis_jit_scene3d end
  const withoutPlaygroundAssets = config => {
    const { assets: _assets, asset_urls: _assetUrls, asset_metadata: _assetMetadata,
      assetMetadata: _camelAssetMetadata, ...rest } = config || {};
    return rest;
  };
  function validatePlaygroundConfig(config) {
    if (!config || typeof config !== "object" || Array.isArray(config)) {
      throw new Error("playground package config must be an object");
    }
    const provider = config.portal?.provider;
    if (provider && provider !== "none") throw new Error("playground packages cannot configure portal effects");
    for (const field of ["assets", "asset_urls"]) {
      const values = config[field];
      if (values === undefined) continue;
      if (!values || typeof values !== "object" || Array.isArray(values)) {
        throw new Error(`playground ${field} must be an object of local asset URLs`);
      }
      for (const [path, url] of Object.entries(values)) {
        if (!path || typeof url !== "string" || !/^(?:blob:|data:)/i.test(url)) {
          throw new Error(`playground asset '${path}' must use a local blob: or data: URL`);
        }
      }
    }
    return config;
  }
  function validatePlaygroundMetadata(metadata, config, expectedDigest, requireSnapshot) {
    if (!metadata || typeof metadata !== "object" || metadata.schemaVersion !== 1) {
      throw new Error("unsupported playground compiler metadata");
    }
    if (typeof metadata.layoutDigest !== "string" || !/^[0-9a-f]{64}$/.test(metadata.layoutDigest)
        || metadata.layoutDigest !== expectedDigest) {
      throw new Error("playground state layout digest mismatch");
    }
    if (!Array.isArray(metadata.imports)
        || metadata.imports.some(value => typeof value !== "string")
        || new Set(metadata.imports).size !== metadata.imports.length
        || metadata.imports.some((value, index) => index > 0 && metadata.imports[index - 1] > value)) {
      throw new Error("playground compiler import metadata must be a sorted unique list");
    }
    const entries = metadata.entrypoints;
    const checkEntry = (name, returnType, optional = false) => {
      const entry = entries?.[name];
      if (optional && (entry === null || entry === undefined)) return false;
      if (!entry || !Array.isArray(entry.parameters) || entry.parameters.length !== 0
          || entry.returnType !== returnType) {
        throw new Error(`playground ${name} metadata must be ${name}(): ${returnType}`);
      }
      return true;
    };
    checkEntry("main", "i32");
    checkEntry("tick", "i32");
    checkEntry("render", "i32");
    const hookPresent = checkEntry("on_code_swap", "void", true);
    if (metadata.hookPresent !== hookPresent) throw new Error("playground on_code_swap metadata disagrees");
    if (config.collectionViewAbiVersion !== COLLECTION_VIEW_ABI_VERSION) {
      throw new Error(`playground collection view ABI must be ${COLLECTION_VIEW_ABI_VERSION}`);
    }
    if (metadata.snapshotSupported !== true && requireSnapshot) {
      throw new Error("hot swap requires canonical user-state snapshots");
    }
    const descriptor = metadata.replayCompatibility?.state_snapshot;
    if (metadata.snapshotSupported === true) {
      if (!descriptor || descriptor.support !== "canonical_bytes"
          || descriptor.size_operation !== "stasis_replay_state_snapshot_size"
          || descriptor.write_operation !== "stasis_replay_state_snapshot_write"
          || descriptor.restore_operation !== "stasis_replay_state_snapshot_restore"
          || !Number.isSafeInteger(descriptor.required_bytes) || descriptor.required_bytes < 0
          || descriptor.required_bytes > 64 * 1024 * 1024) {
        throw new Error("playground canonical state snapshot descriptor is invalid");
      }
    }
    return { hookPresent, descriptor };
  }
  const playgroundRendererContract = config => stablePlaygroundJson({
    collectionViewAbiVersion: config.collectionViewAbiVersion ?? 1,
    renderContractVersion: config.renderContractVersion ?? GFX_CMD_LEGACY_VERSION,
    renderConstructionLifecycleVersion: config.renderConstructionLifecycleVersion ?? 0,
    spriteAtlasPageSize: config.spriteAtlasPageSize ?? 2048,
    atlasBudgetBytes: config.atlasBudgetBytes ?? null,
  });
  function inspectPlaygroundModule(module, metadata) {
    const moduleImports = WebAssembly.Module.imports(module);
    // WasmProcess metadata is a set of imported symbols; a module may contain
    // multiple import entries for one symbol (for example, stdlib plus a user
    // declaration), so compare the same normalized set representation here.
    const actualImports = Array.from(new Set(moduleImports.map(entry => entry.name))).sort();
    if (stablePlaygroundJson(actualImports) !== stablePlaygroundJson(metadata.imports)) {
      throw new Error("playground Wasm imports do not match compiler metadata");
    }
    for (const entry of moduleImports) {
      if (entry.module !== "env" || entry.kind !== "function") {
        throw new Error(`playground Wasm import '${entry.module}.${entry.name}' is unsupported`);
      }
      if (!PLAYGROUND_ALLOWED_IMPORTS.has(entry.name)) {
        throw new Error(`playground Wasm import '${entry.name}' is not available in the browser sandbox`);
      }
      if (typeof imports.env[entry.name] !== "function") {
        throw new Error(`playground Wasm import '${entry.name}' has no local host implementation`);
      }
    }
    const moduleExports = new Map(WebAssembly.Module.exports(module).map(entry => [entry.name, entry.kind]));
    for (const name of ["main", "tick", "render"]) {
      if (moduleExports.get(name) !== "function") throw new Error(`playground Wasm is missing ${name}()`);
    }
    if (metadata.hookPresent && moduleExports.get("on_code_swap") !== "function") {
      throw new Error("playground Wasm is missing its declared on_code_swap() hook");
    }
    if (!metadata.hookPresent && moduleExports.has("on_code_swap")) {
      throw new Error("playground Wasm exports an undeclared on_code_swap() hook");
    }
    if (metadata.snapshotSupported) {
      for (const name of [
        "stasis_replay_state_snapshot_size",
        "stasis_replay_state_snapshot_write",
        "stasis_replay_state_snapshot_restore",
      ]) {
        if (moduleExports.get(name) !== "function") throw new Error(`playground Wasm is missing ${name}`);
      }
    }
    return moduleImports;
  }
  function playgroundImportsFor(moduleImports, gate) {
    const env = {};
    for (const entry of moduleImports) {
      const name = entry.name;
      const hostFunction = imports.env[name];
      env[name] = (...args) => {
        if (gate.mode === "active") return hostFunction(...args);
        if (gate.mode === "hook" && PLAYGROUND_REJECT_IMPORTS.has(name)) {
          throw new Error("candidate rejected code swap");
        }
        if (PLAYGROUND_PURE_IMPORTS.has(name)) return hostFunction(...args);
        throw new Error(`playground import '${name}' is blocked during ${gate.mode}`);
      };
    }
    return { env };
  }
  function validatePlaygroundInstance(candidate, metadata, descriptor, requireSnapshot) {
    const exports = candidate?.exports;
    if (!exports || !(exports.memory instanceof WebAssembly.Memory)) {
      throw new Error("playground Wasm must export linear memory");
    }
    for (const name of ["main", "tick", "render"]) {
      if (typeof exports[name] !== "function" || exports[name].length !== 0) {
        throw new Error(`playground Wasm ${name} export has an invalid signature`);
      }
    }
    if (metadata.hookPresent
        && (typeof exports.on_code_swap !== "function" || exports.on_code_swap.length !== 0)) {
      throw new Error("playground Wasm on_code_swap export has an invalid signature");
    }
    const collectionAbi = exports.__stasis_collection_view_abi_version;
    if (!(collectionAbi instanceof WebAssembly.Global)
        || Number(collectionAbi.value) !== COLLECTION_VIEW_ABI_VERSION) {
      throw new Error("playground Wasm collection view ABI does not match the runtime");
    }
    if (requireSnapshot) {
      for (const name of [
        "stasis_replay_state_snapshot_size",
        "stasis_replay_state_snapshot_write",
        "stasis_replay_state_snapshot_restore",
      ]) {
        if (typeof exports[name] !== "function") throw new Error(`playground Wasm is missing ${name}`);
      }
      const required = exports.stasis_replay_state_snapshot_size();
      if (!Number.isSafeInteger(required) || required !== descriptor.required_bytes) {
        throw new Error("playground Wasm snapshot size disagrees with its state descriptor");
      }
    }
  }
  function buildHostFunctionMap(config, exports) {
    const declared = config.host_exports ?? { abi_version: 1, functions: [] };
    if (declared.abi_version !== 1 || !Array.isArray(declared.functions)) {
      throw new Error("unsupported host export ABI version");
    }
    const result = new Map();
    for (const record of declared.functions) {
      const signature = record.signature;
      if (!signature || !/^[A-Za-z_][A-Za-z0-9_]*$/.test(signature.name)
          || record.symbol !== `stasis_host_v1_${signature.name}`
          || result.has(signature.name) || typeof exports[record.symbol] !== "function"
          || !Array.isArray(signature.parameters) || signature.parameters.length > 3
          || signature.parameters.some(type => type !== "i32" && type !== "bool")
          || (signature.return_type !== "void" && signature.return_type !== "i32")) {
        throw new Error("invalid declared host export");
      }
      result.set(signature.name, record);
    }
    return result;
  }
  function applyPlaygroundConfig(config, metadata) {
    game = config;
    inputSlots = observedInputSlots(game);
    cachedHostFrameViews = null;
    playgroundMetadata = metadata;
    stringLiteralTableVersion = game.stringLiteralTableVersion ?? 1;
  }
  function playgroundSnapshotBytes(candidate, metadata) {
    if (!metadata?.snapshotSupported) throw new Error("canonical state snapshots are unavailable for this project");
    const descriptor = metadata.replayCompatibility?.state_snapshot;
    validatePlaygroundMetadata(metadata, metadata.config, metadata.layoutDigest, true);
    validatePlaygroundInstance(candidate, metadata, descriptor, true);
    const memory = candidate.exports.memory;
    const required = descriptor.required_bytes;
    let scratch = playgroundSnapshotScratch.get(memory);
    if (!scratch || scratch.capacity < required || scratch.pointer + required > memory.buffer.byteLength) {
      const pointer = memory.buffer.byteLength;
      if (pointer + required > 0x7fff_ffff) throw new Error("playground state snapshot exceeds Wasm32 memory bounds");
      const pages = Math.ceil(required / 65_536);
      if (pages > 0) {
        try { memory.grow(pages); } catch { throw new Error("unable to allocate playground state snapshot memory"); }
      }
      scratch = { pointer, capacity: pages * 65_536 };
      playgroundSnapshotScratch.set(memory, scratch);
    }
    const written = candidate.exports.stasis_replay_state_snapshot_write(scratch.pointer, required);
    if (written !== required) throw new Error(`playground snapshot write returned ${String(written)}; expected ${required}`);
    return new Uint8Array(memory.buffer, scratch.pointer, required).slice();
  }
  function restorePlaygroundSnapshot(candidate, metadata, bytes) {
    const descriptor = metadata.replayCompatibility.state_snapshot;
    const memory = candidate.exports.memory;
    let scratch = playgroundSnapshotScratch.get(memory);
    const required = descriptor.required_bytes;
    if (!scratch || scratch.capacity < required || scratch.pointer + required > memory.buffer.byteLength) {
      const pointer = memory.buffer.byteLength;
      if (pointer + required > 0x7fff_ffff) throw new Error("playground state snapshot exceeds Wasm32 memory bounds");
      const pages = Math.ceil(required / 65_536);
      if (pages > 0) {
        try { memory.grow(pages); } catch { throw new Error("unable to allocate candidate state snapshot memory"); }
      }
      scratch = { pointer, capacity: pages * 65_536 };
      playgroundSnapshotScratch.set(memory, scratch);
    }
    new Uint8Array(memory.buffer, scratch.pointer, required).set(bytes);
    const restored = candidate.exports.stasis_replay_state_snapshot_restore(scratch.pointer, required);
    if (restored !== required) throw new Error(`candidate state restore returned ${String(restored)}; expected ${required}`);
  }
  async function preparePlaygroundCandidate(request, requestId) {
    const metadata = request?.metadata;
    const expectedDigest = playgroundMetadata?.layoutDigest;
    const activeSnapshotDescriptorKey = stablePlaygroundJson(playgroundMetadata?.replayCompatibility?.state_snapshot);
    if (!expectedDigest || request?.layoutDigest !== expectedDigest) {
      throw new Error("hot swap requires the active state's exact layout digest");
    }
    if (typeof activeSnapshotDescriptorKey !== "string") {
      throw new Error("hot swap requires the active canonical state snapshot descriptor");
    }
    if (!request.config || stablePlaygroundJson(withoutPlaygroundAssets(request.config))
        !== stablePlaygroundJson(withoutPlaygroundAssets(metadata?.config))) {
      throw new Error("playground package config disagrees with compiler metadata");
    }
    const config = validatePlaygroundConfig(request.config);
    const { descriptor } = validatePlaygroundMetadata(metadata, config, expectedDigest, true);
    const snapshotDescriptorKey = stablePlaygroundJson(descriptor);
    if (snapshotDescriptorKey !== activeSnapshotDescriptorKey) {
      throw new Error("hot swap changes the canonical state snapshot descriptor");
    }
    if (playgroundRendererContract(config) !== playgroundRendererContract(game)) {
      throw new Error("hot swap changes a renderer ABI or allocation setting");
    }
    const byteSource = request.wasmBytes;
    const bytes = byteSource instanceof ArrayBuffer
      ? byteSource
      : ArrayBuffer.isView(byteSource)
        ? byteSource.buffer.slice(byteSource.byteOffset, byteSource.byteOffset + byteSource.byteLength)
        : null;
    if (!bytes || bytes.byteLength === 0 || bytes.byteLength > 32 * 1024 * 1024) {
      throw new Error("playground Wasm bytes are missing or exceed the 32 MiB limit");
    }
    const module = await WebAssembly.compile(bytes);
    const moduleImports = inspectPlaygroundModule(module, metadata);
    const gate = { mode: "instantiate", requestId };
    const result = await WebAssembly.instantiate(module, playgroundImportsFor(moduleImports, gate));
    const candidate = result.instance || result;
    validatePlaygroundInstance(candidate, metadata, descriptor, true);
    const hostFunctions = buildHostFunctionMap(config, candidate.exports);
    return { candidate, metadata, config, gate, hostFunctions, requestId, snapshotDescriptorKey };
  }
  function queuePlaygroundSwap(request) {
    if (!playgroundEnabled) return Promise.reject(new Error("playground hot swap is unavailable"));
    if (!instance || !playgroundMetadata) return Promise.reject(new Error("playground runtime is not ready"));
    const requestId = ++playgroundRequestId;
    return preparePlaygroundCandidate(request, requestId).then(candidate => new Promise((resolve, reject) => {
      if (requestId !== playgroundRequestId) {
        candidate.gate.mode = "revoked";
        reject(new Error("playground swap was superseded"));
        return;
      }
      if (pendingPlaygroundSwap) {
        pendingPlaygroundSwap.gate.mode = "revoked";
        pendingPlaygroundSwap.reject(new Error("playground swap was superseded"));
      }
      pendingPlaygroundSwap = { ...candidate, resolve, reject };
    }));
  }
  function commitPendingPlaygroundSwap() {
    const pending = pendingPlaygroundSwap;
    if (!pending) return;
    pendingPlaygroundSwap = null;
    try {
      if (pending.requestId !== playgroundRequestId) throw new Error("playground swap was superseded");
      if (pending.metadata.layoutDigest !== playgroundMetadata.layoutDigest) {
        throw new Error("active state layout changed while the candidate was compiling");
      }
      const activeSnapshotDescriptorKey = stablePlaygroundJson(playgroundMetadata?.replayCompatibility?.state_snapshot);
      const candidateSnapshotDescriptorKey = stablePlaygroundJson(pending.metadata?.replayCompatibility?.state_snapshot);
      if (pending.snapshotDescriptorKey !== activeSnapshotDescriptorKey
          || pending.snapshotDescriptorKey !== candidateSnapshotDescriptorKey) {
        throw new Error("active or candidate canonical state snapshot descriptor changed while the candidate was compiling");
      }
      const bytes = playgroundSnapshotBytes(instance, playgroundMetadata);
      restorePlaygroundSnapshot(pending.candidate, pending.metadata, bytes);
      pending.gate.mode = "hook";
      if (pending.metadata.hookPresent) pending.candidate.exports.on_code_swap();
      const previousGate = activePlaygroundGate;
      instance = pending.candidate;
      applyPlaygroundConfig(pending.config, pending.metadata);
      activeHostFunctions = pending.hostFunctions;
      playgroundGeneration += 1;
      pending.gate.mode = "active";
      activePlaygroundGate = pending.gate;
      if (previousGate) previousGate.mode = "revoked";
      if (document.body?.dataset) document.body.dataset.playgroundGeneration = String(playgroundGeneration);
      pending.resolve({ generation: playgroundGeneration, layoutDigest: playgroundMetadata.layoutDigest });
    } catch (error) {
      pending.gate.mode = "revoked";
      pending.reject(error);
    }
  }
  function resetPlaygroundClock(timestamp = null) {
    const baseline = Number.isFinite(timestamp) ? timestamp : null;
    playgroundClockLastTimestamp = baseline;
    playgroundClockAccumulator = 0;
    playgroundRenderDeadline = null;
    if (baseline !== null && playgroundClockSimulationTimestamp === null) {
      playgroundClockSimulationTimestamp = baseline;
    }
  }
  function takePlaygroundTickTimestamps(timestamp) {
    const now = Number.isFinite(timestamp) ? timestamp : performance.now();
    if (playgroundPaused) {
      const hadSimulationTime = playgroundClockSimulationTimestamp !== null;
      resetPlaygroundClock(now);
      if (playgroundSteps === 0) return [];
      if (!hadSimulationTime) playgroundClockSimulationTimestamp = now;
      else playgroundClockSimulationTimestamp += PLAYGROUND_TICK_MS;
      return [playgroundClockSimulationTimestamp];
    }
    if (playgroundClockLastTimestamp === null) {
      const hadSimulationTime = playgroundClockSimulationTimestamp !== null;
      resetPlaygroundClock(now);
      if (!hadSimulationTime) return [now];
      playgroundClockSimulationTimestamp += PLAYGROUND_TICK_MS;
      return [playgroundClockSimulationTimestamp];
    }

    const elapsed = Math.max(0, now - playgroundClockLastTimestamp);
    playgroundClockLastTimestamp = now;
    const maxAccumulated = PLAYGROUND_TICK_MS * PLAYGROUND_MAX_CATCH_UP_TICKS;
    playgroundClockAccumulator = Math.min(maxAccumulated, playgroundClockAccumulator + elapsed);
    const tickCount = Math.min(
      PLAYGROUND_MAX_CATCH_UP_TICKS,
      Math.floor((playgroundClockAccumulator + 0.000001) / PLAYGROUND_TICK_MS),
    );
    if (tickCount === 0) return [];

    playgroundClockAccumulator = Math.max(0, playgroundClockAccumulator - tickCount * PLAYGROUND_TICK_MS);
    const tickTimestamps = [];
    for (let index = 0; index < tickCount; index += 1) {
      playgroundClockSimulationTimestamp += PLAYGROUND_TICK_MS;
      tickTimestamps.push(playgroundClockSimulationTimestamp);
    }
    return tickTimestamps;
  }
  function shouldRenderPlayground(timestamp) {
    const now = Number.isFinite(timestamp) ? timestamp : performance.now();
    if (playgroundRenderDeadline === null) {
      playgroundRenderDeadline = now + PLAYGROUND_TICK_MS;
      return true;
    }
    if (now + PLAYGROUND_RENDER_EARLY_TOLERANCE_MS < playgroundRenderDeadline) return false;
    const intervals = Math.max(
      1,
      Math.floor((now - playgroundRenderDeadline + PLAYGROUND_RENDER_EARLY_TOLERANCE_MS) / PLAYGROUND_TICK_MS) + 1,
    );
    playgroundRenderDeadline += intervals * PLAYGROUND_TICK_MS;
    return true;
  }
  function pausePlayground(value) {
    playgroundPaused = Boolean(value);
    resetPlaygroundClock();
    if (!playgroundPaused) {
      playgroundSteps = 0;
      for (const resolve of playgroundStepWaiters.splice(0)) resolve({ stepped: false, generation: playgroundGeneration });
    }
    return playgroundPaused;
  }
  function stepPlayground() {
    if (!playgroundEnabled) return Promise.reject(new Error("playground stepping is unavailable"));
    if (!playgroundPaused) return Promise.reject(new Error("pause the playground before stepping"));
    playgroundSteps += 1;
    return new Promise(resolve => playgroundStepWaiters.push(resolve));
  }
  function completePlaygroundStep() {
    if (!playgroundPaused || playgroundSteps === 0) return;
    playgroundSteps -= 1;
    const resolve = playgroundStepWaiters.shift();
    resolve?.({ stepped: true, generation: playgroundGeneration });
  }
  function snapshotPlaygroundState() {
    if (!playgroundEnabled || !instance || !playgroundMetadata) {
      throw new Error("playground runtime is not ready");
    }
    return Object.freeze({
      generation: playgroundGeneration,
      layoutDigest: playgroundMetadata.layoutDigest,
      bytes: playgroundSnapshotBytes(instance, playgroundMetadata),
    });
  }
  async function initializePlayground(boot) {
    const metadata = boot?.metadata;
    const config = validatePlaygroundConfig(metadata?.config);
    const digest = metadata?.layoutDigest;
    if (boot?.layoutDigest !== digest) throw new Error("playground boot layout digest disagrees with metadata");
    const { descriptor } = validatePlaygroundMetadata(metadata, config, digest, false);
    const contract = playgroundRendererContract(config);
    const byteSource = boot.wasmBytes;
    const bytes = byteSource instanceof ArrayBuffer
      ? byteSource
      : ArrayBuffer.isView(byteSource)
        ? byteSource.buffer.slice(byteSource.byteOffset, byteSource.byteOffset + byteSource.byteLength)
        : null;
    if (!bytes || bytes.byteLength === 0 || bytes.byteLength > 32 * 1024 * 1024) {
      throw new Error("playground boot Wasm bytes are missing or exceed the 32 MiB limit");
    }
    const module = await WebAssembly.compile(bytes);
    const moduleImports = inspectPlaygroundModule(module, metadata);
    const gate = { mode: "instantiate", requestId: 0 };
    const result = await WebAssembly.instantiate(module, playgroundImportsFor(moduleImports, gate));
    const candidate = result.instance || result;
    validatePlaygroundInstance(candidate, metadata, descriptor, metadata.snapshotSupported === true);
    const hostFunctions = buildHostFunctionMap(config, candidate.exports);
    if (playgroundRendererContract(config) !== contract) throw new Error("invalid playground renderer config");
    activePlaygroundGate = gate;
    activeHostFunctions = hostFunctions;
    gate.mode = "active";
    return candidate;
  }

  document.addEventListener("paste", event => {
    clipboardText = event.clipboardData?.getData("text/plain") || clipboardText;
  });
  // @stasis-feature audio begin
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) suspendWebAudio();
    else resumeWebAudio();
  });
  addEventListener("pagehide", event => {
    if (event.persisted) setAudioLifecycleReason("pagehide", true);
    else shutdownWebAudio();
  });
  addEventListener("pageshow", event => {
    if (event.persisted) setAudioLifecycleReason("pagehide", false);
  });
  // @stasis-feature audio end
  if (WEB_PORTAL_RUNTIME) addEventListener("pagehide", event => {
    if (event.persisted) return;
    callAdVoid("dispose");
    adLifecycle = unavailableAdLifecycle;
    currentAdGesture = null;
  });

  // The visible canvas has exactly one renderer. Guest memory is copied into
  // reusable host staging arrays before upload; Canvas2D is resource prep only.
  function getGpuBatcher() {
    if (gpuBatcher !== undefined) return gpuBatcher;
    try {
      const target = canvas;
      const gl = target.getContext("webgl2", {
        alpha: false, premultipliedAlpha: true, antialias: false,
        // @stasis-import stasis_jit_scene3d begin
        depth: true,
        // @stasis-import stasis_jit_scene3d end
        preserveDrawingBuffer: false
      });
      if (!gl) throw new Error("WebGL2 is required by the Stasis Web renderer");
      const makeProgram = (name, vertexSource, fragmentSource) => {
        const vertex = gl.createShader(gl.VERTEX_SHADER);
        const fragment = gl.createShader(gl.FRAGMENT_SHADER);
        const program = gl.createProgram();
        if (!vertex || !fragment || !program) throw new Error(`${name} WebGL allocation failed`);
        gl.shaderSource(vertex, vertexSource);
        gl.compileShader(vertex);
        if (!gl.getShaderParameter(vertex, gl.COMPILE_STATUS)) {
          throw new Error(`${name} vertex shader failed: ${gl.getShaderInfoLog?.(vertex) || "unknown compile error"}`);
        }
        gl.shaderSource(fragment, fragmentSource);
        gl.compileShader(fragment);
        if (!gl.getShaderParameter(fragment, gl.COMPILE_STATUS)) {
          throw new Error(`${name} fragment shader failed: ${gl.getShaderInfoLog?.(fragment) || "unknown compile error"}`);
        }
        gl.attachShader(program, vertex);
        gl.attachShader(program, fragment);
        gl.linkProgram(program);
        if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
          throw new Error(`${name} program failed: ${gl.getProgramInfoLog?.(program) || "unknown link error"}`);
        }
        return { program, vertex, fragment };
      };
      const spriteProgram = makeProgram("sprite", `#version 300 es
        layout(location = 0) in vec2 p;
        layout(location = 1) in vec4 rect;
        layout(location = 2) in vec4 uv;
        layout(location = 3) in vec4 color;
        layout(location = 4) in vec4 rotation;
        uniform vec2 size;
        out vec2 textureUv;
        out vec4 vertexColor;
        void main() {
          vec2 local = p * rect.zw - rotation.zw;
          vec2 rotated = vec2(local.x * rotation.y - local.y * rotation.x,
            local.x * rotation.x + local.y * rotation.y);
          vec2 q = rect.xy + rotation.zw + rotated;
          gl_Position = vec4(q.x / size.x * 2.0 - 1.0,
            1.0 - q.y / size.y * 2.0, 0.0, 1.0);
          textureUv = mix(uv.xy, uv.zw, p);
          vertexColor = color;
        }`, `#version 300 es
        // Keep normalized atlas coordinates texel-accurate through 4096px pages.
        precision highp float;
        uniform sampler2D sprite;
        in vec2 textureUv;
        in vec4 vertexColor;
        out vec4 outputColor;
        void main() { outputColor = texture(sprite, textureUv) * vertexColor; }`);
      const spriteVao = gl.createVertexArray();
      const unitBuffer = gl.createBuffer();
      const instanceBuffer = gl.createBuffer();
      if (!spriteVao || !unitBuffer || !instanceBuffer) throw new Error("WebGL buffers failed");
      gl.bindBuffer(gl.ARRAY_BUFFER, unitBuffer);
      gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([0, 0, 1, 0, 0, 1, 1, 1]), gl.STATIC_DRAW);
      gl.bindVertexArray(spriteVao);
      gl.bindBuffer(gl.ARRAY_BUFFER, unitBuffer);
      gl.enableVertexAttribArray(0);
      gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
      gl.bindBuffer(gl.ARRAY_BUFFER, instanceBuffer);
      gl.bufferData(gl.ARRAY_BUFFER, spriteScratch.byteLength, gl.DYNAMIC_DRAW);
      for (const [attribute, offset] of [[1, 0], [2, 16], [3, 32], [4, 48]]) {
        gl.enableVertexAttribArray(attribute);
        gl.vertexAttribPointer(attribute, 4, gl.FLOAT, false, 64, offset);
        gl.vertexAttribDivisor(attribute, 1);
      }
      gl.bindVertexArray(null);
      const spriteSize = gl.getUniformLocation(spriteProgram.program, "size");
      const spriteSampler = gl.getUniformLocation(spriteProgram.program, "sprite");
      const atlasPages = [];
      const atlasByResource = new WeakMap();
      const maxTextureSize = Math.max(1, Number(gl.getParameter?.(gl.MAX_TEXTURE_SIZE)) || ATLAS_PAGE_MAX);
      if (maxTextureSize < ATLAS_PAGE_MIN) {
        throw new StasisConfigError(
          `WebGL MAX_TEXTURE_SIZE ${maxTextureSize} is below the minimum sprite atlas page size ${ATLAS_PAGE_MIN}`
        );
      }
      let sharedPageSize = Math.min(spriteAtlasPageSize, maxTextureSize);
      while (sharedPageSize > 0 && (sharedPageSize & (sharedPageSize - 1)) !== 0) {
        sharedPageSize &= sharedPageSize - 1;
      }
      if (sharedPageSize < ATLAS_PAGE_MIN) {
        throw new StasisConfigError(
          `WebGL MAX_TEXTURE_SIZE ${maxTextureSize} cannot satisfy the minimum sprite atlas page size ${ATLAS_PAGE_MIN}`
        );
      }
      let textSharedPageSize = Math.min(TEXT_ATLAS_PAGE_SIZE, maxTextureSize);
      while (textSharedPageSize > 0 && (textSharedPageSize & (textSharedPageSize - 1)) !== 0) {
        textSharedPageSize &= textSharedPageSize - 1;
      }
      const sharedPageBytes = sharedPageSize * sharedPageSize * 4;
      if (atlasBudgetBytes !== null && atlasBudgetBytes < sharedPageBytes) {
        throw new StasisConfigError(
          `web.atlas_budget_bytes must fit one ${sharedPageSize}x${sharedPageSize} sprite atlas page (${sharedPageBytes} bytes)`
        );
      }
      // Upload counters are cumulative for this helper/context lifetime;
      // page and live-entry counts describe the current atlas.
      let atlasUploadCount = 0;
      let atlasUploadBytes = 0;
      let atlasAllocatedBytes = 0;
      let frameTextureBinds = 0;
      let frameAtlasTransitions = 0;
      let lastTexture = null;
      let stagingCanvas;
      let stagingContext;
      let lost = false;
      const failIfLost = () => {
        if (lost || (typeof gl.isContextLost === "function" && gl.isContextLost())) {
          throw gpuFailure("WebGL context lost");
        }
      };
      const failIfBad = () => {
        failIfLost();
        if (typeof gl.getError === "function") {
          const error = gl.getError();
          if (error !== (gl.NO_ERROR ?? 0)) throw gpuFailure(`WebGL error (${error})`);
        }
      };
      const drainPendingErrors = () => {
        failIfLost();
        if (typeof gl.getError !== "function") return;
        while (gl.getError() !== (gl.NO_ERROR ?? 0)) failIfLost();
      };
      let disposed = false;
      const dispose = () => {
        if (disposed) return;
        disposed = true;
        // @stasis-import stasis_jit_scene3d begin
        sceneGeneration++;
        for (const [handle, resource] of sprites) if (resource.scene || resource.sceneGeometry) {
          if (resource.scene) destroyScene3d(resource.scene);
          else destroySceneGeometry(resource.sceneGeometry);
          sprites.delete(handle);
        }
        for (const shader of scenePrograms.values()) gl.deleteProgram(shader.program);
        // @stasis-import stasis_jit_scene3d end
        for (const page of atlasPages) {
          gl.deleteTexture?.(page.texture);
          page.deleted = true;
        }
        atlasPages.length = 0;
        atlasAllocatedBytes = 0;
        gl.deleteBuffer?.(instanceBuffer);
        gl.deleteBuffer?.(unitBuffer);
        gl.deleteVertexArray?.(spriteVao);
        gl.deleteProgram?.(spriteProgram.program);
      };
      const fail = () => {
        lost = true;
        dispose();
        if (gpuBatcher?.target === target) gpuBatcher = null;
      };
      loseWebGlRenderer = fail;
      if (!webglLifecycleInstalled) {
        webglLifecycleInstalled = true;
        target.addEventListener?.("webglcontextlost", event => {
          event.preventDefault?.();
          loseWebGlRenderer();
        });
        target.addEventListener?.("webglcontextrestored", () => {
          gpuBatcher = undefined;
          const restored = getGpuBatcher();
          if (!restored) return;
          try {
            for (const resource of sprites.values()) {
              if (!resource.ready) continue;
              restored.atlasFor(resource, spriteVariantFor(resource, false));
              if (resource.sourceDrawable && resource.sourceDrawableWidth && resource.sourceDrawableHeight) {
                restored.atlasFor(resource, spriteVariantFor(resource, true));
              }
            }
            for (const resource of preparedText.values()) restored.atlasFor(resource, null);
          } catch (error) {
            restored.dispose?.();
            publishGpuError(error, "context");
            gpuBatcher = null;
            return;
          }
          clearGpuError("context");
        });
      }
      const createAtlasPage = (size, domain = "sprite") => {
        if (size > maxTextureSize) throw gpuFailure("WebGL2 atlas page exceeds MAX_TEXTURE_SIZE");
        const pageBytes = size * size * 4;
        if (atlasBudgetBytes !== null && atlasAllocatedBytes + pageBytes > atlasBudgetBytes) {
          throw gpuFailure(
            `WebGL2 atlas memory budget exhausted (web.atlas_budget_bytes): budget=${atlasBudgetBytes} current=${atlasAllocatedBytes} requested=${pageBytes} pages=${atlasPages.length}`
          );
        }
        let texture;
        const solidPixels = new Uint8Array([
          255, 255, 255, 255, 255, 255, 255, 255,
          255, 255, 255, 255, 255, 255, 255, 255
        ]);
        try {
          drainPendingErrors();
          texture = gl.createTexture();
          if (!texture) throw gpuFailure("WebGL atlas texture allocation failed");
          gl.bindTexture(gl.TEXTURE_2D, texture);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
          failIfBad();
          drainPendingErrors();
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, size, size, 0,
            gl.RGBA, gl.UNSIGNED_BYTE, null);
          failIfBad();
          drainPendingErrors();
          gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 2, 2, gl.RGBA, gl.UNSIGNED_BYTE, solidPixels);
          failIfBad();
        } catch (error) {
          try { if (texture) gl.deleteTexture?.(texture); } catch (_) { /* preserve the upload error */ }
          throw isGpuError(error) ? error : gpuFailure(String(error?.message || error), error);
        }
        const page = {
          texture, size, cursorX: 2, cursorY: 0, rowHeight: 2,
          domain,
          allocatedBytes: pageBytes, solidUv: 0.5 / size,
          entries: new Set(), freeRects: []
        };
        atlasUploadCount += 1;
        atlasUploadBytes += solidPixels.byteLength;
        atlasPages.push(page);
        atlasAllocatedBytes += pageBytes;
        return page;
      };
      const deleteAtlasPage = page => {
        if (!page || page.deleted) return;
        const index = atlasPages.indexOf(page);
        if (index >= 0) {
          atlasPages.splice(index, 1);
          atlasAllocatedBytes = Math.max(0, atlasAllocatedBytes - page.allocatedBytes);
        }
        gl.deleteTexture?.(page.texture);
        page.deleted = true;
      };
      const coalesceFreeRects = page => {
        let merged = true;
        while (merged) {
          merged = false;
          outer: for (let left = 0; left < page.freeRects.length; left += 1) {
            for (let right = left + 1; right < page.freeRects.length; right += 1) {
              const first = page.freeRects[left];
              const second = page.freeRects[right];
              if (first.y === second.y && first.height === second.height
                  && (first.x + first.width === second.x || second.x + second.width === first.x)) {
                const x = Math.min(first.x, second.x);
                page.freeRects[left] = {
                  x, y: first.y, width: Math.max(first.x + first.width, second.x + second.width) - x,
                  height: first.height
                };
                page.freeRects.splice(right, 1);
                merged = true;
                break outer;
              }
              if (first.x === second.x && first.width === second.width
                  && (first.y + first.height === second.y || second.y + second.height === first.y)) {
                const y = Math.min(first.y, second.y);
                page.freeRects[left] = {
                  x: first.x, y, width: first.width,
                  height: Math.max(first.y + first.height, second.y + second.height) - y
                };
                page.freeRects.splice(right, 1);
                merged = true;
                break outer;
              }
            }
          }
        }
      };
      const releaseAtlasEntry = entry => {
        if (!entry || entry.released) return;
        entry.released = true;
        const page = entry.page;
        page.entries.delete(entry);
        if (entry.allocation && !page.deleted) {
          page.freeRects.push({ ...entry.allocation });
          coalesceFreeRects(page);
        }
        if (page.entries.size === 0 && !page.deleted) deleteAtlasPage(page);
      };
      const allocateAtlasRect = (page, width, height) => {
        const previous = {
          cursorX: page.cursorX, cursorY: page.cursorY, rowHeight: page.rowHeight,
          freeRects: page.freeRects.map(rect => ({ ...rect }))
        };
        const freeIndex = page.freeRects.findIndex(rect =>
          rect.width >= width && rect.height >= height);
        if (freeIndex >= 0) {
          const rect = page.freeRects.splice(freeIndex, 1)[0];
          if (rect.width > width) {
            page.freeRects.push({
              x: rect.x + width, y: rect.y, width: rect.width - width, height: rect.height
            });
          }
          if (rect.height > height) {
            page.freeRects.push({
              x: rect.x, y: rect.y + height, width, height: rect.height - height
            });
          }
          return { x: rect.x, y: rect.y, width, height, previous, source: "free" };
        }
        let x = page.cursorX;
        let y = page.cursorY;
        if (x + width > page.size) {
          x = 0;
          y += page.rowHeight;
        }
        if (y + height > page.size) return null;
        page.cursorX = x + width;
        page.cursorY = y;
        page.rowHeight = y === previous.cursorY
          ? Math.max(previous.rowHeight, height) : height;
        return { x, y, width, height, previous, source: "shelf" };
      };
      const rollbackAtlasAllocation = (page, allocation) => {
        page.cursorX = allocation.previous.cursorX;
        page.cursorY = allocation.previous.cursorY;
        page.rowHeight = allocation.previous.rowHeight;
        page.freeRects = allocation.previous.freeRects.map(rect => ({ ...rect }));
      };
      const uploadAtlasEntry = (page, variant, entry) => {
        stagingCanvas ||= document.createElement?.("canvas");
        stagingContext ||= stagingCanvas?.getContext?.("2d");
        if (!stagingCanvas || !stagingContext) throw new Error("sprite atlas staging unavailable");
        const width = variant.width;
        const height = variant.height;
        const paddedWidth = width + ATLAS_PADDING * 2;
        const paddedHeight = height + ATLAS_PADDING * 2;
        stagingCanvas.width = paddedWidth;
        stagingCanvas.height = paddedHeight;
        stagingContext.clearRect?.(0, 0, paddedWidth, paddedHeight);
        stagingContext.imageSmoothingEnabled = false;
        stagingContext.drawImage(variant.drawable, ATLAS_PADDING, ATLAS_PADDING, width, height);
        // Extrude each edge into the padding to keep LINEAR samples away from
        // neighboring material, including allocations recycled after refresh.
        stagingContext.drawImage(variant.drawable, 0, 0, 1, height, 0, ATLAS_PADDING, ATLAS_PADDING, height);
        stagingContext.drawImage(variant.drawable, width - 1, 0, 1, height,
          ATLAS_PADDING + width, ATLAS_PADDING, ATLAS_PADDING, height);
        stagingContext.drawImage(variant.drawable, 0, 0, width, 1, ATLAS_PADDING, 0, width, ATLAS_PADDING);
        stagingContext.drawImage(variant.drawable, 0, height - 1, width, 1,
          ATLAS_PADDING, ATLAS_PADDING + height, width, ATLAS_PADDING);
        stagingContext.drawImage(variant.drawable, 0, 0, 1, 1,
          0, 0, ATLAS_PADDING, ATLAS_PADDING);
        stagingContext.drawImage(variant.drawable, width - 1, 0, 1, 1,
          ATLAS_PADDING + width, 0, ATLAS_PADDING, ATLAS_PADDING);
        stagingContext.drawImage(variant.drawable, 0, height - 1, 1, 1,
          0, ATLAS_PADDING + height, ATLAS_PADDING, ATLAS_PADDING);
        stagingContext.drawImage(variant.drawable, width - 1, height - 1, 1, 1,
          ATLAS_PADDING + width, ATLAS_PADDING + height, ATLAS_PADDING, ATLAS_PADDING);
        try {
          drainPendingErrors();
          gl.bindTexture(gl.TEXTURE_2D, page.texture);
          failIfBad();
          drainPendingErrors();
          gl.texSubImage2D(gl.TEXTURE_2D, 0, entry.x - ATLAS_PADDING, entry.y - ATLAS_PADDING,
            gl.RGBA, gl.UNSIGNED_BYTE, stagingCanvas);
          failIfBad();
        } catch (error) {
          throw isGpuError(error)
            ? error : gpuFailure(`WebGL atlas upload failed: ${String(error?.message || error)}`, error);
        }
        atlasUploadCount += 1;
        atlasUploadBytes += paddedWidth * paddedHeight * 4;
      };
      const atlasFor = (resource, variant) => {
        // @stasis-import stasis_jit_scene3d begin
        if (resource.scene) return resource.scene;
        // @stasis-import stasis_jit_scene3d end
        const selected = variant?.drawable ? variant : {
          key: "full", drawable: resource.drawable, width: resource.width, height: resource.height
        };
        const variantKey = selected.key || "full";
        let variants = atlasByResource.get(resource);
        const old = variants?.get(variantKey);
        if (old && (old.generation === resource.generation
          || resource.refreshing || resource.refreshError)) return old;
        if (old) {
          releaseAtlasEntry(old);
          variants.delete(variantKey);
        }
        if (!resource.ready || !selected.drawable || !selected.width || !selected.height) return null;
        const paddedWidth = selected.width + ATLAS_PADDING * 2;
        const paddedHeight = selected.height + ATLAS_PADDING * 2;
        if (paddedWidth > maxTextureSize || paddedHeight > maxTextureSize) {
          throw gpuFailure("Sprite exceeds WebGL2 MAX_TEXTURE_SIZE");
        }
        const domain = resource.atlasDomain === "text" ? "text" : "sprite";
        const basePageSize = domain === "text" ? textSharedPageSize : sharedPageSize;
        let pageSize = basePageSize;
        while (pageSize < paddedWidth || pageSize < paddedHeight) pageSize *= 2;
        pageSize = Math.min(pageSize, maxTextureSize);
        let page = null;
        let allocation = null;
        for (const candidate of atlasPages) {
          const compatibleDomain = domain === "text"
            ? candidate.domain === "text"
              || (candidate.domain === "sprite" && candidate.size === textSharedPageSize)
            : candidate.domain === "sprite"
              || (candidate.domain === "text" && candidate.size === sharedPageSize);
          if (!compatibleDomain) continue;
          if (paddedWidth > candidate.size || paddedHeight > candidate.size) continue;
          const candidateAllocation = allocateAtlasRect(candidate, paddedWidth, paddedHeight);
          if (candidateAllocation) {
            page = candidate;
            allocation = candidateAllocation;
            break;
          }
        }
        let createdPage = false;
        if (!page) {
          page = createAtlasPage(pageSize, domain);
          if (!page) return null;
          createdPage = true;
          allocation = allocateAtlasRect(page, paddedWidth, paddedHeight);
          if (!allocation) {
            deleteAtlasPage(page);
            return null;
          }
        }
        const entry = {
          page, x: allocation.x + ATLAS_PADDING, y: allocation.y + ATLAS_PADDING,
          width: selected.width, height: selected.height,
          generation: resource.generation, variantKey,
          allocation: {
            x: allocation.x, y: allocation.y, width: allocation.width, height: allocation.height
          }
        };
        try {
          uploadAtlasEntry(page, selected, entry);
        } catch (error) {
          rollbackAtlasAllocation(page, allocation);
          if (createdPage) {
            deleteAtlasPage(page);
          }
          throw error;
        }
        page.entries.add(entry);
        if (!variants) {
          variants = new Map();
          atlasByResource.set(resource, variants);
        }
        variants.set(variantKey, entry);
        return entry;
      };
      const releaseAtlasVariants = variants => {
        if (!variants) return;
        for (const entry of variants.values()) releaseAtlasEntry(entry);
      };
      const releaseResource = resource => {
        // @stasis-import stasis_jit_scene3d begin
        if (resource.scene) { destroyScene3d(resource.scene); return; }
        if (resource.sceneGeometry) { destroySceneGeometry(resource.sceneGeometry); return; }
        // @stasis-import stasis_jit_scene3d end
        const variants = atlasByResource.get(resource);
        if (!variants) return;
        atlasByResource.delete(resource);
        releaseAtlasVariants(variants);
      };
      const stageResource = (target, candidate, variants) => {
        const stagedVariants = new Map();
        atlasByResource.set(candidate, stagedVariants);
        try {
          for (const variant of variants) atlasFor(candidate, variant);
        } catch (error) {
          releaseResource(candidate);
          throw error;
        }
        let settled = false;
        return {
          commit: () => {
            if (settled || atlasByResource.get(candidate) !== stagedVariants) {
              throw gpuFailure("WebGL atlas staging transaction is no longer active");
            }
            const oldVariants = atlasByResource.get(target);
            atlasByResource.set(target, stagedVariants);
            atlasByResource.delete(candidate);
            releaseAtlasVariants(oldVariants);
            settled = true;
          },
          rollback: () => {
            if (settled) return;
            releaseResource(candidate);
            settled = true;
          }
        };
      };
      // @stasis-import stasis_jit_scene3d begin
      let timerEpoch = 0;
      const scenePrograms = new Map();
      // Each rotated record fits three vec3 uniforms, including the mesh
      // range. Keep well below WebGL2's 256 vertex uniform vector minimum.
      const poseLimit = 64;
      const meshProgramKind = data => data[0] !== 5 ? "mesh"
        : data[7] > 1 && data[7] <= poseLimit ? "poses" : "rotated";
      const sceneProgram = kind => {
        if (scenePrograms.has(kind)) return scenePrograms.get(kind);
        const projection = `#version 300 es
          uniform vec3 center;
          uniform vec4 basis;
          uniform vec2 scale;
          uniform float cameraDistance;
          // Match the top-down UV convention used by ordinary sprite uploads.
          vec4 project(vec3 world, vec2 offset, float bias) {
            vec3 p = world - center;
            float across = dot(p.xz, vec2(basis.x, -basis.y));
            float along = dot(p.xz, basis.yx);
            float up = p.y*basis.z - along*basis.w;
            float depth = along*basis.z + p.y*basis.w;
            vec2 xy = (vec2(across,up)+offset)*scale;
            if (cameraDistance == 0.0) return vec4(xy, -(depth+bias)/4096.0, 1.0);
            float w = 1.0 - (depth+bias)/cameraDistance;
            return vec4(xy, w-0.02, w);
          }
        `;
        const link = (name, vs, fs) => {
          const { program, vertex, fragment } = makeProgram(name, projection + vs, fs);
          gl.deleteShader(vertex);
          gl.deleteShader(fragment);
          const shader = { program };
          if (kind === "poses") shader.poses = gl.getUniformLocation(program, "poses[0]");
          for (const uniform of ["center", "basis", "scale", "region", "cameraDistance", "prelit"]) {
            shader[uniform] = gl.getUniformLocation(program, uniform);
          }
          scenePrograms.set(kind, shader);
          return shader;
        };
        if (kind !== "billboard") {
          // Compile the additional rotations only for v5. The yaw-only
          // shader has no extra trigonometry or per-vertex branch.
          const rotated = kind !== "mesh";
          const poses = kind === "poses";
          return link("scene mesh", `
          layout(location=0) in vec3 pos;
          layout(location=1) in vec3 rgb;
          ${poses ? `uniform vec3 poses[${poseLimit*3}];` : `
          layout(location=2) in vec3 translate;
          layout(location=3) in ${rotated ? "vec4" : "vec2"} transform;`}
          out vec3 world;
          out vec3 color;
          void main() {
            ${poses ? `
            int base = gl_InstanceID * 3;
            vec3 translate = vec3(poses[base].z, poses[base+1].xy);
            vec4 transform = vec4(poses[base+1].z, poses[base+2]);` : ""}
            vec3 p = pos;
            ${rotated ? `
            if (transform.x == 36000.0 && transform.z <= -1.0 && transform.z >= -64.0 &&
                transform.w >= 0.0 && transform.w <= 16777215.0) {
              highp uint tint = uint(transform.w);
              color = rgb * vec3(tint >> 16u, (tint >> 8u) & 255u, tint & 255u) / 255.0;
              world = translate + transform.y * p;
              gl_Position = project(world,vec2(0),0.0);
              return;
            }
            vec2 angles = radians(transform.zw);
            vec2 co = cos(angles), si = sin(angles);
            p.yz = vec2(co.x*p.y-si.x*p.z, si.x*p.y+co.x*p.z);
            p.xy = vec2(co.y*p.x-si.y*p.y, si.y*p.x+co.y*p.y);
            ` : ""}
            float angle = radians(transform.x);
            float c = cos(angle), s = sin(angle);
            world = translate + transform.y * vec3(p.x*c-p.z*s, p.y, p.x*s+p.z*c);
            color = rgb;
            gl_Position = project(world,vec2(0),0.0);
          }`, `#version 300 es
          precision highp float;
          in vec3 world;
          in vec3 color;
          uniform bool prelit;
          out vec4 result;
          void main() {
            if (prelit) { result = vec4(color,1.0); return; }
            vec3 normal = normalize(cross(dFdx(world),dFdy(world)));
            if (!gl_FrontFacing) normal = -normal;
            float light = 0.62 + 0.42*clamp(dot(normal,vec3(-0.48,0.84,0.25)),0.0,1.0);
            result = vec4(color*light,1.0);
          }`);
        }
        return link("scene billboard", `
            layout(location=0) in vec3 foot;
            layout(location=1) in vec2 extent;
            layout(location=2) in vec4 uv;
            layout(location=3) in vec2 corner;
            uniform vec4 region;
            out vec2 coord;
            void main() {
              gl_Position = project(foot,vec2(corner.x-0.5,1.0-corner.y)*extent,0.015);
              coord = region.xy + mix(uv.xy,uv.zw,corner)*region.zw;
            }`, `#version 300 es
            precision highp float;
            in vec2 coord;
            uniform sampler2D image;
            out vec4 result;
            void main() {
              // Match native point sampling without changing the shared 2D atlas filter.
              ivec2 size = textureSize(image,0);
              ivec2 pixel = clamp(ivec2(coord * vec2(size)),ivec2(0),size - 1);
              vec4 texel = texelFetch(image,pixel,0);
              if (texel.a < 0.5) discard;
              result = vec4(texel.rgb,1.0);
            }`);
      };
      // Only profiled scene targets own queries. Never block on the GPU or
      // substitute JS elapsed time when the timer extension is unavailable.
      const beginSceneTimer = (scene, data, end) => {
        data[end] = -1;
        if (scene.timer === undefined) {
          const ext = gl.getExtension("EXT_disjoint_timer_query_webgl2");
          scene.timer = ext ? { ext, slots: [], pending: 0, head: 0, epoch: timerEpoch } : null;
        }
        const timer = scene.timer;
        if (!timer) return null;
        const { ext, slots } = timer;
        // A disjoint affects every target in the context. Reading the flag
        // consumes it, so other targets must also reject their old intervals.
        if (gl.getParameter(ext.GPU_DISJOINT_EXT)) timerEpoch++;
        if (timer.epoch !== timerEpoch) {
          timer.epoch = timerEpoch;
          for (const slot of slots) gl.deleteQuery(slot.query);
          slots.length = timer.head = timer.pending = 0;
          return null;
        }
        while (timer.pending) {
          const slot = slots[timer.head];
          if (!gl.getQueryParameter(slot.query, gl.QUERY_RESULT_AVAILABLE)) break;
          const ns = gl.getQueryParameter(slot.query, gl.QUERY_RESULT);
          if (ns > 0) {
            data[end] = ns / 1e6;
            data[end+1] = -1;
            data[end+2] = slot.triangles;
            data[end+3] = slot.billboards;
          }
          timer.head = (timer.head + 1) % 8;
          timer.pending--;
        }
        if (timer.pending === 8 || gl.getQuery(ext.TIME_ELAPSED_EXT, gl.CURRENT_QUERY)) return null;
        const index = (timer.head + timer.pending) % 8;
        if (!slots[index]) {
          const query = gl.createQuery();
          if (!query) return null;
          slots[index] = { query };
        }
        const slot = slots[index];
        slot.triangles = 0;
        const stride = sceneMeshStride(data[0]);
        for (let i = 0; i < data[7]; i++) slot.triangles += data[12 + i*stride] / 3;
        slot.billboards = data[8];
        gl.beginQuery(ext.TIME_ELAPSED_EXT, slot.query);
        timer.pending++;
        return ext;
      };
      // Build the index stream just once, before the immutable upload. Exact
      // comparisons include color so vertices at a material seam stay distinct.
      const compactGeometry = source => {
        const count = source.length / 6;
        const words = new Uint32Array(source.buffer, source.byteOffset, source.length);
        const packed = new Uint32Array(source.length), indices = new Uint32Array(count);
        let buckets = 16;
        while (buckets < count * 2) buckets *= 2;
        const table = new Uint32Array(buckets);
        let unique = 0;
        for (let i = 0; i < count; i++) {
          const start = i*6;
          let hash = 2166136261;
          for (let k = 0; k < 6; k++) hash = Math.imul(hash ^ words[start+k], 16777619);
          let slot = (hash ^ (hash >>> 16)) & (buckets - 1);
          let probes = 0;
          while (table[slot]) {
            const other = (table[slot]-1)*6;
            let k = 0;
            while (k < 6 && packed[other+k] === words[start+k]) k++;
            if (k === 6) break;
            // Bound collision work even for pathological vertex streams.
            if (++probes > 96) return { vertices: source, indices: null };
            slot = (slot+1) & (buckets-1);
          }
          if (!table[slot]) {
            for (let k = 0; k < 6; k++) packed[unique*6+k] = words[start+k];
            table[slot] = ++unique;
            // Every future vertex can only increase the compact storage cost.
            if (unique*24 + count*4 >= source.byteLength) return { vertices: source, indices: null };
          }
          indices[i] = table[slot]-1;
        }
        return { vertices: new Float32Array(packed.buffer, 0, unique*6), indices };
      };
      const destroySceneGeometry = mesh => {
        if (!mesh || mesh.disposed) return;
        gl.deleteBuffer(mesh.buffer);
        if (mesh.elements) gl.deleteBuffer(mesh.elements);
        mesh.disposed = true;
      };
      const uploadSceneGeometry = source => {
        failIfLost();
        const { vertices, indices } = compactGeometry(source);
        const mesh = { buffer: gl.createBuffer(), elements: indices && gl.createBuffer(),
          count: source.length / 6, unique: vertices.length / 6,
          bytes: vertices.byteLength + (indices?.byteLength || 0) };
        try {
          if (!mesh.buffer || (indices && !mesh.elements)) throw gpuFailure("WebGL2 scene geometry allocation failed");
          gl.bindVertexArray(null);
          gl.bindBuffer(gl.ARRAY_BUFFER, mesh.buffer);
          gl.bufferData(gl.ARRAY_BUFFER, vertices, gl.STATIC_DRAW);
          if (indices) {
            gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, mesh.elements);
            gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, indices, gl.STATIC_DRAW);
          }
          failIfBad();
          return mesh;
        } catch (error) {
          destroySceneGeometry(mesh);
          throw error;
        } finally {
          gl.bindBuffer(gl.ARRAY_BUFFER, null);
          if (indices) gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, null);
        }
      };
      const destroyScene3d = scene => {
        if (scene.timer) for (const slot of scene.timer.slots) gl.deleteQuery(slot.query);
        if (!scene.direct) {
          gl.deleteFramebuffer(scene.fbo);
          gl.deleteRenderbuffer(scene.depth);
          gl.deleteTexture(scene.page.texture);
        }
        gl.deleteVertexArray(scene.vao);
        destroySceneGeometry(scene.local);
        gl.deleteBuffer(scene.instances);
        atlasAllocatedBytes -= scene.bytes;
      };
      const createScene3d = (width, height, direct) => {
        const bytes = direct ? 0 : width * height * 8;
        if (atlasBudgetBytes !== null && atlasAllocatedBytes + bytes > atlasBudgetBytes) {
          throw gpuFailure("WebGL2 scene exceeds web.atlas_budget_bytes");
        }
        // A direct page is just an ordered draw token. No color texture or FBO.
        const page = { domain: "scene3d", size: 1, texture: direct ? {} : gl.createTexture() };
        const scene = { page, x: 0, y: 0, width: 1, height: 1, bytes, direct,
          fbo: direct ? null : gl.createFramebuffer(), depth: direct ? null : gl.createRenderbuffer(),
          vao: gl.createVertexArray(), instances: gl.createBuffer(), capacity: 0 };
        atlasAllocatedBytes += bytes;
        try {
          if (!page.texture || !scene.vao || !scene.instances || (!direct && (!scene.fbo || !scene.depth))) {
            throw gpuFailure("WebGL2 scene allocation failed");
          }
          if (direct) {
            if (gl.getContextAttributes?.()?.depth === false) throw gpuFailure("WebGL2 direct scene requires depth");
            page.texture.directScene = scene;
            return scene;
          }
          gl.bindTexture(gl.TEXTURE_2D, page.texture);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
          gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA8, width, height);
          gl.bindRenderbuffer(gl.RENDERBUFFER, scene.depth);
          gl.renderbufferStorage(gl.RENDERBUFFER, gl.DEPTH_COMPONENT24, width, height);
          gl.bindFramebuffer(gl.FRAMEBUFFER, scene.fbo);
          gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, page.texture, 0);
          gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.RENDERBUFFER, scene.depth);
          if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) {
            throw gpuFailure("WebGL2 scene framebuffer incomplete");
          }
          failIfBad();
          return scene;
        } catch (error) {
          destroyScene3d(scene);
          throw error;
        }
      };
      const renderScene3d = (old, sprite, data, geometry, width, height) => {
        failIfLost();
        const end = 11 + data[7]*sceneMeshStride(data[0]) + data[8]*9;
        const extended = data[0] === 3 || data[0] === 5, flags = extended ? data[end] : 0;
        const direct = !!(flags & 4);
        if (direct && (width !== display.logicalWidth || height !== display.logicalHeight)) return null;
        const asset = extended ? data[end+2] + 65536 * data[end+3] : 0;
        const shared = asset ? sprites.get(asset).sceneGeometry : null;
        // Link before accepting a deferred view, so errors surface at publication.
        if (data[7]) sceneProgram(meshProgramKind(data));
        if (data[8]) sceneProgram("billboard");
        let scene = old;
        try {
          scene ||= createScene3d(width, height, direct);
          if (geometry || shared) {
            const local = geometry?.length ? uploadSceneGeometry(geometry) : null;
            destroySceneGeometry(scene.local);
            scene.local = local;
          }
          const mesh = shared || scene.local;
          if (flags & 1) data[end+4] = -1;
          if (direct) {
            // Copy back only completed replays. Canceled frames issue no draw or upload.
            data.fill(0, end+8, end+12);
            if (scene.packet) {
              if (flags & 1) for (let i = 0; i < 4; i++) data[end+4+i] = scene.packet[scene.report+i];
              for (let i = 4; i < 8; i++) data[end+4+i] = scene.packet[scene.report+i];
            }
            // Save only the active records, never a view into growable Wasm memory.
            if (!scene.packet || scene.packet.length < end+12) scene.packet = new Float32Array(end+12);
            scene.packet.set(data.subarray(0,end+4));
            scene.report = end+4;
            scene.packet.fill(0, end+4, end+12);
            scene.packet[scene.report] = -1;
            scene.sprite = sprite;
            scene.mesh = mesh;
            scene.logicalWidth = width;
            scene.logicalHeight = height;
          } else {
            drawScene3d(scene, sprite, data, mesh, width, height);
          }
          return scene;
        } catch (error) {
          if (scene && !old) destroyScene3d(scene);
          throw error;
        }
      };
      const drawScene3d = (scene, sprite, data, mesh, width, height) => {
        if (mesh?.disposed || (sprite && !sprite.ready)) throw gpuFailure("Released WebGL2 scene input");
        const atlas = sprite && atlasFor(sprite, spriteVariantFor(sprite, false));
        if (sprite && !atlas) throw gpuFailure("Missing WebGL2 scene atlas");
        const rotated = data[0] === 5, extended = data[0] === 3 || rotated;
        const stride = sceneMeshStride(data[0]);
        const count = data[8], stop = 11 + data[7]*stride;
        const end = stop + count*9, floats = end - 11;
        const kind = meshProgramKind(data);
        const poses = kind === "poses";
        const bufferStart = poses ? stop : 11;
        const bufferFloats = end - bufferStart;
        const flags = extended ? data[end] : 0;
        const distance = extended ? data[end+1] : 0;
        const direct = scene.direct;
        let timer = null;
        try {
          gl.activeTexture(gl.TEXTURE0);
          gl.bindVertexArray(scene.vao);
          if (bufferFloats) {
            gl.bindBuffer(gl.ARRAY_BUFFER, scene.instances);
            if (scene.capacity < bufferFloats) {
              gl.bufferData(gl.ARRAY_BUFFER, bufferFloats*4, gl.DYNAMIC_DRAW);
              failIfBad();
              scene.capacity = bufferFloats;
            }
            gl.bufferSubData(gl.ARRAY_BUFFER, 0, data, bufferStart, bufferFloats);
          }
          if (data[0] === 2 || (flags & 1)) timer = beginSceneTimer(scene, data, data[0] === 2 ? end : end+4);
          gl.bindFramebuffer(gl.FRAMEBUFFER, scene.fbo);
          gl.viewport(0, 0, direct ? display.backingWidth : width, direct ? display.backingHeight : height);
          gl.disable(gl.BLEND);
          gl.enable(gl.DEPTH_TEST);
          if (direct) {
            gl.clear(gl.DEPTH_BUFFER_BIT);
          } else {
            gl.disable(gl.SCISSOR_TEST);
            gl.clearColor(0, 0, 0, 0);
            gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
          }
          const yaw = data[4]*Math.PI/180, tilt = data[5]*Math.PI/180;
          const use = shader => {
            gl.useProgram(shader.program);
            gl.uniform3f(shader.center, data[1], data[2], data[3]);
            gl.uniform4f(shader.basis, Math.cos(yaw), Math.sin(yaw), Math.cos(tilt), Math.sin(tilt));
            gl.uniform2f(shader.scale, 2*data[6]/width, (direct ? 2 : -2)*data[6]/height);
            gl.uniform1f(shader.cameraDistance, distance);
          };
          const attribute = (id, size, stride, offset, divisor) => {
            gl.enableVertexAttribArray(id);
            gl.vertexAttribPointer(id, size, gl.FLOAT, false, stride*4, offset*4);
            gl.vertexAttribDivisor(id, divisor);
          };
          let runs = 0;
          if (data[7]) {
            const shader = scenePrograms.get(kind);
            use(shader);
            gl.uniform1i(shader.prelit, (flags & 8) ? 1 : 0);
            if (flags & 2) {
              // Offscreen targets invert Y to match the 2D atlas UV convention.
              gl.cullFace(direct ? gl.BACK : gl.FRONT);
              gl.enable(gl.CULL_FACE);
            }
            gl.bindBuffer(gl.ARRAY_BUFFER, mesh.buffer);
            gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, mesh.elements);
            attribute(0,3,6,0,0);
            attribute(1,3,6,3,0);
            gl.bindBuffer(gl.ARRAY_BUFFER, scene.instances);
            if (poses) {
              gl.disableVertexAttribArray(2);
              gl.disableVertexAttribArray(3);
            }
            for (let i = 11; i < stop;) {
              let next = i + stride;
              while (next < stop && data[next] === data[i] && data[next+1] === data[i+1]) next += stride;
              // A single transform is constant for the entire draw. Avoid
              // fetching divisor-one attributes for every vertex on ANGLE.
              if (poses) {
                // ANGLE can spend milliseconds fetching per-instance
                // attributes. Upload the contiguous run without repacking.
                gl.uniform3fv(shader.poses, data, i, next-i);
              } else if (next === i + stride) {
                gl.disableVertexAttribArray(2);
                gl.disableVertexAttribArray(3);
                gl.vertexAttrib4f(2, data[i+2], data[i+3], data[i+4], 1);
                gl.vertexAttrib4f(3, data[i+5], data[i+6], rotated ? data[i+7] : 0, rotated ? data[i+8] : 1);
              } else {
                attribute(2,3,stride,i-11+2,1);
                attribute(3,rotated ? 4 : 2,stride,i-11+5,1);
              }
              if (mesh.elements) {
                gl.drawElementsInstanced(gl.TRIANGLES, data[i+1], gl.UNSIGNED_INT, data[i]*4, (next-i)/stride);
              } else {
                gl.drawArraysInstanced(gl.TRIANGLES, data[i], data[i+1], (next-i)/stride);
              }
              runs++;
              i = next;
            }
            if (flags & 2) gl.disable(gl.CULL_FACE);
          }
          if (count) {
            const shader = scenePrograms.get("billboard");
            use(shader);
            const size = atlas.page.size;
            gl.uniform4f(shader.region, atlas.x/size, atlas.y/size, atlas.width/size, atlas.height/size);
            gl.bindTexture(gl.TEXTURE_2D, atlas.page.texture);
            gl.bindBuffer(gl.ARRAY_BUFFER, scene.instances);
            attribute(0,3,9,stop-bufferStart,1);
            attribute(1,2,9,stop-bufferStart+3,1);
            attribute(2,4,9,stop-bufferStart+5,1);
            gl.bindBuffer(gl.ARRAY_BUFFER, unitBuffer);
            attribute(3,2,2,0,0);
            gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, count);
          }
          gl.invalidateFramebuffer(gl.FRAMEBUFFER, [direct ? gl.DEPTH : gl.DEPTH_ATTACHMENT]);
          if (timer) gl.endQuery(timer.TIME_ELAPSED_EXT);
          timer = null;
          failIfLost();
          if (extended) {
            data[end+8] = mesh?.unique || 0;
            data[end+9] = mesh?.bytes || 0;
            data[end+10] = floats*4 + (data[10] ? data[end+9] : 0);
            data[end+11] = runs + (count ? 1 : 0);
          }
        } finally {
          if (timer) gl.endQuery(timer.TIME_ELAPSED_EXT);
          if (flags & 2) {
            gl.disable(gl.CULL_FACE);
            gl.cullFace(gl.BACK);
          }
          gl.bindFramebuffer(gl.FRAMEBUFFER, null);
          gl.bindRenderbuffer(gl.RENDERBUFFER, null);
          gl.bindVertexArray(null);
          gl.bindBuffer(gl.ARRAY_BUFFER, null);
          gl.bindTexture(gl.TEXTURE_2D, null);
          gl.disable(gl.DEPTH_TEST);
          gl.enable(gl.BLEND);
          gl.viewport(0, 0, display.backingWidth, display.backingHeight);
          gl.useProgram(null);
        }
      };
      // @stasis-import stasis_jit_scene3d end
      const draw = (values, count, texture) => {
        // @stasis-import stasis_jit_scene3d begin
        if (texture.directScene) {
          const scene = texture.directScene;
          if (count !== 1 || values[0] !== 0 || values[1] !== 0 ||
              values[2] !== display.logicalWidth || values[3] !== display.logicalHeight ||
              values[4] !== 0 || values[5] !== 0 || values[6] !== 1 || values[7] !== 1 ||
              values[8] !== 1 || values[9] !== 1 || values[10] !== 1 || values[11] !== 1 ||
              values[12] !== 0 || values[13] !== 1) throw gpuFailure("Direct 3D requires an unmodified fullscreen draw");
          drawScene3d(scene, scene.sprite, scene.packet, scene.mesh, scene.logicalWidth, scene.logicalHeight);
          return;
        }
        // @stasis-import stasis_jit_scene3d end
        const width = display.backingWidth;
        const height = display.backingHeight;
        const logicalWidth = Math.max(1, display.logicalWidth);
        const logicalHeight = Math.max(1, display.logicalHeight);
        failIfLost();
        gl.viewport(0, 0, width, height);
        gl.useProgram(spriteProgram.program);
        gl.uniform2f(spriteSize, logicalWidth, logicalHeight);
        gl.uniform1i?.(spriteSampler, 0);
        gl.bindVertexArray(spriteVao);
        gl.bindBuffer(gl.ARRAY_BUFFER, instanceBuffer);
        gl.bufferSubData(gl.ARRAY_BUFFER, 0, values, 0, count * 16);
        gl.enable(gl.BLEND);
        gl.blendFuncSeparate(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA, gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
        gl.activeTexture?.(gl.TEXTURE0);
        gl.bindTexture(gl.TEXTURE_2D, texture);
        frameTextureBinds += 1;
        if (lastTexture !== null && lastTexture !== texture) frameAtlasTransitions += 1;
        lastTexture = texture;
        gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, count);
        gl.bindVertexArray(null);
        failIfLost();
      };
      return (gpuBatcher = {
        target,
        maxTextureSize,
        flush: () => {},
        resetFrameMetrics: () => {
          frameTextureBinds = 0;
          frameAtlasTransitions = 0;
          lastTexture = null;
        },
        clearPhysicalTarget: (red, green, blue, alpha = 1) => {
          gl.clearColor(red, green, blue, alpha);
          gl.clear(gl.COLOR_BUFFER_BIT);
        },
        beginLogicalFrame: (red, green, blue, alpha = 1) => {
          const width = display.backingWidth;
          const height = display.backingHeight;
          const logicalWidth = Math.max(1, display.logicalWidth);
          const logicalHeight = Math.max(1, display.logicalHeight);
          const logicalAspect = logicalWidth / logicalHeight;
          const targetAspect = width / height;
          let x = 0;
          let y = 0;
          let clearWidth = width;
          let clearHeight = height;
          if (targetAspect > logicalAspect) {
            clearWidth = Math.max(1, Math.min(width, Math.round(height * logicalAspect)));
            x = Math.floor((width - clearWidth) / 2);
          } else if (targetAspect < logicalAspect) {
            clearHeight = Math.max(1, Math.min(height, Math.round(width / logicalAspect)));
            y = Math.floor((height - clearHeight) / 2);
          }
          gl.enable(gl.SCISSOR_TEST);
          gl.scissor(x, y, clearWidth, clearHeight);
          try {
            gl.clearColor(red, green, blue, alpha);
            gl.clear(gl.COLOR_BUFFER_BIT);
          } finally {
            gl.disable(gl.SCISSOR_TEST);
          }
        },
        prepareFrame: () => {
          failIfLost();
          gl.colorMask(true, true, true, true);
          gl.disable(gl.SCISSOR_TEST);
          gl.viewport(0, 0, display.backingWidth, display.backingHeight);
        },
        setClip: clip => {
          if (!clip) { gl.disable(gl.SCISSOR_TEST); return; }
          const sx = display.backingWidth / Math.max(1, display.logicalWidth);
          const sy = display.backingHeight / Math.max(1, display.logicalHeight);
          const x = Math.max(0, Math.floor(clip.x * sx));
          const top = Math.max(0, Math.floor(clip.y * sy));
          const right = Math.min(display.backingWidth, Math.ceil((clip.x + clip.width) * sx));
          const bottom = Math.min(display.backingHeight, Math.ceil((clip.y + clip.height) * sy));
          gl.enable(gl.SCISSOR_TEST);
          gl.scissor(x, display.backingHeight - bottom, Math.max(0, right - x), Math.max(0, bottom - top));
        },
        atlasFor,
        stageResource,
        // @stasis-import stasis_jit_scene3d begin
        renderScene3d, uploadSceneGeometry,
        // @stasis-import stasis_jit_scene3d end
        solidFor: preferredPage => {
          // @stasis-import stasis_jit_scene3d begin
          if (preferredPage?.domain === "scene3d") preferredPage = null;
          // @stasis-import stasis_jit_scene3d end
          const page = (!preferredPage?.deleted && preferredPage)
            || atlasPages.find(candidate => !candidate.deleted
              && (candidate.domain === "sprite" || candidate.size === sharedPageSize))
            || createAtlasPage(sharedPageSize, "sprite");
          return page ? { page, uv: page.solidUv } : null;
        },
        drawSprites: (values, count, page) => draw(values, count, page.texture),
        releaseResource: resource => {
          releaseResource(resource);
        },
        dispose,
        metrics: () => ({
          pages: atlasPages.length,
          liveEntries: atlasPages.reduce((total, page) => total + page.entries.size, 0),
          allocatedBytes: atlasAllocatedBytes,
          width: atlasPages.reduce((total, page) => total + page.size, 0),
          height: atlasPages.reduce((maximum, page) => Math.max(maximum, page.size), 0),
          generation: atlasPages.reduce((maximum, page) => Math.max(
            maximum, ...Array.from(page.entries, entry => entry.generation || 0)
          ), 0),
          uploadCount: atlasUploadCount,
          uploadBytes: atlasUploadBytes,
          frameTextureBinds,
          frameAtlasTransitions
        })
      });
    } catch (error) {
      publishGpuError(error, "renderer");
      document.body.dataset.backend = "unsupported";
      setLoading("This game requires WebGL2.", "failed");
      if (errorBox) errorBox.textContent = String(error?.message || error);
      return (gpuBatcher = null);
    }
  }
  const writeQuad = (target, x, y, width, height, atlas, red, green, blue, alpha,
    radians = 0, pivotX = width * 0.5, pivotY = height * 0.5) => {
    spriteScratch[target] = x;
    spriteScratch[target + 1] = y;
    spriteScratch[target + 2] = width;
    spriteScratch[target + 3] = height;
    if (Object.prototype.hasOwnProperty.call(atlas, "uv")) {
      for (let field = 4; field < 8; field += 1) spriteScratch[target + field] = atlas.uv;
    } else {
      spriteScratch[target + 4] = atlas.u0;
      spriteScratch[target + 5] = atlas.v0;
      spriteScratch[target + 6] = atlas.u1;
      spriteScratch[target + 7] = atlas.v1;
    }
    spriteScratch[target + 8] = red;
    spriteScratch[target + 9] = green;
    spriteScratch[target + 10] = blue;
    spriteScratch[target + 11] = alpha;
    spriteScratch[target + 12] = Math.sin(radians);
    spriteScratch[target + 13] = Math.cos(radians);
    spriteScratch[target + 14] = pivotX;
    spriteScratch[target + 15] = pivotY;
  };
  const drawImmediateSolid = (x, y, width, height, red, green, blue, alpha = 1,
    radians = 0, pivotX = width * 0.5, pivotY = height * 0.5) => {
    const renderer = getGpuBatcher();
    if (!renderer) return false;
    const atlas = renderer.solidFor();
    if (!atlas) throw gpuFailure("WebGL2 solid atlas allocation failed");
    writeQuad(0, x, y, width, height, atlas, red, green, blue, alpha, radians, pivotX, pivotY);
    renderer.drawSprites(spriteScratch, 1, atlas.page);
    performanceWorkload.instances += 1;
    performanceWorkload.batches += 1;
    performanceWorkload.drawCalls += 1;
    performanceWorkload.uploadedBytes += 16 * Float32Array.BYTES_PER_ELEMENT;
    return true;
  };
  const preparedTextResource = (fontHandle, text) => {
    const loadedFont = fonts.get(fontHandle);
    if (!loadedFont && fontHandle !== 0) return null;
    if (loadedFont && loadedFont.status !== ASSET_STATE_LOADED) return null;
    const font = loadedFont || {
      family: "ui-monospace, Consolas, monospace", size: 18, renderSize: 18, baseline: 18,
      densityTier: display.densityTier, calibrationGeneration: 0
    };
    const rasterScale = display.textRasterScale;
    const key = `${fontHandle}|${rasterScale}|${font.calibrationGeneration || 0}|${text}`;
    const frameResource = activeFrameTextCache?.get(key);
    if (frameResource) return frameResource;
    const existing = preparedText.get(key);
    if (existing) {
      // Map iteration order is the LRU order used by the bounded cache.
      preparedText.delete(key);
      preparedText.set(key, existing);
      if (activeFrameTextCache) {
        activeFrameTextCache.set(key, existing);
        activeFrameTextResources.add(existing);
      }
      return existing;
    }
    const { context: measurement } = resourcePreparationContext();
    let metrics;
    measurement.save();
    try {
      setPreparationFont(measurement, font);
      metrics = measurement.measureText(text);
    } finally {
      measurement.restore();
    }
    const descent = Number.isFinite(metrics.actualBoundingBoxDescent)
      ? Math.max(0, metrics.actualBoundingBoxDescent) : Math.max(0, font.size - font.baseline);
    const logicalWidth = Math.max(1, Math.ceil(metrics.width));
    const logicalHeight = Math.max(1, Math.ceil(font.baseline + descent));
    // Keep layout and the submitted quad in logical units, while the Canvas
    // surface and atlas entry carry pixels at the active physical density.
    const width = Math.max(1, Math.ceil(logicalWidth * rasterScale));
    const height = Math.max(1, Math.ceil(logicalHeight * rasterScale));
    const byteLength = width * height * 4;
    const rendererMaxTextureSize = Number(gpuBatcher?.maxTextureSize);
    // Check the renderer extent before assigning the physical Canvas size.
    // The cache byte limit below is residency policy; oversized resources may
    // still be prepared transiently when the device can represent them.
    if (!Number.isSafeInteger(width) || !Number.isSafeInteger(height)
      || !Number.isSafeInteger(byteLength) || byteLength <= 0
      || (Number.isSafeInteger(rendererMaxTextureSize)
        && (width > rendererMaxTextureSize - ATLAS_PADDING * 2
          || height > rendererMaxTextureSize - ATLAS_PADDING * 2))) {
      throw gpuFailure("WebGL2 text raster dimensions exceed the available texture extent");
    }
    const surface = document.createElement?.("canvas");
    const preparation = surface?.getContext?.("2d", { alpha: true });
    if (!surface || !preparation) throw new Error("Canvas2D text resource preparation unavailable");
    surface.width = width;
    surface.height = height;
    preparation.save();
    try {
      if (typeof preparation.setTransform !== "function") {
        throw new Error("Canvas2D text raster scaling unavailable");
      }
      // The atlas maps the entire rounded surface back to the logical quad.
      // Match that mapping so fractional extent rounding cannot shift baselines.
      preparation.setTransform(width / logicalWidth, 0, 0, height / logicalHeight, 0, 0);
      setPreparationFont(preparation, font);
      preparation.clearRect(0, 0, logicalWidth, logicalHeight);
      preparation.fillStyle = "white";
      preparation.fillText(text, 0, font.baseline);
    } finally {
      preparation.restore();
    }
    const resource = {
      ready: true, drawable: surface, width, height, logicalWidth, logicalHeight,
      rasterScale, generation: 1, baseline: font.baseline, text, fontHandle, byteLength,
      atlasDomain: "text", transient: false
    };
    if (activeFrameTextCache) {
      activeFrameTextCache.set(key, resource);
      activeFrameTextResources.add(resource);
    }
    if (resource.byteLength > PREPARED_TEXT_MAX_BYTES) {
      resource.transient = true;
      return resource;
    }
    preparedText.set(key, resource);
    preparedTextBytes += resource.byteLength;
    trimPreparedTextCache();
    return resource;
  };
  const trimPreparedTextCache = () => {
    for (const [candidateKey, candidate] of preparedText) {
      if (preparedText.size <= PREPARED_TEXT_MAX_ENTRIES
          && preparedTextBytes <= PREPARED_TEXT_MAX_BYTES) break;
      if (activeFrameTextResources?.has(candidate)) continue;
      preparedText.delete(candidateKey);
      preparedTextBytes = Math.max(0, preparedTextBytes - candidate.byteLength);
      gpuBatcher?.releaseResource(candidate);
    }
  };
  const beginFrameTextPreparation = () => {
    activeFrameTextCache = new Map();
    activeFrameTextResources = new Set();
  };
  const finishFrameTextPreparation = () => {
    const resources = activeFrameTextResources;
    activeFrameTextCache = null;
    activeFrameTextResources = null;
    if (resources) {
      for (const resource of resources) {
        if (resource.transient) gpuBatcher?.releaseResource(resource);
      }
    }
    trimPreparedTextCache();
  };
  const drawPreparedText = (fontHandle, text, x, y, red, green, blue, alpha) => {
    if (!text) return;
    const renderer = getGpuBatcher();
    if (!renderer) return;
    const resource = preparedTextResource(fontHandle, text);
    if (!resource) return;
    try {
      const entry = renderer.atlasFor(resource, null);
      if (!entry) throw gpuFailure("WebGL2 text atlas allocation failed");
      writeQuad(0, x, y, resource.logicalWidth, resource.logicalHeight, {
        u0: entry.x / entry.page.size, v0: entry.y / entry.page.size,
        u1: (entry.x + entry.width) / entry.page.size,
        v1: (entry.y + entry.height) / entry.page.size
      }, red, green, blue, alpha);
      renderer.drawSprites(spriteScratch, 1, entry.page);
      performanceWorkload.instances += 1;
      performanceWorkload.batches += 1;
      performanceWorkload.drawCalls += 1;
      performanceWorkload.uploadedBytes += 16 * Float32Array.BYTES_PER_ELEMENT;
    } finally {
      if (resource.transient && !activeFrameTextResources?.has(resource)) {
        renderer.releaseResource(resource);
      }
    }
  };
  const preflightTextResource = (renderer, fontHandle, text) => {
    if (!text) return;
    const resource = preparedTextResource(fontHandle, text);
    if (!resource) return;
    if (!renderer.atlasFor(resource, null)) throw gpuFailure("WebGL2 text atlas allocation failed");
  };
  const replayLegacyCommands = (renderer, frameCommands) => {
    performanceWorkload.commands += frameCommands.length;
    for (const command of frameCommands) {
      if (command[0] === 0) {
        renderer.beginLogicalFrame((command[1] & 255) / 255,
          (command[2] & 255) / 255, (command[3] & 255) / 255, 1);
      } else if (command[0] === 1) {
        drawImmediateSolid(command[1], command[2], command[3], command[4],
          (command[5] & 255) / 255, (command[6] & 255) / 255, (command[7] & 255) / 255);
      } else if (command[0] === 2) {
        // Legacy direct text commands are prepared once per distinct value and
        // submitted through the same texture path as canonical text below.
        drawPreparedText(0, `score ${command[3]}`, command[1], command[2], 0.875, 0.965, 1, 1);
      }
    }
  };
  const preflightLegacyCommands = (renderer, frameCommands) => {
    for (const command of frameCommands) {
      if (command[0] === 1) {
        if (!renderer.solidFor()) throw gpuFailure("WebGL2 solid atlas allocation failed");
      } else if (command[0] === 2) {
        preflightTextResource(renderer, 0, `score ${command[3]}`);
      }
    }
  };
  const replayLegacyOnlyFrame = frameCommands => {
    if (frameCommands.length === 0) return;
    const batcher = getGpuBatcher();
    if (!batcher) return;
    beginFrameTextPreparation();
    preflightLegacyCommands(batcher, frameCommands);
    batcher.prepareFrame();
    batcher.clearPhysicalTarget(0, 0, 0, 1);
    replayLegacyCommands(batcher, frameCommands);
  };
  function executeCommands() {
    const frameCommands = commands.splice(0, commands.length);
    try {
      if (WEB_COMMAND_BUFFER) executeStasisBuffer(frameCommands);
      else if ((game.renderContractVersion ?? GFX_CMD_LEGACY_VERSION) === GFX_CMD_LEGACY_VERSION) {
        replayLegacyOnlyFrame(frameCommands);
      }
    } finally {
      finishFrameTextPreparation();
    }
  }

  function executeStasisBuffer(frameCommands) {
    const iLayout = game.memory.gfx_cmd_i32;
    const fLayout = game.memory.gfx_cmd_f32;
    if (!iLayout || !fLayout || !instance.exports.memory) {
      if ((game.renderContractVersion ?? GFX_CMD_LEGACY_VERSION) !== GFX_CMD_LEGACY_VERSION) return;
      replayLegacyOnlyFrame(frameCommands);
      return;
    }
    const i32 = new Int32Array(instance.exports.memory.buffer, iLayout.offset, iLayout.length);
    const f32 = new Float32Array(instance.exports.memory.buffer, fLayout.offset, fLayout.length);
    if (i32[GFX_I_MAGIC] !== GFX_CMD_MAGIC) {
      if ((game.renderContractVersion ?? GFX_CMD_LEGACY_VERSION) === GFX_CMD_LEGACY_VERSION) {
        replayLegacyOnlyFrame(frameCommands);
      }
      return;
    }
    const version = i32[GFX_I_VERSION];
    if (version !== GFX_CMD_VERSION && version !== GFX_CMD_LEGACY_VERSION) return;
    const publishedSprites = i32[GFX_I_SPRITE_COUNT];
    const publishedRuns = i32[GFX_I_SPRITE_RUN_COUNT];
    if (publishedSprites < 0 || publishedSprites > GFX_MAX_SPRITES
        || publishedRuns < 0 || publishedRuns > GFX_MAX_SPRITE_RUNS) return;
    for (let run = 0; run < publishedRuns; run += 1) {
      const base = GFX_I_SPRITE_RUN_BASE + run * GFX_SPRITE_RUN_STRIDE_I32;
      const first = i32[base];
      const count = i32[base + 1];
      if (first < 0 || count <= 0 || first + count > publishedSprites
          || i32[base + 2] < -1 || i32[base + 3] !== 0 || i32[base + 4] !== 0
          || i32[base + 5] !== 0 || i32[base + 6] !== 0 || i32[base + 7] !== 0) return;
    }
    for (let sprite = 0; sprite < publishedSprites; sprite += 1) {
      const baseI = GFX_I_SPRITE_BASE + sprite * GFX_SPRITE_STRIDE_I32;
      const baseF = GFX_F_SPRITE_BASE + sprite * GFX_SPRITE_STRIDE_F32;
      // Instance flag bit 0 (whole image) is the only defined flag; without it
      // the source crop must have a positive size.
      const fullSource = (i32[baseI + 2] & GFX_SPRITE_INSTANCE_FULL_SOURCE) !== 0;
      if (i32[baseI] === 0 || (i32[baseI + 2] & ~GFX_SPRITE_INSTANCE_FULL_SOURCE) !== 0) return;
      for (let field = 0; field < GFX_SPRITE_STRIDE_F32; field += 1) {
        if (!Number.isFinite(f32[baseF + field])) return;
      }
      if (f32[baseF + 2] <= 0 || f32[baseF + 3] <= 0 || f32[baseF + 4] < 0
          || f32[baseF + 5] < 0 || f32[baseF + 6] < 0 || f32[baseF + 7] < 0
          || (fullSource
            ? (f32[baseF + 4] !== 0 || f32[baseF + 5] !== 0 || f32[baseF + 6] !== 0 || f32[baseF + 7] !== 0)
            : (f32[baseF + 6] <= 0 || f32[baseF + 7] <= 0))
          || f32[baseF + 10] === 0 || f32[baseF + 11] === 0) return;
    }
    const spriteStride = GFX_SPRITE_STRIDE_F32;
    const textBase = GFX_F_TEXT_BASE;
    const batcher = getGpuBatcher();
    if (!batcher) return;
    const flags = i32[GFX_I_FLAGS];
    if (version >= 8 && !(flags & GFX_FLAG_PRESENT)) return;
    if (version >= 8 && (flags & ~(GFX_FLAG_CLEAR | GFX_FLAG_PRESENT))) return;
    const drawLine = index => {
      performanceWorkload.lines += 1;
      const base = GFX_F_LINE_BASE + index * GFX_LINE_STRIDE_F32;
      const dx = f32[base + 2] - f32[base];
      const dy = f32[base + 3] - f32[base + 1];
      const length = Math.hypot(dx, dy);
      if (length <= 0) return;
      drawImmediateSolid(f32[base], f32[base + 1] - 0.5, length, 1,
        f32[base + 4], f32[base + 5], f32[base + 6], f32[base + 7],
        Math.atan2(dy, dx), 0, 0.5);
    };
    const drawRectRun = (start, count, ordered) => {
      if (count <= 0) return;
      performanceWorkload.rectangles += count;
      const solid = batcher.solidFor();
      if (!solid) throw gpuFailure("WebGL2 solid atlas allocation failed");
      for (let first = 0; first < count; first += SPRITE_CAP) {
        const chunk = Math.min(SPRITE_CAP, count - first);
        for (let offset = 0; offset < chunk; offset += 1) {
          const index = ordered
            ? i32[GFX_I_ORDER_BASE + start + first + offset] % GFX_ORDER_KIND_SCALE
            : start + first + offset;
          const source = GFX_F_RECT_REVERSE_BASE - index * GFX_GEOMETRY_STRIDE_F32;
          writeQuad(offset * 16, f32[source], f32[source + 1], f32[source + 2], f32[source + 3],
            solid, f32[source + 4], f32[source + 5], f32[source + 6], f32[source + 7]);
        }
        batcher.drawSprites(spriteScratch, chunk, solid.page);
        performanceWorkload.batches += 1;
        performanceWorkload.drawCalls += 1;
        performanceWorkload.uploadedBytes += chunk * 16 * Float32Array.BYTES_PER_ELEMENT;
      }
      performanceWorkload.instances += count;
    };
    const spriteInfo = index => {
      const baseI = GFX_I_SPRITE_BASE + index * GFX_SPRITE_STRIDE_I32;
      const baseF = GFX_F_SPRITE_BASE + index * spriteStride;
      let resource = sprites.get(i32[baseI]);
      if (!resource?.ready || !resource.drawable || !resource.width || !resource.height) {
        if (resource?.error && isVisibleRuntimeError(resource.error)) {
          throw resource.error;
        }
        resource = deterministicMissingSprite();
      }
      const x = f32[baseF];
      const y = f32[baseF + 1];
      const width = f32[baseF + 2];
      const height = f32[baseF + 3];
      const cropRequested = !resource.missing
        && (i32[baseI + 2] & GFX_SPRITE_INSTANCE_FULL_SOURCE) === 0;
      const variant = resource.missing
        ? { key: "missing", drawable: resource.drawable, width: 2, height: 2 }
        : spriteVariantFor(resource, cropRequested);
      const logicalWidth = resource.logicalWidth || resource.width;
      const logicalHeight = resource.logicalHeight || resource.height;
      const logicalX = cropRequested ? f32[baseF + 4] : 0;
      const logicalY = cropRequested ? f32[baseF + 5] : 0;
      const logicalCropWidth = cropRequested ? f32[baseF + 6] : logicalWidth;
      const logicalCropHeight = cropRequested ? f32[baseF + 7] : logicalHeight;
      if (logicalX < 0 || logicalY < 0 || logicalCropWidth <= 0 || logicalCropHeight <= 0
          || logicalX + logicalCropWidth > logicalWidth
          || logicalY + logicalCropHeight > logicalHeight) return null;
      const u0 = logicalX / logicalWidth;
      const v0 = logicalY / logicalHeight;
      const u1 = (logicalX + logicalCropWidth) / logicalWidth;
      const v1 = (logicalY + logicalCropHeight) / logicalHeight;
      const tint = i32[baseI + 1] >>> 0;
      return { handle: i32[baseI], resource, variant, x, y, width, height,
        u0, v0, u1, v1,
        pivotX: f32[baseF + 8], pivotY: f32[baseF + 9],
        scaleX: f32[baseF + 10], scaleY: f32[baseF + 11],
        red: ((tint >>> 24) & 255) / 255, green: ((tint >>> 16) & 255) / 255,
        blue: ((tint >>> 8) & 255) / 255, alpha: (tint & 255) / 255,
        radians: f32[baseF + 12] * Math.PI / 180 };
    };
    const preparedSprites = new Map();
    const preparedSprite = index => {
      if (preparedSprites.has(index)) return preparedSprites.get(index);
      const info = spriteInfo(index);
      if (!info) {
        preparedSprites.set(index, null);
        return null;
      }
      const atlas = batcher.atlasFor(info.resource, info.variant);
      if (!atlas) throw gpuFailure("WebGL2 sprite atlas allocation failed");
      const prepared = { ...info, atlas };
      preparedSprites.set(index, prepared);
      return prepared;
    };
    const drawSprite = index => {
      performanceWorkload.sprites += 1;
      const info = preparedSprite(index);
      if (!info) return;
      const { atlas } = info;
      writeQuad(0,
        info.x + info.pivotX - info.pivotX * info.scaleX,
        info.y + info.pivotY - info.pivotY * info.scaleY,
        info.width * info.scaleX, info.height * info.scaleY, {
          u0: (atlas.x + info.u0 * atlas.width) / atlas.page.size,
          v0: (atlas.y + info.v0 * atlas.height) / atlas.page.size,
          u1: (atlas.x + info.u1 * atlas.width) / atlas.page.size,
          v1: (atlas.y + info.v1 * atlas.height) / atlas.page.size
        }, info.red, info.green, info.blue, info.alpha, info.radians,
        info.pivotX * info.scaleX, info.pivotY * info.scaleY);
      batcher.drawSprites(spriteScratch, 1, atlas.page);
      performanceWorkload.instances += 1;
      performanceWorkload.batches += 1;
      performanceWorkload.drawCalls += 1;
      performanceWorkload.uploadedBytes += 16 * Float32Array.BYTES_PER_ELEMENT;
    };
    const drawSpriteRun = (start, count) => {
      let offset = 0;
      while (offset < count) {
        let batchCount = 0;
        let page = null;
        while (offset + batchCount < count && batchCount < SPRITE_CAP) {
          const value = preparedSprite(start + offset + batchCount);
          if (!value) { if (batchCount === 0) offset += 1; break; }
          const { atlas } = value;
          if (!atlas || (page && atlas.page !== page)) break;
          page ||= atlas.page;
          writeQuad(batchCount * 16,
            value.x + value.pivotX - value.pivotX * value.scaleX,
            value.y + value.pivotY - value.pivotY * value.scaleY,
            value.width * value.scaleX, value.height * value.scaleY, {
              u0: (atlas.x + value.u0 * atlas.width) / atlas.page.size,
              v0: (atlas.y + value.v0 * atlas.height) / atlas.page.size,
              u1: (atlas.x + value.u1 * atlas.width) / atlas.page.size,
              v1: (atlas.y + value.v1 * atlas.height) / atlas.page.size
            }, value.red, value.green, value.blue, value.alpha, value.radians,
            value.pivotX * value.scaleX, value.pivotY * value.scaleY);
          batchCount += 1;
        }
        if (batchCount > 0) {
          batcher.drawSprites(spriteScratch, batchCount, page);
          performanceWorkload.instances += batchCount;
          performanceWorkload.batches += 1;
          performanceWorkload.drawCalls += 1;
          performanceWorkload.sprites += batchCount;
          performanceWorkload.uploadedBytes += batchCount * 16 * Float32Array.BYTES_PER_ELEMENT;
        }
        offset += batchCount;
      }
    };
    // Decode adjacent semantic rectangles and sprite runs into one private
    // ordered 64-byte quad stream. Rectangles sample a host-owned white atlas
    // texel; no synthetic handle or physical page enters guest-visible data.
    const drawMixedOrderRun = (firstOrder, orderLength) => {
      let itemCount = 0;
      for (let offset = 0; offset < orderLength; offset += 1) {
        const entry = i32[GFX_I_ORDER_BASE + firstOrder + offset];
        const kind = Math.floor(entry / GFX_ORDER_KIND_SCALE);
        const index = entry % GFX_ORDER_KIND_SCALE;
        if (kind === GFX_ORDER_RECT) itemCount += 1;
        else {
          const runBase = GFX_I_SPRITE_RUN_BASE + index * GFX_SPRITE_RUN_STRIDE_I32;
          itemCount += i32[runBase + 1];
        }
      }
      if (itemCount < 2) return false;
      let batchCount = 0;
      let batchRects = 0;
      let batchSprites = 0;
      let page = null;
      let executionDomain = null;
      const flush = () => {
        if (batchCount === 0) return;
        batcher.drawSprites(spriteScratch, batchCount, page);
        performanceWorkload.instances += batchCount;
        performanceWorkload.rectangles += batchRects;
        performanceWorkload.sprites += batchSprites;
        performanceWorkload.batches += 1;
        performanceWorkload.drawCalls += 1;
        performanceWorkload.uploadedBytes += batchCount * 16 * Float32Array.BYTES_PER_ELEMENT;
        batchCount = 0;
        batchRects = 0;
        batchSprites = 0;
        page = null;
        executionDomain = null;
      };
      const emit = (kind, index, domain, preferredPage = null) => {
        if (kind !== GFX_ORDER_RECT && executionDomain !== null && executionDomain !== domain) flush();
        if (kind !== GFX_ORDER_RECT) executionDomain = domain;
        let atlas;
        let value;
        if (kind === GFX_ORDER_RECT) {
          atlas = batcher.solidFor(page || preferredPage);
        } else {
          value = preparedSprite(index);
          if (!value) {
            flush();
            return;
          }
          atlas = value.atlas;
        }
        if (!atlas) {
          throw gpuFailure("WebGL2 atlas allocation failed");
        }
        if (page && atlas.page !== page) flush();
        if (batchCount >= SPRITE_CAP) flush();
        executionDomain = domain;
        page = atlas.page;
        const target = batchCount * 16;
        if (kind === GFX_ORDER_RECT) {
          const source = GFX_F_RECT_REVERSE_BASE - index * GFX_GEOMETRY_STRIDE_F32;
          spriteScratch[target] = f32[source];
          spriteScratch[target + 1] = f32[source + 1];
          spriteScratch[target + 2] = f32[source + 2];
          spriteScratch[target + 3] = f32[source + 3];
          for (let uv = 4; uv < 8; uv += 1) spriteScratch[target + uv] = atlas.uv;
          spriteScratch[target + 8] = f32[source + 4];
          spriteScratch[target + 9] = f32[source + 5];
          spriteScratch[target + 10] = f32[source + 6];
          spriteScratch[target + 11] = f32[source + 7];
          spriteScratch[target + 12] = 0;
          spriteScratch[target + 13] = 1;
          spriteScratch[target + 14] = f32[source + 2] * 0.5;
          spriteScratch[target + 15] = f32[source + 3] * 0.5;
          batchRects += 1;
        } else {
          spriteScratch[target] = value.x + value.pivotX - value.pivotX * value.scaleX;
          spriteScratch[target + 1] = value.y + value.pivotY - value.pivotY * value.scaleY;
          spriteScratch[target + 2] = value.width * value.scaleX;
          spriteScratch[target + 3] = value.height * value.scaleY;
          spriteScratch[target + 4] = (atlas.x + value.u0 * atlas.width) / atlas.page.size;
          spriteScratch[target + 5] = (atlas.y + value.v0 * atlas.height) / atlas.page.size;
          spriteScratch[target + 6] = (atlas.x + value.u1 * atlas.width) / atlas.page.size;
          spriteScratch[target + 7] = (atlas.y + value.v1 * atlas.height) / atlas.page.size;
          spriteScratch[target + 8] = value.red;
          spriteScratch[target + 9] = value.green;
          spriteScratch[target + 10] = value.blue;
          spriteScratch[target + 11] = value.alpha;
          spriteScratch[target + 12] = Math.sin(value.radians);
          spriteScratch[target + 13] = Math.cos(value.radians);
          spriteScratch[target + 14] = value.pivotX * value.scaleX;
          spriteScratch[target + 15] = value.pivotY * value.scaleY;
          batchSprites += 1;
        }
        batchCount += 1;
      };
      try {
        for (let offset = 0; offset < orderLength; offset += 1) {
          const entry = i32[GFX_I_ORDER_BASE + firstOrder + offset];
          const kind = Math.floor(entry / GFX_ORDER_KIND_SCALE);
          const index = entry % GFX_ORDER_KIND_SCALE;
          if (kind === GFX_ORDER_RECT) {
            let preferredPage = null;
            if (!page) {
              for (let lookahead = offset + 1; lookahead < orderLength; lookahead += 1) {
                const future = i32[GFX_I_ORDER_BASE + firstOrder + lookahead];
                if (Math.floor(future / GFX_ORDER_KIND_SCALE) !== GFX_ORDER_SPRITE) continue;
                const futureRun = GFX_I_SPRITE_RUN_BASE
                  + (future % GFX_ORDER_KIND_SCALE) * GFX_SPRITE_RUN_STRIDE_I32;
                const futureValue = preparedSprite(i32[futureRun]);
                if (futureValue) preferredPage = futureValue.atlas.page;
                break;
              }
            }
            emit(kind, index, executionDomain, preferredPage);
          } else {
            const runBase = GFX_I_SPRITE_RUN_BASE + index * GFX_SPRITE_RUN_STRIDE_I32;
            const first = i32[runBase];
            const count = i32[runBase + 1];
            const domain = `${i32[runBase + 2]}|${i32[runBase + 3]}|${i32[runBase + 4]}|${i32[runBase + 5]}|${i32[runBase + 6]}|${i32[runBase + 7]}`;
            for (let item = 0; item < count; item += 1) emit(kind, first + item, domain);
          }
        }
        flush();
        return true;
      } catch (error) {
        throw error;
      }
    };
    const textInvocation = index => {
      const baseI = GFX_I_TEXT_BASE + index * GFX_TEXT_STRIDE_I32;
      const baseF = textBase + index * GFX_TEXT_STRIDE_F32;
      const offset = i32[baseI + 1];
      const cached = offset < 0 ? cachedText.get(-offset) : null;
      const fontHandle = cached ? cached.font : i32[baseI];
      if (fontHandle !== 0 && !fonts.has(fontHandle)) return;
      let text = cached ? cached.text : "";
      if (!cached && game.memory.gfx_cmd_u8) {
        const bytesLayout = game.memory.gfx_cmd_u8;
        const bytes = new Uint8Array(instance.exports.memory.buffer, bytesLayout.offset + offset, i32[baseI + 2]);
        text = new TextDecoder().decode(bytes);
      }
      return { fontHandle, text, x: f32[baseF], y: f32[baseF + 1],
        red: f32[baseF + 2], green: f32[baseF + 3], blue: f32[baseF + 4], alpha: f32[baseF + 5] };
    };
    const prepareTextInvocation = invocation => {
      if (!invocation) return;
      preflightTextResource(batcher, invocation.fontHandle, invocation.text);
    };
    const drawText = index => {
      performanceWorkload.text += 1;
      const invocation = textInvocation(index);
      if (!invocation) return;
      drawPreparedText(invocation.fontHandle, invocation.text, invocation.x, invocation.y,
        invocation.red, invocation.green, invocation.blue, invocation.alpha);
    };
    const lineCount = Math.max(0, Math.min(i32[GFX_I_LINE_COUNT], GFX_MAX_LINES));
    const spriteCount = Math.max(0, Math.min(i32[GFX_I_SPRITE_COUNT], GFX_MAX_SPRITES));
    const spriteRunCount = Math.max(0, Math.min(i32[GFX_I_SPRITE_RUN_COUNT], GFX_MAX_SPRITE_RUNS));
    const textCount = Math.max(0, Math.min(i32[GFX_I_TEXT_COUNT], GFX_MAX_TEXT));
    const rectCount = Math.max(0, Math.min(i32[GFX_I_RECT_COUNT], GFX_MAX_GEOMETRY - lineCount));
    const orderCount = Math.max(0, Math.min(i32[GFX_I_ORDER_COUNT], GFX_MAX_ORDER));
    const clipCount = Math.max(0, Math.min(i32[GFX_I_CLIP_COUNT], GFX_MAX_CLIPS));
    const prepareSolid = () => {
      if (!batcher.solidFor()) throw gpuFailure("WebGL2 solid atlas allocation failed");
    };
    const prepareSpriteRun = run => {
      const base = GFX_I_SPRITE_RUN_BASE + run * GFX_SPRITE_RUN_STRIDE_I32;
      const first = i32[base];
      const count = i32[base + 1];
      for (let item = 0; item < count; item += 1) preparedSprite(first + item);
    };
    beginFrameTextPreparation();
    preflightLegacyCommands(batcher, frameCommands);
    if (orderCount > 0) {
      for (let order = 0; order < orderCount; order += 1) {
        const encoded = i32[GFX_I_ORDER_BASE + order];
        const kind = Math.floor(encoded / GFX_ORDER_KIND_SCALE);
        const index = encoded % GFX_ORDER_KIND_SCALE;
        if ((kind === GFX_ORDER_LINE && index < lineCount)
            || (kind === GFX_ORDER_RECT && index < rectCount)) prepareSolid();
        else if (kind === GFX_ORDER_SPRITE && index < spriteRunCount) prepareSpriteRun(index);
        else if (kind === GFX_ORDER_TEXT && index < textCount) {
          prepareTextInvocation(textInvocation(index));
        }
      }
    } else {
      if (lineCount > 0 || rectCount > 0) prepareSolid();
      for (let run = 0; run < spriteRunCount; run += 1) prepareSpriteRun(run);
      for (let index = 0; index < textCount; index += 1) {
        prepareTextInvocation(textInvocation(index));
      }
    }
    batcher.prepareFrame();
    batcher.clearPhysicalTarget(0, 0, 0, 1);
    replayLegacyCommands(batcher, frameCommands);
    if (flags & GFX_FLAG_CLEAR) {
      batcher.beginLogicalFrame(f32[GFX_F_CLEAR_BASE], f32[GFX_F_CLEAR_BASE + 1],
        f32[GFX_F_CLEAR_BASE + 2], Math.max(0, Math.min(1, f32[GFX_F_CLEAR_BASE + 3])));
    }
    const clipStack = [];
    const pushClip = index => {
      if (index < 0 || index >= clipCount) return;
      const base = GFX_F_CLIP_BASE + index * GFX_CLIP_STRIDE_F32;
      let clip = {
        x: f32[base], y: f32[base + 1],
        width: Math.max(0, f32[base + 2]), height: Math.max(0, f32[base + 3])
      };
      const parent = clipStack[clipStack.length - 1];
      if (parent) {
        const x = Math.max(parent.x, clip.x);
        const y = Math.max(parent.y, clip.y);
        const right = Math.min(parent.x + parent.width, clip.x + clip.width);
        const bottom = Math.min(parent.y + parent.height, clip.y + clip.height);
        clip = { x, y, width: Math.max(0, right - x), height: Math.max(0, bottom - y) };
      }
      clipStack.push(clip);
      batcher.setClip(clip);
    };
    const popClip = () => {
      if (clipStack.length === 0) return;
      clipStack.pop();
      batcher.setClip(clipStack[clipStack.length - 1] || null);
    };
    performanceWorkload.commands += lineCount + rectCount + spriteCount + textCount;
    if (orderCount > 0) {
      for (let order = 0; order < orderCount; order += 1) {
        const encoded = i32[GFX_I_ORDER_BASE + order];
        const kind = Math.floor(encoded / GFX_ORDER_KIND_SCALE);
        const index = encoded % GFX_ORDER_KIND_SCALE;
        if (kind === GFX_ORDER_RECT || kind === GFX_ORDER_SPRITE) {
          let mixedLength = 1;
          while (order + mixedLength < orderCount) {
            const next = i32[GFX_I_ORDER_BASE + order + mixedLength];
            const nextKind = Math.floor(next / GFX_ORDER_KIND_SCALE);
            if (nextKind !== GFX_ORDER_RECT && nextKind !== GFX_ORDER_SPRITE) break;
            mixedLength += 1;
          }
          if (drawMixedOrderRun(order, mixedLength)) {
            order += mixedLength - 1;
            continue;
          }
        }
        if (kind === GFX_ORDER_CLIP_PUSH) pushClip(index);
        else if (kind === GFX_ORDER_CLIP_POP && index === 0) popClip();
        else if (kind === GFX_ORDER_LINE && index < lineCount) drawLine(index);
        else if (kind === GFX_ORDER_SPRITE && index < spriteRunCount) {
          const runBase = GFX_I_SPRITE_RUN_BASE + index * GFX_SPRITE_RUN_STRIDE_I32;
          drawSpriteRun(i32[runBase], i32[runBase + 1]);
        }
        else if (kind === GFX_ORDER_TEXT && index < textCount) drawText(index);
        else if (kind === GFX_ORDER_RECT && index < rectCount) {
          let runCount = 1;
          while (order + runCount < orderCount) {
            const next = i32[GFX_I_ORDER_BASE + order + runCount];
            if (Math.floor(next / GFX_ORDER_KIND_SCALE) !== GFX_ORDER_RECT
                || next % GFX_ORDER_KIND_SCALE >= rectCount) break;
            runCount += 1;
          }
          drawRectRun(order, runCount, true);
          order += runCount - 1;
        }
      }
    } else {
      for (let index = 0; index < lineCount; index += 1) drawLine(index);
      drawRectRun(0, rectCount, false);
      for (let run = 0; run < spriteRunCount; run += 1) {
        const runBase = GFX_I_SPRITE_RUN_BASE + run * GFX_SPRITE_RUN_STRIDE_I32;
        drawSpriteRun(i32[runBase], i32[runBase + 1]);
      }
      for (let index = 0; index < textCount; index += 1) drawText(index);
    }
    batcher.setClip(null);
  }

  function sdlScancode(code) {
    if (/^Key[A-Z]$/.test(code)) return code.charCodeAt(3) - 65 + 4;
    if (/^Digit[1-9]$/.test(code)) return Number(code[5]) + 29;
    const values = {
      Digit0: 39, Enter: 40, Escape: 41, Backspace: 42, Tab: 43, Space: 44,
      Minus: 45, Equal: 46, BracketLeft: 47, BracketRight: 48, Backslash: 49,
      Semicolon: 51, Quote: 52, Backquote: 53, Comma: 54, Period: 55, Slash: 56,
      CapsLock: 57, PrintScreen: 70, ScrollLock: 71, Pause: 72, Insert: 73,
      Home: 74, PageUp: 75, Delete: 76, End: 77, PageDown: 78,
      ArrowRight: 79, ArrowLeft: 80, ArrowDown: 81, ArrowUp: 82,
      NumLock: 83, NumpadDivide: 84, NumpadMultiply: 85, NumpadSubtract: 86,
      NumpadAdd: 87, NumpadEnter: 88, NumpadDecimal: 99, IntlBackslash: 100,
      ContextMenu: 101, ControlLeft: 224, ShiftLeft: 225, AltLeft: 226,
      MetaLeft: 227, ControlRight: 228, ShiftRight: 229, AltRight: 230, MetaRight: 231
    };
    if (/^F(?:[1-9]|1[0-2])$/.test(code)) return Number(code.slice(1)) + 57;
    if (/^Numpad[1-9]$/.test(code)) return Number(code[6]) + 88;
    if (code === "Numpad0") return 98;
    return values[code];
  }

  function observedInputSlots(config) {
    const usage = config.replayCompatibility;
    const supported = usage?.schema === "stasis.replay_compatibility.v1" && usage.host_frame_schema_version === 4;
    const integers = observedSlots(supported ? usage.observed_i32 : null, 768);
    const floats = observedSlots(supported ? usage.observed_f32 : null, 64);
    const keys = integers?.filter(index => index >= hostKeyBase && index < hostKeyEnd) ?? null;
    const bulkPointerI32 = integers?.filter(index => index >= hostKeyEnd && index < hostPointerI32End).length
      === hostPointerI32End - hostKeyEnd;
    const bulkPointerF32 = floats?.filter(index => index < hostPointerF32End).length === hostPointerF32End;
    const pointerFields = new Uint16Array(pointers.length);
    pointerFields.fill((integers === null ? 0x0f : 0) | (floats === null ? 0x3f0 : 0));
    for (const index of integers ?? []) {
      if (index < hostKeyEnd || index >= hostPointerI32End) continue;
      const offset = index - hostKeyEnd;
      pointerFields[offset >> 2] |= 1 << (offset % 4);
    }
    for (const index of floats ?? []) {
      if (index < hostPointerF32End) pointerFields[Math.floor(index / 6)] |= 1 << (4 + index % 6);
    }
    // Plan the observed slots that need an explicit zero, including reserved lanes and absent pointers.
    return {
      keys: keys?.length === hostKeyEnd - hostKeyBase ? null : keys,
      zeroI32: integers?.filter(index => (index >= 1 && index < 7)
        || index >= (bulkPointerI32 ? hostPointerI32End : hostKeyEnd)) ?? null,
      zeroF32: floats?.filter(index => index >= 61 || (!bulkPointerF32 && index < hostPointerF32End)) ?? null,
      bulkPointerI32, bulkPointerF32,
      pointerFields
    };
  }

  function observedSlots(fields, length) {
    if (!Array.isArray(fields)) return null;
    const slots = new Set();
    for (const field of fields) {
      const index = field?.index;
      if (!Number.isInteger(index) || index < 0 || index >= length) return null;
      slots.add(index);
    }
    return slots.size === length ? null : Array.from(slots);
  }

  function updateHeldScancode(code, change) {
    const scancode = sdlScancode(code);
    if (!Number.isInteger(scancode) || scancode < 0 || scancode >= hostKeyEnd - hostKeyBase) return;
    const slot = hostKeyBase + scancode;
    const count = (heldScancodes.get(slot) ?? 0) + change;
    if (count === 0) heldScancodes.delete(slot);
    else heldScancodes.set(slot, count);
  }

  function getHostFrameViews() {
    const buffer = instance?.exports.memory?.buffer;
    if (!buffer) return null;
    if (cachedHostFrameViews?.buffer !== buffer) {
      const iLayout = game.memory.host_i32;
      const fLayout = game.memory.host_f32;
      if (!iLayout || !fLayout) return null;
      cachedHostFrameViews = {
        buffer,
        i32: new Int32Array(buffer, iLayout.offset, iLayout.length),
        f32: new Float32Array(buffer, fLayout.offset, fLayout.length)
      };
    }
    return cachedHostFrameViews;
  }

  function writeHostFrame(timestamp) {
    const bounds = canvas.getBoundingClientRect?.() || {};
    syncDisplayState(bounds);
    const views = getHostFrameViews();
    if (!views) {
      resizeGenerationPending = false;
      return;
    }
    const { i32, f32 } = views;
    const { keys: boundKeys, zeroI32, zeroF32, pointerFields } = inputSlots;
    if (zeroI32 === null) {
      i32.fill(0);
    } else {
      if (inputSlots.bulkPointerI32) i32.fill(0, hostKeyEnd, hostPointerI32End);
      for (let i = 0; i < zeroI32.length; i++) i32[zeroI32[i]] = 0;
    }
    if (zeroF32 === null) {
      f32.fill(0);
    } else {
      if (inputSlots.bulkPointerF32) f32.fill(0, 0, hostPointerF32End);
      for (let i = 0; i < zeroF32.length; i++) f32[zeroF32[i]] = 0;
    }
    const gameplayBlocked = WEB_PORTAL_RUNTIME && isAdGameplayBlocked();
    if (WEB_PORTAL_RUNTIME && gameplayBlocked) clearGameplayInput();
    const elapsedMs = timestamp - startedAt;
    const focused = document.hasFocus() ? 1 : 0;
    i32[0] = Math.floor(elapsedMs) | 0;
    i32[7] = 0;
    i32[8] = 0;
    i32[9] = 0;
    i32[10] = tickIndex++;
    i32[11] = resized ? 1 : 0;
    i32[12] = hostDesktopDimension(globalThis.screen?.width, display.cssWidth);
    i32[13] = hostDesktopDimension(globalThis.screen?.height, display.cssHeight);
    i32[14] = 4;
    i32[15] = (focused ? 2 : 0) | (document.hidden ? 4 : 0) | (resized ? 8 : 0);
    i32[16] = playgroundEnabled && !replayController ? 60 : 0;
    i32[17] = focused;
    i32[18] = document.hidden ? 1 : 0;
    i32[19] = Math.floor(elapsedMs * 1000) | 0;
    i32[20] = Math.round(display.logicalWidth);
    i32[21] = Math.round(display.logicalHeight);
    i32[22] = Math.round(display.cssWidth);
    i32[23] = Math.round(display.cssHeight);
    i32[24] = display.backingWidth;
    i32[25] = display.backingHeight;
    i32[26] = 0;
    i32[27] = 0;
    i32[28] = Math.round(display.logicalWidth);
    i32[29] = Math.round(display.logicalHeight);
    i32[30] = display.displayGeneration;
    i32[31] = display.densityGeneration;
    if (boundKeys === null) {
      if (zeroI32 !== null) i32.fill(0, hostKeyBase, hostKeyEnd);
      if (!gameplayBlocked) for (const slot of heldScancodes.keys()) i32[slot] = 1;
    } else {
      for (let i = 0; i < boundKeys.length; i++) {
        const slot = boundKeys[i];
        i32[slot] = !gameplayBlocked && heldScancodes.has(slot) ? 1 : 0;
      }
    }
    // Slots are stable through a contact. Count spans holes up to the last
    // active slot or unconsumed edge, as in the native SDL host.
    for (let slot = 0; slot < pointers.length; ++slot) {
      const p = pointers[slot];
      if (p.cancelPending || !(p.hover || p.down || p.wentDown || p.wentUp)) continue;
      // Refit held contacts without moving press/release coordinates.
      if (!p.wentDown && !p.wentUp) {
        const position = logicalPointerPosition(p.clientX, p.clientY, bounds);
        p.x = position.x;
        p.y = position.y;
        p.hover = p.hover && position.inside;
        if (!p.hover && !p.down) continue;
      }
      i32[7] = slot + 1;
      const fields = pointerFields[slot];
      const ii = hostKeyEnd + slot * 4;
      const ff = slot * 6;
      if (fields & (1 << 0)) i32[ii] = p.id;
      if (fields & (1 << 1)) i32[ii + 1] = p.down ? 1 : 0;
      if (fields & (1 << 2)) i32[ii + 2] = p.wentDown ? 1 : 0;
      if (fields & (1 << 3)) i32[ii + 3] = p.wentUp ? 1 : 0;
      if (fields & (1 << 4)) f32[ff] = p.x;
      if (fields & (1 << 5)) f32[ff + 1] = p.y;
      if (fields & (1 << 6)) f32[ff + 2] = p.dx;
      if (fields & (1 << 7)) f32[ff + 3] = p.dy;
      if (fields & (1 << 8)) f32[ff + 4] = display.logicalWidth ? p.x / display.logicalWidth : 0;
      if (fields & (1 << 9)) f32[ff + 5] = display.logicalHeight ? p.y / display.logicalHeight : 0;
    }
    f32[48] = display.contentScale;
    f32[49] = display.rasterScale;
    f32[50] = display.logicalWidth;
    f32[51] = display.logicalHeight;
    f32[52] = 0;
    f32[53] = 0;
    f32[54] = display.logicalWidth;
    f32[55] = display.logicalHeight;
    f32[56] = display.availableWidth;
    f32[57] = display.availableHeight;
    f32[58] = display.effectiveDpr;
    f32[59] = display.scaleX;
    f32[60] = display.scaleY;
    document.body.dataset.hostTick = String(i32[10]);
    document.body.dataset.hostTimeMs = String(i32[0]);
    if (resized) document.body.dataset.resizeTick = String(i32[10]);
    resized = false;
    resizeGenerationPending = false;
  }

  function hostFrameViews() {
    const views = getHostFrameViews();
    if (!views) throw new Error("replay requires canonical HostFrame memory metadata");
    return views;
  }

  function finishHostFrame() {
    clearExternalActionGesture();
    for (const p of pointers) {
      // A cancellation must produce a gap in this slot before reusing it.
      if (p.cancelPending) {
        p.cancelPending = false;
        continue;
      }
      p.wentDown = p.wentUp = false;
      p.dx = p.dy = 0;
    }
  }

  function exportedI32(name) {
    // A Wasm global is exported under its path; one in linear memory is read
    // at its layout offset.
    const value = instance?.exports[name];
    if (value && typeof value.value === "number") return value.value;
    const layout = game.memory?.[name];
    const memory = instance?.exports.memory;
    return layout && memory ? new DataView(memory.buffer).getInt32(layout.offset, true) : undefined;
  }

  function setCanvasSize(width, height) {
    setLogicalCanvas(width, height);
  }

  function markResized() {
    requestDisplaySync();
  }

  function applyWindowRequest() {
    const sequence = exportedI32("host_req_seq");
    if (sequence === undefined || sequence === lastWindowRequest) return;
    lastWindowRequest = sequence;
    const flags = exportedI32("host_req_flags") || 0;
    const width = exportedI32("host_req_window_w_px") || display.logicalWidth;
    const height = exportedI32("host_req_window_h_px") || display.logicalHeight;
    if (flags & 1) {
      canvas.style.width = "";
      canvas.style.height = "";
      setCanvasSize(width, height);
      pendingFullscreen = false;
      document.body.dataset.windowMode = "windowed";
    } else if (flags & 2) {
      pendingFullscreen = true;
      document.body.dataset.windowMode = "fullscreen-pending";
    } else if (flags & 4) {
      setCanvasSize(width, height);
      document.body.dataset.windowMode = "maximized";
    } else if (flags & 8) {
      // set_canvas_size: only the logical canvas changes; the page keeps its
      // layout and window mode
      setCanvasSize(width, height);
    }
    document.body.dataset.windowRequestSeq = String(sequence);
  }

  async function applyFullscreenGesture() {
    if (pendingFullscreen === undefined) return;
    try {
      if (pendingFullscreen && !document.fullscreenElement) await canvas.requestFullscreen();
      if (!pendingFullscreen && document.fullscreenElement) await document.exitFullscreen();
      document.body.dataset.windowMode = pendingFullscreen ? "fullscreen" : "windowed";
      pendingFullscreen = undefined;
    } catch (error) {
      document.body.dataset.fullscreenError = String(error);
    }
  }

  function frame(timestamp) {
    if (playgroundEnabled) {
      commitPendingPlaygroundSwap();
      if (playgroundPaused && playgroundSteps === 0) {
        resetPlaygroundClock(timestamp);
        requestAnimationFrame(frame);
        return;
      }
    }
    if (!getGpuBatcher()) {
      // Context loss suspends publication. The restore event makes the same
      // visible WebGL2 renderer recreatable; there is no alternate backend.
      if (playgroundEnabled) resetPlaygroundClock(timestamp);
      requestAnimationFrame(frame);
      return;
    }
    const playgroundTickTimestamps = playgroundEnabled && !replayController
      ? takePlaygroundTickTimestamps(timestamp) : null;
    const shouldRender = playgroundEnabled && !replayController
      ? shouldRenderPlayground(timestamp) : true;
    if (playgroundTickTimestamps && playgroundTickTimestamps.length === 0 && !shouldRender) {
      requestAnimationFrame(frame);
      return;
    }
    applyWindowRequest();
    let tickMs = 0;
    const tickTimestamps = playgroundTickTimestamps || [timestamp];
    for (let index = 0; index < tickTimestamps.length; index += 1) {
      if (playgroundTickTimestamps && index > 0) finishHostFrame();
      if (replayController) {
        try {
          const host = hostFrameViews();
          replayController.applyHostFrame(replayTick, host.i32, host.f32);
          document.body.dataset.hostTick = String(replayTick);
        } catch (error) {
          publishReplayFailure(error);
          return;
        }
      } else {
        writeHostFrame(tickTimestamps[index]);
      }
      const tickStart = performance.now();
      try {
        instance.exports.tick();
        if (replayController) replayController.verifyTick(replayTick);
      } catch (error) {
        if (replayController) {
          publishReplayFailure(error);
          return;
        }
        if (playgroundEnabled) {
          document.body.dataset.playgroundFrameError = String(error?.message || error).slice(0, 512);
          completePlaygroundStep();
          requestAnimationFrame(frame);
          return;
        }
        throw error;
      }
      tickMs += performance.now() - tickStart;
    }
    advanceLoadingHold(timestamp);
    if (!shouldRender) {
      if (tickTimestamps.length > 0) {
        finishHostFrame();
        completePlaygroundStep();
      }
      requestAnimationFrame(frame);
      return;
    }
    const wasmRenderStart = performance.now();
    const constructionReset = instance.exports.gfx_cmd_construction_reset;
    const constructionFinish = instance.exports.gfx_cmd_construction_finish;
    if ((typeof constructionReset === "function") !== (typeof constructionFinish === "function")) {
      throw new Error("render construction lifecycle requires matching reset and finish exports");
    }
    const lifecycleVersion = typeof constructionReset === "function" ? 1 : 0;
    if ((game.renderConstructionLifecycleVersion ?? 0) !== lifecycleVersion) {
      throw new Error(`render construction lifecycle mismatch: package=${game.renderConstructionLifecycleVersion ?? 0} runtime=${lifecycleVersion}`);
    }
    const renderContractVersion = game.renderContractVersion ?? GFX_CMD_LEGACY_VERSION;
    const expectedRenderContractVersion = lifecycleVersion === 1
      ? GFX_CMD_VERSION : GFX_CMD_LEGACY_VERSION;
    if (renderContractVersion !== expectedRenderContractVersion) {
      throw new Error(`render contract mismatch: package=${renderContractVersion} lifecycle=${lifecycleVersion} expected=${expectedRenderContractVersion}`);
    }
    if (typeof constructionReset === "function") constructionReset();
    const renderResult = instance.exports.render();
    const constructionResult = typeof constructionFinish === "function"
      ? constructionFinish(renderResult ?? 0) : (renderResult ?? 0);
    if (constructionResult !== 0) {
      commands.length = 0;
      document.body.dataset.guestStopped = String(constructionResult);
      if (playgroundEnabled) {
        if (tickTimestamps.length > 0) {
          finishHostFrame();
          completePlaygroundStep();
        }
        requestAnimationFrame(frame);
      }
      return;
    }
    const wasmRenderMs = performance.now() - wasmRenderStart;
    performanceWorkload.commands = 0;
    performanceWorkload.lines = 0;
    performanceWorkload.rectangles = 0;
    performanceWorkload.sprites = 0;
    performanceWorkload.text = 0;
    performanceWorkload.instances = 0;
    performanceWorkload.batches = 0;
    performanceWorkload.drawCalls = 0;
    performanceWorkload.composites = 0;
    performanceWorkload.renderSubmissions = 0;
    performanceWorkload.uploadedBytes = 0;
    performanceWorkload.textureBinds = 0;
    performanceWorkload.atlasTransitions = 0;
    performanceWorkload.pipelineBoundaries = 0;
    performanceBackend = "WebGL2";
    gpuBatcher.resetFrameMetrics();
    const replayStart = performance.now();
    try {
      executeCommands();
    } catch (error) {
      publishGpuError(error, "frame");
      document.body.dataset.backend = performanceBackend;
      if (tickTimestamps.length > 0) completePlaygroundStep();
      requestAnimationFrame(frame);
      return;
    }
    clearGpuError("frame");
    const browserReplayMs = performance.now() - replayStart;
    const atlasMetrics = gpuBatcher?.metrics?.();
    performanceWorkload.atlasPages = atlasMetrics?.pages ?? -1;
    performanceWorkload.atlasLiveEntries = atlasMetrics?.liveEntries ?? -1;
    performanceWorkload.atlasAllocatedBytes = atlasMetrics?.allocatedBytes ?? -1;
    performanceWorkload.atlasUploadCount = atlasMetrics?.uploadCount ?? -1;
    performanceWorkload.atlasUploadBytes = atlasMetrics?.uploadBytes ?? -1;
    performanceWorkload.textureBinds = atlasMetrics?.frameTextureBinds ?? 0;
    performanceWorkload.atlasTransitions = atlasMetrics?.frameAtlasTransitions ?? 0;
    publishDisplayReceipt();
    const renderMs = wasmRenderMs + browserReplayMs;
    const frameWorkMs = tickMs + renderMs;
    const renderPrepMs = -1;
    const gpuSubmitMs = -1;
    const gpuExecutionMs = -1;
    const presentWaitMs = -1;
    frames += 1;
    if (hud) {
      recordPerformanceWorst(timestamp, tickMs, renderMs, wasmRenderMs, browserReplayMs, frameWorkMs);
    }
    performanceWorkload.renderSubmissions = performanceWorkload.drawCalls + performanceWorkload.composites;
    const underBudget = frameWorkMs <= 16.67;
    if (hud) {
      const uploadText = performanceWorkload.uploadedBytes > 0 ? ` · uploaded ${performanceWorkload.uploadedBytes} B` : "";
      const instanceText = ` · instances ${performanceWorkload.instances} · batches ${performanceWorkload.batches}`;
      const atlasText = performanceWorkload.atlasPages >= 0
        ? ` · atlas ${performanceWorkload.atlasPages} pages/${performanceWorkload.atlasLiveEntries} live · ${performanceWorkload.atlasAllocatedBytes} B · uploads total ${performanceWorkload.atlasUploadCount}` : "";
      hud.textContent = `${performanceBackend} · frame ${frames}\ntick ${tickMs.toFixed(3)} ms (worst ${worstTick.toFixed(3)}) · guest render ${wasmRenderMs.toFixed(3)} ms (worst ${worstWasmRender.toFixed(3)})\nhost replay ${browserReplayMs.toFixed(3)} ms (worst ${worstBrowserReplay.toFixed(3)})\nframe work ${frameWorkMs.toFixed(3)} ms (worst ${worstFrameWork.toFixed(3)}) · ${underBudget ? "UNDER 16.67 ms" : "OVER 16.67 ms"}\ncommands ${performanceWorkload.commands} · lines ${performanceWorkload.lines} · rects ${performanceWorkload.rectangles} · sprites ${performanceWorkload.sprites} · text ${performanceWorkload.text}\ndraws ${performanceWorkload.drawCalls} · composites ${performanceWorkload.composites} · submissions ${performanceWorkload.renderSubmissions} · binds ${performanceWorkload.textureBinds} · atlas transitions ${performanceWorkload.atlasTransitions}${instanceText}${uploadText}${atlasText}`;
    }
    document.body.dataset.frames = String(frames);
    document.body.dataset.tickMs = tickMs.toFixed(3);
    document.body.dataset.renderMs = renderMs.toFixed(3);
    document.body.dataset.wasmRenderMs = wasmRenderMs.toFixed(3);
    document.body.dataset.browserReplayMs = browserReplayMs.toFixed(3);
    document.body.dataset.frameWorkMs = frameWorkMs.toFixed(3);
    document.body.dataset.backend = performanceBackend;
    document.body.dataset.hostReplayMs = browserReplayMs.toFixed(3);
    document.body.dataset.renderPrepMs = String(renderPrepMs);
    document.body.dataset.gpuSubmitMs = String(gpuSubmitMs);
    document.body.dataset.gpuExecutionMs = String(gpuExecutionMs);
    document.body.dataset.presentWaitMs = String(presentWaitMs);
    document.body.dataset.commands = String(performanceWorkload.commands);
    document.body.dataset.lines = String(performanceWorkload.lines);
    document.body.dataset.rectangles = String(performanceWorkload.rectangles);
    document.body.dataset.sprites = String(performanceWorkload.sprites);
    document.body.dataset.text = String(performanceWorkload.text);
    document.body.dataset.instances = String(performanceWorkload.instances);
    document.body.dataset.batches = String(performanceWorkload.batches);
    document.body.dataset.drawCalls = String(performanceWorkload.drawCalls);
    document.body.dataset.composites = String(performanceWorkload.composites);
    document.body.dataset.renderSubmissions = String(performanceWorkload.renderSubmissions);
    document.body.dataset.uploadedBytes = String(performanceWorkload.uploadedBytes);
    document.body.dataset.textureBinds = String(performanceWorkload.textureBinds);
    document.body.dataset.atlasTransitions = String(performanceWorkload.atlasTransitions);
    document.body.dataset.pipelineBoundaries = String(performanceWorkload.pipelineBoundaries);
    document.body.dataset.atlasPages = String(performanceWorkload.atlasPages);
    document.body.dataset.atlasLiveEntries = String(performanceWorkload.atlasLiveEntries);
    document.body.dataset.atlasAllocatedBytes = String(performanceWorkload.atlasAllocatedBytes);
    document.body.dataset.atlasUploadCount = String(performanceWorkload.atlasUploadCount);
    document.body.dataset.atlasUploadBytes = String(performanceWorkload.atlasUploadBytes);
    document.body.dataset.preparedTextEntries = String(preparedText.size);
    document.body.dataset.preparedTextBytes = String(preparedTextBytes);
    document.body.dataset.worstTickMs = worstTick.toFixed(3);
    document.body.dataset.worstRenderMs = worstRender.toFixed(3);
    document.body.dataset.worstWasmRenderMs = worstWasmRender.toFixed(3);
    document.body.dataset.worstBrowserReplayMs = worstBrowserReplay.toFixed(3);
    document.body.dataset.worstFrameWorkMs = worstFrameWork.toFixed(3);
    document.body.dataset.underBudget = String(underBudget);
    if (instance.exports.player_x) document.body.dataset.playerX = String(instance.exports.player_x.value);
    if (tickTimestamps.length > 0) {
      finishHostFrame();
      completePlaygroundStep();
    }
    if (replayController) {
      if (replayController.completed) {
        document.body.dataset.replayState = "complete";
        document.body.dataset.replayTick = String(replayTick);
        return;
      }
      replayTick += 1;
    }
    requestAnimationFrame(frame);
  }

  function logicalPointerPosition(clientX, clientY, bounds) {
    const width = Math.max(1, finitePositive(bounds.width, display.cssWidth));
    const height = Math.max(1, finitePositive(bounds.height, display.cssHeight));
    const left = bounds.left ?? 0;
    const top = bounds.top ?? 0;
    const right = Number.isFinite(bounds.right) ? bounds.right : left + width;
    const bottom = Number.isFinite(bounds.bottom) ? bounds.bottom : top + height;
    const x = Math.round(Math.max(0, Math.min(display.logicalWidth,
      (clientX - left) * display.logicalWidth / width)));
    const y = Math.round(Math.max(0, Math.min(display.logicalHeight,
      (clientY - top) * display.logicalHeight / height)));
    const inside = clientX >= left && clientX <= right && clientY >= top && clientY <= bottom;
    return { x, y, inside };
  }

  function updatePointer(event, slot) {
    const pointer = pointers[slot];
    const bounds = canvas.getBoundingClientRect();
    const position = logicalPointerPosition(event.clientX, event.clientY, bounds);
    const fields = inputSlots.pointerFields[slot] | inputSlots.pointerFields[0];
    // Playground candidates may begin reading deltas at the next boundary.
    const trackX = playgroundEnabled || (fields & (1 << 6));
    const trackY = playgroundEnabled || (fields & (1 << 7));
    if (trackX || trackY) {
      // Map both samples using the same bounds so resizing is not input motion.
      const previous = pointer.clientX === null ? pointer
        : logicalPointerPosition(pointer.clientX, pointer.clientY, bounds);
      if (trackX) pointer.dx += position.x - previous.x;
      if (trackY) pointer.dy += position.y - previous.y;
    }
    pointer.x = position.x;
    pointer.y = position.y;
    pointer.clientX = event.clientX;
    pointer.clientY = event.clientY;
    pointer.id = event.pointerId | 0;
    pointer.hover = event.pointerType !== "touch" && position.inside;
  }

  function pointerSlot(event, press = false) {
    const id = event.pointerId | 0;
    if (event.pointerType !== "touch") return !pointer.down || pointer.id === id ? 0 : -1;
    let free = -1;
    for (let slot = 1; slot < pointers.length; ++slot) {
      const p = pointers[slot];
      if (p.down && p.id === id) return slot;
      if (free < 0 && !p.down && !p.wentUp) free = slot;
    }
    return press ? free : -1;
  }

  function mirrorTouch(slot, event, press = false) {
    if (!slot) return;
    const p = pointers[slot];
    // Never take the mouse slot away from a held pointer or retarget a
    // secondary finger when the primary one lifts.
    if (pointer.down) {
      if (pointer.id !== p.id) return;
    } else if (!press || event.isPrimary === false || pointer.wentUp) {
      return;
    }
    const pending = pointer.cancelPending;
    Object.assign(pointer, p);
    pointer.cancelPending ||= pending;
  }

  function cancelPointer(event) {
    for (const p of pointers) {
      if (!p.down || (event.pointerId | 0) !== p.id) continue;
      p.hover = p.down = p.wentDown = p.wentUp = false;
      p.cancelPending = true;
      p.dx = p.dy = 0;
    }
  }
  addEventListener("keydown", event => {
    if (!event.repeat && !keys.has(event.code)) markExternalActionGesture();
    if (event.code === "F3" && hud) {
      setPerformanceHudVisible(!performanceHudVisible);
      event.preventDefault();
      return;
    }
    if (WEB_PORTAL_RUNTIME && isAdGameplayBlocked()) {
      clearGameplayInput();
      if (["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Space"].includes(event.code)) event.preventDefault();
      return;
    }
    if (event.repeat && !keys.has(event.code)) return;
    if (!keys.has(event.code)) updateHeldScancode(event.code, 1);
    keys.add(event.code);
    // @stasis-feature audio begin
    void enableWebAudio(true);
    // @stasis-feature audio end
    void applyFullscreenGesture();
    if (["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Space"].includes(event.code)) event.preventDefault();
  });
  addEventListener("keyup", event => {
    if (keys.delete(event.code)) updateHeldScancode(event.code, -1);
    if (WEB_PORTAL_RUNTIME && isAdGameplayBlocked()) clearGameplayInput();
    void applyFullscreenGesture();
  });
  canvas.addEventListener("pointermove", event => {
    if (WEB_PORTAL_RUNTIME && isAdGameplayBlocked()) { clearGameplayInput(); return; }
    const slot = pointerSlot(event);
    if (slot < 0) return;
    updatePointer(event, slot);
    mirrorTouch(slot, event);
  });
  // @stasis-feature audio begin
  addEventListener("pointerdown", () => { void enableWebAudio(true); }, { passive: true });
  // @stasis-feature audio end
  canvas.addEventListener("pointerdown", event => {
    if (WEB_PORTAL_RUNTIME && isAdGameplayBlocked()) { clearGameplayInput(); return; }
    const slot = pointerSlot(event, true);
    if (slot < 0) return;
    const p = pointers[slot];
    if (!p.down) {
      markExternalActionGesture();
      if (slot > 0) {
        p.clientX = event.clientX;
        p.clientY = event.clientY;
      }
    }
    updatePointer(event, slot);
    p.down = p.wentDown = true;
    mirrorTouch(slot, event, true);
    canvas.setPointerCapture(event.pointerId);
    void applyFullscreenGesture();
  });
  canvas.addEventListener("pointerleave", event => {
    if (event.pointerType !== "touch") pointer.hover = false;
  });
  canvas.addEventListener("pointerup", event => {
    if (WEB_PORTAL_RUNTIME && isAdGameplayBlocked()) { clearGameplayInput(); return; }
    const slot = pointerSlot(event);
    if (slot < 0 || !pointers[slot].down) return;
    updatePointer(event, slot);
    pointers[slot].down = false;
    pointers[slot].wentUp = true;
    mirrorTouch(slot, event);
  });
  canvas.addEventListener("pointercancel", cancelPointer);
  canvas.addEventListener("lostpointercapture", cancelPointer);
  function resetGameplayInput() {
    clearExternalActionGesture();
    clearGameplayInput();
  }
  addEventListener("blur", resetGameplayInput);
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) resetGameplayInput();
  });
  addEventListener("resize", markResized);
  addEventListener("orientationchange", markResized);
  if (window.visualViewport) window.visualViewport.addEventListener("resize", markResized);
  addEventListener("stasis-viewport-extent", markResized);
  document.addEventListener("fullscreenchange", markResized);
  // @stasis-feature audio begin
  void enableWebAudio(false);
  // @stasis-feature audio end

  async function wasmBytes() {
    const response = await fetch("__STASIS_WASM_URL__");
    if (!response.ok) throw new Error(`failed to load game.wasm: ${response.status}`);
    // The packager records the decoded size, so progress stays exact when the
    // server compresses the transfer. Other hosts fall back to Content-Length.
    const total = Number("__STASIS_WASM_BYTES__") || Number(response.headers?.get?.("content-length")) || 0;
    const reader = total > 0 ? response.body?.getReader?.() : null;
    if (!reader) return response.arrayBuffer();
    const chunks = [];
    let received = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      chunks.push(value);
      received += value.byteLength;
      setLoadingProgress(LOADING_CODE_SHARE * Math.min(1, received / total));
    }
    const bytes = new Uint8Array(received);
    let offset = 0;
    for (const chunk of chunks) {
      bytes.set(chunk, offset);
      offset += chunk.byteLength;
    }
    return bytes.buffer;
  }

  window.STASIS_RUNTIME_PROMISE = (async () => {
    try {
      setLoading("Preparing…", "loading");
      if (atlasBudgetError) throw atlasBudgetError;
      if (spriteAtlasPageSizeError) throw spriteAtlasPageSizeError;
      if (!getGpuBatcher()) {
        throw activeGpuErrors.get("renderer") || new Error("WebGL2 is required by the Stasis Web renderer");
      }
      if (WEB_PORTAL_RUNTIME) {
        await initializeAdLifecycle();
        callAdVoid("resetGuest");
      }
      if (playgroundEnabled) {
        instance = await initializePlayground(playgroundBoot);
      } else {
        const result = await WebAssembly.instantiate(await wasmBytes(), imports);
        instance = result.instance;
      }
      setLoadingProgress(LOADING_CODE_SHARE);
      if (stringLiteralTableVersion !== STRING_LITERAL_TABLE_VERSION) {
        throw new Error(`string literal table version mismatch: package=${stringLiteralTableVersion} runtime=${STRING_LITERAL_TABLE_VERSION}`);
      }
      const wasmCollectionViewAbi = instance.exports.__stasis_collection_view_abi_version;
      const wasmCollectionViewAbiVersion = wasmCollectionViewAbi instanceof WebAssembly.Global
        ? Number(wasmCollectionViewAbi.value) : 0;
      if (collectionViewAbiVersion !== COLLECTION_VIEW_ABI_VERSION
        || wasmCollectionViewAbiVersion !== COLLECTION_VIEW_ABI_VERSION) {
        throw new Error(`collection view ABI mismatch: package=${collectionViewAbiVersion} wasm=${wasmCollectionViewAbiVersion} runtime=${COLLECTION_VIEW_ABI_VERSION}`);
      }
      let replayModule = null;
      let replayBridge = null;
      let replayBytes = null;
      if (replaySource !== null) {
        if (!replaySource) throw new Error("stasis-replay requires a same-origin replay URL");
        if (!WEB_REPLAY_RUNTIME || !game.replayControllerUrl || !game.replayIdentity || !game.replayCompatibility?.state_snapshot) {
          throw new Error("this Web package does not contain replay compatibility metadata");
        }
        replayModule = await import(new URL(game.replayControllerUrl, globalThis.location.href).href);
        replayBridge = replayModule.createWasmReplayBridge({
          exports: instance.exports,
          descriptor: game.replayCompatibility.state_snapshot,
        });
        replayBytes = await replayModule.fetchReplayBytes(replaySource);
      }
      if (replayModule) {
        const host = hostFrameViews();
        host.i32.fill(0);
        host.f32.fill(0);
      } else {
        writeHostFrame(performance.now());
      }
      activeHostFunctions = buildHostFunctionMap(game, instance.exports);
      const mainResult = instance.exports.main();
      finishHostFrame();
      window.STASIS_HOST = Object.freeze({
        invoke(name, ...args) {
          const record = activeHostFunctions.get(name);
          if (!record) throw new Error(`host export '${name}' is not declared`);
          if (args.length !== record.signature.parameters.length) throw new Error("host export argument count mismatch");
          const values = args.map((value, index) => {
            const type = record.signature.parameters[index];
            if (type === "bool") {
              if (typeof value !== "boolean") throw new Error("host export requires bool argument");
              return value ? 1 : 0;
            }
            if (!Number.isInteger(value) || value < -2147483648 || value > 2147483647) {
              throw new Error("host export requires i32 argument");
            }
            return value;
          });
          return instance.exports[record.symbol](...values);
        }
      });
      if (typeof window.STASIS_HOST_READY === "function") await window.STASIS_HOST_READY(window.STASIS_HOST);
      if (replayModule) {
        replayController = replayModule.createReplayController(replayBytes, {
          packageIdentity: game.replayIdentity,
          hashAdapter: replayBridge.hashAdapter,
        });
        replayController.initialize({
          restoreInitialState: initialState => replayBridge.initialStateRestorer.restoreInitialState(initialState),
        });
        document.body.dataset.replayState = "playing";
        document.body.dataset.replayFrames = String(replayController.frameCount);
      }
      applyWindowRequest();
      const startupAssets = [
        ...Array.from(sprites.values(), resource => resource.readyPromise),
        ...fontLoads.values()
      ];
      setLoading("Loading assets…", "loading");
      for (const load of startupAssets) {
        const settle = trackStartupLoad();
        Promise.resolve(load).then(settle, settle);
      }
      await Promise.all(startupAssets);
      await document.fonts.ready;
      beginLoadingHold();
      fonts.forEach(calibrateFont);
      document.body.dataset.ready = "true";
      document.body.dataset.runtime = "wasm";
      document.body.dataset.mainResult = String(mainResult);
      if (playgroundEnabled) {
        document.body.dataset.playgroundGeneration = String(playgroundGeneration);
        resolvePlaygroundReady({ generation: playgroundGeneration, layoutDigest: playgroundMetadata.layoutDigest });
      }
      requestAnimationFrame(frame);
    } catch (error) {
      document.body.dataset.ready = "false";
      if (replaySource !== null) publishReplayFailure(error);
      if (isVisibleRuntimeError(error)) publishGpuError(error, "startup");
      setLoading(`Unable to start this game. ${String(error && error.message || error)}`, "failed");
      if (instance) {
        for (const [label, name] of [
          ["debugPhaseCount", "state.active_run_definition.phase_count"],
          ["debugSimulationTicks", "state.game.simulation_ticks"],
          ["debugRunEnabled", "state.active_run_definition.enabled"]
        ]) {
          const value = instance.exports[name];
          if (value instanceof WebAssembly.Global) document.body.dataset[label] = String(value.value);
        }
      }
      errorBox.textContent = String(error && error.stack || error);
      if (playgroundEnabled) rejectPlaygroundReady(error);
      throw error;
    }
  })();
})();
